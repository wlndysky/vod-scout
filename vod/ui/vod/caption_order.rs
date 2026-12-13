use filmcraft_engine::{Session, vod};
use filmcraft_project::{ItemId, Sequence, TrackId};

/// The timeline's read-only projection of an existing group sequence. The binding and lane
/// identities are stable for the lifetime of those tracks, including during caption edits.
#[derive(Default)]
pub(crate) struct CaptionOrder {
    sequence: Option<(u64, ItemId)>,
    tracks: Vec<TrackId>,
    display: Vec<usize>,
}

impl CaptionOrder {
    pub(crate) fn update(&mut self, session: &Session, item: ItemId, seq: &Sequence) {
        let sequence = Some((session.document_epoch, item));
        let ids = seq.caption_tracks.iter().map(|track| track.id);
        if self.sequence == sequence && ids.clone().eq(self.tracks.iter().copied()) {
            return;
        }
        self.sequence = sequence;
        self.tracks.clear();
        self.tracks.extend(ids);
        self.display.clear();
        if seq.caption_tracks.iter().any(|track| track.stack_speakers)
            && let Some(order) = vod::group_caption_track_order(session, item)
        {
            for id in order {
                let Some(index) = self.tracks.iter().position(|&track| track == id) else {
                    self.display.clear();
                    break;
                };
                self.display.push(index);
            }
        }
    }

    pub(crate) fn index(&self, row: usize) -> usize {
        self.display.get(row).copied().unwrap_or(row)
    }
}
