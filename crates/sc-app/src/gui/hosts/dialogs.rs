//! The dialogs on top of the page: preview, discard, `Match exec`, output.

use egui::{Id, Modal, RichText, ScrollArea, Ui};

use super::{Cmd, Dialog, HostsView, Pending, RawEdit, Then};
use crate::core::Core;
use crate::gui::theme;

/// What the user decided in a dialog.
enum Outcome {
    Open,
    Confirm,
    Cancel,
}

impl HostsView {
    /// Draws the open dialog, if any, and acts on the answer.
    pub(super) fn dialogs_ui(
        &mut self,
        core: &mut Core,
        ctx: &egui::Context,
        _cmds: &mut Vec<Cmd>,
    ) {
        let outcome = match &self.dialog {
            Dialog::None => return,
            Dialog::Review(pending) => review(ctx, pending),
            Dialog::Discard(_) => confirm(
                ctx,
                "hosts_discard",
                "Änderungen verwerfen?",
                "Deine Eingaben sind noch nicht gespeichert und gehen verloren.",
                "Verwerfen",
                true,
            ),
            Dialog::MatchExec(_) => confirm(
                ctx,
                "hosts_match_exec",
                "Match exec in der Konfiguration",
                "Die Konfiguration enthält „Match exec“. ssh -G führt diese Befehle \
                 auf diesem Rechner aus. Nur fortfahren, wenn du ihnen vertraust.",
                "Trotzdem ausführen",
                false,
            ),
            Dialog::Output { alias, text } => output(ctx, alias, text),
        };
        match (outcome, std::mem::take(&mut self.dialog)) {
            (Outcome::Open, dialog) => self.dialog = dialog,
            (Outcome::Cancel, _) => {}
            (Outcome::Confirm, Dialog::Review(pending)) => self.commit(core, pending),
            (Outcome::Confirm, Dialog::Discard(Then::Open(open))) => self.open(core, open),
            (Outcome::Confirm, Dialog::Discard(Then::Tab(tab))) => {
                if let Some(editor) = &mut self.editor {
                    editor.raw = RawEdit::of(editor.raw.base.clone());
                    editor.tab = tab;
                }
            }
            (Outcome::Confirm, Dialog::MatchExec(alias)) => self.spawn_ssh_g(core, alias),
            (Outcome::Confirm, _) => {}
        }
    }
}

/// A question with two buttons.
fn confirm(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    text: &str,
    yes: &str,
    danger: bool,
) -> Outcome {
    let mut outcome = Outcome::Open;
    let modal = Modal::new(Id::unique(id)).show(ctx, |ui| {
        ui.set_width(420.0);
        theme::heading(ui, title);
        ui.add_space(6.0);
        ui.add(egui::Label::new(text).wrap());
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let clicked = if danger {
                theme::danger(ui, yes).clicked()
            } else {
                theme::primary(ui, yes).clicked()
            };
            if clicked {
                outcome = Outcome::Confirm;
            }
            if theme::quiet(ui, "Abbrechen").clicked() {
                outcome = Outcome::Cancel;
            }
        });
    });
    if modal.should_close() {
        outcome = Outcome::Cancel;
    }
    outcome
}

/// The preview of a change with its diff.
fn review(ctx: &egui::Context, pending: &Pending) -> Outcome {
    let palette = theme::palette();
    let mut outcome = Outcome::Open;
    let modal = Modal::new(Id::unique("hosts_review")).show(ctx, |ui| {
        ui.set_width(620.0);
        theme::heading(ui, &pending.title);
        ui.add_space(6.0);
        for note in &pending.notes {
            ui.add(egui::Label::new(RichText::new(note).color(palette.warning)).wrap());
        }
        if !pending.meta.is_empty() {
            ui.label(
                RichText::new(
                    "Einordnung und Tunnel-Profile in ssh-connect.yaml werden angepasst.",
                )
                .color(palette.text_dim),
            );
        }
        ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            for change in &pending.changes {
                if change.is_noop() {
                    continue;
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("Datei: {}", change.file()))
                        .strong()
                        .color(palette.text_dim),
                );
                diff_view(ui, &change.diff());
            }
        });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let clicked = if pending.danger {
                theme::danger(ui, &pending.confirm).clicked()
            } else {
                theme::primary(ui, &pending.confirm).clicked()
            };
            if clicked {
                outcome = Outcome::Confirm;
            }
            if theme::quiet(ui, "Abbrechen").clicked() {
                outcome = Outcome::Cancel;
            }
        });
    });
    if modal.should_close() {
        outcome = Outcome::Cancel;
    }
    outcome
}

/// Colour of a line of a unified diff.
fn diff_color(line: &str) -> egui::Color32 {
    let palette = theme::palette();
    if line.starts_with("+++") || line.starts_with("---") {
        palette.text_dim
    } else if line.starts_with('+') {
        palette.success
    } else if line.starts_with('-') {
        palette.error
    } else if line.starts_with("@@") {
        palette.accent
    } else {
        palette.text_dim
    }
}

/// The coloured diff, one monospace line per line.
fn diff_view(ui: &mut Ui, diff: &str) {
    let palette = theme::palette();
    egui::Frame::NONE
        .fill(palette.input)
        .corner_radius(6)
        .inner_margin(8)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 1.0;
            for line in diff.lines() {
                ui.add(
                    egui::Label::new(RichText::new(line).monospace().color(diff_color(line)))
                        .extend(),
                );
            }
        });
}

/// The output of `ssh -G`.
fn output(ctx: &egui::Context, alias: &str, text: &str) -> Outcome {
    let mut outcome = Outcome::Open;
    let modal = Modal::new(Id::unique("hosts_ssh_g")).show(ctx, |ui| {
        ui.set_width(560.0);
        theme::heading(ui, format!("Effektive Einstellungen für „{alias}“"));
        ui.add_space(6.0);
        ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).monospace()).extend());
        });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if theme::primary(ui, "Schließen").clicked() {
                outcome = Outcome::Cancel;
            }
            if theme::quiet(ui, "Kopieren").clicked() {
                ui.ctx().copy_text(text.to_owned());
            }
        });
    });
    if modal.should_close() {
        outcome = Outcome::Cancel;
    }
    outcome
}
