//! The one pass over the tag headers that builds the [`Index`].

use crate::{Error, Index, Packet, ReadAt, VideoCodec, VideoConfig, sniff};

/// Bytes read per window; tag headers inside one window cost no extra read.
const WINDOW: usize = 1 << 20;
/// A timestamp this far below the newest one starts a new time base (a restarted stream).
const BACKWARD_JUMP_MS: i64 = 1000;
/// `onMetaData` larger than this is skipped (real ones are a few hundred bytes).
const MAX_SCRIPT: u32 = 1 << 16;
/// Tags between progress callbacks.
const REPORT_EVERY: u32 = 4096;

/// Index the whole file.
pub fn scan(src: &(impl ReadAt + ?Sized)) -> Result<Index, Error> {
    scan_with(src, &mut |_| true)
}

/// [`scan`] that reports the byte position now and then; `progress` returns false to cancel.
pub fn scan_with(src: &(impl ReadAt + ?Sized), progress: &mut dyn FnMut(u64) -> bool) -> Result<Index, Error> {
    let len = src.size();
    let mut win = Window { src, len, start: 0, buf: Vec::new() };
    let header = win.get(0, 9)?.ok_or(Error::NotFlv)?;
    if !sniff(header) {
        return Err(Error::NotFlv);
    }
    let data_offset = u64::from(be32(&header[5..9]));
    let mut state = State::default();
    // the first PreviousTagSize (always 0) follows the header
    let mut pos = data_offset + 4;
    let mut tags = 0u32;
    while let Some(h) = win.get(pos, 11)? {
        tags = tags.wrapping_add(1);
        if tags.is_multiple_of(REPORT_EVERY) && !progress(pos) {
            return Err(Error::Cancelled);
        }
        let (kind, size, raw_ts) = (h[0], be24(&h[1..4]), i64::from(be24(&h[4..7]) | u32::from(h[7]) << 24));
        let body = pos + 11;
        let next = body + u64::from(size) + 4;
        if next > len {
            break;
        }
        // bit 5 marks an encrypted tag; nothing in it can be decoded
        if kind & 0x20 == 0 {
            match kind & 0x1f {
                8 => state.audio(&mut win, body, size, raw_ts)?,
                9 => state.video(&mut win, body, size, raw_ts)?,
                18 if size <= MAX_SCRIPT => state.script(&mut win, body, size)?,
                _ => {}
            }
        }
        pos = next;
    }
    let mut index = state.finish()?;
    index.truncated_bytes = len.saturating_sub(pos);
    Ok(index)
}

/// A read window over the source.
struct Window<'a, R: ReadAt + ?Sized> {
    src: &'a R,
    len: u64,
    start: u64,
    buf: Vec<u8>,
}

impl<R: ReadAt + ?Sized> Window<'_, R> {
    /// `n` bytes at `offset`, or `None` past the end of the file.
    fn get(&mut self, offset: u64, n: usize) -> std::io::Result<Option<&[u8]>> {
        if offset.checked_add(n as u64).is_none_or(|end| end > self.len) {
            return Ok(None);
        }
        let inside = offset >= self.start && offset + n as u64 <= self.start + self.buf.len() as u64;
        if !inside {
            let take = (self.len - offset).min(WINDOW.max(n) as u64) as usize;
            self.buf.resize(take, 0);
            self.src.read_at(offset, &mut self.buf)?;
            self.start = offset;
        }
        let at = (offset - self.start) as usize;
        Ok(self.buf.get(at..at + n))
    }
}

/// Timestamps made to keep rising across a restarted stream.
#[derive(Default)]
struct Clock {
    offset: i64,
    newest: Option<i64>,
    jumps: u32,
}

impl Clock {
    fn map(&mut self, raw: i64) -> i64 {
        let mut t = raw + self.offset;
        if let Some(newest) = self.newest
            && t < newest - BACKWARD_JUMP_MS
        {
            self.offset = newest - raw;
            self.jumps += 1;
            t = newest;
        }
        self.newest = Some(self.newest.map_or(t, |n| n.max(t)));
        t
    }
}

#[derive(Default)]
struct State {
    index: Index,
    clock: Clock,
}

impl State {
    fn video<R: ReadAt + ?Sized>(&mut self, win: &mut Window<'_, R>, body: u64, size: u32, raw_ts: i64) -> std::io::Result<()> {
        let Some(head) = win.get(body, size.min(8) as usize)? else {
            return Ok(());
        };
        let Some(tag) = video_tag(head) else {
            return Ok(());
        };
        let skip = tag.header_len;
        if size <= skip {
            return Ok(());
        }
        let (offset, payload) = (body + u64::from(skip), size - skip);
        let track = &mut self.index.video;
        if tag.sequence_header {
            let Some(record) = win.get(offset, payload as usize)? else {
                return Ok(());
            };
            let config = VideoConfig { codec: tag.codec, record: record.to_vec() };
            if track.configs.last() != Some(&config) {
                track.configs.push(config);
            }
            return Ok(());
        }
        // frames before the first sequence header (or of another codec) cannot be decoded
        let Some(config) = track.configs.len().checked_sub(1).filter(|&i| track.configs[i].codec == tag.codec) else {
            return Ok(());
        };
        let dts = self.clock.map(raw_ts);
        track.packets.push(Packet {
            offset,
            size: payload,
            dts,
            pts: dts + i64::from(tag.composition),
            keyframe: tag.keyframe,
            config: u16::try_from(config).unwrap_or(u16::MAX),
        });
        Ok(())
    }

    fn audio<R: ReadAt + ?Sized>(&mut self, win: &mut Window<'_, R>, body: u64, size: u32, raw_ts: i64) -> std::io::Result<()> {
        let Some(head) = win.get(body, size.min(2) as usize)? else {
            return Ok(());
        };
        // sound format 10 is AAC; byte 1 is the AAC packet type
        if head.len() < 2 || head[0] >> 4 != 10 || size <= 2 {
            return Ok(());
        }
        let (offset, payload) = (body + 2, size - 2);
        let track = &mut self.index.audio;
        match head[1] {
            0 => {
                let Some(config) = win.get(offset, payload as usize)? else {
                    return Ok(());
                };
                if track.configs.last().map(Vec::as_slice) != Some(config) {
                    track.configs.push(config.to_vec());
                }
            }
            1 => {
                let Some(config) = track.configs.len().checked_sub(1) else {
                    return Ok(());
                };
                let dts = self.clock.map(raw_ts);
                let config = u16::try_from(config).unwrap_or(u16::MAX);
                track.packets.push(Packet { offset, size: payload, dts, pts: dts, keyframe: true, config });
            }
            _ => {}
        }
        Ok(())
    }

    fn script<R: ReadAt + ?Sized>(&mut self, win: &mut Window<'_, R>, body: u64, size: u32) -> std::io::Result<()> {
        if let Some(data) = win.get(body, size as usize)?
            && let Some(size) = crate::amf::meta_size(data)
        {
            self.index.meta_size.get_or_insert(size);
        }
        Ok(())
    }

    fn finish(self) -> Result<Index, Error> {
        let mut index = self.index;
        if index.video.packets.is_empty() && index.audio.packets.is_empty() {
            return Err(Error::NoStreams);
        }
        let origin = index.video.packets.iter().chain(&index.audio.packets).map(|p| p.dts).min().unwrap_or(0);
        for p in index.video.packets.iter_mut().chain(index.audio.packets.iter_mut()) {
            p.dts -= origin;
            p.pts -= origin;
        }
        index.origin_ms = origin;
        index.discontinuities = self.clock.jumps;
        Ok(index)
    }
}

/// What the first bytes of a video tag say.
struct VideoTag {
    codec: VideoCodec,
    keyframe: bool,
    sequence_header: bool,
    composition: i32,
    /// Bytes before the codec payload.
    header_len: u32,
}

fn video_tag(b: &[u8]) -> Option<VideoTag> {
    let first = *b.first()?;
    let frame_type = (first >> 4) & 0x7;
    // 5 is a command frame, not a picture
    if frame_type == 5 {
        return None;
    }
    let keyframe = frame_type == 1;
    if first & 0x80 != 0 {
        // enhanced FLV: packet type in the low nibble, then a FourCC
        let codec = match b.get(1..5)? {
            b"hvc1" => VideoCodec::Hevc,
            b"avc1" => VideoCodec::H264,
            _ => return None,
        };
        return match first & 0x0f {
            0 => Some(VideoTag { codec, keyframe, sequence_header: true, composition: 0, header_len: 5 }),
            1 => Some(VideoTag { codec, keyframe, sequence_header: false, composition: si24(b.get(5..8)?), header_len: 8 }),
            3 => Some(VideoTag { codec, keyframe, sequence_header: false, composition: 0, header_len: 5 }),
            _ => None,
        };
    }
    let codec = match first & 0x0f {
        7 => VideoCodec::H264,
        12 => VideoCodec::Hevc,
        _ => return None,
    };
    let composition = si24(b.get(2..5)?);
    match *b.get(1)? {
        0 => Some(VideoTag { codec, keyframe, sequence_header: true, composition: 0, header_len: 5 }),
        1 => Some(VideoTag { codec, keyframe, sequence_header: false, composition, header_len: 5 }),
        _ => None,
    }
}

fn be24(b: &[u8]) -> u32 {
    u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn si24(b: &[u8]) -> i32 {
    // sign-extend from 24 bits
    ((be24(b) << 8) as i32) >> 8
}
