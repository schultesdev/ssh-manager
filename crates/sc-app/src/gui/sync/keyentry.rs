//! The form for typing in an existing sync key, or reading it from a file,
//! and checking it against the vaults in the cloud.

use std::sync::Arc;

use egui::{RichText, TextEdit, Ui};
use oc_storage::RemoteStorage;
use sc_sync::key::SyncKey;
use zeroize::{Zeroize, Zeroizing};

use crate::core::Core;
use crate::gui::sync::backend::{self, KeyCheck};
use crate::gui::sync::keyview;
use crate::gui::theme;
use crate::messages::Message;
use crate::task::{self, Task};

type Checked = Result<KeyCheck, String>;
type FromFile = Result<Option<Zeroizing<String>>, String>;

/// Where the vaults to check against are.
#[derive(Clone)]
pub struct Target {
    /// The provider of the account.
    pub provider: Arc<backend::SharedProvider>,
    /// The storage root.
    pub root_id: String,
    /// The folder.
    pub folder: String,
}

/// Input, file dialog and check of one key entry.
pub struct KeyEntry {
    input: String,
    reveal: bool,
    error: Option<String>,
    check: Option<Task<Checked>>,
    checking: Option<SyncKey>,
    file: Option<Task<FromFile>>,
    accepted: Option<SyncKey>,
    id: egui::Id,
}

impl Drop for KeyEntry {
    fn drop(&mut self) {
        self.input.zeroize();
    }
}

impl KeyEntry {
    /// An empty form; `salt` keeps the text field apart from other forms.
    pub fn new(salt: &'static str) -> Self {
        Self {
            input: String::new(),
            reveal: false,
            error: None,
            check: None,
            checking: None,
            file: None,
            accepted: None,
            id: egui::Id::unique(("sync-key-entry", salt)),
        }
    }

    /// A key that passed the check; the form is empty afterwards.
    pub fn take_accepted(&mut self) -> Option<SyncKey> {
        self.accepted.take()
    }

    /// Whether a check or the file dialog is running.
    pub fn busy(&self) -> bool {
        self.check.is_some() || self.file.is_some()
    }

    /// Forgets everything typed, including the text field's undo history.
    pub fn clear(&mut self, ctx: &egui::Context) {
        self.input.zeroize();
        self.input.clear();
        self.checking = None;
        self.check = None;
        self.accepted = None;
        self.error = None;
        ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(self.id));
    }

    /// Collects finished work.
    pub fn logic(&mut self, ctx: &egui::Context) {
        if let Some(result) = task::take(&mut self.file) {
            match result {
                Ok(Ok(Some(text))) => {
                    self.input.zeroize();
                    self.input = text.to_string();
                    self.error = None;
                }
                Ok(Ok(None)) => {}
                Ok(Err(err)) => self.error = Some(err),
                Err(err) => self.error = Some(err.to_string()),
            }
        }
        if let Some(result) = task::take(&mut self.check) {
            let key = self.checking.take();
            match (result, key) {
                (Ok(Ok(KeyCheck::Matches(_))), Some(key)) => {
                    self.clear(ctx);
                    self.accepted = Some(key);
                }
                (Ok(Ok(KeyCheck::WrongKey)), _) => {
                    self.error = Some(
                        "Dieser Schlüssel passt nicht zu den Daten in der Cloud. Prüfe, ob er \
                         vom richtigen Rechner stammt und ob der Schlüssel seitdem gewechselt \
                         wurde."
                            .into(),
                    );
                }
                (Ok(Ok(KeyCheck::Empty)), _) => {
                    self.error = Some(
                        "Im Ordner liegen keine Daten, zu denen ein Schlüssel passen könnte."
                            .into(),
                    );
                }
                (Ok(Ok(KeyCheck::Unreadable(reason))), _) => {
                    self.error = Some(format!(
                        "Die Daten in der Cloud lassen sich nicht lesen ({reason})."
                    ));
                }
                (Ok(Err(err)), _) => self.error = Some(err),
                (Err(err), _) => self.error = Some(err.to_string()),
                (Ok(Ok(KeyCheck::Matches(_))), None) => {}
            }
        }
    }

    /// Draws the form. Returns whether the check was started this frame.
    pub fn ui(&mut self, core: &Core, ui: &mut Ui, target: &Target) {
        let palette = theme::palette();
        let busy = self.busy();
        let label = ui.label("Sync-Schlüssel");
        ui.horizontal(|ui| {
            let edit = TextEdit::singleline(&mut self.input)
                .id(self.id)
                .password(!self.reveal)
                .hint_text("SC1-…")
                .desired_width(ui.available_width() - 120.0);
            ui.add_enabled(!busy, edit).labelled_by(label.id);
            ui.checkbox(&mut self.reveal, "Anzeigen");
        });
        if let Some(error) = &self.error {
            ui.add_space(4.0);
            ui.label(RichText::new(error).color(palette.error));
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let can_check = !busy && !self.input.trim().is_empty();
            if ui
                .add_enabled(!busy, egui::Button::new("Aus Datei lesen…"))
                .clicked()
            {
                self.file = Some(core.spawn(keyview::open_key_dialog()));
            }
            ui.add_enabled_ui(can_check, |ui| {
                if theme::primary(ui, "Schlüssel prüfen").clicked() {
                    self.start_check(core, target);
                }
            });
            if busy {
                ui.spinner();
                ui.label(RichText::new("Wird geprüft…").color(palette.text_dim));
            }
        });
    }

    fn start_check(&mut self, core: &Core, target: &Target) {
        let key = match SyncKey::parse(&self.input) {
            Ok(key) => key,
            Err(err) => {
                self.error = Some(err.message());
                return;
            }
        };
        self.error = None;
        self.checking = Some(key.clone());
        let target = target.clone();
        self.check = Some(core.spawn(async move {
            let storage: Arc<dyn RemoteStorage> = target
                .provider
                .storage(&target.root_id)
                .await
                .map_err(|err| err.message())?;
            backend::check_key(storage, &target.folder, key).await
        }));
    }
}
