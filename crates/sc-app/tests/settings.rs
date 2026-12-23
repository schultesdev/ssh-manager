//! The settings page: launch mode, terminal, autostart and backups, in a
//! sandbox directory that stands in for the home directory.
#![allow(clippy::unwrap_used)]

mod common;

use common::{harness, read_ssh, shot, write_ssh};
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sc_app::gui::App;
use sc_ssh::launch::ExternalTerminal;

/// Clicks a control and lets the window react.
fn click(harness: &mut Harness<'static, App>, label: &str) {
    harness.get_by_label(label).click();
    harness.run_steps(3);
}

/// Opens the page in a window tall enough to show all of it.
fn open_settings(harness: &mut Harness<'static, App>) {
    harness.set_size(egui::vec2(1100.0, 1500.0));
    harness.get_by_label("Einstellungen").click();
    harness.run_steps(3);
}

#[test]
fn page_shows_all_sections() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = harness(dir.path());
    open_settings(&mut harness);
    for label in [
        "Direkt",
        "Lokale Shell im Tab",
        "Externes Terminal",
        "Beim Schließen im Hintergrund weiterlaufen",
        "Mit dem System starten",
        "Alle Pfade kopieren",
    ] {
        harness.get_by_label(label);
    }
    shot(&mut harness, "settings-top");
    harness.get_by_label_contains("Noch keine Backups");
    assert!(!dir.path().join(".ssh").exists(), "looking creates nothing");
}

#[test]
fn launch_mode_goes_into_the_synced_yaml() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", "Host web\n");
    let mut harness = harness(dir.path());
    open_settings(&mut harness);
    click(&mut harness, "Lokale Shell im Tab");
    assert!(read_ssh(dir.path(), "ssh-connect.yaml").contains("launch: local_shell"));
    click(&mut harness, "Externes Terminal");
    assert!(read_ssh(dir.path(), "ssh-connect.yaml").contains("launch: external_terminal"));
}

#[test]
fn close_to_tray_is_saved_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = harness(dir.path());
    open_settings(&mut harness);
    click(&mut harness, "Beim Schließen im Hintergrund weiterlaufen");
    let saved = std::fs::read_to_string(dir.path().join("config/settings.yaml")).unwrap();
    assert!(saved.contains("close_to_tray: true"), "{saved}");
}

#[test]
fn own_command_line_is_checked_and_saved() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = harness(dir.path());
    open_settings(&mut harness);
    harness.get_by_role(Role::ComboBox).click();
    harness.run_steps(3);
    click(&mut harness, "Eigene Befehlszeile");
    let setting = harness.state().core.settings.external_terminal.clone();
    assert_eq!(
        setting,
        ExternalTerminal::Custom {
            argv: vec!["xterm".into(), "-e".into(), "{ssh}".into()]
        }
    );
    shot(&mut harness, "settings-custom");
    let saved = std::fs::read_to_string(dir.path().join("config/settings.yaml")).unwrap();
    assert!(saved.contains("custom"), "{saved}");
}

#[cfg(unix)]
#[test]
fn autostart_writes_below_the_sandbox_home() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = harness(dir.path());
    open_settings(&mut harness);
    let entry = sc_app::autostart::Autostart::sandbox(dir.path().to_path_buf())
        .file()
        .unwrap();
    assert!(entry.starts_with(dir.path()));
    click(&mut harness, "Mit dem System starten");
    assert!(entry.exists());
    click(&mut harness, "Mit dem System starten");
    assert!(!entry.exists());
}

fn with_backup(dir: &std::path::Path) -> Harness<'static, App> {
    write_ssh(dir, "config", "Host neu\n");
    let harness = harness(dir);
    harness
        .state()
        .core
        .store
        .backups()
        .save("config", b"Host alt\n", "Test")
        .unwrap();
    harness
}

#[test]
fn a_backup_is_restored_after_a_preview() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = with_backup(dir.path());
    open_settings(&mut harness);
    harness.get_by_label_contains("1 Stand von 1 Dateien");
    shot(&mut harness, "settings-backups");
    click(&mut harness, "Wiederherstellen …");
    harness.get_by_label("„config“ wiederherstellen?");
    harness.get_by_label("-Host neu");
    harness.get_by_label("+Host alt");
    shot(&mut harness, "settings-restore");
    assert_eq!(read_ssh(dir.path(), "config"), "Host neu\n", "not yet");
    click(&mut harness, "Wiederherstellen");
    assert_eq!(read_ssh(dir.path(), "config"), "Host alt\n");
    harness.get_by_label_contains("2 Stände von 1 Dateien");
    assert_eq!(
        harness.state().core.store.tree.hosts()[0].alias,
        "alt",
        "the store is up to date"
    );
}

#[test]
fn cancelling_the_preview_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = with_backup(dir.path());
    open_settings(&mut harness);
    click(&mut harness, "Wiederherstellen …");
    click(&mut harness, "Abbrechen");
    assert!(harness.query_by_label("Wiederherstellen").is_none());
    assert_eq!(read_ssh(dir.path(), "config"), "Host neu\n");
}

#[test]
fn private_keys_are_restored_without_showing_them() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "id_test", "neu\n");
    let mut harness = harness(dir.path());
    let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nGEHEIM\n-----END OPENSSH PRIVATE KEY-----\n";
    harness
        .state()
        .core
        .store
        .backups()
        .save("id_test", key.as_bytes(), "Test")
        .unwrap();
    open_settings(&mut harness);
    click(&mut harness, "Wiederherstellen …");
    harness.get_by_label_contains("wird nicht angezeigt");
    assert!(harness.query_by_label_contains("GEHEIM").is_none());
    click(&mut harness, "Wiederherstellen");
    assert_eq!(read_ssh(dir.path(), "id_test"), key);
}

#[test]
fn deleting_the_backups_needs_a_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = with_backup(dir.path());
    open_settings(&mut harness);
    click(&mut harness, "Backups löschen");
    shot(&mut harness, "settings-purge");
    click(&mut harness, "Abbrechen");
    harness.get_by_label_contains("1 Stand von 1 Dateien");
    click(&mut harness, "Backups löschen");
    click(&mut harness, "Endgültig löschen");
    harness.get_by_label_contains("Noch keine Backups");
    assert!(
        harness
            .state()
            .core
            .store
            .backups()
            .list_all()
            .unwrap()
            .is_empty()
    );
}
