//! Bounded HTTP byte-range transfers for pinned downloads.

use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, RANGE};
use reqwest::{StatusCode, header::HeaderMap};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::Duration;

const MAX_WORKERS: u64 = 8;
const MIN_PART_BYTES: u64 = 4 * 1024 * 1024;
const BUFFER_BYTES: usize = 64 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Build the HTTPS client used to fetch pinned model files.
pub fn model_client(connect_timeout: Duration, timeout: Duration) -> Result<Client, reqwest::Error> {
    Client::builder()
        .https_only(true)
        .http1_only()
        // ModelScope's redirected weight CDN returns 403 when User-Agent is missing.
        .user_agent("VOD-Scout")
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .build()
}

/// Download exactly `expected_bytes` into a caller-owned writable staging file, replacing its
/// contents. `progress` runs on the calling thread with cumulative bytes, starting at zero.
/// Returning `false` cancels with [`ErrorKind::Interrupted`]. The client controls network
/// timeouts, including how long in-flight requests can take to stop after cancellation.
///
/// On success the file is positioned at the start. Verify its pinned checksum before publishing.
/// Discard the staging file on error, when it may contain an incomplete transfer.
pub fn download_file(client: &Client, url: &str, expected_bytes: u64, output: &mut File, progress: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
    download_file_with_workers(client, url, expected_bytes, output, progress, range_workers(expected_bytes))
}

/// Download with the same size and cancellation checks using a single HTTP response.
pub fn download_file_serial(client: &Client, url: &str, expected_bytes: u64, output: &mut File, progress: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
    download_file_with_workers(client, url, expected_bytes, output, progress, 1)
}

fn download_file_with_workers(
    client: &Client,
    url: &str,
    expected_bytes: u64,
    output: &mut File,
    progress: &mut dyn FnMut(u64) -> bool,
    workers: u64,
) -> io::Result<()> {
    let mut progress = Progress::start(progress)?;
    output.set_len(0)?;
    output.rewind()?;
    let transfer = Transfer { client, url, bytes: expected_bytes };
    match transfer.probe(workers)? {
        Plan::Stream(response) => stream(response, expected_bytes, output, &mut progress)?,
        Plan::Parallel(workers) => transfer.parallel_or_stream(workers, output, &mut progress)?,
    }
    output.rewind()
}

/// Stream straight into the installer's verifying sink with one GET.
pub(crate) fn stream_into(client: &Client, url: &str, bytes: u64, sink: &mut dyn Write, report: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
    let mut progress = Progress::start(report)?;
    stream(Transfer { client, url, bytes }.request(None)?, bytes, sink, &mut progress)
}

/// Adapt the transfer to a sequential sink. The range workers use a private spool only when the
/// server supports ranges, keeping the sink's own verification and publication in control.
pub(crate) fn download_into(
    client: &Client,
    url: &str,
    expected_bytes: u64,
    work_dir: &Path,
    sink: &mut dyn Write,
    report: &mut dyn FnMut(u64) -> bool,
) -> io::Result<()> {
    let mut progress = Progress::start(report)?;
    let transfer = Transfer { client, url, bytes: expected_bytes };
    match transfer.probe(range_workers(expected_bytes))? {
        Plan::Stream(response) => stream(response, expected_bytes, sink, &mut progress),
        Plan::Parallel(workers) => {
            let mut spool = tempfile::tempfile_in(work_dir)?;
            match transfer.parallel(workers, &mut spool, &mut progress) {
                Ok(()) => {}
                Err(RangeError::Failed(error)) => return Err(error),
                Err(RangeError::Unsupported) => {
                    drop(spool);
                    progress.update(0)?;
                    return stream(transfer.request(None)?, expected_bytes, sink, &mut progress);
                }
            }
            spool.rewind()?;
            copy_body(&mut spool, expected_bytes, |buf, _| {
                progress.update(expected_bytes)?;
                sink.write_all(buf)
            })
        }
    }
}

fn range_workers(bytes: u64) -> u64 {
    (bytes / MIN_PART_BYTES).min(MAX_WORKERS)
}

struct Progress<'a> {
    report: &'a mut dyn FnMut(u64) -> bool,
    peak: u64,
}

impl<'a> Progress<'a> {
    fn start(report: &'a mut dyn FnMut(u64) -> bool) -> io::Result<Self> {
        let mut progress = Self { report, peak: 0 };
        progress.update(0)?;
        Ok(progress)
    }

    fn update(&mut self, received: u64) -> io::Result<()> {
        // A server can reject further ranges even after a successful probe. A streaming retry
        // overwrites those bytes, so hold the high water mark until the retry catches up.
        self.peak = self.peak.max(received);
        if (self.report)(self.peak) { Ok(()) } else { Err(stopped()) }
    }
}

struct Transfer<'a> {
    client: &'a Client,
    url: &'a str,
    bytes: u64,
}

struct Range {
    start: u64,
    end: u64,
}

impl Range {
    fn len(&self) -> u64 {
        self.end - self.start + 1
    }
}

enum Plan {
    Stream(Response),
    Parallel(u64),
}

enum RangeError {
    Unsupported,
    Failed(io::Error),
}

impl From<io::Error> for RangeError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

impl Transfer<'_> {
    fn request(&self, range: Option<&Range>) -> io::Result<Response> {
        let mut request = self.client.get(self.url).header(ACCEPT_ENCODING, "identity");
        if let Some(range) = range {
            request = request.header(RANGE, format!("bytes={}-{}", range.start, range.end));
        }
        request.send().map_err(|error| {
            // Redirect URLs can contain signed credentials. Report the host without the URL.
            let host = error.url().and_then(|url| url.host_str()).unwrap_or("the download server").to_owned();
            io::Error::other(format!("{host}: {}", error.without_url()))
        })
    }

    fn probe(&self, workers: u64) -> io::Result<Plan> {
        if workers < 2 {
            return Ok(Plan::Stream(self.request(None)?));
        }
        let first = Range { start: 0, end: 0 };
        let mut response = self.request(Some(&first))?;
        match response.status() {
            StatusCode::PARTIAL_CONTENT => {
                validate_range(&response, &first, self.bytes)?;
                response.read_exact(&mut [0])?;
                expect_eof(&mut response)?;
                Ok(Plan::Parallel(workers))
            }
            // HTTP servers may ignore Range and send the full body. Keep that response.
            StatusCode::OK => Ok(Plan::Stream(response)),
            status if rejects_range(status) => {
                drop(response);
                Ok(Plan::Stream(self.request(None)?))
            }
            _ => Err(status_error(&response)),
        }
    }

    fn parallel_or_stream(&self, workers: u64, output: &mut File, progress: &mut Progress<'_>) -> io::Result<()> {
        match self.parallel(workers, output, progress) {
            Ok(()) => Ok(()),
            Err(RangeError::Failed(error)) => Err(error),
            Err(RangeError::Unsupported) => {
                output.set_len(0)?;
                output.rewind()?;
                progress.update(0)?;
                stream(self.request(None)?, self.bytes, output, progress)
            }
        }
    }

    fn parallel(&self, workers: u64, output: &mut File, progress: &mut Progress<'_>) -> Result<(), RangeError> {
        let output = Mutex::new(output);
        let stop = AtomicBool::new(false);
        let received = AtomicU64::new(0);
        let (finished, results) = mpsc::channel();
        let part_size = self.bytes / workers;
        thread::scope(|scope| {
            for i in 0..workers {
                let start = i * part_size;
                let end = if i + 1 == workers { self.bytes - 1 } else { start + part_size - 1 };
                let (output, stop, received, finished) = (&output, &stop, &received, finished.clone());
                scope.spawn(move || {
                    let result = self.download_range(Range { start, end }, output, stop, received);
                    let _ = finished.send(result);
                });
            }
            drop(finished);
            let mut remaining = workers;
            while remaining != 0 {
                let result = results.recv_timeout(PROGRESS_INTERVAL);
                if let Err(error) = progress.update(received.load(Relaxed)) {
                    stop.store(true, Relaxed);
                    return Err(error.into());
                }
                match result {
                    Ok(Ok(())) => remaining -= 1,
                    Ok(Err(error)) => {
                        stop.store(true, Relaxed);
                        return Err(error);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Err(io::Error::other("the HTTP range workers stopped").into()),
                }
            }
            Ok(())
        })
    }

    fn download_range(&self, range: Range, output: &Mutex<&mut File>, stop: &AtomicBool, received: &AtomicU64) -> Result<(), RangeError> {
        if stop.load(Relaxed) {
            return Err(stopped().into());
        }
        let mut response = self.request(Some(&range))?;
        match response.status() {
            StatusCode::PARTIAL_CONTENT => validate_range(&response, &range, self.bytes)?,
            status if status == StatusCode::OK || rejects_range(status) => return Err(RangeError::Unsupported),
            _ => return Err(status_error(&response).into()),
        }
        copy_body(&mut response, range.len(), |buf, offset| {
            if stop.load(Relaxed) {
                return Err(stopped());
            }
            {
                let mut file = output.lock().map_err(|_| io::Error::other("the staging file lock was poisoned"))?;
                file.seek(SeekFrom::Start(range.start + offset))?;
                file.write_all(buf)?;
            }
            received.fetch_add(buf.len() as u64, Relaxed);
            Ok(())
        })?;
        Ok(())
    }
}

fn validate_range(response: &Response, range: &Range, bytes: u64) -> io::Result<()> {
    let headers = response.headers();
    let mut values = headers.get_all(CONTENT_RANGE).iter();
    let actual = values.next().and_then(|value| parse_range(value.to_str().ok()?));
    if actual != Some((range.start, range.end, bytes)) || values.next().is_some() {
        return Err(io::Error::new(ErrorKind::InvalidData, "the server returned an unexpected Content-Range"));
    }
    validate_body(response, range.len())
}

fn parse_range(value: &str) -> Option<(u64, u64, u64)> {
    fn decimal(value: &str) -> Option<u64> {
        if value.bytes().all(|byte| byte.is_ascii_digit()) { value.parse().ok() } else { None }
    }

    let (unit, value) = value.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (span, total) = value.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    Some((decimal(start)?, decimal(end)?, decimal(total)?))
}

fn identity_encoded(headers: &HeaderMap) -> bool {
    headers.get_all(CONTENT_ENCODING).iter().all(|value| value.as_bytes().eq_ignore_ascii_case(b"identity"))
}

fn validate_body(response: &Response, bytes: u64) -> io::Result<()> {
    if !identity_encoded(response.headers()) {
        return Err(io::Error::new(ErrorKind::InvalidData, "the server unexpectedly encoded the download"));
    }
    if let Some(len) = response.content_length()
        && len != bytes
    {
        return Err(io::Error::new(ErrorKind::InvalidData, format!("the download response has {len} bytes, expected {bytes}")));
    }
    Ok(())
}

fn stream(mut response: Response, bytes: u64, output: &mut dyn Write, progress: &mut Progress<'_>) -> io::Result<()> {
    if response.status() != StatusCode::OK {
        return Err(status_error(&response));
    }
    validate_body(&response, bytes)?;
    copy_body(&mut response, bytes, |buf, offset| {
        output.write_all(buf)?;
        progress.update(offset + buf.len() as u64)
    })
}

fn copy_body(source: &mut impl Read, bytes: u64, mut write: impl FnMut(&[u8], u64) -> io::Result<()>) -> io::Result<()> {
    let mut buffer = [0; BUFFER_BYTES];
    let mut offset = 0;
    while offset < bytes {
        let limit = (bytes - offset).min(BUFFER_BYTES as u64) as usize;
        let read = source.read(&mut buffer[..limit])?;
        if read == 0 {
            return Err(io::Error::new(ErrorKind::UnexpectedEof, format!("the download response ended after {offset} of {bytes} bytes")));
        }
        write(&buffer[..read], offset)?;
        offset += read as u64;
    }
    expect_eof(source)
}

fn expect_eof(source: &mut impl Read) -> io::Result<()> {
    if source.read(&mut [0])? == 0 { Ok(()) } else { Err(io::Error::new(ErrorKind::InvalidData, "the download response exceeded its expected length")) }
}

fn rejects_range(status: StatusCode) -> bool {
    matches!(status, StatusCode::BAD_REQUEST | StatusCode::RANGE_NOT_SATISFIABLE | StatusCode::NOT_IMPLEMENTED)
}

fn status_error(response: &Response) -> io::Error {
    let host = response.url().host_str().unwrap_or("the download server");
    io::Error::other(format!("{host} answered {}", response.status()))
}

fn stopped() -> io::Error {
    io::Error::new(ErrorKind::Interrupted, "stopped")
}
