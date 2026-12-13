//! UI regression for the VOD distribution’s menus and About dialog.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use serde_json::json;

driver!(Driver);

#[test]
fn vod_branding_and_model_credits() {
    let mut d = Driver::open(demo_session(), with_snapshots(builder()));
    let menu = d.ok("ui.menu.list", json!({}));
    let rows = menu.as_array().unwrap();
    for id in ["help.discord", "help.website", "help.appPage", "help.github", "help.reportIssue"] {
        assert!(!rows.iter().any(|row| row["id"] == id), "Help menu lists {id}");
    }
    assert!(!d.has("header.discord"));
    d.ok("engine.execute", json!({"command": "app.about", "params": {}}));
    d.frames(3);
    assert!(d.has("about.tab.about"));
    assert!(!d.has("about.tab.contributors"));
    d.click("about.tab.models");
    assert!(d.has("about.models.license"));
    save_snapshot(&mut d, 2, "links-about.png");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(d.harness.state().dialog.is_none(), "Escape closes About");
    for mode in ["home", "import"] {
        d.ok("engine.execute", json!({"command": format!("mode.{mode}"), "params": {}}));
        d.frames(3);
        assert!(d.ids(&format!("{mode}.link.")).is_empty(), "{mode} shows community links");
    }
}
