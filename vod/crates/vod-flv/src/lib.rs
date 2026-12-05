//! FLV demuxer for live-stream recordings.
//!
//! [`scan`] reads every tag header once and returns an [`Index`]: where each video and audio
//! packet is, its time, whether it is a keyframe, and the decoder configuration in force for it.
//! Packets are read back on demand with [`read_packet`], so a multi-hour recording never sits in
//! memory. The scan reads the file in large windows and skips packet bodies.
//!
//! What recorders produce and this handles:
//! - H.264 (codec id 7), HEVC as codec id 12 (the extension Chinese live platforms use) and HEVC /
//!   H.264 in enhanced FLV (`hvc1` / `avc1` FourCC); AAC audio.
//! - A new sequence header mid-stream (a reconnect, a resolution change): packets after it point at
//!   the new configuration, so a decoder is rebuilt only where the stream really changed.
//! - Timestamps that jump backwards (a stream restarted at zero inside one file): later packets
//!   are shifted so time keeps rising. Forward gaps are kept, so time still matches the wall clock
//!   the danmaku and Super Chat logs were written against.
//! - A truncated last tag (a recorder that was killed): the scan stops at the last whole tag.
//!
//! All times are milliseconds from the first packet ([`Index::origin_ms`] is the raw timestamp it
//! had in the file).

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod amf;
mod scan;

pub use scan::{scan, scan_with};

/// Random-access bytes: a file handle, or memory in tests.
pub trait ReadAt {
    /// Total length in bytes.
    fn size(&self) -> u64;
    /// Fill `buf` from `offset`; an error when fewer bytes exist.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()>;
}

impl ReadAt for [u8] {
    fn size(&self) -> u64 {
        <[u8]>::len(self) as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let start = usize::try_from(offset).map_err(|_| std::io::ErrorKind::UnexpectedEof)?;
        let src = self.get(start..start.saturating_add(buf.len())).ok_or(std::io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

impl ReadAt for Vec<u8> {
    fn size(&self) -> u64 {
        self.as_slice().len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.as_slice().read_at(offset, buf)
    }
}

/// Why a file is not a usable FLV.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// Not an FLV file (wrong signature or header).
    NotFlv,
    /// FLV, but neither H.264/HEVC video nor AAC audio with a configuration.
    NoStreams,
    /// The scan was cancelled.
    Cancelled,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "cannot read the FLV file: {e}"),
            Error::NotFlv => f.write_str("not an FLV file"),
            Error::NoStreams => f.write_str("the FLV file has no H.264, HEVC or AAC stream"),
            Error::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// True when `head` (the first bytes of a file) starts like an FLV file.
pub fn sniff(head: &[u8]) -> bool {
    head.len() >= 9 && head.starts_with(b"FLV") && head[3] == 1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    /// Configurations are AVCDecoderConfigurationRecords (`avcC`); packets are length-prefixed NAL units.
    H264,
    /// Configurations are HEVCDecoderConfigurationRecords (`hvcC`); packets are length-prefixed NAL units.
    Hevc,
}

/// Where one packet's bytes are, and when it plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet {
    /// File offset of the codec payload (after the FLV tag and codec headers).
    pub offset: u64,
    pub size: u32,
    /// Decode time, ms from the first packet.
    pub dts: i64,
    /// Presentation time (`dts` + composition offset), ms from the first packet.
    pub pts: i64,
    pub keyframe: bool,
    /// Index into the track's `configs` of the sequence header in force.
    pub config: u16,
}

/// One video sequence header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoConfig {
    pub codec: VideoCodec,
    /// The `avcC` / `hvcC` record.
    pub record: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct VideoTrack {
    /// Sequence headers in file order; a repeat of the one in force is not added again.
    pub configs: Vec<VideoConfig>,
    pub packets: Vec<Packet>,
}

#[derive(Clone, Debug, Default)]
pub struct AudioTrack {
    /// AudioSpecificConfigs in file order.
    pub configs: Vec<Vec<u8>>,
    pub packets: Vec<Packet>,
}

/// Everything [`scan`] learned about a file.
#[derive(Clone, Debug, Default)]
pub struct Index {
    pub video: VideoTrack,
    pub audio: AudioTrack,
    /// The raw timestamp (ms) of the first packet; every time in the index is relative to it.
    pub origin_ms: i64,
    /// How many backward timestamp jumps were repaired.
    pub discontinuities: u32,
    /// Bytes at the end that did not form a whole tag (a recording cut off mid-write).
    pub truncated_bytes: u64,
    /// `width` / `height` from `onMetaData`, when the recorder wrote them.
    pub meta_size: Option<(u32, u32)>,
}

impl Index {
    /// Time of the last packet end, ms: the duration of the recording.
    pub fn duration_ms(&self) -> i64 {
        let end = |packets: &[Packet], step: i64| packets.iter().map(|p| p.pts).max().map_or(0, |t| t + step);
        end(&self.video.packets, self.video_step_ms()).max(end(&self.audio.packets, 21))
    }

    /// The typical gap between video frames, ms (the median of the first frames' decode steps).
    pub fn video_step_ms(&self) -> i64 {
        let mut steps: Vec<i64> = self.video.packets.windows(2).take(240).map(|w| w[1].dts - w[0].dts).filter(|d| *d > 0).collect();
        steps.sort_unstable();
        steps.get(steps.len() / 2).copied().unwrap_or(33)
    }
}

/// Read one packet's payload.
pub fn read_packet(src: &(impl ReadAt + ?Sized), packet: &Packet) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0; packet.size as usize];
    src.read_at(packet.offset, &mut buf)?;
    Ok(buf)
}
