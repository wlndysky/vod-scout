//! The video track: a sample table for [`GopCache`](filmcraft_codecs::gop::GopCache) and the
//! decoders behind it.
//!
//! Every packet points at the sequence header in force for it, and the scanner adds a header only
//! where it changed, so configurations follow one another in decode order: configuration `k` is
//! one run of packets. A file with one run gets one decoder for its whole length. With several,
//! [`Switching`] keeps one decoder for the configuration in force: when the samples fed to it move
//! into another run it drains the old decoder and makes one for the new configuration, so each
//! decoder sees only the parameter sets its pictures were coded with, and each can still be a
//! hardware decoder.

use std::sync::Arc;

use filmcraft_codecs::gop::VideoSamples;
use filmcraft_codecs::video::{DecodedFrame, VideoDecoder};
use filmcraft_codecs::{CodecError, make_video_decoder};
use filmcraft_isobmff::{AvcConfig, HevcConfig, SampleEntry};
use filmcraft_media::{SharedReader, VideoStreamInfo};
use filmcraft_time::{FrameRate, Tick};
use vod_flv::{Index, Packet, VideoCodec};

/// What a sequence header says about its pictures.
struct Picture {
    width: u32,
    height: u32,
    par: (u32, u32),
    /// VUI colour code points (primaries, matrix, transfer) and full range.
    color: (u8, u8, u8, bool),
}

/// The pictures the first SPS of `record` describes (cropped size, aspect, colour).
fn picture(codec: VideoCodec, record: &[u8]) -> Option<Picture> {
    let unescape = filmcraft_bitstream::unescape_rbsp;
    match codec {
        VideoCodec::H264 => {
            let c = AvcConfig::parse(record).ok()?;
            // NAL header byte: nal_unit_type 7 is an SPS
            let nal = c.sps.iter().find(|n| n.first().is_some_and(|h| h & 0x1f == 7))?;
            let sps = craft_video::h264::decode::params::Sps::parse(&unescape(nal.get(1..)?)).ok()?;
            let (_, _, width, height) = sps.crop_rect();
            let (par, color) = match &sps.vui {
                Some(v) => (v.sar, (v.colour_primaries, v.matrix_coefficients, v.transfer_characteristics, v.full_range)),
                None => ((0, 0), (2, 2, 2, false)),
            };
            Some(Picture { width, height, par: filmcraft_codecs::video::sar_par(par), color })
        }
        VideoCodec::Hevc => {
            let c = HevcConfig::parse(record).ok()?;
            // two-byte NAL header: nal_unit_type 33 is an SPS
            let nal = c.arrays.iter().flat_map(|a| &a.nalus).find(|n| n.first().is_some_and(|h| (h >> 1) & 0x3f == 33))?;
            let sps = craft_video::hevc::decode::params::Sps::parse(&unescape(nal.get(2..)?)).ok()?;
            let (_, _, width, height) = sps.crop_rect();
            let (par, color) = match &sps.vui {
                Some(v) => (v.sar, (v.colour_primaries, v.matrix_coefficients, v.transfer_characteristics, v.full_range)),
                None => ((0, 0), (2, 2, 2, false)),
            };
            Some(Picture { width, height, par: filmcraft_codecs::video::sar_par(par), color })
        }
    }
}

/// The decoder description of one sequence header (`None`: a record that does not parse).
fn sample_entry(codec: VideoCodec, record: &[u8], fallback: (u32, u32)) -> Option<SampleEntry> {
    let (w, h) = picture(codec, record).map_or(fallback, |p| (p.width, p.height));
    let (w, h) = (u16::try_from(w).unwrap_or(u16::MAX), u16::try_from(h).unwrap_or(u16::MAX));
    Some(match codec {
        VideoCodec::H264 => SampleEntry::avc(AvcConfig::parse(record).ok()?, w, h),
        VideoCodec::Hevc => SampleEntry::hevc(HevcConfig::parse(record).ok()?, w, h),
    })
}

fn codec_label(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::Hevc => "HEVC",
    }
}

/// Frames per window [`frame_rate`] times.
const RATE_WINDOW: usize = 120;

/// The nominal frame rate. Stamps are whole milliseconds (single steps of a 30 fps stream read 33
/// or 34 ms) and a live stream's first seconds jitter, so it is frames over the time windows of
/// [`RATE_WINDOW`] frames span, in presentation order: the median window of the first minute or so.
fn frame_rate(packets: &[Packet], step_ms: i64) -> FrameRate {
    let mut pts: Vec<i64> = packets.iter().take(RATE_WINDOW * 20 + 1).map(|p| p.pts).collect();
    pts.sort_unstable();
    let window = RATE_WINDOW.min(pts.len().saturating_sub(1));
    let mut spans: Vec<i64> = pts.windows(window + 1).step_by(window.max(1)).filter_map(|w| Some(w.last()?.saturating_sub(*w.first()?))).collect();
    spans.sort_unstable();
    let fps = match spans.get(spans.len() / 2) {
        Some(&span) if span > 0 && window > 0 => window as f64 * 1000.0 / span as f64,
        _ => 1000.0 / step_ms.max(1) as f64,
    };
    FrameRate::from_f64_within(fps.clamp(1.0, 240.0), 0.01)
}

/// The packets of one configuration, in decode order, and the presentation times they span.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Run {
    config: u16,
    min_pts: i64,
    max_pts: i64,
}

impl Run {
    fn holds(&self, pts: i64) -> bool {
        (self.min_pts..=self.max_pts).contains(&pts)
    }
}

/// The video packets of a file, from its first keyframe on, as a sample table.
pub(crate) struct VideoTable {
    pub(crate) info: VideoStreamInfo,
    packets: Vec<Packet>,
    /// Indices of the keyframes (ascending).
    keys: Vec<usize>,
    /// `(pts, index)` in presentation order.
    order: Vec<(i64, usize)>,
    /// One decoder description per configuration of the file (`None`: unreadable).
    entries: Arc<[Option<SampleEntry>]>,
    runs: Arc<[Run]>,
}

impl VideoTable {
    /// `None` when the file has no video FilmCraft can decode.
    pub(crate) fn new(index: &Index, duration: Tick) -> Option<Self> {
        let all = &index.video.packets;
        // pictures before the first keyframe reference pictures the recording does not have
        let first_key = all.iter().position(|p| p.keyframe).unwrap_or(0);
        let packets: Vec<Packet> = all.get(first_key..)?.to_vec();
        let first = packets.first()?;
        let config = index.video.configs.get(usize::from(first.config))?;
        let pic = picture(config.codec, &config.record);
        let (width, height) = pic.as_ref().map(|p| (p.width, p.height)).or(index.meta_size).filter(|&(w, h)| w > 0 && h > 0)?;
        let entries: Arc<[Option<SampleEntry>]> = index.video.configs.iter().map(|c| sample_entry(c.codec, &c.record, (width, height))).collect();
        // no decoder for the stream's own start: no video
        entries.get(usize::from(first.config))?.as_ref()?;
        let mut runs: Vec<Run> = Vec::new();
        for p in &packets {
            match runs.last_mut() {
                Some(r) if r.config == p.config => {
                    r.min_pts = r.min_pts.min(p.pts);
                    r.max_pts = r.max_pts.max(p.pts);
                }
                _ => runs.push(Run { config: p.config, min_pts: p.pts, max_pts: p.pts }),
            }
        }
        let mut keys: Vec<usize> = packets.iter().enumerate().filter(|(_, p)| p.keyframe).map(|(i, _)| i).collect();
        if keys.first() != Some(&0) {
            // no keyframe flagged at all: decoding can only start at the beginning
            keys.insert(0, 0);
        }
        let mut order: Vec<(i64, usize)> = packets.iter().enumerate().map(|(i, p)| (p.pts, i)).collect();
        order.sort_unstable();
        let (primaries, matrix, transfer, full_range) = pic.as_ref().map_or((2, 2, 2, false), |p| p.color);
        let secs = duration.seconds();
        let bitrate = (secs > 0.0).then(|| (packets.iter().map(|p| u64::from(p.size)).sum::<u64>() as f64 * 8.0 / secs) as u64);
        let info = VideoStreamInfo {
            width,
            height,
            frame_rate: frame_rate(&packets, index.video_step_ms()),
            par: pic.as_ref().map_or((1, 1), |p| p.par),
            codec: codec_label(config.codec).into(),
            pixel_format: String::new(),
            color: filmcraft_codecs::video::vui_color(width, height, primaries, matrix, transfer, full_range),
            has_alpha: false,
            bitrate,
            hdr: None,
            color_assumed: None,
        };
        Some(Self { info, packets, keys, order, entries, runs: runs.into() })
    }
}

/// The table with the bytes behind it.
pub(crate) struct Samples<'a> {
    pub(crate) table: &'a VideoTable,
    pub(crate) reader: &'a SharedReader,
}

impl VideoSamples for Samples<'_> {
    fn count(&self) -> usize {
        self.table.packets.len()
    }
    fn pts(&self, i: usize) -> i64 {
        self.table.packets.get(i).map_or(0, |p| p.pts)
    }
    fn sync_before(&self, i: usize) -> usize {
        let keys = &self.table.keys;
        keys.partition_point(|&k| k <= i).checked_sub(1).and_then(|k| keys.get(k)).copied().unwrap_or(0)
    }
    fn sample_at(&self, t: i64) -> Option<usize> {
        let order = &self.table.order;
        // the last picture shown at or before `t`; the first one before it starts
        let k = order.partition_point(|&(pts, _)| pts <= t).saturating_sub(1);
        order.get(k).map(|&(_, i)| i)
    }
    fn read(&self, i: usize) -> filmcraft_codecs::Result<Vec<u8>> {
        let p = self.table.packets.get(i).ok_or_else(|| CodecError::Container("video packet out of range".into()))?;
        crate::read_packet(self.reader, p).map_err(|e| CodecError::Container(format!("cannot read the FLV file: {e}")))
    }
    fn sample_size(&self, i: usize) -> Option<u64> {
        self.table.packets.get(i).map(|p| u64::from(p.size))
    }
    fn make_decoder(&self) -> filmcraft_codecs::Result<Box<dyn VideoDecoder>> {
        let t = self.table;
        let first = t.runs.first().map_or(0, |r| r.config);
        let decoder = make(&t.entries, first)?;
        if t.runs.len() < 2 {
            return Ok(decoder);
        }
        Ok(Box::new(Switching { entries: t.entries.clone(), runs: t.runs.clone(), current: first, inner: decoder, draft: false }))
    }
}

/// A decoder for configuration `config`.
fn make(entries: &[Option<SampleEntry>], config: u16) -> filmcraft_codecs::Result<Box<dyn VideoDecoder>> {
    match entries.get(usize::from(config)) {
        Some(Some(e)) => make_video_decoder(e),
        _ => Err(CodecError::Unsupported("an FLV video sequence header FilmCraft cannot read".into())),
    }
}

/// One decoder at a time, for the configuration of the samples it is fed (see the module docs).
/// Samples are told apart by their presentation time, which is what the cache passes with each.
struct Switching {
    entries: Arc<[Option<SampleEntry>]>,
    runs: Arc<[Run]>,
    current: u16,
    inner: Box<dyn VideoDecoder>,
    draft: bool,
}

impl Switching {
    /// The configuration of the sample presented at `pts`: the one in force when its run holds
    /// that time (runs can overlap by a reordered picture or two), else the run that does.
    fn config_for(&self, pts: i64) -> u16 {
        let runs = &self.runs;
        let current = runs.binary_search_by_key(&self.current, |r| r.config).ok().and_then(|i| runs.get(i));
        if current.is_some_and(|r| r.holds(pts)) {
            return self.current;
        }
        let k = runs.partition_point(|r| r.min_pts <= pts);
        k.checked_sub(1).and_then(|k| runs.get(k)).filter(|r| r.holds(pts)).map_or(self.current, |r| r.config)
    }
}

impl VideoDecoder for Switching {
    fn decode(&mut self, sample: &[u8], pts: i64) -> filmcraft_codecs::Result<Vec<DecodedFrame>> {
        let config = self.config_for(pts);
        let mut out = Vec::new();
        if config != self.current {
            let mut next = make(&self.entries, config)?;
            next.set_draft(self.draft);
            // the pictures the old decoder still holds come out before the new stream's
            out = self.inner.flush();
            self.inner = next;
            self.current = config;
        }
        out.extend(self.inner.decode(sample, pts)?);
        Ok(out)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.inner.flush()
    }
    fn reset(&mut self) {
        self.inner.reset();
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.inner.is_random_access(sample)
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.inner.is_disposable(sample)
    }
    fn set_draft(&mut self, on: bool) {
        self.draft = on;
        self.inner.set_draft(on);
    }
    fn thread_limited(&self) -> bool {
        self.inner.thread_limited()
    }
}
