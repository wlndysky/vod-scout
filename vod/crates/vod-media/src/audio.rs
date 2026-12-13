//! The AAC track: packet start positions, decoding with a small cache, and resampled reads.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_codecs::audio::{FixedFrames, PacketDecoder, PacketTime, contiguous_starts, fixed_packet_samples};
use filmcraft_frame::AudioBuffer;
use filmcraft_media::{AudioStreamInfo, MediaError, SharedReader};
use vod_flv::{Index, Packet};

/// Decoded packets kept for the next reads (about ten seconds of 48 kHz AAC).
const CACHED_PACKETS: usize = 512;
/// Packets read to tell HE-AAC (output at twice the core rate) from AAC-LC.
const RATE_PROBE_PACKETS: usize = 8;

struct State {
    /// The decoder and the configuration it was made for.
    decoder: Option<(u16, PacketDecoder)>,
    /// The packet the decoder decoded last (the next one continues without priming).
    last: Option<usize>,
    cache: HashMap<usize, Arc<Vec<Vec<f32>>>>,
    order: VecDeque<usize>,
}

pub(crate) struct AudioTrack {
    pub(crate) info: AudioStreamInfo,
    packets: Vec<Packet>,
    /// Packet start positions, in samples at `info.sample_rate`.
    starts: Vec<i64>,
    /// AudioSpecificConfigs, indexed by `Packet::config`.
    configs: Vec<Vec<u8>>,
    state: Mutex<State>,
}

impl AudioTrack {
    /// `None` when the file has no AAC audio FilmCraft can decode.
    pub(crate) fn new(index: &Index, reader: &SharedReader) -> std::io::Result<Option<Self>> {
        let Some(first) = index.audio.packets.first() else { return Ok(None) };
        let Some(asc) = index.audio.configs.get(usize::from(first.config)) else { return Ok(None) };
        let Ok(config) = craft_audio::aac::AudioSpecificConfig::parse(asc) else { return Ok(None) };
        // HE-AAC with implicit signalling only shows in its first access units
        let units: Vec<_> = index.audio.packets.iter().take(RATE_PROBE_PACKETS).map(|p| crate::read_packet(reader, p)).collect::<std::io::Result<_>>()?;
        let rate = filmcraft_codecs::audio::aac_output_rate(asc, units.iter().map(Vec::as_slice)).unwrap_or(config.sample_rate);
        let channels = u32::try_from(config.channels()).ok().filter(|&c| c > 0).unwrap_or(2);
        let Ok((rate, channels)) = filmcraft_media::bounded_audio_dimensions(rate, channels) else { return Ok(None) };
        let packets = index.audio.packets.clone();
        let configs = index.audio.configs.clone();
        let frames: Vec<Option<i64>> = configs.iter().map(|c| fixed_packet_samples(FixedFrames::Aac(c), &[], rate)).collect();
        let at = |ms: i64| i64::try_from(i128::from(ms) * i128::from(rate) / 1000).unwrap_or(if ms < 0 { i64::MIN } else { i64::MAX });
        let times = packets.iter().map(|p| PacketTime { stamp: at(p.pts), stamped: true, samples: frames.get(usize::from(p.config)).copied().flatten() });
        // stamps are whole milliseconds: a packet more than half a frame (and two stamps) off where
        // the previous one ended is a real gap
        let frame = frames.get(usize::from(first.config)).copied().flatten().unwrap_or(1024);
        let starts = contiguous_starts(times, (frame / 2).max(at(2) + 1));
        let info = AudioStreamInfo { sample_rate: rate, channels, codec: "AAC".into(), bits_per_sample: None };
        let state = Mutex::new(State { decoder: None, last: None, cache: HashMap::new(), order: VecDeque::new() });
        Ok(Some(Self { info, packets, starts, configs, state }))
    }

    /// Packet `i` decoded (silence for a codec error; source I/O errors are not cached).
    fn packet(&self, reader: &SharedReader, st: &mut State, i: usize) -> std::io::Result<Arc<Vec<Vec<f32>>>> {
        if let Some(p) = st.cache.get(&i) {
            return Ok(p.clone());
        }
        let decoded = Arc::new(self.decode(reader, st, i)?);
        st.cache.insert(i, decoded.clone());
        st.order.push_back(i);
        while st.order.len() > CACHED_PACKETS {
            if let Some(old) = st.order.pop_front() {
                st.cache.remove(&old);
            }
        }
        Ok(decoded)
    }

    fn decode(&self, reader: &SharedReader, st: &mut State, i: usize) -> std::io::Result<Vec<Vec<f32>>> {
        let p = &self.packets[i];
        let data = crate::read_packet(reader, p)?;
        let rate = self.info.sample_rate;
        if st.decoder.as_ref().is_none_or(|(c, _)| *c != p.config) {
            st.decoder = self.configs.get(usize::from(p.config)).and_then(|asc| PacketDecoder::aac(asc, rate).ok()).map(|d| (p.config, d));
            st.last = None;
        }
        let Some((_, dec)) = st.decoder.as_mut() else { return Ok(Vec::new()) };
        if i.checked_sub(1).is_none_or(|prev| st.last != Some(prev)) {
            // a seek: start clean, primed with the packet before (AAC overlaps one frame)
            let prime = i.checked_sub(1).map(|k| &self.packets[k]).filter(|q| q.config == p.config).map(|prev| crate::read_packet(reader, prev)).transpose()?;
            // Do not change the decoder's position until the source reads succeeded.
            dec.reset();
            if let Some(prime) = prime {
                let _ = dec.decode(&prime, 0);
            }
        }
        st.last = Some(i);
        Ok(dec.decode(&data, 0).unwrap_or_default())
    }

    /// `frames` samples at `sample_rate` from output sample `start` (media time).
    pub(crate) fn read(&self, reader: &SharedReader, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        let src_rate = self.info.sample_rate;
        let ch = self.info.channels.max(1) as usize;
        let source_frames = filmcraft_media::resample_source_frames(frames, src_rate, sample_rate)?;
        let need = source_frames.checked_add(2).ok_or_else(|| MediaError::Decode("audio source window overflows".into()))?;
        filmcraft_media::validate_audio_buffer_shape(ch, need)?;
        filmcraft_media::validate_audio_buffer_shape(ch, frames)?;
        let s0 = (start as f64 * f64::from(src_rate) / f64::from(sample_rate)).floor() as i64;
        let end = s0.saturating_add(i64::try_from(need).unwrap_or(i64::MAX));
        let mut src: Vec<Vec<f32>> = vec![vec![0.0; need]; ch];
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut i = self.starts.partition_point(|&x| x <= s0).saturating_sub(1);
        while let Some(&at) = self.starts.get(i) {
            if at >= end {
                break;
            }
            let pk = self.packet(reader, &mut st, i).map_err(|e| MediaError::Io(format!("cannot read FLV audio: {e}")))?;
            for (c, dst) in src.iter_mut().enumerate() {
                let Some(chan) = pk.get(c.min(pk.len().saturating_sub(1))) else { continue };
                for (k, v) in chan.iter().enumerate() {
                    let pos = at.saturating_add(k as i64).saturating_sub(s0);
                    if let Some(d) = usize::try_from(pos).ok().and_then(|p| dst.get_mut(p)) {
                        *d = *v;
                    }
                }
            }
            i += 1;
        }
        drop(st);
        let mut out = AudioBuffer::silence(sample_rate, ch, frames);
        filmcraft_media::resample_window_into(&src, s0, src_rate, start, sample_rate, &mut out.channels);
        Ok(out)
    }
}
