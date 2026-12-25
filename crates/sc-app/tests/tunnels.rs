//! The tunnel page with fake `ssh` scripts: start, failure, retry, stop,
//! the editor, and the confirmation of reachable-from-outside profiles.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{click_button, harness, open_panel, read_ssh, shot, write_ssh};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use sc_app::gui::{App, SidePanel};
use sc_ssh::SshContext;
use sc_ssh::askpass::AskpassServer;

/// Frames a freshly opened dialog needs until it has its final place.
const SETTLE: usize = 6;

const CONFIG: &str = "Host web\n  HostName 127.0.0.1\nHost db\n  HostName 127.0.0.2\n";

fn profile(id: &str, name: &str, host: &str, port: u16, bind: &str, autostart: bool) -> String {
    format!(
        "  {id}:\n    name: {name}\n    host: {host}\n    autostart: {autostart}\n    forwards:\n      \
         - type: local\n        bind: {bind}\n        port: {port}\n        target_host: db\n        \
         target_port: 5432\n"
    )
}

fn write_profiles(root: &Path, profiles: &[String]) {
    write_ssh(root, "config", CONFIG);
    write_ssh(
        root,
        "ssh-connect.yaml",
        &format!("version: 1\ntunnels:\n{}", profiles.concat()),
    );
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Fake `ssh`: host `web` comes up, `db` is refused, `gone` drops at once.
fn fake_ssh(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let pid = root.join("pid");
    script(
        &bin,
        "ssh",
        &format!(
            "for host; do :; done\n\
             case \"$host\" in\n\
             db) echo 'user@db: Permission denied (publickey).' >&2; exit 255;;\n\
             gone) echo 'ssh: connect to host gone port 22: Connection refused' >&2; exit 255;;\n\
             esac\n\
             echo $$ > '{}'\n\
             echo SC_READY\n\
             exec sleep 60",
            pid.display()
        ),
    )
}

/// Fake `ssh-connect-helper`: the supervisor ends ssh when its stdin closes.
fn fake_helper(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(
        &bin,
        "helper",
        "shift\nexec 3<&0\n\"$@\" &\npid=$!\n(cat <&3 >/dev/null; kill $pid 2>/dev/null) >/dev/null 2>&1 &\nwait $pid",
    )
}

/// The window with the fake tools installed.
fn rig(root: &Path) -> Harness<'static, App> {
    let mut harness = harness(root);
    let handle = harness.state().core.runtime().clone();
    let _guard = handle.enter();
    let helper = fake_helper(root);
    let (server, requests) = AskpassServer::start(helper.clone()).unwrap();
    std::mem::forget(requests);
    harness.state_mut().core.ssh = Ok(SshContext {
        ssh: fake_ssh(root),
        helper,
        config_file: None,
        askpass: server,
    });
    harness
}

/// Steps the window until `done` holds.
fn wait(
    harness: &mut Harness<'static, App>,
    what: &str,
    done: impl Fn(&Harness<'static, App>) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        harness.step();
        if done(harness) {
            return;
        }
        if Instant::now() >= end {
            shot(harness, &format!("timeout-{}", what.replace(' ', "-")));
            panic!("timeout waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn has(harness: &Harness<'static, App>, label: &str) -> bool {
    harness.query_by_label(label).is_some()
}

fn has_part(harness: &Harness<'static, App>, label: &str) -> bool {
    harness.query_by_label_contains(label).is_some()
}

fn process_alive(root: &Path) -> bool {
    let Ok(pid) = std::fs::read_to_string(root.join("pid")) else {
        return false;
    };
    std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn text_fields(harness: &Harness<'static, App>) -> usize {
    harness
        .query_all_by_role(egui::accesskit::Role::TextInput)
        .count()
}

/// Types `text` into the `index`th text field.
fn fill(harness: &mut Harness<'static, App>, index: usize, text: &str) {
    harness
        .query_all_by_role(egui::accesskit::Role::TextInput)
        .nth(index)
        .unwrap()
        .click();
    harness.run_steps(SETTLE);
    harness
        .query_all_by_role(egui::accesskit::Role::TextInput)
        .nth(index)
        .unwrap()
        .type_text(text);
    harness.run_steps(SETTLE);
}

fn open_tunnels(harness: &mut Harness<'static, App>) {
    open_panel(harness, SidePanel::Tunnels);
    harness.run_steps(SETTLE);
}

/// Chooses an entry of the menu of a profile.
fn tunnel_menu(harness: &mut Harness<'static, App>, name: &str, entry: &str) {
    click_button(harness, &format!("Weitere Aktionen: {name}"));
    click_button(harness, entry);
    harness.run_steps(SETTLE);
}

#[test]
fn a_tunnel_starts_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[profile("t1", "Datenbank", "web", 18080, "127.0.0.1", false)],
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    assert!(has(&harness, "Datenbank"));
    assert!(has(&harness, "Lokal 127.0.0.1:18080 → db:5432"));
    shot(&mut harness, "tunnels-idle");

    harness.get_by_label("Starten").click();
    wait(&mut harness, "the tunnel to come up", |h| {
        has(h, "Stoppen") && has_part(h, "Protokoll (")
    });
    wait(&mut harness, "ssh to run", |_| process_alive(dir.path()));
    harness.run_steps(SETTLE);
    shot(&mut harness, "tunnels-up");

    harness.get_by_label("Stoppen").click();
    wait(&mut harness, "the tunnel to stop", |h| has(h, "Starten"));
    wait(&mut harness, "ssh to end", |_| !process_alive(dir.path()));
}

#[test]
fn a_refused_login_is_explained() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[profile("t1", "Gesperrt", "db", 18081, "127.0.0.1", false)],
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    harness.get_by_label("Starten").click();
    wait(&mut harness, "the failure", |h| has(h, "Erneut starten"));
    assert!(has_part(&harness, "Die Anmeldung ist fehlgeschlagen"));
    assert!(has_part(&harness, "Permission denied (publickey)"));
    shot(&mut harness, "tunnels-failed");
    // Also visible while another list is shown.
    assert_eq!(harness.state().tunnels_view().failed_count(), 1);
    open_panel(&mut harness, SidePanel::Hosts);
    shot(&mut harness, "tunnels-failed-rail");
    let icon = harness.get_by_role_and_label(egui::accesskit::Role::Button, "Tunnel");
    assert_eq!(
        icon.accesskit_node().description().as_deref(),
        Some("1 fehlgeschlagen")
    );
}

#[test]
fn a_lost_connection_is_retried() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", "Host gone\n  HostName 127.0.0.1\n");
    write_ssh(
        dir.path(),
        "ssh-connect.yaml",
        &format!(
            "version: 1\ntunnels:\n{}",
            profile("t1", "Wackelig", "gone", 18082, "127.0.0.1", false)
        ),
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    harness.get_by_label("Starten").click();
    wait(&mut harness, "the retry", |h| {
        has_part(h, "Letzter Fehler: ssh: connect to host gone")
    });
    assert!(has(&harness, "Stoppen"));
    shot(&mut harness, "tunnels-retrying");
    harness.get_by_label("Stoppen").click();
    wait(&mut harness, "the stop", |h| has(h, "Starten"));
}

#[test]
fn autostart_starts_confirmed_profiles_only() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[
            profile("a", "Lokal", "web", 18083, "127.0.0.1", true),
            profile("b", "Offen", "web", 18084, "0.0.0.0", true),
        ],
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    wait(&mut harness, "the autostart", |h| has(h, "Stoppen"));
    harness.run_steps(SETTLE);
    assert_eq!(harness.get_all_by_label("Stoppen").count(), 1);
    assert_eq!(harness.get_all_by_label("Starten").count(), 1);
    assert!(has(&harness, "Von außen erreichbar"));
    assert!(
        harness
            .state()
            .core
            .toasts
            .iter()
            .any(|toast| toast.text.contains("noch nicht bestätigt"))
    );
    shot(&mut harness, "tunnels-autostart");

    // Starting by hand asks first; after the confirmation it is trusted here.
    harness.get_by_label("Starten").click();
    harness.run_steps(SETTLE);
    assert!(has(&harness, "Tunnel für andere Rechner öffnen?"));
    shot(&mut harness, "tunnels-confirm-start");
    harness.get_by_label("Bestätigen und starten").click();
    wait(&mut harness, "the second tunnel", |h| {
        h.get_all_by_label("Stoppen").count() == 2
    });
    assert!(
        harness
            .state()
            .core
            .settings
            .extra
            .contains_key("confirmed_tunnel_binds")
    );
}

#[test]
fn a_changed_profile_offers_a_restart_and_a_deleted_one_stops() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[profile("t1", "Datenbank", "web", 18085, "127.0.0.1", false)],
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    harness.get_by_label("Starten").click();
    wait(&mut harness, "the tunnel", |h| has(h, "Stoppen"));
    wait(&mut harness, "ssh", |_| process_alive(dir.path()));

    // The sync brings another port.
    write_ssh(
        dir.path(),
        "ssh-connect.yaml",
        &format!(
            "version: 1\ntunnels:\n{}",
            profile("t1", "Datenbank", "web", 18086, "127.0.0.1", false)
        ),
    );
    harness.state_mut().core.store.reload();
    wait(&mut harness, "the hint", |h| has(h, "Neu starten"));
    harness.run_steps(SETTLE);
    shot(&mut harness, "tunnels-changed");
    harness.get_by_label("Neu starten").click();
    wait(&mut harness, "the restart", |h| {
        !has(h, "Neu starten") && has(h, "Stoppen")
    });

    tunnel_menu(&mut harness, "Datenbank", "Löschen");
    shot(&mut harness, "tunnels-delete");
    harness.get_all_by_label("Löschen").last().unwrap().click();
    wait(&mut harness, "the card to go", |h| !has(h, "Datenbank"));
    wait(&mut harness, "ssh to end", |_| !process_alive(dir.path()));
    assert!(!read_ssh(dir.path(), "ssh-connect.yaml").contains("Datenbank"));
}

#[test]
fn a_missing_host_is_marked_and_cannot_start() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[profile("t1", "Verwaist", "weg", 18087, "127.0.0.1", false)],
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    assert!(has(&harness, "Host fehlt"));
    assert!(
        harness
            .get_by_label("Starten")
            .accesskit_node()
            .is_disabled()
    );
    shot(&mut harness, "tunnels-missing-host");
}

#[test]
fn without_ssh_the_page_explains_and_start_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[profile("t1", "Datenbank", "web", 18088, "127.0.0.1", false)],
    );
    let mut harness = harness(dir.path());
    open_tunnels(&mut harness);
    assert!(has(&harness, "Tunnel können nicht gestartet werden"));
    assert!(
        harness
            .get_by_label("Starten")
            .accesskit_node()
            .is_disabled()
    );
    shot(&mut harness, "tunnels-no-ssh");
}

#[test]
fn a_profile_is_created_through_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    assert!(has(&harness, "Noch keine Tunnel"));
    shot(&mut harness, "tunnels-empty");

    harness
        .get_all_by_label("Neues Profil")
        .next()
        .unwrap()
        .click();
    harness.run_steps(SETTLE);
    harness.get_by_label("Speichern").click();
    harness.run_steps(SETTLE);
    assert!(has_part(&harness, "Weiterleitung 1: Port"));
    shot(&mut harness, "tunnels-editor-invalid");

    // Name, bind, port, target host, target port.
    assert_eq!(text_fields(&harness), 5);
    fill(&mut harness, 0, " Datenbank");
    fill(&mut harness, 2, "18090");
    fill(&mut harness, 4, "5432");
    harness.run_steps(SETTLE);
    shot(&mut harness, "tunnels-editor");
    harness.get_by_label("Speichern").click();
    harness.run_steps(SETTLE);
    assert!(has(&harness, "web Datenbank"));
    let yaml = read_ssh(dir.path(), "ssh-connect.yaml");
    assert!(yaml.contains("port: 18090"), "{yaml}");
    assert!(
        yaml.contains("host: web") && !yaml.contains("autostart"),
        "{yaml}"
    );
}

#[test]
fn a_reachable_bind_needs_a_confirmation_when_saving() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[profile("t1", "Offen", "web", 18091, "0.0.0.0", false)],
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    tunnel_menu(&mut harness, "Offen", "Bearbeiten");
    harness.get_by_label("Speichern").click();
    harness.run_steps(SETTLE);
    assert!(has(&harness, "Für andere Rechner erreichbar"));
    shot(&mut harness, "tunnels-confirm-save");
    harness.get_by_label("Zurück").click();
    harness.run_steps(SETTLE);
    assert!(has(&harness, "Tunnel-Profil bearbeiten"));
    harness.get_by_label("Speichern").click();
    harness.run_steps(SETTLE);
    harness.get_by_label("Trotzdem speichern").click();
    harness.run_steps(SETTLE);
    assert!(!has(&harness, "Tunnel-Profil bearbeiten"));
    assert!(
        harness
            .state()
            .core
            .settings
            .extra
            .contains_key("confirmed_tunnel_binds")
    );
}

#[test]
fn forwards_of_the_host_config_can_be_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    write_ssh(
        dir.path(),
        "config",
        "Host web\n  HostName 127.0.0.1\n  LocalForward 18092 db:5432\n  DynamicForward 18093\n",
    );
    write_ssh(
        dir.path(),
        "ssh-connect.yaml",
        &format!(
            "version: 1\ntunnels:\n{}",
            profile("t1", "Mit Config", "web", 18094, "127.0.0.1", false)
        ),
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    assert!(has_part(&harness, "öffnet zusätzlich 2 Weiterleitungen"));
    tunnel_menu(&mut harness, "Mit Config", "Bearbeiten");
    assert!(has_part(&harness, "enthält selbst 2 Weiterleitungen"));
    shot(&mut harness, "tunnels-editor-config");
    harness.get_by_label("In das Profil übernehmen").click();
    harness.run_steps(SETTLE);
    assert!(!has(&harness, "In das Profil übernehmen"));
    harness.get_by_label("Speichern").click();
    harness.run_steps(SETTLE);
    let yaml = read_ssh(dir.path(), "ssh-connect.yaml");
    assert!(
        yaml.contains("port: 18092") && yaml.contains("port: 18093"),
        "{yaml}"
    );
}

#[test]
fn shutdown_ends_every_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[profile("t1", "Datenbank", "web", 18095, "127.0.0.1", true)],
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    wait(&mut harness, "the autostart", |h| has(h, "Stoppen"));
    wait(&mut harness, "ssh", |_| process_alive(dir.path()));
    harness.state_mut().shutdown();
    wait(&mut harness, "ssh to end", |_| !process_alive(dir.path()));
}

#[test]
fn a_restart_into_a_reachable_bind_asks_first() {
    let dir = tempfile::tempdir().unwrap();
    write_profiles(
        dir.path(),
        &[profile("t1", "Datenbank", "web", 18090, "127.0.0.1", false)],
    );
    let mut harness = rig(dir.path());
    open_tunnels(&mut harness);
    harness.get_by_label("Starten").click();
    wait(&mut harness, "the tunnel", |h| has(h, "Stoppen"));

    // The sync brings a profile that listens on every interface.
    write_ssh(
        dir.path(),
        "ssh-connect.yaml",
        &format!(
            "version: 1\ntunnels:\n{}",
            profile("t1", "Datenbank", "web", 18091, "0.0.0.0", false)
        ),
    );
    harness.state_mut().core.store.reload();
    wait(&mut harness, "the hint", |h| has(h, "Neu starten"));
    harness.get_by_label("Neu starten").click();
    harness.run_steps(SETTLE);
    assert!(has(&harness, "Bestätigen und starten"));
    harness.get_by_label("Abbrechen").click();
    harness.run_steps(SETTLE);
    assert!(has(&harness, "Neu starten"));
}
