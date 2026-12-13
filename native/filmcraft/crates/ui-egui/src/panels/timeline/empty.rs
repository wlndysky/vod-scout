//! The Timeline’s empty state accepts project items and files to create the first sequence.

use craft::ui::contract::Show as _;
use craft::ui::display::{Shade, Text};
use craft::ui::runtime::drag::{DropZone, OsFiles, zone_target};
use egui::Ui;

use super::drops::{self, EmptyDrop};
use crate::FilmcraftApp;
use crate::drag::DragPayload;

/// Shows the empty-state body and registers its drop zones, one per payload type.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut Ui) {
    let room = ui.available_rect_before_wrap();
    let has_sequence = app.session.project.items.values().any(|i| matches!(i.kind, filmcraft_project::ItemKind::Sequence(_)));
    let mut notice = crate::panels::empty_state(tl!("Drop media here to create sequence."));
    if has_sequence {
        notice = notice.content(Text::new(tl!("Double-click a sequence in the Project panel to open it here.")).shade(Shade::Muted), |_| {});
    }
    notice.show(ui);
    // the zones are named every pass the body shows, so a drop released over it always has a target
    let owner = ui.scope_id().with("timeline-empty-drops");
    let zone = || DropZone::new(ui.layer_id(), room);
    let target = drops::empty_rule(room, app.session.prefs.timeline.drop_import_to_timeline);
    let items: Option<EmptyDrop> = zone_target::<DragPayload, _>(ui, owner.with("items"), zone(), &target);
    let files: Option<EmptyDrop> = zone_target::<OsFiles, _>(ui, owner.with("files"), zone(), &target);
    if let Some(drop) = items.or(files) {
        drops::empty_apply(app, ui.ctx(), drop);
    }
}
