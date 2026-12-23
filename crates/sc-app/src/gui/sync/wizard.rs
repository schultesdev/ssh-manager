//! The setup assistant: service and server, browser login, storage root and
//! folder, the sync key, and (shown by the page itself) the first plan.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{RichText, TextEdit, Ui};
use futures_util::future::{AbortHandle, Abortable, Aborted};
use oc_auth::LoginUrlHook;
use oc_storage::{RemoteStorage, StorageRoot};
use sc_sync::ids::DeviceId;
use sc_sync::key::SyncKey;
use zeroize::Zeroizing;

use crate::cloud::{CloudAccess, normalize_server_url};
use crate::core::Core;
use crate::gui::sync::backend::{self, LoginUrl, SharedProvider};
use crate::gui::sync::keyentry::{KeyEntry, Target};
use crate::gui::sync::keyview::{self, KeyDisplay};
use crate::gui::theme;
use crate::messages::Message;
use crate::settings::{Provider, SyncAccount};
use crate::task::{self, Task};

/// Folder suggested for the sync.
pub const DEFAULT_FOLDER: &str = "ssh-connect";

/// What the assistant needs from the page.
pub struct Services {
    /// Keyring and services.
    pub cloud: Arc<dyn CloudAccess>,
    /// Receives the login URL.
    pub login_url: LoginUrl,
    /// Reports the login URL to the page.
    pub hook: LoginUrlHook,
}

/// The steps in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Service, server address, device name.
    Service,
    /// Login in the browser.
    Login,
    /// Storage root and folder.
    Storage,
    /// The sync key.
    Key,
    /// First plan, approved on the page.
    Preview,
}

/// What the page has to do after the assistant ran.
pub enum Event {
    /// The user gave up: remove everything that was created.
    Cancel,
    /// Login and provider of this account are no longer used.
    Discard(Arc<SharedProvider>, String),
    /// Key and account are ready: save the account, start the sync.
    Configured {
        /// The account for the settings.
        account: SyncAccount,
        /// Its provider.
        provider: Arc<SharedProvider>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyMode {
    Existing,
    New,
    NewReplacing,
}

struct Login {
    task: Task<Result<Result<(), String>, Aborted>>,
    abort: AbortHandle,
}

struct Generated {
    key: SyncKey,
    display: KeyDisplay,
}

/// State of the assistant.
pub struct Wizard {
    step: Step,
    service: Provider,
    url: String,
    device_name: String,
    error: Option<String>,
    account: Option<SyncAccount>,
    provider: Option<Arc<SharedProvider>>,
    login: Option<Login>,
    roots: Option<Task<Result<Vec<StorageRoot>, String>>>,
    root_list: Vec<StorageRoot>,
    root_index: usize,
    folder: String,
    detect: Option<Task<Result<Vec<String>, String>>>,
    vaults: Vec<String>,
    mode: KeyMode,
    entry: KeyEntry,
    generated: Option<Generated>,
    acknowledged: bool,
    replace_understood: bool,
    save: Option<Task<Result<Option<PathBuf>, String>>>,
    finishing: Option<Task<Result<(), String>>>,
    saved_to: Option<PathBuf>,
}

/// Longest name of a device, in characters.
pub const MAX_DEVICE_NAME: usize = 60;

/// The part of a host name that is suggested as device name: without the
/// domain (`.local` on macOS) and never longer than allowed.
fn device_name_from(host: &str) -> Option<String> {
    let short = host.trim().split('.').next().unwrap_or_default();
    let name: String = short.chars().take(MAX_DEVICE_NAME).collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// The host name, as default name of the device.
pub fn default_device_name() -> String {
    let from_env = ["COMPUTERNAME", "HOSTNAME", "HOST"]
        .iter()
        .find_map(|name| std::env::var(name).ok());
    let from_file = || std::fs::read_to_string("/etc/hostname").ok();
    let from_command = || {
        std::process::Command::new("hostname")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    from_env
        .or_else(from_file)
        .or_else(from_command)
        .and_then(|name| device_name_from(&name))
        .unwrap_or_else(|| "Dieser Rechner".to_owned())
}

/// Checks and cleans the folder name; `/`-separated, no empty or special
/// parts.
pub fn validate_folder(input: &str) -> Result<String, String> {
    let trimmed = input.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Err("Bitte einen Ordnernamen eingeben.".into());
    }
    let mut parts = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err("Der Ordnername enthält ungültige Teile („..“ oder leere Namen).".into());
        }
        if part.contains(['\\', '\0', ':', '*', '?', '"', '<', '>', '|']) {
            return Err("Der Ordnername enthält Zeichen, die nicht überall erlaubt sind.".into());
        }
        parts.push(part);
    }
    if trimmed.len() > 200 {
        return Err("Der Ordnername ist zu lang.".into());
    }
    Ok(parts.join("/"))
}

/// Picks the personal storage root if there is one, else the first.
pub fn default_root(roots: &[StorageRoot]) -> usize {
    roots
        .iter()
        .position(|root| root.kind == "personal")
        .unwrap_or(0)
}

impl Wizard {
    /// Starts at the first step.
    pub fn new() -> Self {
        Self {
            step: Step::Service,
            service: Provider::Nextcloud,
            url: String::new(),
            device_name: default_device_name(),
            error: None,
            account: None,
            provider: None,
            login: None,
            roots: None,
            root_list: Vec::new(),
            root_index: 0,
            folder: DEFAULT_FOLDER.to_owned(),
            detect: None,
            vaults: Vec::new(),
            mode: KeyMode::Existing,
            entry: KeyEntry::new("wizard"),
            generated: None,
            acknowledged: false,
            replace_understood: false,
            save: None,
            finishing: None,
            saved_to: None,
        }
    }

    /// The current step.
    pub fn step(&self) -> Step {
        self.step
    }

    /// Moves on to the plan preview, which the page shows.
    pub fn show_preview(&mut self) {
        self.step = Step::Preview;
        self.generated = None;
    }

    /// The account built so far, with its provider, for removing it again.
    pub fn leftovers(&mut self) -> Option<(Arc<SharedProvider>, String)> {
        if let Some(login) = self.login.take() {
            login.abort.abort();
        }
        let account = self.account.take()?;
        Some((self.provider.take()?, account.id))
    }

    /// Collects finished work and moves on.
    pub fn logic(&mut self, core: &mut Core, svc: &Services) -> Vec<Event> {
        let mut events = Vec::new();
        self.entry.logic(&core.ctx);
        if let Some(result) = task::take(&mut self.save) {
            match result {
                Ok(Ok(Some(path))) => self.saved_to = Some(path),
                Ok(Ok(None)) => {}
                Ok(Err(err)) => self.error = Some(err),
                Err(err) => self.error = Some(err.to_string()),
            }
        }
        self.poll_login(core);
        self.poll_roots();
        self.poll_detect(core);
        if let Some(key) = self.entry.take_accepted() {
            self.finish(core, svc, key, None);
        }
        if let Some(result) = task::take(&mut self.finishing) {
            match result {
                Ok(Ok(())) => {
                    if let (Some(account), Some(provider)) =
                        (self.account.clone(), self.provider.clone())
                    {
                        events.push(Event::Configured { account, provider });
                    }
                }
                Ok(Err(err)) => self.error = Some(err),
                Err(err) => self.error = Some(err.to_string()),
            }
        }
        events
    }

    fn poll_login(&mut self, core: &Core) {
        let Some(login) = &mut self.login else {
            return;
        };
        let Some(result) = login.task.poll() else {
            return;
        };
        self.login = None;
        match result {
            Ok(Ok(Ok(()))) => {
                self.error = None;
                self.step = Step::Storage;
                self.load_roots(core);
            }
            Ok(Ok(Err(err))) => self.error = Some(err),
            Ok(Err(Aborted)) => {}
            Err(err) => self.error = Some(err.to_string()),
        }
    }

    fn poll_roots(&mut self) {
        if let Some(result) = task::take(&mut self.roots) {
            match result {
                Ok(Ok(roots)) if roots.is_empty() => {
                    self.error = Some(
                        "Der Server meldet keinen Speicherbereich, in dem der Sync Platz hätte."
                            .into(),
                    );
                }
                Ok(Ok(roots)) => {
                    self.root_index = default_root(&roots);
                    self.root_list = roots;
                    self.error = None;
                }
                Ok(Err(err)) => self.error = Some(err),
                Err(err) => self.error = Some(err.to_string()),
            }
        }
    }

    fn poll_detect(&mut self, core: &Core) {
        if let Some(result) = task::take(&mut self.detect) {
            match result {
                Ok(Ok(vaults)) => {
                    self.error = None;
                    self.mode = if vaults.is_empty() {
                        KeyMode::New
                    } else {
                        KeyMode::Existing
                    };
                    self.vaults = vaults;
                    self.generated = None;
                    self.acknowledged = false;
                    self.entry.clear(&core.ctx);
                    self.step = Step::Key;
                }
                Ok(Err(err)) => self.error = Some(err),
                Err(err) => self.error = Some(err.to_string()),
            }
        }
    }

    fn load_roots(&mut self, core: &Core) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        self.root_list.clear();
        self.error = None;
        self.roots = Some(core.spawn(async move { backend::roots(&provider).await }));
    }

    fn start_login(&mut self, core: &Core, svc: &Services) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        if let Ok(mut url) = svc.login_url.lock() {
            *url = None;
        }
        self.error = None;
        let (abort, registration) = AbortHandle::new_pair();
        let work = Abortable::new(async move { backend::login(&provider).await }, registration);
        self.login = Some(Login {
            task: core.spawn(work),
            abort,
        });
    }

    fn discard(&mut self, events: &mut Vec<Event>) {
        if let Some((provider, id)) = self.leftovers() {
            events.push(Event::Discard(provider, id));
        }
    }

    fn submit_service(&mut self, core: &Core, svc: &Services, events: &mut Vec<Event>) {
        let url = match normalize_server_url(&self.url) {
            Ok(url) => url,
            Err(err) => {
                self.error = Some(err);
                return;
            }
        };
        let name = self.device_name.trim().to_owned();
        if name.is_empty() || name.chars().count() > MAX_DEVICE_NAME {
            self.error =
                Some("Bitte einen Namen für diesen Rechner eingeben (bis 60 Zeichen).".into());
            return;
        }
        let Ok(id) = DeviceId::generate() else {
            self.error = Some("Das System liefert keine Zufallszahlen.".into());
            return;
        };
        self.discard(events);
        let account = SyncAccount {
            id: id.to_string(),
            provider: self.service,
            server_url: url,
            root_id: String::new(),
            root_name: String::new(),
            folder: DEFAULT_FOLDER.to_owned(),
            device_name: name,
            include_authorized_keys: false,
            enabled: true,
        };
        self.provider = Some(Arc::new(SharedProvider::new(
            svc.cloud.clone(),
            account.clone(),
            svc.hook.clone(),
        )));
        self.account = Some(account);
        self.step = Step::Login;
        self.start_login(core, svc);
    }

    fn submit_storage(&mut self, core: &Core) {
        let folder = match validate_folder(&self.folder) {
            Ok(folder) => folder,
            Err(err) => {
                self.error = Some(err);
                return;
            }
        };
        let (Some(root), Some(provider), Some(account)) = (
            self.root_list.get(self.root_index).cloned(),
            self.provider.clone(),
            self.account.as_mut(),
        ) else {
            return;
        };
        self.folder.clone_from(&folder);
        account.root_id = root.id.clone();
        account.root_name = root.name;
        account.folder.clone_from(&folder);
        self.error = None;
        self.detect = Some(core.spawn(async move {
            let storage = provider
                .storage(&root.id)
                .await
                .map_err(|err| err.message())?;
            backend::vault_files(&storage, &folder)
                .await
                .map_err(|err| err.message())
        }));
    }

    fn finish(&mut self, core: &Core, svc: &Services, key: SyncKey, replace: Option<Vec<String>>) {
        let (Some(account), Some(provider)) = (self.account.clone(), self.provider.clone()) else {
            return;
        };
        let cloud = svc.cloud.clone();
        self.error = None;
        self.finishing = Some(core.spawn(async move {
            // The key first: if the keyring refuses, the old vaults of the
            // other machines are still in the cloud.
            backend::save_key(&cloud, &account.id, &key)
                .await
                .map_err(|err| err.to_string())?;
            if let Some(paths) = replace {
                let storage: Arc<dyn RemoteStorage> = provider
                    .storage(&account.root_id)
                    .await
                    .map_err(|err| err.message())?;
                backend::delete_vaults(&storage, &paths)
                    .await
                    .map_err(|err| err.message())?;
            }
            Ok(())
        }));
    }

    fn generate(&mut self, mode: KeyMode) {
        match SyncKey::generate() {
            Ok(key) => {
                let display = KeyDisplay::new(key.to_text());
                self.generated = Some(Generated { key, display });
                self.mode = mode;
                self.acknowledged = false;
                self.saved_to = None;
                self.error = None;
            }
            Err(err) => {
                self.error = Some(format!("Der Schlüssel konnte nicht erzeugt werden: {err}"))
            }
        }
    }

    /// Draws the step; returns what the page has to do.
    pub fn ui(&mut self, core: &mut Core, ui: &mut Ui, svc: &Services) -> Vec<Event> {
        let mut events = Vec::new();
        theme::heading(ui, "Sync einrichten");
        ui.label(
            RichText::new(
                "Deine SSH-Dateien werden verschlüsselt in deiner Cloud abgelegt und auf \
                 deine Rechner verteilt.",
            )
            .color(theme::palette().text_dim),
        );
        ui.add_space(10.0);
        if self.step == Step::Preview {
            return events;
        }
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            match self.step {
                Step::Service => self.service_ui(core, ui, svc, &mut events),
                Step::Login => self.login_ui(core, ui, svc, &mut events),
                Step::Storage => self.storage_ui(core, ui, &mut events),
                Step::Key => self.key_ui(core, ui, svc, &mut events),
                Step::Preview => {}
            }
            if let Some(error) = &self.error {
                ui.add_space(8.0);
                ui.label(RichText::new(error).color(theme::palette().error));
            }
        });
        events
    }

    fn service_ui(&mut self, core: &Core, ui: &mut Ui, svc: &Services, events: &mut Vec<Event>) {
        theme::step(ui, 1, "Dienst und Server");
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.service, Provider::Nextcloud, "Nextcloud");
            ui.add_space(12.0);
            ui.radio_value(&mut self.service, Provider::OpenCloud, "OpenCloud");
        });
        ui.add_space(6.0);
        let label = ui.label("Adresse des Servers");
        ui.add(
            TextEdit::singleline(&mut self.url)
                .hint_text("cloud.beispiel.de")
                .desired_width(f32::INFINITY),
        )
        .labelled_by(label.id);
        ui.add_space(6.0);
        let label = ui.label("Name dieses Rechners");
        ui.add(TextEdit::singleline(&mut self.device_name).desired_width(f32::INFINITY))
            .labelled_by(label.id);
        ui.label(
            RichText::new("So erscheint dieser Rechner auf deinen anderen Geräten.")
                .size(12.0)
                .color(theme::palette().text_dim),
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if theme::primary(ui, "Weiter").clicked() {
                self.submit_service(core, svc, events);
            }
            if theme::quiet(ui, "Abbrechen").clicked() {
                events.push(Event::Cancel);
            }
        });
    }

    fn login_ui(&mut self, core: &Core, ui: &mut Ui, svc: &Services, events: &mut Vec<Event>) {
        let palette = theme::palette();
        theme::step(ui, 2, "Anmeldung im Browser");
        if self.login.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Warte auf die Anmeldung im Browser…");
            });
            let url = svc.login_url.lock().ok().and_then(|url| url.clone());
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Öffnet sich kein Browser, kopiere diese Adresse und öffne sie selbst:",
                )
                .color(palette.text_dim),
            );
            match url {
                Some(url) => {
                    ui.add(
                        egui::Label::new(RichText::new(&url).monospace().size(12.5))
                            .selectable(true)
                            .wrap(),
                    );
                    if theme::quiet(ui, "Adresse kopieren").clicked() {
                        ui.ctx().copy_text(url);
                    }
                }
                None => {
                    ui.label(
                        RichText::new("Die Adresse wird vorbereitet…").color(palette.text_dim),
                    );
                }
            }
        } else {
            ui.label("Die Anmeldung wurde nicht abgeschlossen.");
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if self.login.is_none() && theme::primary(ui, "Erneut versuchen").clicked() {
                self.start_login(core, svc);
            }
            if theme::quiet(ui, "Zurück").clicked() {
                self.discard(events);
                self.error = None;
                self.step = Step::Service;
            }
            if theme::quiet(ui, "Abbrechen").clicked() {
                events.push(Event::Cancel);
            }
        });
    }

    fn storage_ui(&mut self, core: &Core, ui: &mut Ui, events: &mut Vec<Event>) {
        theme::step(ui, 3, "Speicherort");
        if self.roots.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Speicherbereiche werden geladen…");
            });
        } else if self.root_list.len() > 1 {
            ui.label("Speicherbereich");
            for (index, root) in self.root_list.iter().enumerate() {
                ui.radio_value(
                    &mut self.root_index,
                    index,
                    format!("{} ({})", root.name, root.kind),
                );
            }
        } else if let Some(root) = self.root_list.first() {
            ui.label(format!("Speicherbereich: {}", root.name));
        }
        ui.add_space(6.0);
        let label = ui.label("Ordner darin");
        ui.add(TextEdit::singleline(&mut self.folder).desired_width(f32::INFINITY))
            .labelled_by(label.id);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let ready = self.roots.is_none() && !self.root_list.is_empty() && self.detect.is_none();
            ui.add_enabled_ui(ready, |ui| {
                if theme::primary(ui, "Weiter").clicked() {
                    self.submit_storage(core);
                }
            });
            if self.detect.is_some() {
                ui.spinner();
            }
            if self.root_list.is_empty()
                && self.roots.is_none()
                && theme::quiet(ui, "Erneut laden").clicked()
            {
                self.load_roots(core);
            }
            if theme::quiet(ui, "Zurück").clicked() {
                self.discard(events);
                self.error = None;
                self.step = Step::Service;
            }
            if theme::quiet(ui, "Abbrechen").clicked() {
                events.push(Event::Cancel);
            }
        });
    }

    fn key_ui(&mut self, core: &Core, ui: &mut Ui, svc: &Services, events: &mut Vec<Event>) {
        let palette = theme::palette();
        theme::step(ui, 4, "Sync-Schlüssel");
        let busy = self.finishing.is_some();
        match (self.mode, &self.generated) {
            (KeyMode::Existing, _) => {
                ui.label(format!(
                    "Im Ordner „{}“ liegen schon Daten von {}. Gib den Schlüssel ein, den du \
                     auf einem der anderen Rechner unter „Schlüssel anzeigen“ findest.",
                    self.folder,
                    plural_devices(self.vaults.len())
                ));
                ui.add_space(6.0);
                if let (Some(account), Some(provider)) = (&self.account, &self.provider) {
                    let target = Target {
                        provider: provider.clone(),
                        root_id: account.root_id.clone(),
                        folder: account.folder.clone(),
                    };
                    self.entry.ui(core, ui, &target);
                }
                ui.add_space(8.0);
                if theme::danger(ui, "Stattdessen neuen Schlüssel erzeugen…").clicked() {
                    self.mode = KeyMode::NewReplacing;
                    self.replace_understood = false;
                }
            }
            (KeyMode::NewReplacing, None) => {
                theme::card()
                    .stroke(egui::Stroke::new(1.0, palette.warning))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("Die anderen Rechner sind dann nicht mehr eingebunden")
                                .strong()
                                .color(palette.warning),
                        );
                        ui.label(format!(
                            "Die Daten von {} in diesem Ordner sind mit dem alten Schlüssel \
                             verschlüsselt. Ein neuer Schlüssel kann sie nicht lesen, deshalb \
                             werden sie gelöscht. Diese Rechner melden danach „Schlüssel \
                             passt nicht“, bis du dort den neuen Schlüssel eingibst. Wähle \
                             stattdessen einen anderen Ordner, wenn du nichts davon ändern \
                             willst.",
                            plural_devices(self.vaults.len())
                        ));
                        ui.checkbox(
                            &mut self.replace_understood,
                            "Ich weiß, dass die anderen Rechner danach nicht mehr eingebunden sind",
                        );
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(self.replace_understood, |ui| {
                        if theme::danger(ui, "Neuen Schlüssel erzeugen").clicked() {
                            self.generate(KeyMode::NewReplacing);
                        }
                    });
                    if theme::quiet(ui, "Zurück zur Eingabe").clicked() {
                        self.mode = KeyMode::Existing;
                    }
                });
            }
            (_, None) => {
                ui.label(format!(
                    "Im Ordner „{}“ liegt noch nichts. Dieser Rechner legt den Anfang und \
                     erzeugt dafür einen Schlüssel, der alle Daten verschlüsselt.",
                    self.folder
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if theme::primary(ui, "Neuen Sync-Schlüssel erzeugen").clicked() {
                        self.generate(KeyMode::New);
                    }
                    if theme::quiet(ui, "Ich habe schon einen Schlüssel").clicked() {
                        self.mode = KeyMode::Existing;
                    }
                });
            }
            (_, Some(_)) => self.generated_ui(core, ui),
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if busy {
                ui.spinner();
                ui.label("Schlüssel wird gespeichert…");
            }
            if self.generated.is_some() {
                let ready = self.acknowledged && !busy;
                ui.add_enabled_ui(ready, |ui| {
                    if theme::primary(ui, "Weiter").clicked() {
                        self.confirm_generated(core, svc);
                    }
                });
            }
            ui.add_enabled_ui(!busy, |ui| {
                if theme::quiet(ui, "Zurück").clicked() {
                    self.generated = None;
                    self.entry.clear(&core.ctx);
                    self.error = None;
                    self.step = Step::Storage;
                }
                if theme::quiet(ui, "Abbrechen").clicked() {
                    events.push(Event::Cancel);
                }
            });
        });
    }

    fn generated_ui(&mut self, core: &Core, ui: &mut Ui) {
        let palette = theme::palette();
        let Some(generated) = &self.generated else {
            return;
        };
        ui.label(
            "Das ist dein Sync-Schlüssel. Ohne ihn kommst du nicht mehr an die Daten in der \
             Cloud, und jeder weitere Rechner braucht ihn bei der Einrichtung.",
        );
        ui.label(
            RichText::new("Bewahre ihn sicher auf, zum Beispiel im Passwortmanager.")
                .strong()
                .color(palette.warning),
        );
        ui.add_space(8.0);
        let clicks = generated.display.ui(ui);
        if clicks.save {
            let text = Zeroizing::new(generated.display.text().to_owned());
            self.save = Some(core.spawn(keyview::save_key_dialog(text)));
        }
        if let Some(path) = &self.saved_to {
            ui.label(
                RichText::new(format!("Gespeichert unter {}", path.display()))
                    .color(palette.success),
            );
        }
        ui.add_space(8.0);
        ui.checkbox(
            &mut self.acknowledged,
            "Ich habe den Schlüssel sicher aufbewahrt",
        );
    }

    fn confirm_generated(&mut self, core: &Core, svc: &Services) {
        let Some(generated) = self.generated.as_ref() else {
            return;
        };
        let key = generated.key.clone();
        let replace = (self.mode == KeyMode::NewReplacing).then(|| self.vaults.clone());
        self.finish(core, svc, key, replace);
    }
}

impl Default for Wizard {
    fn default() -> Self {
        Self::new()
    }
}

fn plural_devices(count: usize) -> String {
    if count == 1 {
        "1 Gerät".to_owned()
    } else {
        format!("{count} Geräten")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(id: &str, kind: &str) -> StorageRoot {
        StorageRoot {
            id: id.into(),
            name: id.into(),
            kind: kind.into(),
            quota: None,
        }
    }

    #[test]
    fn folders_are_cleaned_and_checked() {
        assert_eq!(validate_folder(" /ssh-connect/ ").unwrap(), "ssh-connect");
        assert_eq!(validate_folder("a/b").unwrap(), "a/b");
        for bad in ["", "  ", "..", "a/../b", "a//b", "a\\b", "x:y", "a/./b"] {
            assert!(validate_folder(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_personal_root_is_the_default() {
        let roots = [root("a", "project"), root("b", "personal")];
        assert_eq!(default_root(&roots), 1);
        assert_eq!(default_root(&[root("a", "files")]), 0);
        assert_eq!(default_root(&[]), 0);
    }

    #[test]
    fn device_names_are_never_empty() {
        assert!(!default_device_name().is_empty());
    }

    #[test]
    fn suggested_device_names_are_always_accepted() {
        assert_eq!(device_name_from("laptop\n").as_deref(), Some("laptop"));
        assert_eq!(device_name_from("Mac.local").as_deref(), Some("Mac"));
        assert_eq!(device_name_from("  "), None);
        assert_eq!(device_name_from(".local"), None);
        let long = device_name_from(&"ä".repeat(70)).unwrap();
        assert_eq!(long.chars().count(), MAX_DEVICE_NAME);
    }
}
