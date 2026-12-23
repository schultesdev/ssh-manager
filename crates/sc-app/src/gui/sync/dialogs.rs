//! The dialogs of the page: approval of a plan, confirmations, and showing
//! a key.

use std::path::PathBuf;

use egui::{Modal, RichText, Ui};
use sc_sshdir::config::{Document, EditError};
use sc_sync::ids::DeviceId;
use sc_sync::key::SyncKey;
use sc_sync::plan::{DeletionChoice, HeldDeletion, HeldDirection};
use zeroize::Zeroizing;

use super::backend::{self, Op};
use super::keyview::{self, KeyDisplay};
use super::panels::{self, ApprovalClick};
use super::preview;
use super::{Act, SyncView};
use crate::core::Core;
use crate::gui::theme;
use crate::store::Change;
use crate::task::{self, Task};

/// An open dialog.
pub(super) enum Dialog {
    /// The plan in `Live::plan`.
    Approval,
    /// Second question before the held deletions are carried out.
    ConfirmDeletions,
    /// Remove the data of another device.
    RemoveDevice {
        /// Its id.
        id: DeviceId,
        /// Its name.
        name: String,
    },
    /// Explanation and question before switching to a new key.
    Rotate,
    /// Warning before the key is shown.
    ShowKeyWarning,
    /// A key is shown.
    Key(KeyDialog),
    /// Remove the account from this machine.
    RemoveAccount {
        /// Also delete this machine's data in the cloud.
        also_vault: bool,
    },
    /// Offer to add `IgnoreUnknown`.
    IgnoreUnknown(IgnoreUnknown),
}

/// A dialog that shows a key.
pub(super) struct KeyDialog {
    title: &'static str,
    intro: String,
    display: Option<KeyDisplay>,
    loading: Option<Task<Result<Option<SyncKey>, String>>>,
    ack_required: bool,
    ack: bool,
    save: Option<Task<Result<Option<PathBuf>, String>>>,
    saved_to: Option<PathBuf>,
    error: Option<String>,
}

impl KeyDialog {
    /// Shows `text` right away. `rotated` is the new key after a change,
    /// which must be confirmed as safely stored.
    pub(super) fn shown(text: String, rotated: bool) -> Self {
        Self {
            title: if rotated {
                "Neuer Sync-Schlüssel"
            } else {
                "Sync-Schlüssel"
            },
            intro: if rotated {
                "Der Schlüssel wurde gewechselt. Jeder andere Rechner braucht jetzt diesen \
                 neuen Schlüssel: Gib ihn dort ein, sobald „Schlüssel passt nicht“ erscheint."
                    .to_owned()
            } else {
                "Das ist der Schlüssel dieses Rechners.".to_owned()
            },
            display: Some(KeyDisplay::new(text)),
            loading: None,
            ack_required: rotated,
            ack: false,
            save: None,
            saved_to: None,
            error: None,
        }
    }

    fn loading(task: Task<Result<Option<SyncKey>, String>>) -> Self {
        Self {
            title: "Sync-Schlüssel",
            intro: "Wer diesen Schlüssel sieht, kann alle synchronisierten Dateien lesen, \
                    auch private SSH-Schlüssel."
                .to_owned(),
            display: None,
            loading: Some(task),
            ack_required: false,
            ack: false,
            save: None,
            saved_to: None,
            error: None,
        }
    }

    fn logic(&mut self) {
        if let Some(result) = task::take(&mut self.loading) {
            match result {
                Ok(Ok(Some(key))) => self.display = Some(KeyDisplay::new(key.to_text())),
                Ok(Ok(None)) => {
                    self.error = Some("Auf diesem Rechner ist kein Schlüssel hinterlegt.".into());
                }
                Ok(Err(err)) => self.error = Some(err),
                Err(err) => self.error = Some(err.to_string()),
            }
        }
        if let Some(result) = task::take(&mut self.save) {
            match result {
                Ok(Ok(Some(path))) => self.saved_to = Some(path),
                Ok(Ok(None)) => {}
                Ok(Err(err)) => self.error = Some(err),
                Err(err) => self.error = Some(err.to_string()),
            }
        }
    }
}

/// The prepared edit that adds `IgnoreUnknown`.
pub(super) struct IgnoreUnknown {
    path: String,
    keyword: String,
    change: Change,
}

/// Adds `keyword` to the `IgnoreUnknown` of the global section, or creates
/// the line. A keyword that is already listed is left alone.
pub fn add_ignore_unknown(doc: &mut Document, keyword: &str) -> Result<(), EditError> {
    let existing = doc
        .directives(0)
        .into_iter()
        .find(|directive| directive.keyword.eq_ignore_ascii_case("IgnoreUnknown"));
    match existing {
        Some(directive) => {
            let list = directive.args.join(",");
            if list
                .split(',')
                .any(|item| item.eq_ignore_ascii_case(keyword))
            {
                return Ok(());
            }
            doc.set_args(directive.index, &[format!("{list},{keyword}")])
        }
        None => doc
            .add(0, "IgnoreUnknown", &[keyword.to_owned()])
            .map(|_| ()),
    }
}

impl IgnoreUnknown {
    /// Prepares the edit of `path` (relative to `~/.ssh`).
    pub(super) fn prepare(core: &Core, path: &str, keyword: &str) -> Result<Self, String> {
        let change = core
            .store
            .prepare_path(path, |doc| add_ignore_unknown(doc, keyword))
            .map_err(|err| err.to_string())?;
        if change.is_noop() {
            return Err(format!(
                "{keyword} steht in {path} schon unter IgnoreUnknown."
            ));
        }
        Ok(Self {
            path: path.to_owned(),
            keyword: keyword.to_owned(),
            change,
        })
    }
}

fn modal<R>(ctx: &egui::Context, key: &str, width: f32, add: impl FnOnce(&mut Ui) -> R) -> bool {
    let response = Modal::new(egui::Id::unique(("sync-dialog", key))).show(ctx, |ui| {
        ui.set_width(width);
        add(ui)
    });
    response.should_close()
}

fn heading(ui: &mut Ui, text: impl Into<RichText>) {
    theme::heading(ui, text);
    ui.add_space(6.0);
}

fn paragraph(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(text).wrap());
    ui.add_space(4.0);
}

impl SyncView {
    /// Draws the open dialog; returns requests for the page.
    pub(super) fn dialogs(&mut self, core: &mut Core, ctx: &egui::Context) -> Vec<Act> {
        let mut acts = Vec::new();
        let Some(dialog) = self.dialog.take() else {
            return acts;
        };
        let keep = match dialog {
            Dialog::Approval => self.approval_dialog(core, ctx),
            Dialog::ConfirmDeletions if self.live.held.is_empty() => None,
            // What is asked about is what is held now, so nothing that
            // appeared meanwhile is deleted unseen.
            Dialog::ConfirmDeletions => confirm_deletions(ctx, self.live.held.clone(), &mut acts),
            Dialog::RemoveDevice { id, name } => self.remove_device(core, ctx, id, name),
            Dialog::Rotate => self.rotate_dialog(core, ctx),
            Dialog::ShowKeyWarning => self.show_key_warning(core, ctx),
            Dialog::Key(key) => key_dialog(core, ctx, key),
            Dialog::RemoveAccount { also_vault } => {
                self.remove_account_dialog(core, ctx, also_vault)
            }
            Dialog::IgnoreUnknown(change) => ignore_unknown(core, ctx, change, &mut acts),
        };
        if self.dialog.is_none() {
            self.dialog = keep;
        }
        acts
    }

    fn approval_dialog(&mut self, core: &mut Core, ctx: &egui::Context) -> Option<Dialog> {
        self.live.plan.as_ref()?;
        let mut click = None;
        let closed = modal(ctx, "approval", 700.0, |ui| {
            heading(ui, "Erster Abgleich prüfen");
            ui.add_space(6.0);
            click = panels::approval_card(
                ui,
                self.live.plan.as_ref(),
                &self.live.names,
                self.live.run,
                self.live.error.as_ref(),
                false,
            );
        });
        match click {
            Some(ApprovalClick::Approve(generation)) => {
                self.approve(core, generation);
                return self.dialog.take();
            }
            Some(ApprovalClick::Decline) => {
                self.decline();
                return None;
            }
            None => {}
        }
        if closed {
            self.decline();
            return None;
        }
        Some(Dialog::Approval)
    }

    fn remove_device(
        &mut self,
        core: &mut Core,
        ctx: &egui::Context,
        id: DeviceId,
        name: String,
    ) -> Option<Dialog> {
        let (mut confirm, mut cancel) = (false, false);
        let closed = modal(ctx, "remove-device", 460.0, |ui| {
            heading(ui, format!("Daten von „{name}“ entfernen?"));
            paragraph(
                ui,
                "Der Stand dieses Geräts wird aus der Cloud gelöscht. Seine Dateien bleiben \
                 dort, wo sie sind.",
            );
            paragraph(
                ui,
                "Läuft auf dem Gerät noch SSH-Connect, lädt es seinen Stand beim nächsten \
                 Abgleich wieder hoch und taucht erneut auf. Ist das Gerät verloren oder \
                 gestohlen, reicht Entfernen nicht: Wer es hat, kann den Sync-Schlüssel \
                 noch lesen. Dann brauchst du „Schlüssel wechseln“.",
            );
            ui.horizontal(|ui| {
                confirm = theme::danger(ui, "Daten entfernen").clicked();
                cancel = theme::quiet(ui, "Abbrechen").clicked();
            });
        });
        if confirm {
            self.maintain(core, Op::RemoveDevice(id));
            return None;
        }
        if cancel || closed {
            return None;
        }
        Some(Dialog::RemoveDevice { id, name })
    }

    fn rotate_dialog(&mut self, core: &mut Core, ctx: &egui::Context) -> Option<Dialog> {
        let (mut confirm, mut cancel) = (false, false);
        let closed = modal(ctx, "rotate", 520.0, |ui| {
            heading(ui, "Schlüssel wechseln?");
            paragraph(
                ui,
                "Es wird ein neuer Sync-Schlüssel erzeugt. Die Daten aller anderen Rechner in \
                 der Cloud werden gelöscht, weil sie mit dem alten Schlüssel verschlüsselt \
                 sind. Jeder andere Rechner meldet danach „Schlüssel passt nicht“ und braucht \
                 den neuen Schlüssel.",
            );
            paragraph(
                ui,
                "Das ist der richtige Schritt, wenn ein Rechner verloren ging oder gestohlen \
                 wurde. Wer ihn hat, besitzt aber weiterhin Kopien deiner SSH-Schlüssel: Ersetze \
                 diese auf den Servern durch neue (neue Schlüssel erzeugen, die alten \
                 öffentlichen Schlüssel aus authorized_keys entfernen).",
            );
            ui.horizontal(|ui| {
                confirm = theme::danger(ui, "Neuen Schlüssel erzeugen").clicked();
                cancel = theme::quiet(ui, "Abbrechen").clicked();
            });
        });
        if confirm {
            self.maintain(core, Op::Rotate);
            return None;
        }
        if cancel || closed {
            return None;
        }
        Some(Dialog::Rotate)
    }

    fn show_key_warning(&mut self, core: &mut Core, ctx: &egui::Context) -> Option<Dialog> {
        let (mut show, mut cancel) = (false, false);
        let closed = modal(ctx, "show-key-warning", 460.0, |ui| {
            heading(ui, "Sync-Schlüssel anzeigen?");
            paragraph(
                ui,
                "Wer diesen Schlüssel sieht, kann alle synchronisierten SSH-Dateien lesen, \
                 auch deine privaten Schlüssel. Zeige ihn nur an, wenn niemand mitsehen kann, \
                 und gib ihn nie über unsichere Wege weiter.",
            );
            ui.horizontal(|ui| {
                show = theme::primary(ui, "Schlüssel anzeigen").clicked();
                cancel = theme::quiet(ui, "Abbrechen").clicked();
            });
        });
        if show {
            let account_id = core.settings.sync.as_ref()?.id.clone();
            let cloud = self.options.cloud.clone();
            let task = core.spawn(async move {
                backend::load_key(&cloud, &account_id)
                    .await
                    .map_err(|err| err.to_string())
            });
            return Some(Dialog::Key(KeyDialog::loading(task)));
        }
        if cancel || closed {
            return None;
        }
        Some(Dialog::ShowKeyWarning)
    }

    fn remove_account_dialog(
        &mut self,
        core: &mut Core,
        ctx: &egui::Context,
        mut also_vault: bool,
    ) -> Option<Dialog> {
        let (mut confirm, mut cancel) = (false, false);
        let closed = modal(ctx, "remove-account", 520.0, |ui| {
            heading(ui, "Sync-Konto von diesem Rechner entfernen?");
            paragraph(
                ui,
                "Der Sync-Schlüssel und die Anmeldung werden aus dem Schlüsselbund dieses \
                 Rechners gelöscht, der Sync hört hier auf. Deine Dateien in ~/.ssh bleiben \
                 unverändert.",
            );
            ui.label(
                RichText::new(
                    "Hast du den Schlüssel sonst nirgends (anderer Rechner, Passwortmanager), \
                     kannst du die Daten in der Cloud danach nicht mehr entschlüsseln.",
                )
                .color(theme::palette().warning),
            );
            ui.add_space(6.0);
            ui.radio_value(&mut also_vault, false, "Daten in der Cloud behalten");
            ui.radio_value(
                &mut also_vault,
                true,
                "Auch den Stand dieses Rechners in der Cloud löschen",
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                confirm = theme::danger(ui, "Konto entfernen").clicked();
                cancel = theme::quiet(ui, "Abbrechen").clicked();
            });
        });
        if confirm {
            self.remove_account(core, also_vault);
            return None;
        }
        if cancel || closed {
            return None;
        }
        Some(Dialog::RemoveAccount { also_vault })
    }
}

fn confirm_deletions(
    ctx: &egui::Context,
    files: Vec<HeldDeletion>,
    acts: &mut Vec<Act>,
) -> Option<Dialog> {
    let (mut confirm, mut cancel) = (false, false);
    let outgoing = files
        .iter()
        .any(|file| file.direction == HeldDirection::Outgoing);
    let closed = modal(ctx, "confirm-deletions", 520.0, |ui| {
        heading(ui, "Diese Dateien wirklich löschen?");
        if outgoing {
            paragraph(
                ui,
                "Die Dateien fehlen auf diesem Rechner. Sie werden nun auch auf allen anderen \
                 Rechnern gelöscht.",
            );
        } else {
            paragraph(
                ui,
                "Die Dateien wurden anderswo gelöscht und werden nun auch hier gelöscht.",
            );
        }
        egui::ScrollArea::vertical()
            .max_height(200.0)
            .show(ui, |ui| {
                for file in &files {
                    let text = if file.private_key {
                        format!("{} (privater Schlüssel)", file.path)
                    } else {
                        file.path.clone()
                    };
                    ui.label(RichText::new(text).monospace());
                }
            });
        ui.add_space(4.0);
        paragraph(
            ui,
            "Eine Sicherung der gelöschten Dateien bleibt 30 Tage im Datenordner der App.",
        );
        ui.horizontal(|ui| {
            confirm = theme::danger(ui, "Ja, löschen").clicked();
            cancel = theme::quiet(ui, "Abbrechen").clicked();
        });
    });
    if confirm {
        acts.push(Act::Deletions(DeletionChoice::Apply));
        return None;
    }
    if cancel || closed {
        return None;
    }
    Some(Dialog::ConfirmDeletions)
}

fn key_dialog(core: &Core, ctx: &egui::Context, mut key: KeyDialog) -> Option<Dialog> {
    key.logic();
    let mut close = false;
    let mut save = false;
    let closed = modal(ctx, "key", 620.0, |ui| {
        heading(ui, key.title);
        paragraph(ui, &key.intro);
        if let Some(error) = &key.error {
            ui.label(RichText::new(error).color(theme::palette().error));
        }
        match &key.display {
            Some(display) => {
                save = display.ui(ui).save;
                if let Some(path) = &key.saved_to {
                    ui.label(
                        RichText::new(format!("Gespeichert unter {}", path.display()))
                            .color(theme::palette().success),
                    );
                }
            }
            None if key.loading.is_some() => {
                ui.spinner();
            }
            None => {}
        }
        ui.add_space(8.0);
        if key.ack_required {
            ui.checkbox(&mut key.ack, "Ich habe den Schlüssel sicher aufbewahrt");
        }
        ui.add_enabled_ui(!key.ack_required || key.ack, |ui| {
            close = theme::primary(ui, "Schließen").clicked();
        });
    });
    if save && let Some(display) = &key.display {
        let text = Zeroizing::new(display.text().to_owned());
        key.save = Some(core.spawn(keyview::save_key_dialog(text)));
    }
    if close || (closed && !key.ack_required) {
        return None;
    }
    Some(Dialog::Key(key))
}

fn ignore_unknown(
    core: &mut Core,
    ctx: &egui::Context,
    dialog: IgnoreUnknown,
    acts: &mut Vec<Act>,
) -> Option<Dialog> {
    let (mut confirm, mut cancel) = (false, false);
    let lines = preview::parse_unified(&dialog.change.diff());
    let closed = modal(ctx, "ignore-unknown", 560.0, |ui| {
        theme::heading(
            ui,
            format!("„{}“ in {} erlauben?", dialog.keyword, dialog.path),
        );
        paragraph(
            ui,
            "Die Option kennt OpenSSH nur auf manchen Systemen. Mit einer IgnoreUnknown-Zeile \
             ignoriert es sie dort, statt jeden ssh-Aufruf abzubrechen. So sieht die Änderung \
             aus:",
        );
        preview::show_lines(ui, "ignore-unknown-diff", &lines, 160.0);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            confirm = theme::primary(ui, "Zeile hinzufügen").clicked();
            cancel = theme::quiet(ui, "Abbrechen").clicked();
        });
    });
    if confirm {
        match core.store.commit(&dialog.change, "Sync: IgnoreUnknown") {
            Ok(()) => {
                core.success("IgnoreUnknown wurde hinzugefügt.");
                acts.push(Act::SyncNow);
            }
            Err(err) => core.error(err.to_string()),
        }
        return None;
    }
    if cancel || closed {
        return None;
    }
    Some(Dialog::IgnoreUnknown(dialog))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(text: &str) -> String {
        let mut doc = Document::parse(text.as_bytes());
        add_ignore_unknown(&mut doc, "UseKeychain").unwrap();
        String::from_utf8(doc.to_bytes()).unwrap()
    }

    #[test]
    fn ignore_unknown_is_added_at_the_top() {
        assert_eq!(
            edit("Host a\n  UseKeychain yes\n"),
            "IgnoreUnknown UseKeychain\n\nHost a\n  UseKeychain yes\n"
        );
        assert_eq!(edit(""), "IgnoreUnknown UseKeychain\n");
    }

    #[test]
    fn an_existing_list_is_extended_once() {
        let once = edit("IgnoreUnknown Foo\nHost a\n");
        assert_eq!(once, "IgnoreUnknown Foo,UseKeychain\nHost a\n");
        assert_eq!(edit(&once), once);
        assert_eq!(
            edit("IgnoreUnknown usekeychain\n"),
            "IgnoreUnknown usekeychain\n"
        );
    }

    #[test]
    fn the_diff_is_what_the_user_sees() {
        let diff = sc_sshdir::files::diff_text("Host a\n", "IgnoreUnknown UseKeychain\n\nHost a\n");
        assert!(diff.contains("+IgnoreUnknown UseKeychain"));
    }
}
