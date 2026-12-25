//! The sync page, driven through the window against a directory that plays
//! the cloud and a keyring in memory.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use futures_util::future::BoxFuture;
use oc_auth::LoginUrlHook;
use oc_storage::{RemoteStorage, StorageError, StorageProvider, StorageResult, StorageRoot};
use sc_app::cloud::{CloudAccess, KeyringError};
use sc_app::gui::App;
use sc_app::gui::sync::SyncOptions;
use sc_app::paths::AppPaths;
use sc_app::settings::SyncAccount;
use sc_sync::dir_storage::{DirStorage, Faults, FaultyStorage};
use sc_sync::key::SyncKey;
use sc_sync::runner::RunnerConfig;

const KEY_A: &str =
    "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n";
const KEY_B: &str =
    "-----BEGIN OPENSSH PRIVATE KEY-----\nBBBB\n-----END OPENSSH PRIVATE KEY-----\n";

/// What a test can see of the fake account.
#[derive(Default)]
struct Account {
    logged_in: AtomicBool,
    logouts: AtomicUsize,
    hang_login: AtomicBool,
}

struct TestProvider {
    storage: Arc<dyn RemoteStorage>,
    account: Arc<Account>,
    hook: Option<LoginUrlHook>,
}

impl StorageProvider for TestProvider {
    fn has_stored_login(&self) -> bool {
        self.account.logged_in.load(Ordering::SeqCst)
    }

    fn login<'a>(&'a self, _open: bool, _timeout: Duration) -> BoxFuture<'a, StorageResult<()>> {
        Box::pin(async move {
            if let Some(hook) = &self.hook {
                hook(&reqwest::Url::parse("https://cloud.test/login?state=1").unwrap());
            }
            if self.account.hang_login.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            self.account.logged_in.store(true, Ordering::SeqCst);
            Ok(())
        })
    }

    fn logout<'a>(&'a self) -> BoxFuture<'a, StorageResult<()>> {
        Box::pin(async move {
            self.account.logouts.fetch_add(1, Ordering::SeqCst);
            self.account.logged_in.store(false, Ordering::SeqCst);
            Ok(())
        })
    }

    fn roots<'a>(&'a self) -> BoxFuture<'a, StorageResult<Vec<StorageRoot>>> {
        Box::pin(async {
            Ok(vec![StorageRoot {
                id: "personal".into(),
                name: "Persönlich".into(),
                kind: "personal".into(),
                quota: None,
            }])
        })
    }

    fn storage(&self, _root: &str) -> StorageResult<Arc<dyn RemoteStorage>> {
        Ok(self.storage.clone())
    }
}

/// The keyring in memory and the provider of one machine.
struct TestCloud {
    storage: Arc<dyn RemoteStorage>,
    account: Arc<Account>,
    keys: Mutex<HashMap<String, SyncKey>>,
    provider_calls: AtomicUsize,
    fail_save: AtomicBool,
}

impl TestCloud {
    fn new(storage: Arc<dyn RemoteStorage>) -> Arc<Self> {
        Arc::new(Self {
            storage,
            account: Arc::new(Account::default()),
            keys: Mutex::new(HashMap::new()),
            provider_calls: AtomicUsize::new(0),
            fail_save: AtomicBool::new(false),
        })
    }

    fn key(&self) -> Option<SyncKey> {
        self.keys.lock().unwrap().values().next().cloned()
    }

    fn key_count(&self) -> usize {
        self.keys.lock().unwrap().len()
    }
}

impl CloudAccess for TestCloud {
    fn provider(
        &self,
        _account: &SyncAccount,
        on_login_url: Option<LoginUrlHook>,
    ) -> Result<Arc<dyn StorageProvider>, StorageError> {
        self.provider_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(TestProvider {
            storage: self.storage.clone(),
            account: self.account.clone(),
            hook: on_login_url,
        }))
    }

    fn load_key(&self, account_id: &str) -> Result<Option<SyncKey>, KeyringError> {
        Ok(self.keys.lock().unwrap().get(account_id).cloned())
    }

    fn save_key(&self, account_id: &str, key: &SyncKey) -> Result<(), KeyringError> {
        if self.fail_save.load(Ordering::SeqCst) {
            return Err(KeyringError::Unavailable("gesperrt".into()));
        }
        self.keys
            .lock()
            .unwrap()
            .insert(account_id.to_owned(), key.clone());
        Ok(())
    }

    fn delete_key(&self, account_id: &str) -> Result<(), KeyringError> {
        self.keys.lock().unwrap().remove(account_id);
        Ok(())
    }
}

fn build(root: &Path, cloud: Arc<TestCloud>) -> Harness<'static, App> {
    let paths = AppPaths::sandbox(root.to_path_buf());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let options = SyncOptions {
        cloud,
        runner: RunnerConfig {
            debounce: Duration::from_millis(100),
            poll: Duration::from_millis(150),
            full: Duration::from_secs(3600),
            backoff_min: Duration::from_millis(150),
            backoff_max: Duration::from_millis(400),
            watch: false,
        },
    };
    let app = App::with_sync(paths, &egui::Context::default(), runtime, false, options);
    let harness = Harness::builder()
        .with_size([1100.0, 860.0])
        .build_ui_state(
            |ui, app: &mut App| {
                let ctx = ui.ctx().clone();
                app.core.ctx = ctx.clone();
                app.tick(&ctx);
                app.draw(ui);
            },
            app,
        );
    sc_app::gui::theme::apply(&harness.ctx);
    sc_term::configure_egui(&harness.ctx);
    harness
}

/// One installation of the app with its own `~/.ssh`.
struct Machine {
    root: tempfile::TempDir,
    harness: Harness<'static, App>,
    cloud: Arc<TestCloud>,
    name: &'static str,
}

impl Machine {
    fn new(storage: Arc<dyn RemoteStorage>, name: &'static str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let cloud = TestCloud::new(storage);
        let harness = build(root.path(), cloud.clone());
        Self {
            root,
            harness,
            cloud,
            name,
        }
    }

    fn restart(&mut self) {
        self.harness.state_mut().shutdown();
        self.harness = build(self.root.path(), self.cloud.clone());
    }

    fn ssh(&self, name: &str) -> PathBuf {
        self.root.path().join(".ssh").join(name)
    }

    fn write(&self, name: &str, text: &str) {
        common::write_ssh(self.root.path(), name, text);
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.ssh(name)).ok()
    }

    fn app(&self) -> &App {
        self.harness.state()
    }

    fn shot(&mut self, name: &str) {
        let full = format!("{}-{name}", self.name);
        common::shot(&mut self.harness, &full);
    }

    fn visible(&self, label: &str) -> bool {
        self.harness.query_all_by_label(label).next().is_some()
    }

    fn visible_part(&self, part: &str) -> bool {
        self.harness
            .query_all_by_label_contains(part)
            .next()
            .is_some()
    }

    fn labels(&self) -> Vec<String> {
        self.harness
            .query_all_by(|_| true)
            .filter_map(|node| {
                let node = node.accesskit_node();
                node.label().or_else(|| node.value())
            })
            .collect()
    }

    /// Clicks as soon as the control is there and enabled: buttons are locked
    /// while a job in the background is running.
    fn click(&mut self, label: &str) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10)
            && self
                .harness
                .query_by_label(label)
                .is_none_or(|node| node.accesskit_node().is_disabled())
        {
            self.harness.run_steps(1);
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            self.harness.query_by_label(label).is_some(),
            "no {label}; visible: {}",
            self.labels().join(" | ")
        );
        // Not through the pointer: a list that loads meanwhile moves the
        // control away from it.
        self.harness.get_by_label(label).click_accesskit();
        self.harness.run_steps(4);
    }

    fn type_into(&mut self, role: Role, label: &str, text: &str, replace: bool) {
        {
            let node = self.harness.get_by_role_and_label(role, label);
            node.focus();
        }
        self.harness.run_steps(1);
        if replace {
            self.harness
                .key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
            self.harness.run_steps(1);
        }
        self.harness
            .get_by_role_and_label(role, label)
            .type_text(text);
        self.harness.run_steps(2);
    }

    fn type_text(&mut self, label: &str, text: &str) {
        self.type_into(Role::TextInput, label, text, true);
    }

    fn go_to_sync(&mut self) {
        common::open_page(&mut self.harness, "Sync");
    }
}

fn wait_for(
    machines: &mut [&mut Machine],
    what: &str,
    mut done: impl FnMut(&mut [&mut Machine]) -> bool,
) {
    let start = Instant::now();
    loop {
        for machine in machines.iter_mut() {
            machine.harness.run_steps(1);
        }
        if done(machines) {
            return;
        }
        if start.elapsed() > Duration::from_secs(25) {
            let labels = machines[0].labels().join(" | ");
            panic!("timeout waiting for {what}; visible: {labels}");
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn wait_visible(machine: &mut Machine, label: &str) {
    wait_for(&mut [machine], label, |m| m[0].visible(label));
}

fn wait_enabled_click(machine: &mut Machine, label: &str) {
    wait_for(&mut [machine], label, |m| {
        m[0].harness
            .query_by_label(label)
            .is_some_and(|node| !node.accesskit_node().is_disabled())
    });
    machine.click(label);
}

/// Cloud, keyring and a first machine that has the sync set up through the
/// window.
struct World {
    cloud_dir: tempfile::TempDir,
    storage: Arc<dyn RemoteStorage>,
}

impl World {
    fn new() -> Self {
        let cloud_dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(DirStorage::new(cloud_dir.path().to_path_buf()));
        Self { cloud_dir, storage }
    }

    fn faulty(&mut self) -> Arc<Faults> {
        let (faulty, faults) = FaultyStorage::new(self.storage.clone());
        self.storage = Arc::new(faulty);
        faults
    }

    fn machine(&self, name: &'static str) -> Machine {
        Machine::new(self.storage.clone(), name)
    }

    fn vaults(&self) -> usize {
        std::fs::read_dir(self.cloud_dir.path().join("ssh-connect/devices"))
            .map(|entries| entries.filter_map(Result::ok).count())
            .unwrap_or(0)
    }
}

/// Wizard steps 1 and 2 up to the key step; the folder is empty.
fn wizard_to_key_step(m: &mut Machine, device: &str) {
    m.go_to_sync();
    m.click("Sync einrichten");
    m.type_text("Adresse des Servers", "cloud.test");
    m.type_text("Name dieses Rechners", device);
    m.shot("wizard-1-service");
    m.click("Weiter");
    wait_visible(m, "Speicherort");
    wait_enabled_click(m, "Weiter");
    wait_visible(m, "Sync-Schlüssel");
}

/// Sets up the first machine of a new sync: new key, approval, first sync.
fn set_up_first(m: &mut Machine, device: &str) {
    wizard_to_key_step(m, device);
    wait_visible(m, "Neuen Sync-Schlüssel erzeugen");
    m.click("Neuen Sync-Schlüssel erzeugen");
    m.shot("wizard-4-new-key");
    m.click("Ich habe den Schlüssel sicher aufbewahrt");
    m.click("Weiter");
    wait_enabled_click(m, "Übernehmen");
    wait_for(&mut [m], "first sync", |m| {
        m[0].app().core.settings.sync.as_ref().is_some()
            && m[0].visible_part("Zuletzt abgeglichen: ")
            && m[0].visible("Aktuell")
    });
}

/// Sets up another machine with the key of the first one.
fn set_up_next(m: &mut Machine, device: &str, key: &SyncKey) {
    m.go_to_sync();
    m.click("Sync einrichten");
    m.type_text("Adresse des Servers", "cloud.test");
    m.type_text("Name dieses Rechners", device);
    m.click("Weiter");
    wait_visible(m, "Speicherort");
    wait_enabled_click(m, "Weiter");
    wait_visible(m, "Schlüssel prüfen");
    m.type_into(Role::PasswordInput, "Sync-Schlüssel", &key.to_text(), true);
    m.shot("wizard-4-existing-key");
    m.click("Schlüssel prüfen");
}

#[test]
fn two_machines_are_set_up_through_the_gui_and_files_arrive() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host web\n  HostName 1.2.3.4\n");
    m1.write("id_ed25519", KEY_A);
    m1.write("id_ed25519.pub", "ssh-ed25519 AAAA test@m1\n");
    set_up_first(&mut m1, "Laptop");
    m1.shot("synced");
    assert_eq!(world.vaults(), 1);
    assert_eq!(m1.cloud.key_count(), 1);
    assert_eq!(m1.cloud.provider_calls.load(Ordering::SeqCst), 1);
    let account = m1.app().core.settings.sync.clone().unwrap();
    assert_eq!(account.device_name, "Laptop");
    assert_eq!(account.server_url, "https://cloud.test");
    assert_eq!(account.folder, "ssh-connect");

    let mut m2 = world.machine("m2");
    set_up_next(&mut m2, "Desktop", &m1.cloud.key().unwrap());
    wait_for(
        &mut [&mut m1, &mut m2],
        "preview on the second machine",
        |m| m[1].visible("Übernehmen"),
    );
    wait_for(&mut [&mut m1, &mut m2], "preview rows", |m| {
        m[1].visible_part("config · neu")
    });
    m2.shot("first-plan");
    assert!(
        m2.read("config").is_none(),
        "nothing happens before the approval"
    );
    wait_enabled_click(&mut m2, "Übernehmen");
    wait_for(&mut [&mut m1, &mut m2], "files on machine 2", |m| {
        m[1].read("id_ed25519").is_some()
    });
    assert_eq!(m2.read("config").unwrap(), "Host web\n  HostName 1.2.3.4\n");
    assert_eq!(m2.read("id_ed25519").unwrap(), KEY_A);
    assert_eq!(m2.cloud.provider_calls.load(Ordering::SeqCst), 1);
    wait_for(&mut [&mut m1, &mut m2], "both vaults", |_| {
        world.vaults() == 2
    });
    m2.shot("synced");
    m1.go_to_sync();
    wait_for(&mut [&mut m1, &mut m2], "device list", |m| {
        m[0].visible("Desktop")
    });
    m1.shot("devices");
    m1.harness.state_mut().shutdown();
    m2.harness.state_mut().shutdown();
}

#[test]
fn a_wrong_key_is_refused() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    let mut m2 = world.machine("m2");
    let wrong = SyncKey::generate().unwrap();
    set_up_next(&mut m2, "Desktop", &wrong);
    wait_for(&mut [&mut m1, &mut m2], "refusal", |m| {
        m[1].visible_part("passt nicht zu den Daten")
    });
    m2.shot("wrong-key");
    assert!(m2.app().core.settings.sync.is_none());
    assert_eq!(m2.cloud.key_count(), 0);
    // A typo is told apart from a wrong key.
    let mut typo = m1.cloud.key().unwrap().to_text();
    let last = typo.pop().unwrap();
    typo.push(if last == 'A' { 'B' } else { 'A' });
    m2.type_into(Role::PasswordInput, "Sync-Schlüssel", &typo, true);
    m2.click("Schlüssel prüfen");
    wait_for(&mut [&mut m1, &mut m2], "typo hint", |m| {
        m[1].visible_part("Prüfsumme") || m[1].visible_part("sieht nicht wie")
    });
    m1.harness.state_mut().shutdown();
    m2.harness.state_mut().shutdown();
}

#[test]
fn two_private_keys_with_one_name_are_kept_both() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("id_ed25519", KEY_A);
    m1.write("id_ed25519.pub", "ssh-ed25519 AAAA a@m1\n");
    set_up_first(&mut m1, "Laptop");
    let mut m2 = world.machine("m2");
    m2.write("id_ed25519", KEY_B);
    m2.write("id_ed25519.pub", "ssh-ed25519 BBBB b@m2\n");
    set_up_next(&mut m2, "Desktop", &m1.cloud.key().unwrap());
    wait_for(&mut [&mut m1, &mut m2], "preview", |m| {
        m[1].visible("Übernehmen")
    });
    wait_enabled_click(&mut m2, "Übernehmen");
    wait_for(&mut [&mut m1, &mut m2], "conflict", |m| {
        m[1].visible("Beide behalten…")
    });
    assert_eq!(m2.app().sync_view().attention_count(), 1);
    assert!(m2.app().sync_view().needs_attention());
    let menu = m2
        .harness
        .get_by_role_and_label(Role::Button, "Menü")
        .accesskit_node()
        .description();
    assert!(menu.is_some_and(|text| text.contains("Sync")));
    m2.shot("conflict");
    m2.click("Beide behalten…");
    m2.shot("conflict-keep-both");
    assert!(m2.visible("Beide behalten"));
    m2.click("Beide behalten");
    wait_for(&mut [&mut m1, &mut m2], "settled", |m| {
        m[1].read("id_ed25519_laptop").is_some() && m[1].read("id_ed25519_laptop.pub").is_some()
    });
    assert_eq!(m2.read("id_ed25519").unwrap(), KEY_B);
    assert_eq!(m2.read("id_ed25519_laptop").unwrap(), KEY_A);
    assert_eq!(
        m2.read("id_ed25519_laptop.pub").unwrap(),
        "ssh-ed25519 AAAA a@m1\n"
    );
    wait_for(&mut [&mut m1, &mut m2], "no more attention", |m| {
        m[1].app().sync_view().attention_count() == 0
    });
    m2.shot("conflict-settled");
    m1.harness.state_mut().shutdown();
    m2.harness.state_mut().shutdown();
}

#[test]
fn a_held_deletion_is_restored() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    m1.write("id_ed25519", KEY_A);
    m1.write("id_ed25519.pub", "ssh-ed25519 AAAA a@m1\n");
    set_up_first(&mut m1, "Laptop");
    std::fs::remove_file(m1.ssh("id_ed25519")).unwrap();
    std::fs::remove_file(m1.ssh("id_ed25519.pub")).unwrap();
    wait_for(&mut [&mut m1], "held deletion", |m| {
        m[0].visible("Dateien wiederherstellen")
    });
    assert_eq!(m1.app().sync_view().attention_count(), 2);
    m1.shot("held-deletion");
    m1.click("Dateien wiederherstellen");
    wait_for(&mut [&mut m1], "restored", |m| {
        m[0].read("id_ed25519").is_some()
    });
    assert_eq!(m1.read("id_ed25519").unwrap(), KEY_A);
    wait_for(&mut [&mut m1], "calm again", |m| {
        m[0].app().sync_view().attention_count() == 0
    });
    m1.harness.state_mut().shutdown();
}

#[test]
fn a_held_deletion_needs_a_second_confirmation_to_delete() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    m1.write("id_ed25519", KEY_A);
    set_up_first(&mut m1, "Laptop");
    std::fs::remove_file(m1.ssh("id_ed25519")).unwrap();
    wait_for(&mut [&mut m1], "held deletion", |m| {
        m[0].visible("Auch auf den anderen Rechnern löschen")
    });
    m1.click("Auch auf den anderen Rechnern löschen");
    assert!(m1.visible("Diese Dateien wirklich löschen?"));
    m1.shot("held-deletion-confirm");
    m1.click("Abbrechen");
    assert!(!m1.visible("Diese Dateien wirklich löschen?"));
    assert_eq!(m1.app().sync_view().attention_count(), 1);
    m1.click("Auch auf den anderen Rechnern löschen");
    m1.click("Ja, löschen");
    wait_for(&mut [&mut m1], "applied", |m| {
        m[0].app().sync_view().attention_count() == 0
    });
    assert!(m1.read("id_ed25519").is_none());
    m1.harness.state_mut().shutdown();
}

#[test]
fn offline_is_shown_and_recovered() {
    let mut world = World::new();
    let faults = world.faulty();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    faults.set_offline(true);
    m1.write("config", "Host a\nHost b\n");
    wait_for(&mut [&mut m1], "offline", |m| {
        m[0].visible_part("Offline: nächster Versuch")
    });
    m1.shot("offline");
    faults.set_offline(false);
    wait_for(&mut [&mut m1], "online again", |m| m[0].visible("Aktuell"));
    m1.harness.state_mut().shutdown();
}

#[test]
fn rotating_the_key_replaces_it_and_the_other_machine_asks_for_it() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    let mut m2 = world.machine("m2");
    set_up_next(&mut m2, "Desktop", &m1.cloud.key().unwrap());
    wait_enabled_click(&mut m2, "Übernehmen");
    wait_for(&mut [&mut m1, &mut m2], "two vaults", |_| {
        world.vaults() == 2
    });
    let old = m1.cloud.key().unwrap();
    // The device list shifts the page when it arrives.
    wait_for(&mut [&mut m1, &mut m2], "device list", |m| {
        m[0].visible("Desktop")
    });

    // A keyring that refuses the new key leaves everything as it was.
    m1.cloud.fail_save.store(true, Ordering::SeqCst);
    m1.click("Schlüssel wechseln");
    m1.click("Neuen Schlüssel erzeugen");
    wait_for(&mut [&mut m1, &mut m2], "refusal", |m| {
        m[0].app()
            .core
            .toasts
            .iter()
            .any(|toast| toast.text.contains("nichts geändert"))
    });
    m1.cloud.fail_save.store(false, Ordering::SeqCst);
    wait_for(&mut [&mut m1, &mut m2], "running again", |m| {
        m[0].visible("Aktuell")
    });
    assert_eq!(m1.cloud.key().unwrap(), old);
    assert_eq!(world.vaults(), 2);

    m1.click("Schlüssel wechseln");
    m1.shot("rotate-dialog");
    m1.click("Neuen Schlüssel erzeugen");
    wait_for(&mut [&mut m1, &mut m2], "new key shown", |m| {
        m[0].visible("Neuer Sync-Schlüssel")
    });
    m1.shot("rotate-result");
    let new = m1.cloud.key().unwrap();
    assert_ne!(new, old);
    assert_eq!(world.vaults(), 1, "the vaults of the others are gone");
    assert!(
        !m1.visible("Schließen")
            || m1
                .harness
                .get_by_label("Schließen")
                .accesskit_node()
                .is_disabled()
    );
    m1.click("Ich habe den Schlüssel sicher aufbewahrt");
    m1.click("Schließen");
    wait_for(&mut [&mut m1, &mut m2], "m1 syncs again", |m| {
        m[0].visible("Aktuell")
    });

    wait_for(&mut [&mut m1, &mut m2], "m2 notices", |m| {
        m[1].visible("Der Sync-Schlüssel passt nicht mehr")
    });
    m2.shot("key-changed");
    assert!(m2.visible_part("Schlüssel passt nicht"));
    m2.type_into(Role::PasswordInput, "Sync-Schlüssel", &new.to_text(), true);
    m2.click("Schlüssel prüfen");
    wait_for(&mut [&mut m1, &mut m2], "m2 joins again", |m| {
        m[1].visible("Aktuell") && m[1].cloud.key().as_ref() == Some(&new)
    });
    m1.harness.state_mut().shutdown();
    m2.harness.state_mut().shutdown();
}

#[test]
fn a_cancelled_assistant_leaves_nothing_behind() {
    let world = World::new();
    let mut m = world.machine("m1");
    m.go_to_sync();
    m.click("Sync einrichten");
    m.type_text("Adresse des Servers", "cloud.test");
    m.cloud.account.hang_login.store(true, Ordering::SeqCst);
    m.click("Weiter");
    wait_visible(&mut m, "Warte auf die Anmeldung im Browser…");
    wait_visible(&mut m, "Adresse kopieren");
    m.shot("wizard-2-login");
    m.click("Abbrechen");
    wait_for(&mut [&mut m], "cleanup", |m| {
        m[0].cloud.account.logouts.load(Ordering::SeqCst) >= 1
    });
    assert!(m.app().core.settings.sync.is_none());
    assert!(!m.cloud.account.logged_in.load(Ordering::SeqCst));
    assert!(!m.root.path().join(".ssh").exists());
    assert!(!m.app().core.paths.sync_dir().exists());
    assert!(m.visible("Sync einrichten"), "back at the start");

    // Cancelling at the very end removes the key and the account again.
    m.cloud.account.hang_login.store(false, Ordering::SeqCst);
    m.write("config", "Host a\n");
    wizard_to_key_step(&mut m, "Laptop");
    wait_visible(&mut m, "Neuen Sync-Schlüssel erzeugen");
    m.click("Neuen Sync-Schlüssel erzeugen");
    m.click("Ich habe den Schlüssel sicher aufbewahrt");
    m.click("Weiter");
    wait_for(&mut [&mut m], "preview", |m| {
        m[0].visible_part("config · neu")
    });
    assert_eq!(m.cloud.key_count(), 1);
    assert!(m.app().core.settings.sync.is_some());
    m.shot("wizard-5-preview");
    let logouts = m.cloud.account.logouts.load(Ordering::SeqCst);
    m.click("Einrichtung abbrechen");
    wait_for(&mut [&mut m], "cleanup 2", |m| {
        m[0].cloud.key_count() == 0
            && m[0].cloud.account.logouts.load(Ordering::SeqCst) > logouts
            && !m[0].app().core.paths.sync_dir().exists()
    });
    assert!(m.app().core.settings.sync.is_none());
    assert!(!m.cloud.account.logged_in.load(Ordering::SeqCst));
    assert!(!m.app().core.paths.sync_dir().exists());
    assert_eq!(world.vaults(), 0, "nothing was uploaded");
    assert_eq!(m.read("config").unwrap(), "Host a\n");
    m.harness.state_mut().shutdown();
}

#[test]
fn the_state_survives_a_restart() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    m1.restart();
    m1.go_to_sync();
    wait_for(&mut [&mut m1], "running again", |m| {
        m[0].visible("Aktuell") && m[0].visible_part("Zuletzt abgeglichen")
    });
    assert!(!m1.visible("Sync einrichten"));
    // A missing key is reported with the way out, not silently ignored.
    m1.cloud.keys.lock().unwrap().clear();
    m1.restart();
    m1.go_to_sync();
    wait_for(&mut [&mut m1], "missing key", |m| {
        m[0].visible("Auf diesem Rechner fehlt der Sync-Schlüssel")
    });
    m1.shot("no-key");
    assert!(m1.visible("Schlüssel prüfen"));
    m1.harness.state_mut().shutdown();
}

#[test]
fn use_keychain_from_another_machine_can_be_made_harmless() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host *\n  UseKeychain yes\n");
    set_up_first(&mut m1, "Laptop");
    let mut m2 = world.machine("m2");
    set_up_next(&mut m2, "Desktop", &m1.cloud.key().unwrap());
    wait_enabled_click(&mut m2, "Übernehmen");
    wait_for(&mut [&mut m1, &mut m2], "the note", |m| {
        m[1].visible("IgnoreUnknown hinzufügen…") && m[1].visible_part("Zuletzt abgeglichen")
    });
    m2.shot("use-keychain");
    m2.click("IgnoreUnknown hinzufügen…");
    m2.shot("use-keychain-dialog");
    assert!(m2.visible("Zeile hinzufügen"));
    m2.click("Zeile hinzufügen");
    let config = m2.read("config").unwrap();
    assert!(
        config.starts_with("IgnoreUnknown UseKeychain\n"),
        "{config}"
    );
    wait_for(&mut [&mut m1, &mut m2], "note gone", |m| {
        !m[1].visible("IgnoreUnknown hinzufügen…")
    });
    m1.harness.state_mut().shutdown();
    m2.harness.state_mut().shutdown();
}

#[test]
fn pausing_and_resuming_survive_a_restart() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    m1.click("Pausieren");
    wait_for(&mut [&mut m1], "paused", |m| m[0].visible("Pausiert"));
    assert!(!m1.app().core.settings.sync.as_ref().unwrap().enabled);
    m1.restart();
    m1.go_to_sync();
    m1.harness.run_steps(5);
    assert!(m1.visible("Pausiert"));
    assert!(m1.visible("Fortsetzen"));
    wait_enabled_click(&mut m1, "Fortsetzen");
    wait_for(&mut [&mut m1], "running", |m| m[0].visible("Aktuell"));
    assert!(m1.app().core.settings.sync.as_ref().unwrap().enabled);
    m1.harness.state_mut().shutdown();
}

#[test]
fn removing_the_account_deletes_key_and_login_after_confirmation() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    assert_eq!(world.vaults(), 1);
    m1.click("Konto entfernen…");
    m1.shot("remove-account");
    m1.click("Abbrechen");
    assert!(m1.app().core.settings.sync.is_some());
    assert_eq!(m1.cloud.key_count(), 1);
    m1.click("Konto entfernen…");
    m1.click("Auch den Stand dieses Rechners in der Cloud löschen");
    m1.click("Konto entfernen");
    wait_for(&mut [&mut m1], "removed", |m| {
        m[0].app().core.settings.sync.is_none()
    });
    assert_eq!(m1.cloud.key_count(), 0);
    assert!(!m1.cloud.account.logged_in.load(Ordering::SeqCst));
    assert_eq!(world.vaults(), 0, "this machine's vault is gone");
    assert_eq!(
        m1.read("config").unwrap(),
        "Host a\n",
        "~/.ssh is untouched"
    );
    wait_visible(&mut m1, "Sync einrichten");
    m1.harness.state_mut().shutdown();
}

#[test]
fn rotating_before_the_first_sync_changes_nothing() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    let mut m2 = world.machine("m2");
    set_up_next(&mut m2, "Desktop", &m1.cloud.key().unwrap());
    wait_visible(&mut m2, "Übernehmen");
    // The approval is still open after a restart; the page can be used.
    m2.restart();
    m2.go_to_sync();
    wait_visible(&mut m2, "Erster Abgleich prüfen");
    m2.click("Nicht jetzt");
    let before = m2.cloud.key().unwrap();
    // The declined plan is made again with every poll. Its card comes and
    // goes, which changes the ids of what follows, so a click can get lost.
    for _ in 0..20 {
        m2.click("Schlüssel wechseln");
        if m2.visible("Neuen Schlüssel erzeugen") {
            break;
        }
    }
    m2.click("Neuen Schlüssel erzeugen");
    wait_for(&mut [&mut m1, &mut m2], "answer", |m| {
        m[1].app()
            .core
            .toasts
            .iter()
            .any(|t| t.text.contains("erst wechseln"))
            || m[1].visible("Neuer Sync-Schlüssel")
    });
    assert!(!m2.visible("Neuer Sync-Schlüssel"));
    assert_eq!(m2.cloud.key().unwrap(), before, "the key is unchanged");
    m1.harness.state_mut().shutdown();
    m2.harness.state_mut().shutdown();
}

#[test]
fn a_paused_sync_shows_no_stale_decisions() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    m1.write("id_ed25519", KEY_A);
    set_up_first(&mut m1, "Laptop");
    std::fs::remove_file(m1.ssh("id_ed25519")).unwrap();
    wait_visible(&mut m1, "Dateien wiederherstellen");
    m1.click("Pausieren");
    wait_visible(&mut m1, "Pausiert");
    assert_eq!(m1.app().sync_view().attention_count(), 0);
    assert!(!m1.visible("Dateien wiederherstellen"));
    // The hold comes back with the running sync.
    wait_enabled_click(&mut m1, "Fortsetzen");
    wait_visible(&mut m1, "Dateien wiederherstellen");
    assert_eq!(m1.app().sync_view().attention_count(), 1);
    m1.harness.state_mut().shutdown();
}

#[test]
fn a_dangerous_line_from_another_machine_stays_until_it_is_acknowledged() {
    let world = World::new();
    let mut m1 = world.machine("m1");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    let mut m2 = world.machine("m2");
    set_up_next(&mut m2, "Desktop", &m1.cloud.key().unwrap());
    m2.click("Übernehmen");
    wait_for(&mut [&mut m1, &mut m2], "first sync", |m| {
        m[1].visible("Aktuell") && m[1].read("config").is_some()
    });
    m1.write("config", "Host a\n  ProxyCommand evil %h\n");
    wait_for(&mut [&mut m1, &mut m2], "the note", |m| {
        m[1].visible_part("ProxyCommand evil")
    });
    // Later rounds without such a line must not take the note away.
    m1.write("notes.conf", "Host b\n");
    wait_for(&mut [&mut m1, &mut m2], "another round", |m| {
        m[1].read("notes.conf").is_some() && m[1].visible("Aktuell")
    });
    m2.harness.run_steps(5);
    assert!(m2.visible_part("ProxyCommand evil"));
    assert_eq!(m2.app().sync_view().attention_count(), 1);
    m2.shot("risky-line");
    m2.click("Verstanden");
    assert!(!m2.visible_part("ProxyCommand evil"));
    assert_eq!(m2.app().sync_view().attention_count(), 0);
    m1.harness.state_mut().shutdown();
    m2.harness.state_mut().shutdown();
}

#[test]
fn pausing_during_a_round_does_not_swallow_its_notes() {
    let mut world = World::new();
    let mut m1 = world.machine("m1");
    let faults = world.faulty();
    let mut m2 = world.machine("m2");
    m1.write("config", "Host a\n");
    set_up_first(&mut m1, "Laptop");
    set_up_next(&mut m2, "Desktop", &m1.cloud.key().unwrap());
    m2.click("Übernehmen");
    wait_for(&mut [&mut m1, &mut m2], "first sync", |m| {
        m[1].visible("Aktuell") && m[1].read("config").is_some()
    });
    faults.set_delay(Duration::from_millis(300));
    m1.write("config", "Host a\n  ProxyCommand evil %h\n");
    wait_for(&mut [&mut m1, &mut m2], "the note", |m| {
        m[1].visible_part("ProxyCommand evil")
    });
    // The upload is still running; the round ends while the runner stops.
    m2.click("Pausieren");
    wait_visible(&mut m2, "Pausiert");
    wait_enabled_click(&mut m2, "Fortsetzen");
    wait_visible(&mut m2, "Aktuell");
    assert!(m2.read("config").unwrap().contains("evil"));
    assert!(m2.visible_part("ProxyCommand evil"));
    m1.harness.state_mut().shutdown();
    m2.harness.state_mut().shutdown();
}
