//! Headless UI test: this distribution carries no upstream community promotion links (Help menu
//! commands, header Discord button, About dialog links, Home screen links). Upstream licences and
//! attribution stay in NOTICE / ATTRIBUTION.md and the About dialog credits.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `links-*.png` there; without it no GPU is needed.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("links-{name}.png"));
    }
}

#[test]
fn no_community_promotion_links() {
    const PROMOTION: [&str; 5] = ["help.discord", "help.website", "help.appPage", "help.github", "help.reportIssue"];
    let mut d = Driver::demo();
    let menu = d.ok("ui.menu.list", json!({})).to_string();
    for id in PROMOTION {
        assert!(!menu.contains(id), "Help menu must not list {id}");
    }
    assert!(d.ids("header.discord").is_empty());
    d.snapshot("header");
    // The About dialog still opens and closes; it has credits but no community links.
    d.ok("engine.execute", json!({"command": "app.about", "params": {}}));
    d.frames(3);
    let about = d.ids("about.");
    assert!(!about.is_empty(), "About dialog opens");
    for id in ["about.discord", "about.website", "about.appPage", "about.github", "about.reportIssue"] {
        assert!(!about.iter().any(|a| a == id), "{id} in {about:?}");
    }
    d.snapshot("about");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(d.ids("about.").is_empty(), "Escape closes About");
    d.ok("engine.execute", json!({"command": "mode.import", "params": {}}));
    d.frames(3);
    assert!(d.ids("import.link.").is_empty());
    d.snapshot("home");
}
