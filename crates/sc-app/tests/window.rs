//! The window frame and its navigation.
#![allow(clippy::unwrap_used)]

mod common;

use common::{harness, shot};
use egui_kittest::kittest::Queryable;

#[test]
fn every_page_can_be_opened() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = harness(dir.path());
    for page in [
        "Terminals",
        "Tunnel",
        "Schlüssel",
        "Sync",
        "Einstellungen",
        "Verbindungen",
    ] {
        harness.get_by_label(page).click();
        harness.run_steps(2);
    }
    shot(&mut harness, "window");
    assert!(
        !dir.path().join(".ssh").exists(),
        "looking around creates nothing"
    );
}
