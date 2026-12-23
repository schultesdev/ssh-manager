//! Previews of changed files for the approval and the conflicts: line
//! diffs, text excerpts, and the rule that the content of private keys is
//! never shown.

use std::path::Path;

use egui::{RichText, ScrollArea, Ui};
use sc_sshdir::files::diff_text;
use sc_sync::content::{is_private_key, is_text};
use sc_sync::plan::{Change, ChangeKind, Plan, Preview};

use crate::gui::sync::text;
use crate::gui::theme;

/// Most lines of one preview; the rest is summarized.
const MAX_LINES: usize = 60;

/// Largest local file that is shown.
const MAX_BYTES: usize = 64 * 1024;

/// What a line of a preview is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// Added or new.
    Add,
    /// Removed.
    Remove,
    /// Unchanged context.
    Context,
    /// Position marker or summary.
    Marker,
}

/// One line of a preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Its role.
    pub kind: LineKind,
    /// The text without prefix.
    pub text: String,
}

/// The content of a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// Text or diff lines.
    Lines(Vec<Line>),
    /// Content that is not shown, and why.
    Hidden(&'static str),
    /// Nothing to show (a deletion).
    Nothing,
}

/// One file of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The path.
    pub path: String,
    /// What happens to it.
    pub kind: ChangeKind,
    /// Size of the new content.
    pub size: u64,
    /// The preview.
    pub body: Body,
}

/// A plan prepared for display.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanView {
    /// Files that are uploaded.
    pub uploads: Vec<Row>,
    /// Files written here.
    pub incoming: Vec<Row>,
    /// Files deleted here.
    pub deletions: Vec<Row>,
}

const KEY_HIDDEN: &str = "Inhalt wird nicht angezeigt (Schlüssel oder Binärdatei)";
const TOO_BIG: &str = "Inhalt wird nicht angezeigt (zu groß)";

fn limit(mut lines: Vec<Line>) -> Vec<Line> {
    if lines.len() > MAX_LINES {
        let rest = lines.len() - MAX_LINES;
        lines.truncate(MAX_LINES);
        lines.push(Line {
            kind: LineKind::Marker,
            text: format!("… {rest} weitere Zeilen"),
        });
    }
    lines
}

/// The lines of a unified diff of `old` and `new` without its file header.
pub fn diff_lines(old: &str, new: &str) -> Vec<Line> {
    parse_unified(&diff_text(old, new))
}

/// The lines of a unified diff without its file header.
pub fn parse_unified(diff: &str) -> Vec<Line> {
    let lines = diff
        .lines()
        .filter(|line| !line.starts_with("--- ") && !line.starts_with("+++ "))
        .map(|line| {
            let (kind, text) = match line.chars().next() {
                Some('+') => (LineKind::Add, &line[1..]),
                Some('-') => (LineKind::Remove, &line[1..]),
                Some('@') => (LineKind::Marker, line),
                Some(' ') => (LineKind::Context, &line[1..]),
                _ => (LineKind::Context, line),
            };
            Line {
                kind,
                text: text.to_owned(),
            }
        })
        .collect();
    limit(lines)
}

/// All lines of a text as added lines.
pub fn text_lines(content: &str) -> Vec<Line> {
    limit(
        content
            .lines()
            .map(|line| Line {
                kind: LineKind::Add,
                text: line.to_owned(),
            })
            .collect(),
    )
}

/// The preview of a file that is uploaded; `local` is its content.
pub fn upload_row(change: &Change, local: Option<&[u8]>) -> Row {
    let body = match (change.kind, local) {
        (ChangeKind::Deleted, _) => Body::Nothing,
        (_, Some(bytes)) if bytes.len() > MAX_BYTES => Body::Hidden(TOO_BIG),
        (_, Some(bytes)) if is_text(bytes) && !is_private_key(bytes) => {
            Body::Lines(text_lines(&String::from_utf8_lossy(bytes)))
        }
        _ => Body::Hidden(KEY_HIDDEN),
    };
    Row {
        path: change.path.clone(),
        kind: change.kind,
        size: change.size,
        body,
    }
}

/// The preview of a file that is written here: a diff against the current
/// local content, or the text for a new file.
pub fn incoming_row(change: &Change, incoming: Option<&Preview>, local: Option<&[u8]>) -> Row {
    let body = match (change.kind, incoming) {
        (ChangeKind::Deleted, _) => Body::Nothing,
        (
            _,
            Some(Preview {
                text: Some(new), ..
            }),
        ) => match local {
            Some(old) if is_text(old) && !is_private_key(old) && old.len() <= MAX_BYTES => {
                Body::Lines(diff_lines(&String::from_utf8_lossy(old), new))
            }
            Some(_) => Body::Hidden(KEY_HIDDEN),
            None => Body::Lines(text_lines(new)),
        },
        _ => Body::Hidden(KEY_HIDDEN),
    };
    Row {
        path: change.path.clone(),
        kind: change.kind,
        size: change.size,
        body,
    }
}

/// Prepares a plan for display. Reads the local files, so run it off the GUI
/// thread.
pub fn build(plan: &Plan, ssh_dir: &Path) -> PlanView {
    let read = |path: &str| std::fs::read(ssh_dir.join(path)).ok();
    PlanView {
        // A file that is also written here is part of this machine's vault
        // only because it arrives; the row of the local write shows it.
        uploads: plan
            .uploads
            .iter()
            .filter(|change| plan.incoming_preview(&change.path).is_none())
            .map(|change| upload_row(change, read(&change.path).as_deref()))
            .collect(),
        incoming: plan
            .local_writes
            .iter()
            .map(|change| {
                let incoming = plan.incoming_preview(&change.path);
                incoming_row(change, incoming.as_ref(), read(&change.path).as_deref())
            })
            .collect(),
        deletions: plan
            .local_deletions
            .iter()
            .map(|change| Row {
                path: change.path.clone(),
                kind: change.kind,
                size: 0,
                body: Body::Nothing,
            })
            .collect(),
    }
}

/// Draws lines in a box that scrolls if it is long.
pub fn show_lines(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    lines: &[Line],
    max_height: f32,
) {
    let palette = theme::palette();
    egui::Frame::NONE
        .fill(palette.input)
        .corner_radius(6)
        .inner_margin(8)
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt(id)
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for line in lines {
                        let (prefix, color) = match line.kind {
                            LineKind::Add => ("+ ", palette.success),
                            LineKind::Remove => ("- ", palette.error),
                            LineKind::Context => ("  ", palette.text_dim),
                            LineKind::Marker => ("", palette.accent),
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{prefix}{}", line.text))
                                    .monospace()
                                    .size(12.5)
                                    .color(color),
                            )
                            .wrap_mode(egui::TextWrapMode::Extend),
                        );
                    }
                });
        });
}

/// One row of a plan: path, kind, size and the preview behind a toggle.
pub fn show_row(ui: &mut Ui, group: &str, row: &Row) {
    let palette = theme::palette();
    let title = format!(
        "{} · {} · {}",
        row.path,
        text::change_word(row.kind),
        text::size(row.size)
    );
    match &row.body {
        Body::Nothing => {
            ui.label(RichText::new(title).color(palette.text));
        }
        Body::Hidden(why) => {
            ui.label(RichText::new(title).color(palette.text));
            ui.label(RichText::new(*why).size(12.0).color(palette.text_dim));
        }
        Body::Lines(lines) => {
            egui::CollapsingHeader::new(RichText::new(title).color(palette.text))
                .id_salt((group, &row.path))
                .show(ui, |ui| {
                    show_lines(ui, (group, &row.path, "lines"), lines, 180.0);
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, kind: ChangeKind) -> Change {
        Change {
            path: path.into(),
            kind,
            size: 10,
        }
    }

    #[test]
    fn diffs_have_added_and_removed_lines_without_file_header() {
        let lines = diff_lines("a\nb\nc\n", "a\nB\nc\n");
        assert!(lines.iter().all(|l| !l.text.starts_with("+++")));
        assert!(lines.contains(&Line {
            kind: LineKind::Remove,
            text: "b".into()
        }));
        assert!(lines.contains(&Line {
            kind: LineKind::Add,
            text: "B".into()
        }));
    }

    #[test]
    fn long_previews_are_cut() {
        let text = "x\n".repeat(200);
        let lines = text_lines(&text);
        assert_eq!(lines.len(), MAX_LINES + 1);
        assert_eq!(lines.last().unwrap().text, "… 140 weitere Zeilen");
    }

    #[test]
    fn private_keys_are_never_shown() {
        let key =
            b"-----BEGIN OPENSSH PRIVATE KEY-----\nSECRET\n-----END OPENSSH PRIVATE KEY-----\n";
        let row = upload_row(&change("id_x", ChangeKind::Added), Some(key));
        assert_eq!(row.body, Body::Hidden(KEY_HIDDEN));
        let shown = format!("{row:?}");
        assert!(!shown.contains("SECRET"));
        // The engine leaves the text out of the preview of a key; even if a
        // local key sat at the path, no diff against it is made.
        let incoming = Preview {
            deleted: false,
            size: 5,
            sha256: String::new(),
            text: Some("new\n".into()),
        };
        let row = incoming_row(
            &change("id_x", ChangeKind::Modified),
            Some(&incoming),
            Some(key),
        );
        assert_eq!(row.body, Body::Hidden(KEY_HIDDEN));
    }

    #[test]
    fn text_uploads_and_incoming_diffs() {
        let row = upload_row(&change("config", ChangeKind::Added), Some(b"Host a\n"));
        assert!(matches!(&row.body, Body::Lines(l) if l.len() == 1));
        let incoming = Preview {
            deleted: false,
            size: 14,
            sha256: String::new(),
            text: Some("Host a\nHost b\n".into()),
        };
        let row = incoming_row(
            &change("config", ChangeKind::Modified),
            Some(&incoming),
            Some(b"Host a\n"),
        );
        let Body::Lines(lines) = row.body else {
            panic!("no lines")
        };
        assert!(
            lines
                .iter()
                .any(|l| l.kind == LineKind::Add && l.text == "Host b")
        );
        let new = incoming_row(&change("config", ChangeKind::Added), Some(&incoming), None);
        assert!(matches!(new.body, Body::Lines(_)));
        let gone = upload_row(&change("x", ChangeKind::Deleted), None);
        assert_eq!(gone.body, Body::Nothing);
    }

    #[test]
    fn binary_and_big_files_are_hidden() {
        let row = upload_row(&change("b", ChangeKind::Added), Some(&[0, 1, 2]));
        assert_eq!(row.body, Body::Hidden(KEY_HIDDEN));
        let big = vec![b'a'; MAX_BYTES + 1];
        let row = upload_row(&change("b", ChangeKind::Added), Some(&big));
        assert_eq!(row.body, Body::Hidden(TOO_BIG));
    }
}
