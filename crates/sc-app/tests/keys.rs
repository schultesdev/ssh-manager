//! The page "Schlüssel": list, dialogs and the background work behind them.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{harness, read_ssh, shot, write_ssh};
use egui_kittest::Harness;
use egui_kittest::Node;
use egui_kittest::kittest::{NodeT, Queryable};
use sc_app::gui::App;
use sc_app::paths::AppPaths;
use sc_sshdir::files::{Backups, SshDir};
use sc_sshdir::keys::{self, Encrypted, KeyKind, Passphrase};
use zeroize::Zeroizing;

const CONFIG: &str = "Host web\n  HostName 10.0.0.1\n  User admin\n  IdentityFile ~/.ssh/work\n\n\
                      Host db\n  HostName 10.0.0.2\n\nHost plain\n  HostName 10.0.0.3\n";

fn secret(text: &str) -> Passphrase {
    Zeroizing::new(text.to_owned())
}

fn ssh_dir(root: &Path) -> SshDir {
    SshDir::new(root.join(".ssh"))
}

fn make_key(root: &Path, name: &str, comment: &str, passphrase: Option<&str>) {
    let pass = passphrase.map(secret);
    keys::generate(
        &ssh_dir(root),
        name,
        KeyKind::Ed25519,
        comment,
        pass.as_ref(),
    )
    .unwrap();
}

fn scan(root: &Path) -> Vec<keys::KeyInfo> {
    keys::scan(&ssh_dir(root)).unwrap()
}

/// Two keys, three hosts, the page opened.
fn page(root: &Path) -> Harness<'static, App> {
    write_ssh(root, "config", CONFIG);
    make_key(root, "work", "anna@arbeit", Some("geheim"));
    make_key(root, "id_ed25519", "anna@laptop", None);
    open_page(root)
}

fn open_page(root: &Path) -> Harness<'static, App> {
    let mut harness = harness(root);
    harness.get_by_label("Schlüssel").click();
    harness.run_steps(3);
    harness
}

/// Runs frames until `done` holds; background work needs real time.
fn settle(harness: &mut Harness<'static, App>, done: impl Fn(&Harness<'static, App>) -> bool) {
    let start = Instant::now();
    while !done(harness) {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "background work did not finish"
        );
        harness.run_steps(2);
        std::thread::sleep(Duration::from_millis(20));
    }
    harness.run_steps(2);
}

fn password_field<'a>(harness: &'a Harness<'static, App>, index: usize) -> Node<'a> {
    harness
        .get_all_by_role(egui::accesskit::Role::PasswordInput)
        .nth(index)
        .unwrap()
}

fn nth_label<'a>(harness: &'a Harness<'static, App>, label: &'a str, index: usize) -> Node<'a> {
    harness.get_all_by_label(label).nth(index).unwrap()
}

fn type_into_password_fields(harness: &mut Harness<'static, App>, texts: &[&str]) {
    for (index, text) in texts.iter().enumerate() {
        let fields = harness.get_all_by_role(egui::accesskit::Role::PasswordInput);
        let field = fields.into_iter().nth(index).unwrap();
        field.click();
        harness.run_steps(1);
        let fields = harness.get_all_by_role(egui::accesskit::Role::PasswordInput);
        fields.into_iter().nth(index).unwrap().type_text(text);
        harness.run_steps(2);
    }
}

fn is_disabled(harness: &Harness<'static, App>, label: &str) -> bool {
    harness.get_by_label(label).accesskit_node().is_disabled()
}

#[test]
fn an_empty_page_offers_to_create_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = open_page(dir.path());
    harness.get_by_label("Noch keine Schlüssel");
    harness.get_by_label("Importieren …");
    shot(&mut harness, "keys-empty");
    harness.get_by_label("Schlüssel erzeugen").click();
    harness.run_steps(3);
    harness.get_by_label("Neuen Schlüssel erzeugen");
    shot(&mut harness, "keys-create-empty-dialog");
    assert!(
        !dir.path().join(".ssh").exists(),
        "looking around creates nothing"
    );
}

#[test]
fn the_list_shows_keys_and_the_hosts_that_use_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    harness.get_by_label("work");
    harness.get_by_label("id_ed25519");
    harness.get_by_label("anna@arbeit");
    harness.get_by_label("web");
    harness.get_by_label("db, plain");
    harness.get_by_label("(über den Standardnamen)");
    shot(&mut harness, "keys-list");
}

#[test]
fn a_missing_pub_file_can_be_created_from_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    std::fs::remove_file(dir.path().join(".ssh/work.pub")).unwrap();
    settle(&mut harness, |h| {
        h.query_by_label("Die Datei work.pub fehlt.").is_some()
    });
    shot(&mut harness, "keys-missing-pub");
    harness.get_by_label("Erstellen").click();
    settle(&mut harness, |_| dir.path().join(".ssh/work.pub").exists());
    harness.get_by_label("Die Datei work.pub wurde erstellt.");
    assert!(scan(dir.path()).iter().all(|key| key.has_pub));
}

#[test]
fn a_key_is_created_with_a_passphrase_in_the_background() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = open_page(dir.path());
    harness.get_by_label("Neuer Schlüssel").click();
    harness.run_steps(3);
    assert!(is_disabled(&harness, "Erzeugen"));
    type_into_password_fields(&mut harness, &["geheim", "anders"]);
    assert!(is_disabled(&harness, "Erzeugen"));
    harness.get_by_label("Die beiden Eingaben stimmen nicht überein.");
    shot(&mut harness, "keys-create-mismatch");
    password_field(&harness, 1).click();
    harness.run_steps(1);
    // Replace the second entry.
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    harness.run_steps(1);
    password_field(&harness, 1).type_text("geheim");
    harness.run_steps(2);
    assert!(!is_disabled(&harness, "Erzeugen"));
    shot(&mut harness, "keys-create-ready");
    harness.get_by_label("Erzeugen").click();
    harness.run_steps(2);
    settle(&mut harness, |_| {
        dir.path().join(".ssh/id_ed25519").exists()
    });
    settle(&mut harness, |h| {
        h.query_by_label("Neuen Schlüssel erzeugen").is_none()
    });
    let found = scan(dir.path());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "id_ed25519");
    assert_eq!(found[0].encrypted, Encrypted::Yes);
    assert!(found[0].has_pub);
    harness.get_by_label("Der Schlüssel „id_ed25519“ wurde erzeugt.");
    shot(&mut harness, "keys-created");
}

#[test]
fn no_passphrase_needs_a_deliberate_choice() {
    let dir = tempfile::tempdir().unwrap();
    make_key(dir.path(), "id_ed25519", "x@y", None);
    let mut harness = open_page(dir.path());
    harness.get_by_label("Neuer Schlüssel").click();
    harness.run_steps(3);
    assert!(harness.get_all_by_value("id_ed25519_2").count() > 0);
    assert!(is_disabled(&harness, "Erzeugen"));
    harness
        .get_by_label("Ohne Passphrase anlegen (nicht empfohlen)")
        .click();
    harness.run_steps(2);
    assert!(!is_disabled(&harness, "Erzeugen"));
    shot(&mut harness, "keys-create-no-passphrase");
    harness.get_by_label("Erzeugen").click();
    settle(&mut harness, |_| {
        dir.path().join(".ssh/id_ed25519_2.pub").exists()
    });
    let created = scan(dir.path())
        .into_iter()
        .find(|key| key.name == "id_ed25519_2")
        .unwrap();
    assert_eq!(created.encrypted, Encrypted::No);
}

#[test]
fn a_taken_name_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    make_key(dir.path(), "id_ed25519", "x@y", None);
    let mut harness = open_page(dir.path());
    harness.get_by_label("Neuer Schlüssel").click();
    harness.run_steps(3);
    harness
        .get_all_by_value("id_ed25519_2")
        .next()
        .unwrap()
        .click();
    harness.run_steps(1);
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    harness.run_steps(1);
    harness
        .get_all_by_value("id_ed25519_2")
        .next()
        .unwrap()
        .type_text("work.pub");
    harness.run_steps(2);
    harness.get_by_label("Der Name darf nicht auf „.pub“ enden.");
    assert!(is_disabled(&harness, "Erzeugen"));
}

#[test]
fn a_passphrase_is_set_and_removed_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    let keys = harness.get_all_by_label("Mehr");
    // The list is sorted: id_ed25519 first.
    keys.into_iter().next().unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Passphrase setzen …").click();
    harness.run_steps(3);
    assert!(is_disabled(&harness, "Speichern"));
    type_into_password_fields(&mut harness, &["neues-geheimnis", "neues-geheimnis"]);
    shot(&mut harness, "keys-passphrase-set");
    harness.get_by_label("Speichern").click();
    settle(&mut harness, |_| {
        scan(dir.path())
            .iter()
            .any(|key| key.name == "id_ed25519" && key.encrypted == Encrypted::Yes)
    });
    settle(&mut harness, |h| {
        h.query_by_label("Die Passphrase von „id_ed25519“ wurde gesetzt.")
            .is_some()
    });

    let keys = harness.get_all_by_label("Mehr");
    keys.into_iter().next().unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Passphrase entfernen …").click();
    harness.run_steps(3);
    type_into_password_fields(&mut harness, &["falsch"]);
    harness.get_by_label("Entfernen").click();
    settle(&mut harness, |h| {
        h.query_by_label("Die Passphrase ist falsch.").is_some()
    });
    shot(&mut harness, "keys-passphrase-wrong");
    password_field(&harness, 0).click();
    harness.run_steps(1);
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    harness.run_steps(1);
    password_field(&harness, 0).type_text("neues-geheimnis");
    harness.run_steps(2);
    harness.get_by_label("Entfernen").click();
    settle(&mut harness, |_| {
        scan(dir.path())
            .iter()
            .all(|key| key.encrypted == Encrypted::No || key.name == "work")
    });
    settle(&mut harness, |h| {
        h.query_by_label("Die Passphrase von „id_ed25519“ wurde entfernt.")
            .is_some()
    });
    let backups = Backups::new(AppPaths::sandbox(dir.path().to_path_buf()).backups_dir());
    assert_eq!(backups.list("id_ed25519").unwrap().len(), 2);
}

#[test]
fn deleting_names_the_hosts_and_keeps_a_backup() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    // The second card is "work", used by "web".
    harness.get_all_by_label("Mehr").nth(1).unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Löschen …").click();
    harness.run_steps(3);
    harness.get_by_label("Schlüssel „work“ löschen?");
    harness.get_by_label("Diese Hosts verwenden den Schlüssel noch:");
    assert_eq!(
        harness.get_all_by_label("web").count(),
        2,
        "list and dialog"
    );
    harness.get_by_label_contains("Eine Sicherung bleibt 30 Tage");
    shot(&mut harness, "keys-delete");
    harness.get_by_label("Löschen").click();
    settle(&mut harness, |_| !dir.path().join(".ssh/work").exists());
    assert!(!dir.path().join(".ssh/work.pub").exists());
    let backups = Backups::new(AppPaths::sandbox(dir.path().to_path_buf()).backups_dir());
    assert_eq!(backups.list("work").unwrap().len(), 1);
    assert_eq!(scan(dir.path()).len(), 1);
}

#[test]
fn deleting_can_drop_the_backup_at_once() {
    let dir = tempfile::tempdir().unwrap();
    make_key(dir.path(), "spare", "x@y", None);
    let mut harness = page(dir.path());
    harness.get_all_by_label("Mehr").nth(1).unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Löschen …").click();
    harness.run_steps(3);
    harness.get_by_label("Kein Host verwendet den Schlüssel.");
    harness
        .get_by_label("Sicherung nicht aufbewahren, sofort mitlöschen")
        .click();
    harness.run_steps(2);
    harness.get_by_label("Löschen").click();
    settle(&mut harness, |_| !dir.path().join(".ssh/spare").exists());
    let backups = Backups::new(AppPaths::sandbox(dir.path().to_path_buf()).backups_dir());
    assert!(backups.list("spare").unwrap().is_empty());
    assert!(backups.list("spare.pub").unwrap().is_empty());
}

#[test]
fn a_key_is_assigned_to_a_host_after_a_preview() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    harness.get_all_by_label("Mehr").next().unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Für Verbindung verwenden …").click();
    harness.run_steps(3);
    assert!(is_disabled(&harness, "Übernehmen"));
    harness.get_by_label("db").click();
    harness.run_steps(3);
    harness.get_by_label_contains("+  IdentityFile ~/.ssh/id_ed25519");
    assert!(!is_disabled(&harness, "Übernehmen"));
    shot(&mut harness, "keys-use");
    assert!(!read_ssh(dir.path(), "config").contains("id_ed25519"));
    harness.get_by_label("Übernehmen").click();
    harness.run_steps(3);
    let config = read_ssh(dir.path(), "config");
    assert!(config.contains("Host db\n  HostName 10.0.0.2\n  IdentityFile ~/.ssh/id_ed25519"));
    harness.get_by_label("Der Schlüssel wird jetzt in config verwendet.");
    assert!(harness.query_by_label("Für Verbindung verwenden").is_none());
}

#[test]
fn the_public_key_is_shown() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    harness.get_all_by_label("Mehr").next().unwrap().click();
    harness.run_steps(2);
    harness
        .get_by_label("Öffentlichen Schlüssel anzeigen")
        .click();
    harness.run_steps(3);
    harness.get_by_label("Öffentlicher Schlüssel");
    let public = scan(dir.path())[0].public_openssh.clone().unwrap();
    harness.get_by_label(&public);
    shot(&mut harness, "keys-public");
    harness.get_all_by_label("Kopieren").last().unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Öffentlicher Schlüssel kopiert.");
}

#[cfg(unix)]
mod fake_ssh {
    use std::os::unix::fs::PermissionsExt;

    use sc_ssh::SshContext;
    use sc_ssh::askpass::AskpassServer;

    use super::*;

    fn script(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Puts a context with fake `ssh` and `ssh-add` into the app. `listing`
    /// is the shell code `ssh-add -l` runs; `ssh` answers like a server.
    pub fn install(harness: &mut Harness<'static, App>, tools: &Path, listing: &str) {
        std::fs::create_dir_all(tools).unwrap();
        script(&tools.join("ssh"), "cat >/dev/null; echo SC_ADDED");
        script(
            &tools.join("ssh-add"),
            &format!("case \"$1\" in -l) {listing};; *) exit 0;; esac"),
        );
        script(&tools.join("helper"), "exit 0");
        let runtime = harness.state().core.runtime().clone();
        let _guard = runtime.enter();
        let (server, _requests) =
            AskpassServer::start_in(Some(tools), tools.join("helper")).unwrap();
        harness.state_mut().core.ssh = Ok(SshContext {
            ssh: tools.join("ssh"),
            helper: tools.join("helper"),
            config_file: None,
            askpass: server,
        });
    }
}

#[cfg(unix)]
#[test]
fn the_agent_state_is_shown_and_keys_can_be_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    make_key(dir.path(), "work", "anna@arbeit", Some("geheim"));
    make_key(dir.path(), "id_ed25519", "anna@laptop", None);
    let fingerprint = scan(dir.path())
        .into_iter()
        .find(|key| key.name == "work")
        .and_then(|key| key.fingerprint_sha256)
        .unwrap();
    let mut harness = harness(dir.path());
    fake_ssh::install(
        &mut harness,
        tools.path(),
        &format!("echo \"256 {fingerprint} anna@arbeit (ED25519)\""),
    );
    harness.get_by_label("Schlüssel").click();
    settle(&mut harness, |h| {
        h.query_by_label("Aus Agent entfernen").is_some()
    });
    harness.get_by_label("In Agent laden");
    shot(&mut harness, "keys-agent");
    harness.get_by_label("Aus Agent entfernen").click();
    settle(&mut harness, |h| {
        h.query_by_label("„work“ wurde aus dem Agent entfernt.")
            .is_some()
    });
    nth_label(&harness, "In Agent laden", 0).click();
    settle(&mut harness, |h| {
        h.query_by_label("„id_ed25519“ ist jetzt im Agent geladen.")
            .is_some()
    });
}

#[cfg(unix)]
#[test]
fn no_agent_is_explained_as_normal() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    make_key(dir.path(), "id_ed25519", "anna@laptop", None);
    let mut harness = harness(dir.path());
    // `ssh-add -l` answering 1 means: running, but empty.
    fake_ssh::install(&mut harness, tools.path(), "exit 1");
    harness.get_by_label("Schlüssel").click();
    settle(&mut harness, |h| {
        h.query_by_label_contains("Der Agent hält noch keinen Schlüssel")
            .is_some()
    });
    shot(&mut harness, "keys-agent-empty");
}

#[cfg(unix)]
#[test]
fn a_public_key_is_transferred_to_a_host() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    fake_ssh::install(&mut harness, tools.path(), "exit 1");
    harness.run_steps(2);
    nth_label(&harness, "Auf Host übertragen …", 0).click();
    harness.run_steps(3);
    assert!(is_disabled(&harness, "Übertragen"));
    shot(&mut harness, "keys-deploy");
    harness.get_all_by_label("web").last().unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Übertragen").click();
    settle(&mut harness, |h| {
        h.query_by_label("Der Schlüssel „id_ed25519“ ist jetzt auf „web“ eingetragen.")
            .is_some()
    });
}

#[test]
fn without_the_helper_actions_that_need_ssh_explain_why() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    nth_label(&harness, "Auf Host übertragen …", 0).click();
    harness.run_steps(3);
    harness.get_all_by_label("web").last().unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Übertragen").click();
    harness.run_steps(3);
    assert!(harness.query_by_label("Übertragen").is_some());
    shot(&mut harness, "keys-no-ssh");
}

#[cfg(unix)]
#[test]
fn a_missing_agent_is_explained() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    write_ssh(dir.path(), "config", CONFIG);
    make_key(dir.path(), "id_ed25519", "anna@laptop", None);
    let mut harness = harness(dir.path());
    fake_ssh::install(&mut harness, tools.path(), "exit 2");
    harness.get_by_label("Schlüssel").click();
    settle(&mut harness, |h| {
        h.query_by_label_contains("Ohne Agent fragt SSH bei jeder Verbindung")
            .is_some()
    });
    shot(&mut harness, "keys-agent-none");
}

#[test]
fn terminal_key_types_leave_the_passphrase_to_ssh_keygen() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = open_page(dir.path());
    harness.get_by_label("Neuer Schlüssel").click();
    harness.run_steps(3);
    harness.get_by_role(egui::accesskit::Role::ComboBox).click();
    harness.run_steps(2);
    harness.get_by_label("RSA 4096").click();
    harness.run_steps(3);
    assert!(harness.get_all_by_value("id_rsa").count() > 0);
    harness.get_by_label("Die Passphrase fragt ssh-keygen im Terminal ab.");
    harness.get_by_label("Im Terminal erzeugen");
    assert_eq!(
        harness
            .query_all_by_role(egui::accesskit::Role::PasswordInput)
            .count(),
        0
    );
    shot(&mut harness, "keys-create-rsa");
}

#[test]
fn a_preview_is_rebuilt_when_the_config_changed_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = page(dir.path());
    harness.get_all_by_label("Mehr").next().unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("Für Verbindung verwenden …").click();
    harness.run_steps(3);
    harness.get_by_label("db").click();
    harness.run_steps(3);
    // Another program edits the file; the app notices and reloads.
    write_ssh(dir.path(), "config", &format!("# neu\n{CONFIG}"));
    harness.state_mut().core.store.reload();
    harness.run_steps(3);
    harness.get_by_label("Übernehmen").click();
    harness.run_steps(3);
    let config = read_ssh(dir.path(), "config");
    assert!(config.starts_with("# neu\n"), "{config}");
    assert!(config.contains("HostName 10.0.0.2\n  IdentityFile ~/.ssh/id_ed25519"));
}
