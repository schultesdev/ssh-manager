//! The dialog that creates and changes a tunnel profile.

use egui::{Align, Id, Layout, RichText, TextEdit, Ui};
use sc_ssh::validate_alias;
use sc_sshdir::config::ConfigTree;
use sc_sshdir::meta::{Forward, TunnelProfile};

use super::forwards::{self, ConfigForwards, Draft, Kind};
use crate::gui::askpass::{escaped, sanitize};
use crate::gui::theme;

/// Longest profile name.
const MAX_NAME: usize = 80;

/// A running profile whose ports must not be used again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Busy {
    /// Name of the profile.
    pub name: String,
    /// What it opens.
    pub forwards: Vec<Forward>,
}

/// The input of the dialog, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    /// Name.
    pub name: String,
    /// Host alias.
    pub host: String,
    /// Autostart.
    pub autostart: bool,
    /// The forwardings.
    pub forwards: Vec<Forward>,
}

impl Checked {
    /// Binds that accept connections from other machines.
    pub fn open_binds(&self) -> Vec<String> {
        forwards::open_binds(&self.forwards)
    }
}

/// What the user did in the dialog.
#[derive(Debug)]
pub enum Outcome {
    /// Still open.
    Open,
    /// Closed without saving.
    Cancel,
    /// Save this.
    Save(Checked),
}

/// The state of the open dialog.
#[derive(Debug, Clone)]
pub struct Editor {
    /// Id of the profile; `None` for a new one.
    pub id: Option<String>,
    name: String,
    host: String,
    autostart: bool,
    drafts: Vec<Draft>,
    attempted: bool,
    confirming: Option<Checked>,
}

impl Editor {
    /// A dialog for a new profile.
    pub fn new(host: &str, forwards: &[Forward]) -> Self {
        let drafts = if forwards.is_empty() {
            vec![Draft::new(Kind::Local)]
        } else {
            forwards.iter().map(Draft::from_forward).collect()
        };
        Self {
            id: None,
            name: host.to_owned(),
            host: host.to_owned(),
            autostart: false,
            drafts,
            attempted: false,
            confirming: None,
        }
    }

    /// A dialog for an existing profile.
    pub fn edit(id: &str, profile: &TunnelProfile) -> Self {
        Self {
            id: Some(id.to_owned()),
            name: profile.name.clone(),
            host: profile.host.clone(),
            autostart: profile.autostart,
            drafts: profile.forwards.iter().map(Draft::from_forward).collect(),
            attempted: false,
            confirming: None,
        }
    }

    /// Checks the input; every problem is a German sentence.
    pub fn check(&self, hosts: &[String], busy: &[Busy]) -> Result<Checked, Vec<String>> {
        let mut problems = Vec::new();
        let name = self.name.trim().to_owned();
        if name.is_empty() {
            problems.push("Bitte einen Namen eingeben.".to_owned());
        } else if name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
            problems.push(format!(
                "Der Name darf höchstens {MAX_NAME} Zeichen lang sein und keine Steuerzeichen enthalten."
            ));
        }
        if self.host.is_empty() {
            problems.push("Bitte einen Host wählen.".into());
        } else if !hosts.contains(&self.host) || validate_alias(&self.host).is_err() {
            problems.push(format!(
                "Der Host „{}“ ist nicht in der SSH-Konfiguration.",
                sanitize(&self.host, 60, false)
            ));
        }
        let mut forwards = Vec::new();
        for (index, draft) in self.drafts.iter().enumerate() {
            match draft.to_forward() {
                Ok(forward) => forwards.push(forward),
                Err(problem) => problems.push(format!("Weiterleitung {}: {problem}", index + 1)),
            }
        }
        if self.drafts.is_empty() {
            problems.push("Bitte mindestens eine Weiterleitung hinzufügen.".into());
        }
        if problems.is_empty() {
            problems.extend(forwards::duplicates(&forwards));
            for other in busy {
                problems.extend(forwards::clashes_with(
                    &forwards,
                    &other.name,
                    &other.forwards,
                ));
            }
        }
        if problems.is_empty() {
            Ok(Checked {
                name,
                host: self.host.clone(),
                autostart: self.autostart,
                forwards,
            })
        } else {
            Err(problems)
        }
    }

    /// Draws the dialog.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        tree: &ConfigTree,
        hosts: &[String],
        busy: &[Busy],
    ) -> Outcome {
        let mut outcome = Outcome::Open;
        let modal = egui::Modal::new(Id::unique("tunnel-editor")).show(ctx, |ui| {
            ui.set_width(660.0);
            if let Some(checked) = self.confirming.clone() {
                outcome = self.confirm_ui(ui, checked);
            } else {
                outcome = self.form_ui(ui, tree, hosts, busy);
            }
        });
        if matches!(outcome, Outcome::Open) && escaped(&modal) {
            if self.confirming.is_some() {
                self.confirming = None;
            } else {
                outcome = Outcome::Cancel;
            }
        }
        outcome
    }

    fn confirm_ui(&mut self, ui: &mut Ui, checked: Checked) -> Outcome {
        let palette = theme::palette();
        theme::heading(ui, "Für andere Rechner erreichbar");
        ui.add_space(6.0);
        ui.add(
            egui::Label::new(
                "Diese Weiterleitungen lauschen nicht nur auf diesem Rechner. \
                 Jeder, der das Netzwerk erreicht, kann sie benutzen:",
            )
            .wrap(),
        );
        ui.add_space(4.0);
        for line in checked.open_binds() {
            ui.label(RichText::new(line).monospace().color(palette.warning));
        }
        ui.add_space(6.0);
        ui.add(
            egui::Label::new(
                "Wenn du das nicht brauchst, nimm 127.0.0.1 als Adresse. \
                 Der Tunnel startet erst von allein, wenn du das hier bestätigt hast.",
            )
            .wrap(),
        );
        ui.add_space(10.0);
        let mut outcome = Outcome::Open;
        ui.horizontal(|ui| {
            if theme::primary(ui, "Trotzdem speichern").clicked() {
                outcome = Outcome::Save(checked);
            }
            if theme::quiet(ui, "Zurück").clicked() {
                self.confirming = None;
            }
        });
        outcome
    }

    fn form_ui(
        &mut self,
        ui: &mut Ui,
        tree: &ConfigTree,
        hosts: &[String],
        busy: &[Busy],
    ) -> Outcome {
        let palette = theme::palette();
        theme::heading(
            ui,
            if self.id.is_some() {
                "Tunnel-Profil bearbeiten"
            } else {
                "Neues Tunnel-Profil"
            },
        );
        ui.add_space(8.0);
        egui::Grid::new("tunnel-editor-fields")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                let label = ui.label("Name");
                ui.add(
                    TextEdit::singleline(&mut self.name)
                        .hint_text("z. B. Datenbank")
                        .desired_width(320.0),
                )
                .labelled_by(label.id);
                ui.end_row();
                let label = ui.label("Host");
                self.host_choice(ui, hosts).labelled_by(label.id);
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut self.autostart, "Beim Start von SSH-Connect öffnen");
                ui.end_row();
            });
        let config = forwards::config_forwards(&tree.effective(&self.host));
        if !config.is_empty() {
            ui.add_space(8.0);
            self.config_notice(ui, &config);
        }
        ui.add_space(10.0);
        theme::section_label(ui, "Weiterleitungen");
        let mut remove = None;
        for (index, draft) in self.drafts.iter_mut().enumerate() {
            if forward_row(ui, index, draft) {
                remove = Some(index);
            }
        }
        if let Some(index) = remove {
            self.drafts.remove(index);
        }
        ui.horizontal(|ui| {
            for kind in Kind::ALL {
                if theme::quiet(ui, format!("{} hinzufügen", kind.label())).clicked() {
                    self.drafts.push(Draft::new(kind));
                }
            }
        });
        let checked = self.check(hosts, busy);
        if self.attempted
            && let Err(problems) = &checked
        {
            ui.add_space(8.0);
            for problem in problems {
                ui.add(egui::Label::new(RichText::new(problem).color(palette.error)).wrap());
            }
        }
        ui.add_space(12.0);
        let mut outcome = Outcome::Open;
        ui.horizontal(|ui| {
            if theme::primary(ui, "Speichern").clicked() {
                self.attempted = true;
                if let Ok(checked) = checked {
                    if checked.open_binds().is_empty() {
                        outcome = Outcome::Save(checked);
                    } else {
                        self.confirming = Some(checked);
                    }
                }
            }
            if theme::quiet(ui, "Abbrechen").clicked() {
                outcome = Outcome::Cancel;
            }
        });
        outcome
    }

    fn host_choice(&mut self, ui: &mut Ui, hosts: &[String]) -> egui::Response {
        let shown = if self.host.is_empty() {
            "Host wählen".to_owned()
        } else if hosts.contains(&self.host) {
            self.host.clone()
        } else {
            format!("{} (fehlt)", sanitize(&self.host, 60, false))
        };
        egui::ComboBox::from_id_salt("tunnel-editor-host")
            .selected_text(shown)
            .width(320.0)
            .show_ui(ui, |ui| {
                if hosts.is_empty() {
                    ui.label("Es gibt noch keine Hosts.");
                }
                for host in hosts {
                    ui.selectable_value(&mut self.host, host.clone(), host);
                }
            })
            .response
    }

    fn config_notice(&mut self, ui: &mut Ui, config: &ConfigForwards) {
        let palette = theme::palette();
        let known: Vec<Forward> = self
            .drafts
            .iter()
            .filter_map(|draft| draft.to_forward().ok())
            .collect();
        let missing: Vec<&Forward> = config
            .forwards
            .iter()
            .filter(|forward| !known.contains(forward))
            .collect();
        theme::card().fill(palette.input).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "Die SSH-Konfiguration von „{}“ enthält selbst {} Weiterleitung{}. \
                         ssh öffnet sie beim Start des Tunnels zusätzlich.",
                        sanitize(&self.host, 60, false),
                        config.count(),
                        if config.count() == 1 { "" } else { "en" },
                    ))
                    .color(palette.warning),
                )
                .wrap(),
            );
            for forward in &config.forwards {
                ui.label(
                    RichText::new(forwards::describe(forward))
                        .monospace()
                        .size(12.5),
                );
            }
            if config.unparsed > 0 {
                ui.label(
                    RichText::new(format!("{} Zeile(n) sind nicht lesbar.", config.unparsed))
                        .color(palette.text_dim),
                );
            }
            if !missing.is_empty() && theme::quiet(ui, "In das Profil übernehmen").clicked() {
                let adopt: Vec<Draft> = missing.into_iter().map(Draft::from_forward).collect();
                self.drafts.retain(|draft| draft != &Draft::new(draft.kind));
                self.drafts.extend(adopt);
            }
        });
    }
}

/// One line of the list of forwardings; returns whether to remove it.
fn forward_row(ui: &mut Ui, index: usize, draft: &mut Draft) -> bool {
    let mut remove = false;
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(("tunnel-editor-kind", index))
            .selected_text(draft.kind.label())
            .width(80.0)
            .show_ui(ui, |ui| {
                for kind in Kind::ALL {
                    ui.selectable_value(&mut draft.kind, kind, kind.label());
                }
            });
        ui.add(
            TextEdit::singleline(&mut draft.bind)
                .hint_text("Adresse")
                .desired_width(110.0),
        );
        ui.label(":");
        ui.add(
            TextEdit::singleline(&mut draft.port)
                .hint_text("Port")
                .desired_width(66.0),
        );
        if draft.kind == Kind::Dynamic {
            ui.label(RichText::new("als SOCKS-Proxy").color(theme::palette().text_dim));
        } else {
            ui.label(RichText::new("→").monospace());
            ui.add(
                TextEdit::singleline(&mut draft.target_host)
                    .hint_text("Ziel")
                    .desired_width(120.0),
            );
            ui.label(":");
            ui.add(
                TextEdit::singleline(&mut draft.target_port)
                    .hint_text("Port")
                    .desired_width(66.0),
            );
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            remove = theme::quiet(ui, "Entfernen").clicked();
        });
    });
    remove
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<String> {
        vec!["web".into(), "db".into()]
    }

    fn filled() -> Editor {
        let mut editor = Editor::new("web", &[]);
        editor.drafts[0].port = "8080".into();
        editor.drafts[0].target_port = "80".into();
        editor
    }

    #[test]
    fn a_complete_profile_passes() {
        let checked = filled().check(&hosts(), &[]).unwrap();
        assert_eq!(checked.name, "web");
        assert_eq!(checked.host, "web");
        assert_eq!(checked.forwards.len(), 1);
        assert!(checked.open_binds().is_empty());
    }

    #[test]
    fn problems_are_collected_in_german() {
        let mut editor = Editor::new("", &[]);
        editor.name = "  ".into();
        let problems = editor.check(&hosts(), &[]).unwrap_err();
        assert!(problems.iter().any(|p| p.contains("Namen")));
        assert!(problems.iter().any(|p| p.contains("Host wählen")));
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("Weiterleitung 1: Port"))
        );
        let mut editor = filled();
        editor.host = "gone".into();
        editor.drafts.clear();
        let problems = editor.check(&hosts(), &[]).unwrap_err();
        assert!(
            problems
                .iter()
                .any(|p| p.contains("nicht in der SSH-Konfiguration"))
        );
        assert!(problems.iter().any(|p| p.contains("mindestens eine")));
    }

    #[test]
    fn duplicate_ports_and_running_profiles_are_rejected() {
        let mut editor = filled();
        editor.drafts.push(editor.drafts[0].clone());
        let problems = editor.check(&hosts(), &[]).unwrap_err();
        assert!(problems[0].contains("mehrfach"), "{problems:?}");

        let editor = filled();
        let busy = Busy {
            name: "Andere".into(),
            forwards: vec![Forward::Local {
                bind: "0.0.0.0".into(),
                port: 8080,
                target_host: "x".into(),
                target_port: 1,
            }],
        };
        let problems = editor.check(&hosts(), &[busy]).unwrap_err();
        assert!(problems[0].contains("„Andere“"), "{problems:?}");
    }

    #[test]
    fn open_binds_are_reported_for_the_confirmation() {
        let mut editor = filled();
        editor.drafts[0].bind = "0.0.0.0".into();
        let checked = editor.check(&hosts(), &[]).unwrap();
        assert_eq!(checked.open_binds().len(), 1);
    }

    #[test]
    fn editing_keeps_the_stored_values() {
        let profile = TunnelProfile {
            name: "Datenbank".into(),
            host: "db".into(),
            autostart: true,
            forwards: vec![Forward::Dynamic {
                bind: "127.0.0.1".into(),
                port: 1080,
            }],
            extra: Default::default(),
        };
        let editor = Editor::edit("abc", &profile);
        let checked = editor.check(&hosts(), &[]).unwrap();
        assert_eq!(checked.forwards, profile.forwards);
        assert!(checked.autostart);
        assert_eq!(editor.id.as_deref(), Some("abc"));
    }
}
