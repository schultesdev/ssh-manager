//! The connections: list, menu, editor. Driven through the whole window.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;

use common::{
    SETTLE, click_button, edit_host, harness, host_menu, mark_host, open_page, read_ssh, shot,
    write_ssh,
};
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sc_app::gui::{App, MainView, SidePanel};

const CONFIG: &str = "\
# Arbeit
Host web
    HostName web.example.com
    User bob
    Port 2222
    IdentityFile ~/.ssh/id_work
    IdentityFile ~/.ssh/id_backup
    LocalForward 8080 localhost:80

Host db
    HostName 10.0.0.5
    ProxyJump web

Match host *.internal
    User intern

Host *
    User fallback
    ServerAliveInterval 30
";

const META: &str = "\
version: 1
hosts:
  web:
    group: Kunden
    tags: [prod]
    favorite: true
  db:
    group: Kunden
tunnels:
  t1:
    name: Datenbank
    host: db
    forwards:
      - { type: local, port: 5432, target_host: localhost, target_port: 5432 }
";

type H = Harness<'static, App>;

fn open(root: &Path) -> H {
    let mut harness = harness(root);
    harness.run_steps(3);
    harness
}

fn click(h: &mut H, label: &str) {
    h.get_by_label(label).click();
    h.run_steps(SETTLE);
}

/// Clicks the button of the dialog on top (the page below is still in the tree).
fn click_top(h: &mut H, label: &str) {
    h.get_all_by_label(label).last().unwrap().click();
    h.run_steps(SETTLE);
}

fn replace(h: &mut H, label: &str, text: &str) {
    let node = h.get_by_label(label);
    node.focus();
    h.run_steps(1);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.run_steps(1);
    h.get_by_label(label).type_text(text);
    h.run_steps(2);
}

fn exists(h: &H, label: &str) -> bool {
    h.query_all_by_label(label).next().is_some()
}

fn sandbox() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    write_ssh(dir.path(), "ssh-connect.yaml", META);
    dir
}

#[test]
fn the_list_shows_hosts_grouped_with_summary_and_rules() {
    let dir = sandbox();
    let mut h = open(dir.path());
    assert!(exists(&h, "web") && exists(&h, "db"));
    assert!(exists(&h, "Allgemeine Regeln"));
    shot(&mut h, "hosts-list");
    mark_host(&mut h, "web");
    shot(&mut h, "hosts-selected");
}

#[test]
fn a_click_only_marks_and_the_editor_opens_on_demand() {
    let dir = sandbox();
    let mut h = open(dir.path());
    mark_host(&mut h, "web");
    assert!(!exists(&h, "HostName"), "no form after a click");
    assert!(exists(&h, "Kein Terminal geöffnet"), "the terminals stay");
    for button in ["Verbinden: web", "Bearbeiten: web", "Weitere Aktionen: web"] {
        assert!(exists(&h, button), "{button}");
    }
    click(&mut h, "Bearbeiten: web");
    assert!(exists(&h, "HostName"));
    shot(&mut h, "hosts-editor");
    click(&mut h, "Schließen");
    assert!(!exists(&h, "HostName"), "closes without a question");
    host_menu(&mut h, "db", "Bearbeiten");
    assert_eq!(
        h.get_by_label("HostName").value().as_deref(),
        Some("10.0.0.5")
    );
}

#[test]
fn the_right_mouse_button_opens_the_menu_of_the_row() {
    const ENTRIES: [&str; 7] = [
        "Verbinden",
        "Startart",
        "Bearbeiten",
        "Duplizieren",
        "Tunnel anlegen",
        "Effektive Einstellungen (ssh -G)",
        "Löschen",
    ];
    let dir = sandbox();
    let mut h = open(dir.path());
    // On the row, and on a button of the marked row.
    for target in ["db", "Bearbeiten: db"] {
        h.get_by_role_and_label(Role::Button, target)
            .click_secondary();
        h.run_steps(3);
        for entry in ENTRIES {
            assert!(exists(&h, entry), "{entry} on {target}");
        }
        assert!(exists(&h, "Verbinden: db"), "the row is marked");
        shot(&mut h, "hosts-context-menu");
        h.key_press(Key::Escape);
        h.run_steps(3);
        assert!(!exists(&h, "Duplizieren"));
    }
    mark_host(&mut h, "db");
    click(&mut h, "Weitere Aktionen: db");
    for entry in ENTRIES {
        assert!(exists(&h, entry), "{entry} behind the button");
    }
    shot(&mut h, "hosts-menu");
}

#[test]
fn search_filters_by_alias_host_name_and_tags() {
    let dir = sandbox();
    let mut h = open(dir.path());
    h.get_all_by_role(Role::TextInput).next().unwrap().focus();
    h.run_steps(1);
    h.get_all_by_role(Role::TextInput)
        .next()
        .unwrap()
        .type_text("prod");
    h.run_steps(2);
    assert!(exists(&h, "web") && !exists(&h, "db"));
    h.get_all_by_role(Role::TextInput).next().unwrap().focus();
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.get_all_by_role(Role::TextInput)
        .next()
        .unwrap()
        .type_text("10.0.0");
    h.run_steps(2);
    assert!(!exists(&h, "web") && exists(&h, "db"));
    shot(&mut h, "hosts-search");
}

#[test]
fn editing_one_field_writes_only_that_line_after_the_preview() {
    let dir = sandbox();
    let mut h = open(dir.path());
    edit_host(&mut h, "web");
    replace(&mut h, "User", "alice");
    shot(&mut h, "hosts-dirty");
    click(&mut h, "Speichern");
    shot(&mut h, "hosts-preview");
    assert!(exists(&h, "„web“ speichern?"));
    assert_eq!(
        read_ssh(dir.path(), "config"),
        CONFIG,
        "nothing before confirming"
    );
    click_top(&mut h, "Speichern");
    assert_eq!(
        read_ssh(dir.path(), "config"),
        CONFIG.replace("User bob", "User alice")
    );
    assert!(exists(&h, "web"));
    assert!(!exists(&h, "HostName"), "saving closes the editor");
}

fn exists_containing(h: &H, text: &str) -> bool {
    h.query_all_by_label_contains(text).next().is_some()
}

#[test]
fn closing_a_dirty_form_asks_and_keeps_the_input_on_cancel() {
    let dir = sandbox();
    let mut h = open(dir.path());
    edit_host(&mut h, "web");
    replace(&mut h, "User", "alice");
    h.key_press(Key::Escape);
    h.run_steps(3);
    assert!(exists(&h, "Änderungen verwerfen?"));
    shot(&mut h, "hosts-discard");
    click_top(&mut h, "Abbrechen");
    assert!(!exists(&h, "Änderungen verwerfen?"));
    assert_eq!(h.get_by_label("User").value().as_deref(), Some("alice"));
    // A click beside the dialog is no answer.
    h.event(egui::Event::PointerMoved(egui::pos2(20.0, 400.0)));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: egui::pos2(20.0, 400.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(3);
    assert_eq!(h.get_by_label("User").value().as_deref(), Some("alice"));
    click(&mut h, "Schließen");
    click_top(&mut h, "Verwerfen");
    assert!(!exists(&h, "HostName"));
    edit_host(&mut h, "web");
    assert_eq!(h.get_by_label("User").value().as_deref(), Some("bob"));
    assert_eq!(read_ssh(dir.path(), "config"), CONFIG);
}

#[test]
fn a_change_on_disk_during_the_preview_keeps_the_users_input() {
    let dir = sandbox();
    let mut h = open(dir.path());
    edit_host(&mut h, "web");
    replace(&mut h, "User", "alice");
    click(&mut h, "Speichern");
    let foreign = CONFIG.replace("Port 2222", "Port 2200");
    write_ssh(dir.path(), "config", &foreign);
    click_top(&mut h, "Speichern");
    assert_eq!(
        read_ssh(dir.path(), "config"),
        foreign,
        "foreign edit survives"
    );
    assert_eq!(h.get_by_label("User").value().as_deref(), Some("alice"));
    assert!(exists_containing(&h, "von einem anderen Programm geändert"));
    shot(&mut h, "hosts-external");
    click(&mut h, "Eingaben behalten");
    click(&mut h, "Speichern");
    click_top(&mut h, "Speichern");
    assert_eq!(
        read_ssh(dir.path(), "config"),
        foreign.replace("User bob", "User alice")
    );
}

#[test]
fn an_unchanged_form_follows_changes_on_disk() {
    let dir = sandbox();
    let mut h = open(dir.path());
    edit_host(&mut h, "web");
    write_ssh(
        dir.path(),
        "config",
        &CONFIG.replace("Port 2222", "Port 2200"),
    );
    h.state_mut().core.store.reload();
    h.run_steps(3);
    assert_eq!(h.get_by_label("Port").value().as_deref(), Some("2200"));
    assert!(!exists_containing(
        &h,
        "von einem anderen Programm geändert"
    ));
    write_ssh(dir.path(), "config", "Host other\n");
    h.state_mut().core.store.reload();
    h.run_steps(3);
    assert!(
        !exists(&h, "HostName"),
        "the editor closes when the host is gone"
    );
}

#[test]
fn the_first_connection_is_created_from_the_empty_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = open(dir.path());
    assert!(exists(&h, "Noch keine Verbindungen"));
    shot(&mut h, "hosts-empty");
    click(&mut h, "Erste Verbindung anlegen");
    replace(&mut h, "Namen", "erste");
    replace(&mut h, "HostName", "192.0.2.1");
    replace(&mut h, "Port", "70000");
    assert!(exists_containing(
        &h,
        "Der Port muss zwischen 1 und 65535 liegen."
    ));
    shot(&mut h, "hosts-invalid");
    replace(&mut h, "Port", "2201");
    click(&mut h, "Speichern");
    click_top(&mut h, "Speichern");
    assert_eq!(
        read_ssh(dir.path(), "config"),
        "Host erste\n    HostName 192.0.2.1\n    Port 2201\n"
    );
    assert!(exists_containing(&h, "erste"));
    assert!(!exists(&h, "Noch keine Verbindungen"));
}

#[test]
fn a_host_only_for_this_machine_goes_to_config_local_with_an_include() {
    let dir = sandbox();
    let mut h = open(dir.path());
    click(&mut h, "Neu");
    replace(&mut h, "Namen", "privat");
    replace(&mut h, "HostName", "home.example.org");
    click(&mut h, "Nur auf diesem Rechner (config.local)");
    shot(&mut h, "hosts-new-local");
    click(&mut h, "Speichern");
    shot(&mut h, "hosts-preview-local");
    click_top(&mut h, "Speichern");
    assert_eq!(
        read_ssh(dir.path(), "config.local"),
        "Host privat\n    HostName home.example.org\n"
    );
    let main = read_ssh(dir.path(), "config");
    assert!(main.contains("Include config.local\n"), "{main}");
    assert!(
        main.find("Include config.local").unwrap() < main.find("Host web").unwrap(),
        "the include comes before the first Host"
    );
    // A second host reuses the existing include.
    click(&mut h, "Neu");
    replace(&mut h, "Namen", "privat2");
    click(&mut h, "Nur auf diesem Rechner (config.local)");
    click(&mut h, "Speichern");
    click_top(&mut h, "Speichern");
    assert_eq!(read_ssh(dir.path(), "config").matches("Include").count(), 1);
}

#[test]
fn deleting_warns_about_tunnel_profiles_and_removes_the_metadata() {
    let dir = sandbox();
    let mut h = open(dir.path());
    host_menu(&mut h, "db", "Löschen");
    assert!(exists(&h, "„db“ löschen?"));
    assert!(exists_containing(&h, "Datenbank"));
    shot(&mut h, "hosts-delete");
    click_top(&mut h, "Löschen");
    let config = read_ssh(dir.path(), "config");
    assert!(!config.contains("Host db") && config.contains("Host web"));
    assert!(!read_ssh(dir.path(), "ssh-connect.yaml").contains("  db:"));
    assert!(!exists(&h, "db"));
}

#[test]
fn renaming_moves_the_metadata_and_the_tunnel_profiles() {
    let dir = sandbox();
    let mut h = open(dir.path());
    edit_host(&mut h, "db");
    replace(&mut h, "Namen", "datenbank");
    click(&mut h, "Speichern");
    click_top(&mut h, "Speichern");
    let meta = read_ssh(dir.path(), "ssh-connect.yaml");
    assert!(
        meta.contains("  datenbank:") && !meta.contains("  db:"),
        "{meta}"
    );
    assert!(meta.contains("host: datenbank"), "{meta}");
    assert!(read_ssh(dir.path(), "config").contains("Host datenbank\n"));
    assert!(exists(&h, "datenbank"));
    assert!(
        exists(&h, "Bearbeiten: datenbank"),
        "the mark follows the new name"
    );
}

#[test]
fn metadata_alone_is_saved_without_touching_the_config() {
    let dir = sandbox();
    let mut h = open(dir.path());
    edit_host(&mut h, "db");
    replace(&mut h, "Tags", "intern, db");
    click(&mut h, "Speichern");
    assert!(!exists(&h, "Datei: config"), "no diff for metadata only");
    click_top(&mut h, "Speichern");
    assert_eq!(read_ssh(dir.path(), "config"), CONFIG);
    assert!(read_ssh(dir.path(), "ssh-connect.yaml").contains("- intern"));
}

#[test]
fn other_options_are_listed_and_the_raw_tab_edits_the_block() {
    let dir = sandbox();
    let mut h = open(dir.path());
    edit_host(&mut h, "web");
    assert!(exists(&h, "Option hinzufügen"));
    h.get_by_label("Option hinzufügen").scroll_to_me();
    h.run_steps(20);
    shot(&mut h, "hosts-options");
    h.get_by_label("Rohtext").scroll_to_me();
    h.run_steps(20);
    click(&mut h, "Rohtext");
    shot(&mut h, "hosts-raw");
    let raw = "Host web\n    HostName raw.example.com\n    User raw\n";
    h.get_all_by_role(Role::MultilineTextInput)
        .next()
        .unwrap()
        .set_text_value_accesskit(raw);
    h.run_steps(3);
    click(&mut h, "Speichern");
    click_top(&mut h, "Speichern");
    assert_eq!(
        read_ssh(dir.path(), "config"),
        CONFIG.replacen(
            "Host web\n    HostName web.example.com\n    User bob\n    Port 2222\n    IdentityFile ~/.ssh/id_work\n    IdentityFile ~/.ssh/id_backup\n    LocalForward 8080 localhost:80\n",
            raw,
            1
        )
    );
}

#[test]
fn general_rules_are_edited_as_text() {
    let dir = sandbox();
    let mut h = open(dir.path());
    click(&mut h, "Allgemeine Regeln");
    shot(&mut h, "hosts-rules");
    click(&mut h, "Host *");
    assert!(exists(&h, "Allgemeine Regel"));
    assert!(!exists(&h, "HostName"), "no form for rules");
    h.get_by_role(Role::MultilineTextInput)
        .set_text_value_accesskit("Host *\n    User fallback\n    ServerAliveInterval 60\n");
    h.run_steps(3);
    shot(&mut h, "hosts-rule-edit");
    click(&mut h, "Speichern");
    click_top(&mut h, "Speichern");
    assert_eq!(
        read_ssh(dir.path(), "config"),
        CONFIG.replace("ServerAliveInterval 30", "ServerAliveInterval 60")
    );
}

#[test]
fn an_earlier_line_that_wins_and_inherited_values_are_shown() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(
        dir.path(),
        "config",
        "Host a\n    User first\n    User second\n\nHost b\n    HostName b.example.com\n\nHost *\n    User star\n    IdentityFile ~/.ssh/id_star\n",
    );
    let mut h = open(dir.path());
    edit_host(&mut h, "a");
    assert!(exists_containing(
        &h,
        "wird überschrieben durch config, Zeile 2"
    ));
    shot(&mut h, "hosts-overridden");
    click(&mut h, "Schließen");
    edit_host(&mut h, "b");
    assert!(exists_containing(&h, "gilt aus config, Zeile 9: star"));
    assert!(exists_containing(
        &h,
        "zusätzlich aus config, Zeile 10: ~/.ssh/id_star"
    ));
    shot(&mut h, "hosts-inherited");
}

#[test]
fn duplicating_creates_an_unsaved_copy_with_a_free_name() {
    let dir = sandbox();
    let mut h = open(dir.path());
    host_menu(&mut h, "web", "Duplizieren");
    assert_eq!(
        h.get_by_label("Namen").value().as_deref(),
        Some("web-kopie")
    );
    assert_eq!(read_ssh(dir.path(), "config"), CONFIG);
    click(&mut h, "Speichern");
    click_top(&mut h, "Speichern");
    let config = read_ssh(dir.path(), "config");
    assert!(config.contains("Host web-kopie\n"));
    assert_eq!(config.matches("LocalForward 8080 localhost:80").count(), 2);
    assert_eq!(config.matches("IdentityFile").count(), 4);
}

#[test]
fn a_copy_of_a_local_host_stays_local() {
    let dir = sandbox();
    write_ssh(
        dir.path(),
        "config",
        &format!("Include config.local\n\n{CONFIG}"),
    );
    write_ssh(
        dir.path(),
        "config.local",
        "Host privat\n    HostName home.example.org\n",
    );
    let mut h = open(dir.path());
    let before = read_ssh(dir.path(), "config");
    host_menu(&mut h, "privat", "Duplizieren");
    click(&mut h, "Speichern");
    click_top(&mut h, "Speichern");
    assert!(read_ssh(dir.path(), "config.local").contains("Host privat-kopie\n"));
    assert_eq!(read_ssh(dir.path(), "config"), before);
}

#[test]
fn an_unsafe_alias_only_warns() {
    let dir = sandbox();
    let mut h = open(dir.path());
    click(&mut h, "Neu");
    replace(&mut h, "Namen", "web");
    assert!(exists_containing(&h, "gibt es schon"));
    replace(&mut h, "Namen", "a;b");
    assert!(exists_containing(&h, "„Lokale Shell“"));
    shot(&mut h, "hosts-warnings");
    click(&mut h, "Speichern");
    assert!(
        exists(&h, "Neue Verbindung speichern?"),
        "a warning does not block"
    );
}

#[test]
fn files_outside_of_the_ssh_directory_are_read_only() {
    let dir = sandbox();
    let outside = dir.path().join("elsewhere.conf");
    std::fs::write(&outside, "Host fremd\n    HostName x.example.com\n").unwrap();
    write_ssh(
        dir.path(),
        "config",
        &format!("Include {}\n{CONFIG}", outside.display()),
    );
    let mut h = open(dir.path());
    edit_host(&mut h, "fremd");
    assert!(exists_containing(&h, "außerhalb von ~/.ssh"));
    shot(&mut h, "hosts-readonly");
    click(&mut h, "Schließen");
    host_menu(&mut h, "fremd", "Löschen");
    assert!(!exists(&h, "„fremd“ löschen?"));
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "Host fremd\n    HostName x.example.com\n"
    );
}

#[cfg(unix)]
mod ssh_g {
    use std::os::unix::fs::PermissionsExt;

    use sc_ssh::SshContext;
    use sc_ssh::askpass::AskpassServer;

    use super::*;
    use crate::common::close_panel;

    fn fake_ssh(dir: &Path, h: &mut H) -> tokio::sync::mpsc::Receiver<sc_ssh::askpass::AskRequest> {
        let ssh = dir.join("fake-ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\nsleep 0.5\necho \"hostname fake.example.com\"\necho \"user bob\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let helper = dir.join("fake-helper");
        std::fs::write(&helper, "").unwrap();
        let core = &mut h.state_mut().core;
        let _guard = core.runtime().enter();
        let (askpass, requests) = AskpassServer::start_in(Some(dir), helper.clone()).unwrap();
        core.ssh = Ok(SshContext {
            ssh,
            helper,
            config_file: None,
            askpass,
        });
        requests
    }

    fn wait_for(h: &mut H, label: &str) {
        for _ in 0..100 {
            h.run_steps(2);
            if exists(h, label) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("{label} did not appear");
    }

    #[test]
    fn effective_settings_run_ssh_g_on_demand_only() {
        let dir = tempfile::tempdir().unwrap();
        write_ssh(
            dir.path(),
            "config",
            "Host web\n    HostName web.example.com\n",
        );
        let mut h = open(dir.path());
        let tools = tempfile::tempdir().unwrap();
        let _requests = fake_ssh(tools.path(), &mut h);
        h.run_steps(3);
        assert!(!exists(&h, "Effektive Einstellungen für „web“"));
        host_menu(&mut h, "web", "Effektive Einstellungen (ssh -G)");
        // The answer belongs to no panel.
        close_panel(&mut h);
        wait_for(&mut h, "Effektive Einstellungen für „web“");
        assert!(exists_containing(&h, "hostname fake.example.com"));
        shot(&mut h, "hosts-ssh-g");
        click_top(&mut h, "Schließen");
        assert!(!exists(&h, "Effektive Einstellungen für „web“"));
    }

    #[test]
    fn match_exec_needs_a_confirmation_first() {
        let dir = tempfile::tempdir().unwrap();
        write_ssh(
            dir.path(),
            "config",
            "Host web\n    HostName web.example.com\n\nMatch exec \"true\"\n    User x\n",
        );
        let mut h = open(dir.path());
        let tools = tempfile::tempdir().unwrap();
        let _requests = fake_ssh(tools.path(), &mut h);
        h.run_steps(3);
        host_menu(&mut h, "web", "Effektive Einstellungen (ssh -G)");
        assert!(exists(&h, "Match exec in der Konfiguration"));
        shot(&mut h, "hosts-match-exec");
        click_top(&mut h, "Abbrechen");
        h.run_steps(5);
        assert!(!exists(&h, "Effektive Einstellungen für „web“"));
        host_menu(&mut h, "web", "Effektive Einstellungen (ssh -G)");
        click_top(&mut h, "Trotzdem ausführen");
        wait_for(&mut h, "Effektive Einstellungen für „web“");
    }
}

#[test]
fn the_menu_offers_launch_modes_and_a_new_tunnel() {
    let dir = sandbox();
    let mut h = open(dir.path());
    host_menu(&mut h, "web", "Startart");
    assert!(exists(&h, "Lokale Shell") && exists(&h, "Externes Terminal"));
    shot(&mut h, "hosts-launch-menu");
    h.key_press(Key::Escape);
    h.run_steps(3);
    host_menu(&mut h, "web", "Tunnel anlegen");
    assert!(exists(&h, "Neues Tunnel-Profil"), "the editor is open");
    assert_eq!(h.state().side_panel(), Some(SidePanel::Tunnels));
}

#[test]
fn an_open_editor_survives_nothing_but_an_answer() {
    let dir = sandbox();
    let mut h = open(dir.path());
    edit_host(&mut h, "web");
    replace(&mut h, "User", "alice");
    // Not through the pointer, which the dialog blocks anyway.
    h.get_by_role_and_label(Role::Button, "Neu")
        .click_accesskit();
    h.run_steps(3);
    assert_eq!(h.get_by_label("User").value().as_deref(), Some("alice"));
}

#[test]
fn a_page_of_the_menu_hides_the_list_and_keeps_the_mark() {
    let dir = sandbox();
    let mut h = open(dir.path());
    mark_host(&mut h, "db");
    open_page(&mut h, "Einstellungen");
    assert!(!exists(&h, "db"));
    click_button(&mut h, "Verbindungen");
    assert_eq!(h.state().main_view(), MainView::Terminals);
    assert!(exists(&h, "Bearbeiten: db"));
}
