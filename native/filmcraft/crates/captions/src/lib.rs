//! FilmCraft captions.
//!
//! - **Files:** SubRip, WebVTT, Scenarist SCC, MacCaption MCC, EBU STL and TTML / DFXP come from
//!   [`craft_captions`] in craft-libs, re-exported here (`filmcraft_captions::srt`, [`parse`],
//!   [`write`], [`Document`] and the rest). Format fixes go there.
//! - **Model:** [`track_from_document`] / [`document_from_track`] convert to and from the project's
//!   [`CaptionTrack`]; [`track_format`] names the track format a file maps to.
//! - **Writing:** [`write_options`] fills in FilmCraft's name as the creating program (MCC, EBU STL).
//! - **Burn-in:** [`burn`] lays a caption out with the track style and draws it with the
//!   `filmcraft-text` engine (Inter SemiBold, shaped and kerned).

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod burn;
mod vod_endings;

pub use craft_captions::*;
pub use vod_endings::{vod_display_text, vod_srt_text};

use filmcraft_project::{Caption, CaptionFormat, CaptionTrack, ClipId, TrackId};

/// The creating program FilmCraft's MCC and EBU STL files name.
pub const PROGRAM: &str = "FilmCraft";

/// Write options with FilmCraft as the creating program.
pub fn write_options(drop_frame: bool, rate: Option<FrameRate>) -> WriteOptions {
    WriteOptions { drop_frame, rate, program: PROGRAM, ..WriteOptions::default() }
}

/// The caption track format a file of this kind maps to.
pub fn track_format(format: Format) -> CaptionFormat {
    match format {
        Format::Scc => CaptionFormat::Cea608,
        Format::Mcc => CaptionFormat::Cea708,
        Format::Stl => CaptionFormat::Teletext,
        _ => CaptionFormat::Subtitle,
    }
}

/// Build a caption track from a document, in the document's language when it has one (else
/// the default, `en`). Ids are allocated with `alloc`.
pub fn track_from_document(doc: &Document, id: TrackId, name: &str, format: CaptionFormat, alloc: &mut dyn FnMut() -> u64) -> CaptionTrack {
    let mut t = CaptionTrack::new(id, name.to_string(), format);
    if let Some(language) = &doc.language {
        t.language = language.clone();
    }
    t.vtt_blocks = doc.blocks.clone();
    t.captions = doc
        .cues
        .iter()
        .filter(|c| c.end > c.start)
        .map(|c| Caption {
            id: ClipId(alloc()),
            start: filmcraft_time::Tick(c.start.0),
            duration: filmcraft_time::Tick((c.end - c.start).0),
            text: c.text.clone(),
            speaker: c.speaker.clone(),
            cue_id: c.id.clone(),
            settings: c.settings.clone(),
        })
        .collect();
    t.sort();
    t
}

// Older group projects predate the explicit speaker track flag.
fn speaker_track(track: &CaptionTrack) -> bool {
    track.stack_speakers
        || (track.language == "zh"
            && track.format == CaptionFormat::Subtitle
            && matches!(track.name.as_bytes(), [b'S', b'1'..=b'8'] | b"Unknown speaker")
            && track.captions.first().is_some_and(|c| c.speaker.as_deref().unwrap_or("Unknown speaker") == track.name))
}

/// Whether a caption track carries VOD Scout's cue-ending presentation rule.
pub fn vod_track(track: &CaptionTrack) -> bool {
    // Older ordinary VOD tracks stored no provenance. They were generated as Chinese subtitle
    // tracks with the default title and stroke-only style. Either hint may have been edited.
    track.vod_endings.unwrap_or_else(|| {
        speaker_track(track)
            || (track.language == "zh"
                && track.format == CaptionFormat::Subtitle
                && (track.name == "Subtitles" || (!track.style.background && track.style.outline == 2.5)))
    })
}

/// Export the track as authored, with VOD endings applied when writing an SRT from a VOD track.
pub fn document_for_export(t: &CaptionTrack, offset: filmcraft_time::Tick, format: Format) -> Document {
    track_document(t, offset, format == Format::Srt && vod_track(t))
}

/// The VOD batch exporter knows the sequence's provenance, including older or hand-added tracks.
pub fn vod_srt_document(t: &CaptionTrack, offset: filmcraft_time::Tick) -> Document {
    track_document(t, offset, true)
}

/// The document for a caption track (for export). `offset` is subtracted from every time (export
/// of a range starting later than zero).
pub fn document_from_track(t: &CaptionTrack, offset: filmcraft_time::Tick) -> Document {
    track_document(t, offset, false)
}

fn track_document(t: &CaptionTrack, offset: filmcraft_time::Tick, vod_endings: bool) -> Document {
    Document {
        cues: t
            .captions
            .iter()
            .filter_map(|c| {
                let text = if vod_endings { vod_srt_text(&c.text)? } else { std::borrow::Cow::Borrowed(c.text.as_str()) };
                Some(Cue {
                    start: craft_captions::Tick((c.start - offset).max(filmcraft_time::Tick::ZERO).0),
                    end: craft_captions::Tick((c.end() - offset).0),
                    text: text.into_owned(),
                    speaker: c.speaker.clone(),
                    id: c.cue_id.clone(),
                    settings: c.settings.clone(),
                })
            })
            .collect(),
        blocks: t.vtt_blocks.clone(),
        language: Some(t.language.clone()).filter(|l| !l.is_empty()),
        ..Document::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filmcraft_names_itself_in_mcc_and_stl() {
        let doc = Document {
            cues: vec![Cue { start: Tick(0), end: Tick(filmcraft_time::TICKS_PER_SECOND), text: "Hi".into(), ..Default::default() }],
            ..Default::default()
        };
        let mcc = String::from_utf8(write(&doc, Format::Mcc, write_options(true, None))).unwrap();
        assert!(mcc.contains("Creation Program=FilmCraft"), "{mcc}");
        let stl = write(&doc, Format::Stl, write_options(false, None));
        assert!(stl.windows(PROGRAM.len()).any(|w| w == PROGRAM.as_bytes()));
    }

    #[test]
    fn track_formats() {
        assert_eq!(track_format(Format::Scc), CaptionFormat::Cea608);
        assert_eq!(track_format(Format::Mcc), CaptionFormat::Cea708);
        assert_eq!(track_format(Format::Stl), CaptionFormat::Teletext);
        assert_eq!(track_format(Format::Srt), CaptionFormat::Subtitle);
    }
}
