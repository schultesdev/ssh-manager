//! The window frame: rail, side panel, menu.
#![allow(clippy::unwrap_used)]

mod common;

use common::{click_button, close_panel, harness, open_page, shot, write_ssh};
use egui_kittest::kittest::Queryable;
use sc_app::gui::{MainView, SidePanel};

#[test]
fn every_page_can_be_opened_and_left() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = harness(dir.path());
    for (name, view) in [
        ("Schlüssel", MainView::Keys),
        ("Sync", MainView::Sync),
        ("Einstellungen", MainView::Settings),
    ] {
        open_page(&mut harness, name);
        assert_eq!(harness.state().main_view(), view);
        assert_eq!(
            harness.state().side_panel(),
            None,
            "{name} has all the room"
        );
        shot(&mut harness, &format!("window-{name}"));
        click_button(&mut harness, "Zurück zu den Terminals");
        assert_eq!(harness.state().main_view(), MainView::Terminals);
        assert_eq!(harness.state().side_panel(), Some(SidePanel::Hosts));
    }
    assert!(
        !dir.path().join(".ssh").exists(),
        "looking around creates nothing"
    );
}

#[test]
fn the_icons_open_switch_and_close_the_list() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", "Host web\n  HostName 192.0.2.1\n");
    let mut harness = harness(dir.path());
    harness.run_steps(3);
    assert_eq!(harness.state().side_panel(), Some(SidePanel::Hosts));
    assert!(harness.query_by_label("web").is_some());
    click_button(&mut harness, "Tunnel");
    assert_eq!(harness.state().side_panel(), Some(SidePanel::Tunnels));
    assert!(harness.query_by_label("Noch keine Tunnel").is_some());
    assert!(harness.query_by_label("web").is_none());
    click_button(&mut harness, "Tunnel");
    assert_eq!(harness.state().side_panel(), None);
    shot(&mut harness, "window-closed-list");
    click_button(&mut harness, "Verbindungen");
    assert_eq!(harness.state().side_panel(), Some(SidePanel::Hosts));
    // From a page, an icon always shows its list.
    open_page(&mut harness, "Schlüssel");
    click_button(&mut harness, "Verbindungen");
    assert_eq!(harness.state().side_panel(), Some(SidePanel::Hosts));
}

#[test]
fn everything_fits_into_the_smallest_window() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(
        dir.path(),
        "config",
        "Host web\n  HostName web.example.com\n  User bob\n  Port 2222\n\nHost db\n  HostName 192.0.2.1\n",
    );
    let mut harness = harness(dir.path());
    let window = egui::vec2(760.0, 480.0);
    harness.set_size(window);
    harness.run_steps(3);
    shot(&mut harness, "small-list");
    common::edit_host(&mut harness, "web");
    shot(&mut harness, "small-editor");
    let inside = egui::Rect::from_min_size(egui::Pos2::ZERO, window);
    for button in ["Speichern", "Schließen", "Rohtext"] {
        assert!(
            inside.contains_rect(harness.get_by_label(button).rect()),
            "{button} is reachable"
        );
    }
    click_button(&mut harness, "Schließen");
    close_panel(&mut harness);
    shot(&mut harness, "small-closed");
}
