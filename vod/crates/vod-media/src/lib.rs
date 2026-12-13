//! FLV live-stream recordings as FilmCraft media sources.
//!
//! [`vod_flv::scan`] indexes the file once (tag headers only); pictures and sound are read back
//! packet by packet through the [`filmcraft_media::SharedReader`], so a recording of several
//! hours never sits in memory.
//!
//! - Video (H.264, HEVC): GOP-aware random access through [`filmcraft_codecs::gop::GopCache`].
//!   A file with one sequence header gets one decoder from [`filmcraft_codecs::make_video_decoder`]
//!   (hardware first, where registered). A file whose stream restarted with new parameters (a
//!   reconnect, a resolution change) switches decoders where the configuration changes; see
//!   [`video`].
//! - Audio (AAC): packets run on from one another, sample-exact, resynchronising to their
//!   millisecond stamps only across real gaps ([`filmcraft_codecs::audio::contiguous_starts`]).
//!
//! [`register`] puts [`reader_opener`] in front of FilmCraft's own reader openers.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod audio;
mod video;

use std::sync::Arc;

use filmcraft_codecs::gop::GopCache;
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedReader, SharedSource};
use filmcraft_time::Tick;

/// The reader as the FLV scanner's byte source.
struct Bytes<'a>(&'a SharedReader);

impl vod_flv::ReadAt for Bytes<'_> {
    fn size(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

/// Read one packet's payload.
fn read_packet(reader: &SharedReader, p: &vod_flv::Packet) -> std::io::Result<Vec<u8>> {
    vod_flv::read_packet(&Bytes(reader), p)
}

/// An FLV recording: H.264 / HEVC video and AAC audio.
pub struct FlvSource {
    info: MediaInfo,
    reader: SharedReader,
    video: Option<video::VideoTable>,
    cache: GopCache,
    audio: Option<audio::AudioTrack>,
}

impl FlvSource {
    /// Index the file behind `reader` (tag headers only); packets are read on demand.
    pub fn open(name: &str, reader: SharedReader) -> Result<Self, MediaError> {
        let index = vod_flv::scan(&Bytes(&reader)).map_err(|e| match e {
            vod_flv::Error::Io(e) => MediaError::Io(format!("{name}: {e}")),
            vod_flv::Error::Cancelled => MediaError::Cancelled,
            e => MediaError::Unsupported(e.to_string()),
        })?;
        let duration = Tick::from_rational(index.duration_ms().max(0), 1, 1000);
        let video = video::VideoTable::new(&index, duration);
        let audio = audio::AudioTrack::new(&index, &reader).map_err(|e| MediaError::Io(format!("{name}: {e}")))?;
        if video.is_none() && audio.is_none() {
            return Err(MediaError::Unsupported("the FLV file has no H.264, HEVC or AAC stream FilmCraft can play".into()));
        }
        let info = MediaInfo {
            name: name.to_string(),
            kind: if video.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly },
            duration,
            video: video.as_ref().map(|v| v.info.clone()),
            audio_streams: audio.as_ref().map(|a| a.info.clone()).into_iter().collect(),
            container: "FLV".into(),
            start_timecode: None,
            file_size: Some(reader.len()),
        };
        Ok(Self { info, reader, video, cache: GopCache::new(None), audio })
    }
}

/// A media time as the millisecond stamp to look a frame up by (rounded to the nearest: FLV
/// stamps are frame times rounded to the millisecond).
fn stamp(t: Tick) -> i64 {
    t.max(Tick::ZERO).to_rational_round(1, 1000)
}

impl MediaSource for FlvSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>, MediaError> {
        let table = self.video.as_ref().ok_or(MediaError::NoStream("video"))?;
        let late = filmcraft_media::cancel::catch_up().map(|m| stamp(req.time - m));
        let samples = video::Samples { table, reader: &self.reader };
        Ok(self.cache.frame_late(&samples, stamp(req.time), late)?)
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        let a = self.audio.as_ref().ok_or(MediaError::NoStream("audio"))?;
        a.read(&self.reader, start, frames, sample_rate)
    }
}

/// [`filmcraft_media::ReaderOpener`] for FLV files.
pub fn reader_opener(name: &str, head: &[u8], reader: &SharedReader) -> Option<Result<SharedSource, MediaError>> {
    if !vod_flv::sniff(head) {
        return None;
    }
    Some(FlvSource::open(name, reader.clone()).map(|s| Arc::new(s) as SharedSource))
}

/// Put [`reader_opener`] in front of FilmCraft's reader openers (repeated calls are harmless).
pub fn register() {
    filmcraft_codecs::register_reader_opener(reader_opener);
}
