//! Drawing of the key page: header, agent status and one card per key.

use egui::{Align, Layout, RichText, Ui};
use sc_ssh::agent::AgentState;
use sc_sshdir::keys::{Encrypted, KeyInfo};

use super::usage::{self, Use};
use crate::gui::theme;

/// Hosts named on a card before the rest is counted.
const HOSTS_SHOWN: usize = 6;

/// What the user asked for on the page.
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    /// Open the dialog for a new key.
    New,
    /// Choose a key file to import.
    Import,
    /// Ask the agent again.
    RefreshAgent,
    /// Put `text` on the clipboard and say that `what` was copied.
    Copy {
        /// The text.
        text: String,
        /// German name of what it is.
        what: &'static str,
    },
    /// Show the public key.
    ShowPublic(String),
    /// Copy the public key to a host.
    Deploy(String),
    /// Load the key into the agent, or remove it from there.
    Agent {
        /// The key.
        name: String,
        /// Load (else remove).
        load: bool,
    },
    /// Use the key for a host.
    UseFor(String),
    /// Set, change or remove the passphrase.
    Passphrase {
        /// The key.
        name: String,
        /// Start with "remove" chosen.
        remove: bool,
    },
    /// Delete the key.
    Delete(String),
    /// Write the missing `.pub` file.
    MakePub(String),
}

/// Everything a card shows besides the key itself.
pub struct Row<'a> {
    /// The key.
    pub key: &'a KeyInfo,
    /// Hosts that use it.
    pub uses: &'a [Use],
    /// Whether the agent holds it; `None` if the agent is not known.
    pub loaded: Option<bool>,
    /// A background job runs; actions that start another one wait.
    pub busy: bool,
}

/// A readable name of an algorithm, with the size where it matters.
pub fn algorithm_label(algorithm: &str, bits: Option<u32>) -> String {
    let sk = algorithm.starts_with("sk-");
    let plain = algorithm.strip_prefix("sk-").unwrap_or(algorithm);
    let plain = plain.strip_suffix("@openssh.com").unwrap_or(plain);
    let name = match plain {
        "ssh-ed25519" => "Ed25519".to_owned(),
        "ssh-rsa" => bits.map_or("RSA".to_owned(), |b| format!("RSA {b}")),
        "ssh-dss" => "DSA".to_owned(),
        other => match other.strip_prefix("ecdsa-sha2-nistp") {
            Some(curve) => format!("ECDSA P-{curve}"),
            None => other.to_owned(),
        },
    };
    if sk { format!("{name} (FIDO)") } else { name }
}

/// The title row with the buttons for new and imported keys.
pub fn header(ui: &mut Ui, busy: bool) -> Vec<Act> {
    let mut acts = Vec::new();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Schlüssel").size(20.0).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add_enabled_ui(!busy, |ui| theme::quiet(ui, "Importieren …"))
                .inner
                .clicked()
            {
                acts.push(Act::Import);
            }
            if theme::primary(ui, "Neuer Schlüssel").clicked() {
                acts.push(Act::New);
            }
        });
    });
    acts
}

/// The agent status: whether one runs and what it holds.
pub fn agent_card(ui: &mut Ui, state: Option<&Result<AgentState, String>>) -> Vec<Act> {
    let palette = theme::palette();
    let mut acts = Vec::new();
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            theme::section_label(ui, "SSH-Agent");
            match state {
                None => theme::pill(ui, palette.text_dim, "Wird abgefragt …"),
                Some(Ok(AgentState::NoAgent)) => theme::pill(ui, palette.text_dim, "Kein Agent aktiv"),
                Some(Ok(AgentState::Empty)) => theme::pill(ui, palette.success, "Agent läuft, leer"),
                Some(Ok(AgentState::Keys(keys))) => theme::pill(
                    ui,
                    palette.success,
                    match keys.len() {
                        1 => "Agent läuft, 1 Schlüssel".to_owned(),
                        n => format!("Agent läuft, {n} Schlüssel"),
                    },
                ),
                Some(Err(_)) => theme::pill(ui, palette.warning, "Nicht abfragbar"),
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::quiet(ui, "Aktualisieren").clicked() {
                    acts.push(Act::RefreshAgent);
                }
            });
        });
        let note = match state {
            None => None,
            Some(Ok(AgentState::NoAgent)) => Some(no_agent_text()),
            Some(Ok(AgentState::Empty)) => Some(
                "Der Agent hält noch keinen Schlüssel. Mit „In Agent laden“ musst du die Passphrase \
                 nur einmal eingeben."
                    .to_owned(),
            ),
            Some(Ok(AgentState::Keys(_))) => None,
            Some(Err(err)) => Some(err.clone()),
        };
        if let Some(note) = note {
            ui.add(egui::Label::new(RichText::new(note).color(palette.text_dim)).wrap());
        }
    });
    acts
}

/// Why no agent is not a problem, and how to get one.
fn no_agent_text() -> String {
    let base = "Ohne Agent fragt SSH bei jeder Verbindung nach der Passphrase. Das ist normal und \
                funktioniert. Ein Agent merkt sich geladene Schlüssel, damit die Passphrase nur \
                einmal nötig ist.";
    if cfg!(windows) {
        format!(
            "{base} Unter Windows startest du ihn in der Dienste-Verwaltung: Dienst „OpenSSH \
             Authentication Agent“, Starttyp „Automatisch“."
        )
    } else {
        format!(
            "{base} Er wird meist von der Anmeldung des Desktops oder mit „eval $(ssh-agent)“ gestartet."
        )
    }
}

/// The card of one key.
pub fn key_card(ui: &mut Ui, row: &Row<'_>) -> Vec<Act> {
    let palette = theme::palette();
    let key = row.key;
    let mut acts = Vec::new();
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(&key.name).strong().size(15.0));
            ui.label(
                RichText::new(algorithm_label(&key.algorithm, key.bits)).color(palette.text_dim),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                pills(ui, row);
            });
        });
        if !key.comment.is_empty() {
            theme::ellipsis(ui, RichText::new(&key.comment).color(palette.text_dim));
        }
        ui.add_space(2.0);
        fingerprint_row(ui, key, &mut acts);
        usage_row(ui, row.uses);
        if !key.has_pub {
            missing_pub_row(ui, key, row.busy, &mut acts);
        }
        ui.add_space(4.0);
        buttons(ui, row, &mut acts);
    });
    acts
}

fn pills(ui: &mut Ui, row: &Row<'_>) {
    let palette = theme::palette();
    // Right to left: the first one is the rightmost.
    if row.loaded == Some(true) {
        theme::pill(ui, palette.accent, "Im Agent");
    }
    if row.key.is_fido {
        theme::pill(ui, palette.accent, "FIDO");
        return;
    }
    match row.key.encrypted {
        Encrypted::Yes => theme::pill(ui, palette.success, "Passphrase"),
        Encrypted::No => theme::pill(ui, palette.warning, "Ohne Passphrase"),
        Encrypted::Unknown => theme::pill(ui, palette.text_dim, "Passphrase unbekannt"),
    }
}

fn fingerprint_row(ui: &mut Ui, key: &KeyInfo, acts: &mut Vec<Act>) {
    let palette = theme::palette();
    ui.horizontal(|ui| match &key.fingerprint_sha256 {
        Some(fingerprint) => {
            ui.label(RichText::new("Fingerprint").color(palette.text_dim));
            ui.label(RichText::new(fingerprint).monospace().size(12.5));
            if theme::quiet(ui, "Kopieren").clicked() {
                acts.push(Act::Copy {
                    text: fingerprint.clone(),
                    what: "Fingerprint",
                });
            }
        }
        None => {
            ui.label(
                RichText::new("Fingerprint unbekannt: altes Format ohne .pub-Datei")
                    .color(palette.text_dim),
            );
        }
    });
}

fn usage_row(ui: &mut Ui, uses: &[Use]) {
    let palette = theme::palette();
    ui.horizontal_wrapped(|ui| {
        if uses.is_empty() {
            ui.label(RichText::new("Von keinem Host verwendet").color(palette.text_dim));
            return;
        }
        ui.label(RichText::new("Verwendet von").color(palette.text_dim));
        ui.label(usage::summary(uses, HOSTS_SHOWN));
        if uses.iter().any(|u| u.by_default) {
            let defaults = uses.iter().filter(|u| u.by_default).count();
            let text = if defaults == uses.len() {
                "über den Standardnamen".to_owned()
            } else {
                format!("davon {defaults} über den Standardnamen")
            };
            ui.label(RichText::new(format!("({text})")).color(palette.text_dim));
        }
    });
}

fn missing_pub_row(ui: &mut Ui, key: &KeyInfo, busy: bool, acts: &mut Vec<Act>) {
    let palette = theme::palette();
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("Die Datei {}.pub fehlt.", key.name)).color(palette.warning),
        );
        if key.public_openssh.is_some() {
            if ui
                .add_enabled_ui(!busy, |ui| theme::quiet(ui, "Erstellen"))
                .inner
                .clicked()
            {
                acts.push(Act::MakePub(key.name.clone()));
            }
        } else {
            ui.label(
                RichText::new(
                    "Aus diesem Format lässt sie sich nur mit ssh-keygen -y im Terminal ableiten.",
                )
                .color(palette.text_dim),
            );
        }
    });
}

fn buttons(ui: &mut Ui, row: &Row<'_>, acts: &mut Vec<Act>) {
    let key = row.key;
    let name = &key.name;
    let public = key.public_openssh.as_ref();
    ui.horizontal_wrapped(|ui| {
        let copy = ui.add_enabled_ui(public.is_some(), |ui| {
            theme::quiet(ui, "Öffentlichen Schlüssel kopieren")
        });
        if copy.inner.clicked()
            && let Some(text) = public
        {
            acts.push(Act::Copy {
                text: text.clone(),
                what: "Öffentlicher Schlüssel",
            });
        }
        let deploy = ui.add_enabled_ui(public.is_some() && !row.busy, |ui| {
            theme::quiet(ui, "Auf Host übertragen …")
        });
        if deploy.inner.clicked() {
            acts.push(Act::Deploy(name.clone()));
        }
        let loaded = row.loaded == Some(true);
        let label = if loaded {
            "Aus Agent entfernen"
        } else {
            "In Agent laden"
        };
        let agent = ui.add_enabled_ui(!row.busy, |ui| theme::quiet(ui, label));
        if agent.inner.clicked() {
            acts.push(Act::Agent {
                name: name.clone(),
                load: !loaded,
            });
        }
        more_menu(ui, row, acts);
    });
}

fn more_menu(ui: &mut Ui, row: &Row<'_>, acts: &mut Vec<Act>) {
    let key = row.key;
    let name = &key.name;
    ui.menu_button("Mehr", |ui| {
        let mut item = |ui: &mut Ui, label: &str, enabled: bool, act: Act| {
            if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                acts.push(act);
                ui.close();
            }
        };
        item(
            ui,
            "Öffentlichen Schlüssel anzeigen",
            key.public_openssh.is_some(),
            Act::ShowPublic(name.clone()),
        );
        item(
            ui,
            "Für Verbindung verwenden …",
            !row.busy,
            Act::UseFor(name.clone()),
        );
        if !key.is_fido {
            let label = match key.encrypted {
                Encrypted::No => "Passphrase setzen …",
                Encrypted::Yes => "Passphrase ändern …",
                Encrypted::Unknown => "Passphrase ändern (im Terminal) …",
            };
            item(
                ui,
                label,
                !row.busy,
                Act::Passphrase {
                    name: name.clone(),
                    remove: false,
                },
            );
            if key.encrypted == Encrypted::Yes {
                item(
                    ui,
                    "Passphrase entfernen …",
                    !row.busy,
                    Act::Passphrase {
                        name: name.clone(),
                        remove: true,
                    },
                );
            }
        }
        ui.separator();
        item(ui, "Löschen …", !row.busy, Act::Delete(name.clone()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn algorithms_get_readable_names() {
        let cases = [
            ("ssh-ed25519", Some(256), "Ed25519"),
            ("ssh-rsa", Some(4096), "RSA 4096"),
            ("ssh-rsa", None, "RSA"),
            ("ecdsa-sha2-nistp384", Some(384), "ECDSA P-384"),
            ("sk-ssh-ed25519@openssh.com", Some(256), "Ed25519 (FIDO)"),
            (
                "sk-ecdsa-sha2-nistp256@openssh.com",
                None,
                "ECDSA P-256 (FIDO)",
            ),
            ("ssh-dss", Some(1024), "DSA"),
            ("something-new", None, "something-new"),
        ];
        for (algorithm, bits, expected) in cases {
            assert_eq!(algorithm_label(algorithm, bits), expected, "{algorithm}");
        }
    }
}
