//! The terminal page: tabs, launch modes, shortcuts, closing. The "ssh" that
//! runs is a shell script in the temp directory.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{harness, shot, write_ssh};
use egui::{Event, Key, Modifiers, PointerButton, RawInput};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sc_app::core::Action;
use sc_app::gui::App;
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

fn go_to_terminals(harness: &mut Harness<'static, App>) {
    harness.get_by_label("Terminals").click();
    harness.run_steps(2);
}

#[test]
fn empty_page_points_to_the_connections() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = harness(dir.path());
    go_to_terminals(&mut harness);
    harness.get_by_label("Kein Terminal geöffnet");
    harness.get_by_label("Lokale Shell starten");
    assert!(!terminal_has_focus(&mut harness));
    shot(&mut harness, "terminals-empty");
    harness.get_by_label("Zu den Verbindungen").click();
    harness.run_steps(3);
    assert!(harness.query_by_label("Kein Terminal geöffnet").is_none());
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
    go_to_terminals(&mut harness);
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
    harness.get_by_label("web");
    assert!(terminal_has_focus(&mut harness));
    shot(&mut harness, "terminals-direct");
    // Another page: the session keeps running, the focus is not claimed.
    harness.get_by_label("Tunnel").click();
    harness.run_steps(2);
    assert!(!terminal_has_focus(&mut harness));
    go_to_terminals(&mut harness);
    harness.run_steps(2);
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
    harness.get_by_label("web");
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
        .get_by_label("web")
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
    assert_eq!(harness.get_all_by_label("web").count(), 2);
    shot(&mut harness, "terminals-two-tabs");
    harness.key_press_modifiers(CTRL, Key::PageUp);
    harness.run_steps(3);
    assert!(terminal_has_focus(&mut harness));
    harness.key_press_modifiers(CTRL_SHIFT, Key::W);
    harness.run_steps(3);
    harness.get_by_label("Sitzung beenden").click();
    harness.run_steps(3);
    assert_eq!(harness.get_all_by_label("web").count(), 1);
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
    go_to_terminals(&mut harness);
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
    go_to_terminals(&mut harness);
    harness.get_by_label("Kein Terminal geöffnet");
}
