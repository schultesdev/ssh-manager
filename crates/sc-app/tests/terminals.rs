//! The terminal page: tabs, launch modes, shortcuts, closing. The "ssh" that
//! runs is a shell script in the temp directory.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{
    click_button, close_panel, edit_host, harness, harness_with_step, mark_host, open_page,
    quick_clicks, shot, write_ssh,
};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, RawInput};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sc_app::core::Action;
use sc_app::gui::{App, SidePanel};
use sc_ssh::SshContext;
use sc_ssh::askpass::AskpassServer;
use sc_ssh::launch::ExternalTerminal;
use sc_sshdir::meta::LaunchMode;

const CONFIG: &str = "Host web\n  HostName 192.0.2.1\nHost db\n  HostName 192.0.2.2\n";

const CTRL_SHIFT: Modifiers = Modifiers {
    ctrl: true,
    shift: true,
    command: true,
    ..Modifiers::NONE
};

const CTRL: Modifiers = Modifiers {
    ctrl: true,
    command: true,
    ..Modifiers::NONE
};

/// Puts an `ssh` made from `body` into the app and returns its path.
fn install_ssh(harness: &mut Harness<'static, App>, root: &Path, body: &str) -> PathBuf {
    let script = root.join("fake-ssh");
    std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let core = &mut harness.state_mut().core;
    let handle = core.runtime().clone();
    let _guard = handle.enter();
    let helper = root.join("helper");
    let (askpass, _requests) = AskpassServer::start_in(Some(root), helper.clone()).unwrap();
    core.ssh = Ok(SshContext {
        ssh: script.clone(),
        helper,
        config_file: Some(root.join(".ssh/config")),
        askpass,
    });
    script
}

/// A session that logs its arguments and stays open.
fn staying(harness: &mut Harness<'static, App>, root: &Path) -> PathBuf {
    let log = root.join("calls");
    let body = format!(
        "echo \"$@\" >> '{}'; echo verbunden; exec sleep 120",
        log.display()
    );
    install_ssh(harness, root, &body);
    log
}

fn connect(harness: &mut Harness<'static, App>, alias: &str, mode: Option<LaunchMode>) {
    harness.state_mut().core.act(Action::Connect {
        alias: alias.into(),
        mode,
    });
    harness.run_steps(3);
}

/// Steps until `done` holds; fails after a few seconds.
fn wait(
    harness: &mut Harness<'static, App>,
    what: &str,
    done: impl Fn(&Harness<'static, App>) -> bool,
) {
    let start = Instant::now();
    while !done(harness) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(40));
        harness.run_steps(2);
    }
}

fn calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Whether the visible terminal would keep Ctrl+C for itself, which is what
/// `App::raw_input_hook` decides by `has_focus`.
fn terminal_has_focus(harness: &mut Harness<'static, App>) -> bool {
    let ctx = harness.ctx.clone();
    let mut input = RawInput {
        events: vec![Event::Key {
            key: Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: CTRL,
        }],
        ..RawInput::default()
    };
    eframe::App::raw_input_hook(harness.state_mut(), &ctx, &mut input);
    matches!(input.events.first(), Some(Event::Key { .. }))
}

/// Number of terminal tabs with this title; the list has rows with the same
/// names.
fn tabs(harness: &Harness<'static, App>, title: &str) -> usize {
    harness
        .query_all_by_role_and_label(Role::Tab, title)
        .count()
}

#[test]
fn empty_page_points_to_the_connections() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = harness(dir.path());
    harness.run_steps(3);
    harness.get_by_label("Kein Terminal geöffnet");
    harness.get_by_label("Lokale Shell starten");
    assert!(!terminal_has_focus(&mut harness));
    assert!(harness.query_by_label("Verbindungen anzeigen").is_none());
    close_panel(&mut harness);
    shot(&mut harness, "terminals-empty");
    click_button(&mut harness, "Verbindungen anzeigen");
    assert_eq!(harness.state().side_panel(), Some(SidePanel::Hosts));
}

#[test]
fn without_ssh_the_reason_is_shown() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    connect(&mut harness, "web", None);
    assert!(
        !harness.state().core.toasts.is_empty(),
        "the missing helper is reported"
    );
    harness.get_by_label("Kein Terminal geöffnet");
}

#[test]
fn direct_mode_opens_a_focused_tab_with_the_config_file() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    let log = staying(&mut harness, dir.path());
    connect(&mut harness, "web", None);
    wait(&mut harness, "ssh to start", |_| !calls(&log).is_empty());
    let config = dir.path().join(".ssh/config");
    assert_eq!(calls(&log), [format!("-F {} -- web", config.display())]);
    assert_eq!(tabs(&harness, "web"), 1);
    assert!(terminal_has_focus(&mut harness));
    shot(&mut harness, "terminals-direct");
    // Another page: the session keeps running, the focus is not claimed, so
    // Ctrl+C copies from the fields there.
    open_page(&mut harness, "Einstellungen");
    assert!(!terminal_has_focus(&mut harness));
    click_button(&mut harness, "Zurück zu den Terminals");
    assert!(
        terminal_has_focus(&mut harness),
        "focus returns with the page"
    );
}

#[test]
fn closing_a_running_tab_asks_first_and_takes_the_focus_away() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    staying(&mut harness, dir.path());
    connect(&mut harness, "web", None);
    harness.get_by_label("Tab schließen: web").click();
    harness.run_steps(3);
    harness.get_by_label("Sitzung beenden");
    assert!(
        !terminal_has_focus(&mut harness),
        "never with a dialog open"
    );
    shot(&mut harness, "terminals-close-dialog");
    harness.get_by_label("Abbrechen").click();
    harness.run_steps(3);
    assert_eq!(tabs(&harness, "web"), 1);
    assert!(terminal_has_focus(&mut harness), "focus is back");
    harness.get_by_label("Tab schließen: web").click();
    harness.run_steps(3);
    harness.get_by_label("Sitzung beenden").click();
    harness.run_steps(3);
    harness.get_by_label("Kein Terminal geöffnet");
}

#[test]
fn an_ended_program_leaves_a_bar_and_can_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    let log = dir.path().join("calls");
    let body = format!(
        "echo \"$@\" >> '{}'; echo 'Verbindung getrennt'; exit 3",
        log.display()
    );
    install_ssh(&mut harness, dir.path(), &body);
    connect(&mut harness, "web", None);
    wait(&mut harness, "the exit bar", |h| {
        h.query_by_label("Neu verbinden").is_some()
    });
    harness.get_by_label("Beendet mit Exit-Code 3.");
    assert_eq!(harness.state().core.toasts.len(), 0);
    shot(&mut harness, "terminals-ended");
    harness.get_by_label("Neu verbinden").click();
    wait(&mut harness, "the second call", |_| calls(&log).len() == 2);
    wait(&mut harness, "the exit bar again", |h| {
        h.query_by_label("Neu verbinden").is_some()
    });
    harness.get_by_label("Schließen").click();
    harness.run_steps(3);
    harness.get_by_label("Kein Terminal geöffnet");
}

#[test]
fn middle_click_closes_an_ended_tab() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    install_ssh(&mut harness, dir.path(), "exit 0");
    connect(&mut harness, "web", None);
    wait(&mut harness, "the exit bar", |h| {
        h.query_by_label("Neu verbinden").is_some()
    });
    harness
        .get_by_role_and_label(Role::Tab, "web")
        .click_button(PointerButton::Middle);
    harness.run_steps(3);
    harness.get_by_label("Kein Terminal geöffnet");
}

#[test]
fn shortcuts_open_switch_and_close_tabs() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    let log = staying(&mut harness, dir.path());
    connect(&mut harness, "web", None);
    wait(&mut harness, "ssh to start", |_| calls(&log).len() == 1);
    harness.key_press_modifiers(CTRL_SHIFT, Key::T);
    harness.run_steps(3);
    wait(&mut harness, "the second ssh", |_| calls(&log).len() == 2);
    assert!(calls(&log).iter().all(|call| call.ends_with("-- web")));
    assert!(
        calls(&log).iter().all(|call| call.contains("-F ")),
        "same start as the first tab"
    );
    assert_eq!(tabs(&harness, "web"), 2);
    shot(&mut harness, "terminals-two-tabs");
    harness.key_press_modifiers(CTRL, Key::PageUp);
    harness.run_steps(3);
    assert!(terminal_has_focus(&mut harness));
    harness.key_press_modifiers(CTRL_SHIFT, Key::W);
    harness.run_steps(3);
    harness.get_by_label("Sitzung beenden").click();
    harness.run_steps(3);
    assert_eq!(tabs(&harness, "web"), 1);
}

#[test]
fn zoom_shortcuts_change_the_font_size_and_save_it() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    staying(&mut harness, dir.path());
    connect(&mut harness, "web", None);
    let before = harness.state().core.settings.font_size;
    harness.key_press_modifiers(CTRL, Key::Plus);
    harness.run_steps(3);
    assert_eq!(harness.state().core.settings.font_size, before + 1.0);
    harness.key_press_modifiers(CTRL_SHIFT, Key::Minus);
    harness.run_steps(3);
    harness.key_press_modifiers(CTRL_SHIFT, Key::Minus);
    harness.run_steps(3);
    assert_eq!(harness.state().core.settings.font_size, before - 1.0);
    harness.key_press_modifiers(CTRL, Key::Num0);
    harness.run_steps(3);
    assert_eq!(harness.state().core.settings.font_size, before);
    let saved = std::fs::read_to_string(dir.path().join("config/settings.yaml")).unwrap();
    assert!(saved.contains("font_size: 14"), "{saved}");
}

#[test]
fn plus_menu_lists_the_hosts() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    let log = staying(&mut harness, dir.path());
    close_panel(&mut harness);
    harness.get_by_label("+").click();
    harness.run_steps(3);
    harness.get_by_label("Lokale Shell");
    harness.get_by_label("web");
    shot(&mut harness, "terminals-menu");
    harness.get_by_label("db").click();
    harness.run_steps(3);
    wait(&mut harness, "ssh to start", |_| calls(&log).len() == 1);
    assert!(calls(&log)[0].ends_with("-- db"));
}

#[test]
fn external_terminal_runs_detached_and_opens_no_tab() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    let ssh = install_ssh(&mut harness, dir.path(), "exit 0");
    let out = dir.path().join("external");
    let terminal = dir.path().join("fake-terminal");
    std::fs::write(
        &terminal,
        format!("#!/bin/sh\necho \"$@\" > '{}'\n", out.display()),
    )
    .unwrap();
    std::fs::set_permissions(&terminal, std::fs::Permissions::from_mode(0o755)).unwrap();
    harness.state_mut().core.settings.external_terminal = ExternalTerminal::Custom {
        argv: vec![terminal.display().to_string(), "{ssh}".into()],
    };
    connect(&mut harness, "web", Some(LaunchMode::ExternalTerminal));
    wait(&mut harness, "the terminal to run", |_| {
        std::fs::read_to_string(&out).is_ok_and(|text| text.ends_with('\n'))
    });
    let line = std::fs::read_to_string(&out).unwrap();
    assert_eq!(line.trim(), format!("{} -- web", ssh.display()));
    harness.get_by_label_contains("externen Terminal geöffnet");
    shot(&mut harness, "terminals-external");
    harness.get_by_label("Kein Terminal geöffnet");
}

#[test]
fn a_double_click_on_a_host_opens_one_focused_session() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness_with_step(dir.path(), 0.03);
    let log = staying(&mut harness, dir.path());
    harness.run_steps(3);
    let row = harness.get_by_role_and_label(Role::Button, "db").rect();
    quick_clicks(&mut harness, row.center(), 2);
    assert_eq!(tabs(&harness, "db"), 1);
    assert!(terminal_has_focus(&mut harness));
    wait(&mut harness, "ssh to start", |_| calls(&log).len() == 1);
    shot(&mut harness, "terminals-beside-list");
    // Impatient clicks on the button of the row start one session, too.
    mark_host(&mut harness, "web");
    // Not part of the double click.
    harness.run_steps(20);
    let button = harness
        .get_by_role_and_label(Role::Button, "Verbinden: web")
        .rect();
    quick_clicks(&mut harness, button.center(), 4);
    assert_eq!(tabs(&harness, "web"), 1);
}

#[test]
fn a_double_click_at_the_right_edge_never_connects_and_edits() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    // (distance from the right edge, sessions, whether the editor opens)
    for (from_right, sessions, editor) in [(3.0, 1, false), (45.0, 0, true), (71.0, 1, false)] {
        let mut harness = harness_with_step(dir.path(), 0.03);
        staying(&mut harness, dir.path());
        harness.run_steps(3);
        // The row is not marked and the pointer comes from elsewhere.
        let row = harness.get_by_role_and_label(Role::Button, "db").rect();
        let pos = row.right_center() - egui::vec2(from_right, 0.0);
        quick_clicks(&mut harness, pos, 2);
        assert_eq!(tabs(&harness, "db"), sessions, "at {from_right}");
        assert_eq!(
            harness.query_by_label("HostName").is_some(),
            editor,
            "at {from_right}"
        );
    }
}

#[test]
fn the_row_works_with_the_keyboard_alone() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    staying(&mut harness, dir.path());
    harness.run_steps(3);
    let press = |harness: &mut Harness<'static, App>, key| {
        harness.key_press(key);
        harness.run_steps(4);
    };
    harness.get_by_role_and_label(Role::Button, "db").focus();
    harness.run_steps(2);
    for name in ["Verbinden: db", "Bearbeiten: db", "Weitere Aktionen: db"] {
        press(&mut harness, Key::Tab);
        assert!(harness.get_by_label(name).is_focused(), "{name}");
    }
    press(&mut harness, Key::Enter);
    harness.get_by_label("Duplizieren").focus();
    harness.run_steps(2);
    press(&mut harness, Key::Enter);
    assert!(
        harness.query_by_label("Tunnel anlegen").is_none(),
        "the menu closes"
    );
    assert_eq!(
        harness.get_by_label("Namen").value().as_deref(),
        Some("db-kopie")
    );
}

#[test]
fn the_fields_of_a_page_get_the_clipboard_keys() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    staying(&mut harness, dir.path());
    connect(&mut harness, "web", None);
    // Without the pointer, so that the terminal has the focus to the end.
    harness
        .get_by_role_and_label(Role::Button, "Menü")
        .click_accesskit();
    harness.run_steps(3);
    assert!(terminal_has_focus(&mut harness));
    harness.get_by_label("Einstellungen").click_accesskit();
    harness.run_steps(3);
    assert!(harness.query_by_label("Zurück zu den Terminals").is_some());
    assert!(!terminal_has_focus(&mut harness));
    assert!(harness.query_by_label("Schlüssel").is_none(), "menu closed");
}

#[test]
fn a_click_into_the_terminal_takes_the_focus_from_the_search() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    staying(&mut harness, dir.path());
    connect(&mut harness, "web", None);
    assert!(terminal_has_focus(&mut harness));
    harness.get_by_role(Role::TextInput).click();
    harness.run_steps(3);
    assert!(!terminal_has_focus(&mut harness));
    harness.get_by_role(Role::TextInput).type_text("db");
    harness.run_steps(3);
    assert_eq!(
        harness.get_by_role(Role::TextInput).value().as_deref(),
        Some("db"),
        "the search keeps the focus beside a terminal"
    );
    let pos = egui::pos2(800.0, 400.0);
    harness.event(Event::PointerMoved(pos));
    for pressed in [true, false] {
        harness.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    harness.run_steps(3);
    assert!(terminal_has_focus(&mut harness));
}

#[test]
fn closing_the_list_or_a_dialog_gives_the_focus_back() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = harness(dir.path());
    staying(&mut harness, dir.path());
    connect(&mut harness, "web", None);
    edit_host(&mut harness, "db");
    assert!(!terminal_has_focus(&mut harness));
    click_button(&mut harness, "Schließen");
    assert!(terminal_has_focus(&mut harness), "after the editor");
    mark_host(&mut harness, "db");
    close_panel(&mut harness);
    assert!(terminal_has_focus(&mut harness), "after closing the list");
    assert_eq!(tabs(&harness, "web"), 1);
}
