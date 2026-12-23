//! The smaller dialogs of the key page: passphrase, deletion, public key,
//! transfer to a host, use for a connection.

use egui::{Id, RichText, Ui};
use sc_sshdir::keys::Passphrase;

use super::secret::{self, Secret, new_problem};
use super::usage::Use;
use crate::gui::theme;
use crate::store::{Change, Store};

/// What a frame of a dialog did.
pub enum Event<T> {
    /// Nothing yet.
    Idle,
    /// The dialog was cancelled or closed.
    Cancel,
    /// The user confirmed.
    Submit(T),
}

/// A row of buttons with a confirming and a cancelling one.
fn buttons<T>(
    ui: &mut Ui,
    label: &str,
    enabled: bool,
    destructive: bool,
    make: impl FnOnce() -> Option<T>,
) -> Event<T> {
    let mut event = Event::Idle;
    ui.horizontal(|ui| {
        let clicked = ui
            .add_enabled_ui(enabled, |ui| {
                if destructive {
                    theme::danger(ui, label)
                } else {
                    theme::primary(ui, label)
                }
            })
            .inner
            .clicked();
        if clicked && let Some(value) = make() {
            event = Event::Submit(value);
        }
        if theme::quiet(ui, "Abbrechen").clicked() {
            event = Event::Cancel;
        }
    });
    event
}

fn dim(ui: &mut Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(text).color(theme::palette().text_dim)).wrap());
}

fn busy_row(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.spinner();
        dim(ui, text);
    });
}

// ---------------------------------------------------------------- passphrase

/// The dialog to set, change or remove a passphrase.
pub struct PassphraseForm {
    name: String,
    encrypted: bool,
    remove: bool,
    old: Secret,
    new: Secret,
    repeat: Secret,
}

/// What the passphrase dialog asks for.
pub struct PassphraseRequest {
    /// The key.
    pub name: String,
    /// The current passphrase, if the key has one.
    pub old: Option<Passphrase>,
    /// The new one; `None` removes the protection.
    pub new: Option<Passphrase>,
}

impl PassphraseForm {
    /// A form for `name`; `encrypted` tells whether it has a passphrase now.
    pub fn new(name: &str, encrypted: bool, remove: bool) -> Self {
        Self {
            name: name.to_owned(),
            encrypted,
            remove: remove && encrypted,
            old: Secret::default(),
            new: Secret::default(),
            repeat: Secret::default(),
        }
    }

    fn ids() -> [Id; 3] {
        [
            Id::unique("keys-pass-old"),
            Id::unique("keys-pass-new"),
            Id::unique("keys-pass-repeat"),
        ]
    }

    /// Wipes the buffers and what `egui` remembers of them.
    pub fn close(&mut self, ctx: &egui::Context) {
        self.wipe();
        for id in Self::ids() {
            secret::forget(ctx, id);
        }
    }

    fn wipe(&mut self) {
        self.old.clear();
        self.new.clear();
        self.repeat.clear();
    }

    fn problem(&self) -> Option<&'static str> {
        if self.encrypted && self.old.is_empty() {
            return Some("Bitte die aktuelle Passphrase eingeben.");
        }
        if self.remove {
            return None;
        }
        new_problem(&self.new, &self.repeat)
    }

    /// Draws the dialog. `busy` while the change runs, `error` is the last failure.
    pub fn ui(&mut self, ui: &mut Ui, busy: bool, error: Option<&str>) -> Event<PassphraseRequest> {
        let palette = theme::palette();
        let title = match (self.encrypted, self.remove) {
            (false, _) => "Passphrase setzen",
            (true, true) => "Passphrase entfernen",
            (true, false) => "Passphrase ändern",
        };
        theme::heading(ui, title);
        ui.label(RichText::new(&self.name).color(palette.text_dim));
        ui.add_space(8.0);
        let [old_id, new_id, repeat_id] = Self::ids();
        ui.add_enabled_ui(!busy, |ui| {
            if self.encrypted {
                ui.label("Aktuelle Passphrase");
                secret::field(ui, old_id, &mut self.old, "Aktuelle Passphrase");
                ui.add_space(6.0);
                ui.checkbox(&mut self.remove, "Passphrase entfernen");
            }
            if self.remove {
                ui.label(
                    RichText::new(
                        "Danach ist der Schlüssel ungeschützt: Wer die Datei bekommt, kann ihn benutzen.",
                    )
                    .color(palette.warning),
                );
            } else {
                ui.add_space(6.0);
                ui.label("Neue Passphrase");
                secret::field(ui, new_id, &mut self.new, "Neue Passphrase");
                secret::field(ui, repeat_id, &mut self.repeat, "Neue Passphrase wiederholen");
                if !self.new.is_empty()
                    && let Some(problem) = new_problem(&self.new, &self.repeat)
                {
                    ui.label(RichText::new(problem).color(palette.warning));
                }
            }
        });
        if let Some(error) = error {
            ui.add_space(6.0);
            ui.label(RichText::new(error).color(palette.error));
        }
        ui.add_space(12.0);
        let label = if self.remove {
            "Entfernen"
        } else {
            "Speichern"
        };
        let ready = self.problem().is_none() && !busy;
        let event = buttons(ui, label, ready, self.remove, || {
            Some(PassphraseRequest {
                name: self.name.clone(),
                old: self.encrypted.then(|| self.old.copy()),
                new: (!self.remove).then(|| self.new.copy()),
            })
        });
        if busy {
            busy_row(ui, "Der Schlüssel wird neu verschlüsselt …");
        }
        event
    }
}

// ------------------------------------------------------------------- delete

/// The confirmation before a key is deleted.
pub struct DeleteForm {
    name: String,
    hosts: Vec<Use>,
    purge: bool,
}

impl DeleteForm {
    /// A confirmation for `name`, which `hosts` still use.
    pub fn new(name: &str, hosts: Vec<Use>) -> Self {
        Self {
            name: name.to_owned(),
            hosts,
            purge: false,
        }
    }

    /// Draws the dialog; `backups` is where the copies are kept. A confirmed
    /// deletion returns whether the backups are to be deleted too.
    pub fn ui(&mut self, ui: &mut Ui, backups: &str, busy: bool) -> Event<(String, bool)> {
        let palette = theme::palette();
        theme::heading(ui, format!("Schlüssel „{}“ löschen?", self.name));
        ui.add_space(8.0);
        if self.hosts.is_empty() {
            dim(ui, "Kein Host verwendet den Schlüssel.");
        } else {
            theme::card().fill(palette.input).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Diese Hosts verwenden den Schlüssel noch:")
                        .color(palette.warning),
                );
                let names: Vec<String> = self
                    .hosts
                    .iter()
                    .map(|u| {
                        if u.by_default {
                            format!("{} (Standardname)", u.alias)
                        } else {
                            u.alias.clone()
                        }
                    })
                    .collect();
                ui.add(egui::Label::new(names.join(", ")).wrap());
                dim(
                    ui,
                    "Dort ist danach keine Anmeldung mit diesem Schlüssel mehr möglich.",
                );
            });
        }
        ui.add_space(8.0);
        ui.add(
            egui::Label::new(format!(
                "Beide Dateien (privat und öffentlich) werden gelöscht. Eine Sicherung bleibt 30 Tage im Datenordner der App erhalten: {backups}"
            ))
            .wrap(),
        );
        ui.add_space(6.0);
        ui.add_enabled(
            !busy,
            egui::Checkbox::new(
                &mut self.purge,
                "Sicherung nicht aufbewahren, sofort mitlöschen",
            ),
        );
        ui.add_space(12.0);
        let purge = self.purge;
        let event = buttons(ui, "Löschen", !busy, true, || {
            Some((self.name.clone(), purge))
        });
        if busy {
            busy_row(ui, "Wird gelöscht …");
        }
        event
    }
}

// ----------------------------------------------------------- public key text

/// Shows a public key.
pub struct PublicView {
    name: String,
    text: String,
}

impl PublicView {
    /// Shows `text`, the public key of `name`.
    pub fn new(name: &str, text: String) -> Self {
        Self {
            name: name.to_owned(),
            text,
        }
    }

    /// The text to copy.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Draws the dialog: `Submit` asks to copy, `Cancel` to close.
    pub fn ui(&self, ui: &mut Ui) -> Event<()> {
        let palette = theme::palette();
        theme::heading(ui, "Öffentlicher Schlüssel");
        ui.label(RichText::new(&self.name).color(palette.text_dim));
        ui.add_space(8.0);
        theme::card().fill(palette.input).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(RichText::new(&self.text).monospace().size(12.5))
                    .wrap()
                    .selectable(true),
            );
        });
        ui.add_space(6.0);
        dim(
            ui,
            "Diese Zeile gehört in die Datei ~/.ssh/authorized_keys des Servers.",
        );
        ui.add_space(12.0);
        let mut event = Event::Idle;
        ui.horizontal(|ui| {
            if theme::primary(ui, "Kopieren").clicked() {
                event = Event::Submit(());
            }
            if theme::quiet(ui, "Schließen").clicked() {
                event = Event::Cancel;
            }
        });
        event
    }
}

// -------------------------------------------------------------- host picking

/// A searchable list of host aliases.
#[derive(Default)]
pub struct HostPick {
    filter: String,
    /// The chosen alias.
    pub selected: Option<String>,
}

impl HostPick {
    /// Draws the list; returns whether the choice changed.
    fn ui(&mut self, ui: &mut Ui, aliases: &[String]) -> bool {
        if aliases.is_empty() {
            dim(
                ui,
                "Es gibt noch keine Hosts. Lege zuerst unter „Verbindungen“ einen an.",
            );
            return false;
        }
        let mut changed = false;
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .id(Id::unique("keys-host-filter"))
                .hint_text("Host suchen")
                .desired_width(f32::INFINITY),
        );
        let needle = self.filter.to_lowercase();
        let matches: Vec<&String> = aliases
            .iter()
            .filter(|alias| alias.to_lowercase().contains(&needle))
            .collect();
        egui::ScrollArea::vertical()
            .id_salt("keys-host-list")
            .max_height(170.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for alias in &matches {
                    let chosen = self.selected.as_ref() == Some(*alias);
                    if ui.selectable_label(chosen, alias.as_str()).clicked() {
                        self.selected = Some((*alias).clone());
                        changed = true;
                    }
                }
                if matches.is_empty() {
                    dim(ui, "Kein Host passt zur Suche.");
                }
            });
        changed
    }
}

/// All concrete host aliases, sorted.
pub fn aliases(store: &Store) -> Vec<String> {
    let mut names: Vec<String> = store.tree.hosts().into_iter().map(|h| h.alias).collect();
    names.sort();
    names.dedup();
    names
}

// ------------------------------------------------------------------- deploy

/// Choosing the host to copy a public key to.
pub struct DeployForm {
    name: String,
    pick: HostPick,
}

/// What the transfer dialog asks for.
pub struct DeployRequest {
    /// The key.
    pub name: String,
    /// The host alias.
    pub alias: String,
}

impl DeployForm {
    /// A form for the key `name`.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            pick: HostPick::default(),
        }
    }

    /// Draws the dialog.
    pub fn ui(&mut self, ui: &mut Ui, aliases: &[String], busy: bool) -> Event<DeployRequest> {
        theme::heading(ui, "Auf Host übertragen");
        ui.label(RichText::new(&self.name).color(theme::palette().text_dim));
        ui.add_space(8.0);
        ui.add(
            egui::Label::new(
                "Der öffentliche Schlüssel wird in ~/.ssh/authorized_keys des Hosts eingetragen. \
                 Dafür baut SSH eine Verbindung auf und fragt womöglich nach einem Passwort.",
            )
            .wrap(),
        );
        ui.add_space(8.0);
        ui.add_enabled_ui(!busy, |ui| {
            self.pick.ui(ui, aliases);
        });
        ui.add_space(12.0);
        let chosen = self.pick.selected.clone();
        let event = buttons(ui, "Übertragen", chosen.is_some() && !busy, false, || {
            chosen.clone().map(|alias| DeployRequest {
                name: self.name.clone(),
                alias,
            })
        });
        if busy {
            busy_row(
                ui,
                "Verbindung läuft, Rückfragen erscheinen in einem Fenster …",
            );
        }
        event
    }
}

// ---------------------------------------------------------------------- use

/// Choosing the host that gets `IdentityFile` for a key, with a preview.
pub struct UseForm {
    name: String,
    value: String,
    pick: HostPick,
    preview: Option<(String, Result<Change, String>)>,
}

impl UseForm {
    /// A form for the key `name`, which is written as `value`.
    pub fn new(name: &str, value: String) -> Self {
        Self {
            name: name.to_owned(),
            value,
            pick: HostPick::default(),
            preview: None,
        }
    }

    /// Forgets the preview; it was made for a state of the config that is gone.
    pub fn invalidate(&mut self) {
        self.preview = None;
    }

    fn prepare(&mut self, store: &Store) {
        let Some(alias) = self.pick.selected.clone() else {
            self.preview = None;
            return;
        };
        if self
            .preview
            .as_ref()
            .is_some_and(|(shown, _)| *shown == alias)
        {
            return;
        }
        let result = store
            .tree
            .hosts()
            .into_iter()
            .find(|host| host.alias == alias)
            .ok_or_else(|| "Der Host ist nicht mehr vorhanden.".to_owned())
            .and_then(|host| {
                store
                    .prepare(host.file, |doc| {
                        doc.set(
                            host.block,
                            "IdentityFile",
                            std::slice::from_ref(&self.value),
                        )
                    })
                    .map_err(|err| err.to_string())
            });
        self.preview = Some((alias, result));
    }

    /// Draws the dialog; a confirmed change is returned for the caller to commit.
    pub fn ui(&mut self, ui: &mut Ui, store: &Store, error: Option<&str>) -> Event<Change> {
        let palette = theme::palette();
        theme::heading(ui, "Für Verbindung verwenden");
        ui.label(RichText::new(&self.name).color(palette.text_dim));
        ui.add_space(8.0);
        ui.add(
            egui::Label::new(format!(
                "Der Host bekommt die Zeile „IdentityFile {}“ in seinem Eintrag.",
                self.value
            ))
            .wrap(),
        );
        ui.add_space(8.0);
        self.pick.ui(ui, &aliases(store));
        self.prepare(store);
        let mut ready = None;
        if let Some((alias, result)) = &self.preview {
            ui.add_space(8.0);
            match result {
                Err(err) => {
                    ui.add(egui::Label::new(RichText::new(err).color(palette.error)).wrap());
                }
                Ok(change) if change.is_noop() => {
                    dim(ui, format!("„{alias}“ verwendet diesen Schlüssel schon."));
                }
                Ok(change) => {
                    dim(ui, format!("Änderung in {}:", change.file()));
                    diff_box(ui, &change.diff());
                    ready = Some(change.clone());
                }
            }
        }
        if let Some(error) = error {
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(error).color(palette.error)).wrap());
        }
        ui.add_space(12.0);
        buttons(ui, "Übernehmen", ready.is_some(), false, || ready)
    }
}

/// A unified diff in a monospace box, colored by line kind.
fn diff_box(ui: &mut Ui, diff: &str) {
    let palette = theme::palette();
    theme::card().fill(palette.input).show(ui, |ui| {
        ui.set_width(ui.available_width());
        for line in diff
            .lines()
            .filter(|l| !l.starts_with("---") && !l.starts_with("+++"))
        {
            let color = match line.chars().next() {
                Some('+') => palette.success,
                Some('-') => palette.error,
                Some('@') => palette.text_dim,
                _ => palette.text,
            };
            ui.add(
                egui::Label::new(RichText::new(line).monospace().size(12.0).color(color))
                    .truncate(),
            );
        }
    });
}
