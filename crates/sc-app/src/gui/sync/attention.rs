//! What waits for a decision: conflicts, with side by side previews and the
//! ways to settle them, and deletions the brake has held back.

use egui::{RichText, TextEdit, Ui};
use sc_sshdir::keys::KeyInfo;
use sc_sync::ids::DeviceId;
use sc_sync::plan::{
    Conflict, DeletionChoice, HeldDeletion, HeldDirection, Preview, RemoteSide, Resolution,
};

use crate::gui::sync::preview::{self, Line, LineKind};
use crate::gui::sync::text::{self, DeviceNames};
use crate::gui::theme;

/// A conflict and the state of its form.
pub struct ConflictItem {
    /// The engine's description.
    pub conflict: Conflict,
    diff: Vec<Line>,
    keep_both: Option<KeepBoth>,
    /// A decision was sent; waiting for the next round.
    pub pending: bool,
}

struct KeepBoth {
    name: String,
    existing: Vec<String>,
}

impl ConflictItem {
    /// Prepares a conflict for display.
    pub fn new(conflict: Conflict) -> Self {
        let diff = match (
            conflict.local.as_ref().and_then(|p| p.text.as_deref()),
            conflict
                .remotes
                .first()
                .and_then(|r| r.preview.text.as_deref()),
        ) {
            (Some(local), Some(remote)) => preview::diff_lines(local, remote),
            _ => Vec::new(),
        };
        Self {
            conflict,
            diff,
            keep_both: None,
            pending: false,
        }
    }
}

/// Why "Beide behalten" is not possible, if it is not.
pub fn keep_both_blocked(conflict: &Conflict) -> Option<&'static str> {
    let mut distinct: Vec<&Preview> = Vec::new();
    for side in &conflict.remotes {
        if !distinct.contains(&&side.preview) {
            distinct.push(&side.preview);
        }
    }
    if distinct.len() > 1 {
        Some(
            "„Beide behalten“ geht nur bei zwei Versionen. Hier gibt es mehr: entscheide dich \
             zuerst für eine, die übrigen kannst du danach getrennt behandeln.",
        )
    } else if distinct.first().is_none_or(|preview| preview.deleted) {
        Some("Die andere Version ist eine Löschung, es gibt nichts unter neuem Namen zu behalten.")
    } else {
        None
    }
}

/// Button labels for held deletions: (carry out, undo).
pub fn held_labels(held: &[HeldDeletion]) -> (&'static str, &'static str) {
    let outgoing = held
        .iter()
        .any(|file| file.direction == HeldDirection::Outgoing);
    let incoming = held
        .iter()
        .any(|file| file.direction == HeldDirection::Incoming);
    match (outgoing, incoming) {
        (true, true) => (
            "Alle Löschungen ausführen",
            "Alle Löschungen rückgängig machen",
        ),
        (false, true) => ("Auch hier löschen", "Dateien behalten"),
        _ => (
            "Auch auf den anderen Rechnern löschen",
            "Dateien wiederherstellen",
        ),
    }
}

fn short_hash(preview: &Preview) -> String {
    preview.sha256.chars().take(16).collect()
}

fn side_ui(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    preview: Option<&Preview>,
    key_line: Option<String>,
) {
    let palette = theme::palette();
    ui.label(RichText::new(title).strong());
    let Some(preview) = preview else {
        ui.label(RichText::new("Gibt es hier nicht.").color(palette.text_dim));
        return;
    };
    if preview.deleted {
        ui.label(RichText::new("Gelöscht").color(palette.error));
        return;
    }
    match &preview.text {
        Some(content) => {
            let lines: Vec<Line> = content
                .lines()
                .take(40)
                .map(|line| Line {
                    kind: LineKind::Context,
                    text: line.to_owned(),
                })
                .collect();
            preview::show_lines(ui, id, &lines, 140.0);
        }
        None => {
            ui.label(
                RichText::new(
                    "Inhalt wird nicht angezeigt (Schlüssel, Binärdatei oder große Datei).",
                )
                .color(palette.text_dim),
            );
        }
    }
    if let Some(line) = key_line {
        ui.label(line);
    }
    ui.label(
        RichText::new(format!(
            "{} · Prüfsumme {}",
            text::size(preview.size),
            short_hash(preview)
        ))
        .size(12.0)
        .color(palette.text_dim),
    );
}

/// Type and fingerprint of the local private key at `path`, if it is one.
fn local_key_line(keys: &[KeyInfo], path: &str) -> Option<String> {
    let key = keys.iter().find(|key| key.name == path)?;
    let kind = key.algorithm.trim_start_matches("ssh-");
    Some(match &key.fingerprint_sha256 {
        Some(fingerprint) => format!("Schlüsseltyp {kind} · Fingerabdruck {fingerprint}"),
        None => format!("Schlüsseltyp {kind}"),
    })
}

fn remote_title(side: &RemoteSide, names: &DeviceNames) -> String {
    if side.device_name.is_empty() {
        format!("Version von „{}“", text::device_label(names, &side.device))
    } else {
        format!("Version von „{}“", side.device_name)
    }
}

/// Draws one conflict. Returns the decision if the user made one.
pub fn conflict_ui(
    ui: &mut Ui,
    item: &mut ConflictItem,
    names: &DeviceNames,
    keys: &[KeyInfo],
    list_paths: &dyn Fn() -> Vec<String>,
) -> Option<(String, Resolution)> {
    let palette = theme::palette();
    let mut decision = None;
    let path = item.conflict.path.clone();
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(&path).monospace().strong().size(15.0));
        ui.label(
            RichText::new(text::conflict_reason(&item.conflict.reason)).color(palette.text_dim),
        );
        if item.conflict.members.len() > 1 {
            ui.label(
                RichText::new(format!(
                    "Zusammen entschieden werden: {}",
                    item.conflict.members.join(", ")
                ))
                .size(12.0)
                .color(palette.text_dim),
            );
        }
        ui.add_space(8.0);
        let sides = 1 + item.conflict.remotes.len();
        ui.columns(sides.min(3), |columns| {
            side_ui(
                &mut columns[0],
                (&path, "local"),
                "Dieser Rechner",
                item.conflict.local.as_ref(),
                local_key_line(keys, &path),
            );
            for (index, side) in item.conflict.remotes.iter().take(2).enumerate() {
                side_ui(
                    &mut columns[index + 1],
                    (&path, "remote", index),
                    &remote_title(side, names),
                    Some(&side.preview),
                    None,
                );
            }
        });
        if item.conflict.remotes.len() > 2 {
            ui.label(
                RichText::new(format!(
                    "Außerdem gibt es {} weitere Versionen.",
                    item.conflict.remotes.len() - 2
                ))
                .color(palette.text_dim),
            );
        }
        if !item.diff.is_empty() {
            egui::CollapsingHeader::new("Unterschiede anzeigen")
                .id_salt((&path, "diff"))
                .show(ui, |ui| {
                    preview::show_lines(ui, (&path, "difflines"), &item.diff, 220.0);
                });
        }
        ui.add_space(8.0);
        if item.pending {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Entscheidung wird übernommen…");
            });
            return;
        }
        decision = buttons(ui, item, names, list_paths);
    });
    ui.add_space(8.0);
    decision
}

fn buttons(
    ui: &mut Ui,
    item: &mut ConflictItem,
    names: &DeviceNames,
    list_paths: &dyn Fn() -> Vec<String>,
) -> Option<(String, Resolution)> {
    let palette = theme::palette();
    let path = item.conflict.path.clone();
    let mut decision = None;
    ui.horizontal_wrapped(|ui| {
        if theme::primary(ui, "Lokale Version behalten").clicked() {
            decision = Some(Resolution::KeepLocal);
        }
        let mut seen: Vec<DeviceId> = Vec::new();
        for side in &item.conflict.remotes {
            if seen.contains(&side.device) {
                continue;
            }
            seen.push(side.device);
            let name = if side.device_name.is_empty() {
                text::device_label(names, &side.device)
            } else {
                side.device_name.clone()
            };
            if theme::quiet(ui, format!("Version von „{name}“ nehmen")).clicked() {
                decision = Some(Resolution::TakeRemote(side.device));
            }
        }
        let blocked = keep_both_blocked(&item.conflict);
        let both = ui.add_enabled(blocked.is_none(), egui::Button::new("Beide behalten…"));
        if both.clicked() && item.keep_both.is_none() {
            let other = item
                .conflict
                .remotes
                .first()
                .map(|side| {
                    if side.device_name.is_empty() {
                        text::device_label(names, &side.device)
                    } else {
                        side.device_name.clone()
                    }
                })
                .unwrap_or_default();
            item.keep_both = Some(KeepBoth {
                name: text::suggest_name(&path, &other),
                existing: list_paths(),
            });
        }
        if let Some(reason) = blocked {
            both.on_disabled_hover_text(reason);
        }
        if theme::quiet(ui, "Nur auf diesem Rechner").clicked() {
            decision = Some(Resolution::LocalOnly);
        }
    });
    if let Some(reason) = keep_both_blocked(&item.conflict) {
        ui.label(RichText::new(reason).size(12.0).color(palette.text_dim));
    }
    let mut close = false;
    if let Some(form) = &mut item.keep_both {
        ui.add_space(6.0);
        let label = ui.label("Die andere Version wird unter diesem neuen Namen gespeichert:");
        ui.add(TextEdit::singleline(&mut form.name).desired_width(f32::INFINITY))
            .labelled_by(label.id);
        let check = text::check_new_name(&form.name, &form.existing);
        if let Err(problem) = &check {
            ui.label(RichText::new(problem).color(palette.error));
        }
        ui.horizontal(|ui| {
            ui.add_enabled_ui(check.is_ok(), |ui| {
                if theme::primary(ui, "Beide behalten").clicked() {
                    decision = Some(Resolution::KeepBoth {
                        new_name: form.name.trim().to_owned(),
                    });
                }
            });
            if theme::quiet(ui, "Abbrechen").clicked() {
                close = true;
            }
        });
    }
    if close {
        item.keep_both = None;
    }
    decision.map(|resolution| {
        item.pending = true;
        item.keep_both = None;
        (path, resolution)
    })
}

/// Draws the held deletions. Returns the choice if the user made one.
pub fn held_ui(ui: &mut Ui, held: &[HeldDeletion]) -> Option<DeletionChoice> {
    let palette = theme::palette();
    let mut choice = None;
    let outgoing: Vec<&HeldDeletion> = held
        .iter()
        .filter(|file| file.direction == HeldDirection::Outgoing)
        .collect();
    let incoming: Vec<&HeldDeletion> = held
        .iter()
        .filter(|file| file.direction == HeldDirection::Incoming)
        .collect();
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::heading(ui, "Gehaltene Löschungen");
        ui.label(
            RichText::new(
                "Der Abgleich hat angehalten, weil auf einmal viele Dateien oder ein privater \
                 Schlüssel verschwunden sind. Das wirkt wie ein Versehen. Entscheide, was \
                 passieren soll.",
            )
            .color(palette.text_dim),
        );
        ui.add_space(6.0);
        if !outgoing.is_empty() {
            ui.label(
                RichText::new("Diese Dateien fehlen auf diesem Rechner. Sie würden auch auf den anderen Rechnern gelöscht:")
                    .strong(),
            );
            file_list(ui, &outgoing);
        }
        if !incoming.is_empty() {
            ui.label(
                RichText::new("Auf einem anderen Rechner wurden diese Dateien gelöscht. Sie würden auch hier gelöscht:")
                    .strong(),
            );
            file_list(ui, &incoming);
        }
        ui.add_space(8.0);
        let (apply, restore) = held_labels(held);
        ui.horizontal_wrapped(|ui| {
            if theme::primary(ui, restore).clicked() {
                choice = Some(DeletionChoice::Restore);
            }
            if theme::danger(ui, apply).clicked() {
                choice = Some(DeletionChoice::Apply);
            }
        });
    });
    ui.add_space(8.0);
    choice
}

fn file_list(ui: &mut Ui, files: &[&HeldDeletion]) {
    let palette = theme::palette();
    for file in files {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&file.path).monospace());
            if file.private_key {
                theme::chip(egui::Color32::from_rgba_unmultiplied(235, 100, 105, 50)).show(
                    ui,
                    |ui| {
                        ui.label(
                            RichText::new("privater Schlüssel")
                                .size(12.0)
                                .strong()
                                .color(palette.error),
                        );
                    },
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_sync::merge::ConflictReason;

    fn side(device: u8, sha: &str, deleted: bool) -> RemoteSide {
        RemoteSide {
            device: DeviceId::from_bytes([device; 16]),
            device_name: format!("D{device}"),
            preview: Preview {
                deleted,
                size: 1,
                sha256: sha.into(),
                text: None,
            },
        }
    }

    fn conflict(remotes: Vec<RemoteSide>) -> Conflict {
        Conflict {
            path: "id".into(),
            members: vec!["id".into()],
            reason: ConflictReason::PrivateKey,
            local: None,
            remotes,
        }
    }

    #[test]
    fn keep_both_needs_exactly_one_other_live_version() {
        assert!(keep_both_blocked(&conflict(vec![side(1, "a", false)])).is_none());
        // Two devices with the same content count as one version.
        assert!(
            keep_both_blocked(&conflict(vec![side(1, "a", false), side(2, "a", false)])).is_none()
        );
        let several = keep_both_blocked(&conflict(vec![side(1, "a", false), side(2, "b", false)]));
        assert!(several.unwrap().contains("mehr"));
        assert!(keep_both_blocked(&conflict(vec![side(1, "", true)])).is_some());
        assert!(keep_both_blocked(&conflict(vec![])).is_some());
    }

    #[test]
    fn held_buttons_follow_the_direction() {
        let file = |direction| HeldDeletion {
            path: "p".into(),
            direction,
            private_key: false,
        };
        let out = [file(HeldDirection::Outgoing)];
        let inc = [file(HeldDirection::Incoming)];
        let both = [file(HeldDirection::Outgoing), file(HeldDirection::Incoming)];
        assert_eq!(held_labels(&out).0, "Auch auf den anderen Rechnern löschen");
        assert_eq!(held_labels(&out).1, "Dateien wiederherstellen");
        assert_eq!(held_labels(&inc).0, "Auch hier löschen");
        assert_eq!(held_labels(&both).0, "Alle Löschungen ausführen");
    }

    #[test]
    fn text_conflicts_get_a_diff() {
        let mut c = conflict(vec![side(1, "a", false)]);
        c.local = Some(Preview {
            deleted: false,
            size: 2,
            sha256: "x".into(),
            text: Some("a\n".into()),
        });
        c.remotes[0].preview.text = Some("b\n".into());
        let item = ConflictItem::new(c);
        assert!(item.diff.iter().any(|l| l.kind == LineKind::Add));
    }
}
