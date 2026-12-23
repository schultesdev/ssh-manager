//! The right side: header, form, raw text and the save bar.

use egui::containers::menu::MenuButton;
use egui::{
    Align, Button, ComboBox, Key, Layout, Modifiers, RichText, ScrollArea, TextEdit, TextStyle, Ui,
    vec2,
};
use sc_sshdir::meta::LaunchMode;

use super::catalog;
use super::model::{
    self, FORWARD_AGENT, Field, HOST_NAME, HostForm, IDENTITIES_ONLY, Issue, PORT, PROXY_JUMP, Row,
    USER,
};
use super::{Cmd, Dialog, Editor, HostsView, Tab, Target, check_raw, relative, taken};
use crate::core::Core;
use crate::gui::theme;

/// Width of the label column of the form.
const LABEL_WIDTH: f32 = 118.0;

/// The launch modes with their names in the menus.
const MODES: [(LaunchMode, &str); 3] = [
    (LaunchMode::Direct, "Direkt"),
    (LaunchMode::LocalShell, "Lokale Shell"),
    (LaunchMode::ExternalTerminal, "Externes Terminal"),
];

/// Values from other blocks for one keyword: `(value, place)`.
type Inherited = Vec<(String, String)>;

impl HostsView {
    /// Draws the editor pane.
    pub(super) fn detail_ui(&mut self, core: &mut Core, ui: &mut Ui, cmds: &mut Vec<Cmd>) {
        let busy = self.ssh_g.is_some();
        let free = matches!(self.dialog, Dialog::None);
        let Some(editor) = self.editor.as_mut() else {
            let palette = theme::palette();
            ui.add_space(80.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("Wähle links eine Verbindung oder lege eine neue an.")
                        .color(palette.text_dim),
                );
            });
            return;
        };
        let taken = taken(core, editor);
        let untouched = editor.target == Target::New && !editor.dirty();
        let issues = editor
            .form
            .as_ref()
            .filter(|_| !untouched)
            .map(|form| form.validate(&taken))
            .unwrap_or_default();
        let raw_problem = (editor.tab == Tab::Raw)
            .then(|| match &editor.target {
                Target::Rule(rule) => {
                    let global =
                        catalog::find_rule(&core.store.tree, rule).is_some_and(|(f, b)| {
                            core.store.tree.files()[f].doc.blocks()[b].kind
                                == sc_sshdir::config::BlockKind::Global
                        });
                    check_raw(&editor.raw.text, global).err()
                }
                _ => check_raw(&editor.raw.text, false).err(),
            })
            .flatten();
        let has_errors = if editor.tab == Tab::Raw {
            raw_problem.is_some()
        } else {
            issues.iter().any(|issue| issue.blocking)
        };
        let can_save = editor.dirty() && !has_errors && !editor.read_only;
        let is_new = editor.target == Target::New;
        let dirty = editor.dirty();
        egui::Panel::bottom("hosts_actions").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let save = ui.add_enabled_ui(can_save, |ui| theme::primary(ui, "Speichern"));
                if save.inner.clicked() {
                    cmds.push(Cmd::Save);
                }
                if is_new {
                    if theme::quiet(ui, "Verwerfen").clicked() {
                        cmds.push(Cmd::CloseNew);
                    }
                } else if ui
                    .add_enabled_ui(dirty, |ui| theme::quiet(ui, "Zurücksetzen"))
                    .inner
                    .clicked()
                {
                    cmds.push(Cmd::Reset);
                }
                let palette = theme::palette();
                if has_errors {
                    ui.label(RichText::new("Bitte die Eingaben prüfen.").color(palette.error));
                } else if dirty {
                    ui.label(RichText::new("Nicht gespeichert").color(palette.text_dim));
                }
            });
            ui.add_space(6.0);
        });
        if can_save && free && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::S)) {
            cmds.push(Cmd::Save);
        }
        let cache = self.cache.as_ref();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            theme::content_column(ui, |ui| {
                ui.add_space(6.0);
                header(ui, core, editor, cache, busy, cmds);
                ui.add_space(8.0);
                banners(ui, core, editor, raw_problem.as_deref(), cmds);
                if matches!(editor.target, Target::Host(_)) {
                    tabs(ui, editor, cmds);
                    ui.add_space(8.0);
                }
                let read_only = editor.read_only;
                ui.add_enabled_ui(!read_only, |ui| {
                    if editor.tab == Tab::Raw {
                        raw_body(ui, editor);
                    } else {
                        form_body(ui, core, editor, &issues);
                    }
                    if editor.form.is_some() {
                        ui.add_space(10.0);
                        meta_card(ui, editor);
                    }
                });
                ui.add_space(16.0);
            });
        });
    }
}

fn header(
    ui: &mut Ui,
    core: &Core,
    editor: &Editor,
    cache: Option<&super::Cache>,
    busy: bool,
    cmds: &mut Vec<Cmd>,
) {
    let palette = theme::palette();
    let store = &core.store;
    let rel = relative(store);
    let (title, subtitle) = match &editor.target {
        Target::Host(alias) => {
            let place = store
                .tree
                .hosts()
                .into_iter()
                .find(|entry| &entry.alias == alias)
                .and_then(|entry| {
                    let file = &store.tree.files()[entry.file];
                    let line = file.doc.blocks().get(entry.block)?.header_line?;
                    Some(format!(
                        "{}, Zeile {}",
                        catalog::file_label(&file.path, &rel),
                        line + 1
                    ))
                });
            (alias.clone(), place.unwrap_or_default())
        }
        Target::Rule(rule) => {
            let entry = cache.and_then(|cache| cache.rules.iter().find(|e| &e.rule == rule));
            (
                "Allgemeine Regel".to_owned(),
                entry.map_or_else(String::new, |entry| {
                    format!(
                        "{}  ({})",
                        entry.label,
                        catalog::file_label(&rule.path, &rel)
                    )
                }),
            )
        }
        Target::New => ("Neue Verbindung".to_owned(), String::new()),
    };
    ui.label(RichText::new(title).size(21.0).strong());
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).color(palette.text_dim));
    }
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| match &editor.target {
        Target::Host(alias) => {
            if theme::primary(ui, "Verbinden").clicked() {
                cmds.push(Cmd::Connect(None));
            }
            let default = core.store.meta.launch_mode(alias);
            MenuButton::from_button(
                Button::new("Startart")
                    .fill(egui::Color32::TRANSPARENT)
                    .stroke(egui::Stroke::new(1.0, palette.card_stroke)),
            )
            .ui(ui, |ui| {
                ui.label(RichText::new("Nur dieser Start").color(palette.text_dim));
                for (mode, name) in MODES {
                    if ui.add(Button::selectable(mode == default, name)).clicked() {
                        cmds.push(Cmd::Connect(Some(mode)));
                    }
                }
            });
            if theme::quiet(ui, "Tunnel anlegen").clicked() {
                cmds.push(Cmd::NewTunnel);
            }
            if theme::quiet(ui, "Duplizieren").clicked() {
                cmds.push(Cmd::Duplicate);
            }
            let delete = ui.add_enabled_ui(!editor.read_only, |ui| theme::danger(ui, "Löschen"));
            if delete.inner.clicked() {
                cmds.push(Cmd::Delete);
            }
        }
        Target::Rule(rule) => {
            if !rule.key.is_empty() {
                let delete =
                    ui.add_enabled_ui(!editor.read_only, |ui| theme::danger(ui, "Löschen"));
                if delete.inner.clicked() {
                    cmds.push(Cmd::Delete);
                }
            }
        }
        Target::New => {}
    });
    if matches!(editor.target, Target::Host(_)) {
        let label = if busy {
            "ssh -G läuft …"
        } else {
            "Effektive Einstellungen (ssh -G)"
        };
        ui.add_space(2.0);
        if ui
            .add_enabled_ui(!busy, |ui| theme::quiet(ui, label))
            .inner
            .clicked()
        {
            cmds.push(Cmd::SshG);
        }
    }
}

/// A framed note in the given color.
fn notice(ui: &mut Ui, color: egui::Color32, text: &str, buttons: impl FnOnce(&mut Ui)) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
        buttons(ui);
    });
    ui.add_space(6.0);
}

fn banners(
    ui: &mut Ui,
    core: &Core,
    editor: &Editor,
    raw_problem: Option<&str>,
    cmds: &mut Vec<Cmd>,
) {
    let palette = theme::palette();
    if editor.read_only {
        let path = match &editor.target {
            Target::Host(alias) => core
                .store
                .tree
                .hosts()
                .into_iter()
                .find(|entry| &entry.alias == alias)
                .map(|entry| core.store.tree.files()[entry.file].path.clone()),
            Target::Rule(rule) => Some(rule.path.clone()),
            Target::New => None,
        };
        let text = format!(
            "Diese Datei liegt außerhalb von ~/.ssh und wird nur angezeigt. \
             SSH-Connect verändert sie nicht.{}",
            path.map(|path| format!(" ({})", path.display()))
                .unwrap_or_default()
        );
        notice(ui, palette.warning, &text, |_| {});
    }
    if editor.external {
        notice(
            ui,
            palette.warning,
            "Die Konfiguration wurde von einem anderen Programm geändert, \
             während du etwas bearbeitet hast.",
            |ui| {
                ui.horizontal(|ui| {
                    if theme::quiet(ui, "Eingaben behalten").clicked() {
                        cmds.push(Cmd::KeepInputs);
                    }
                    if theme::danger(ui, "Neu laden, Eingaben verwerfen").clicked() {
                        cmds.push(Cmd::Reload);
                    }
                });
            },
        );
    }
    if let Some(problem) = raw_problem {
        notice(ui, palette.error, problem, |_| {});
    }
}

fn tabs(ui: &mut Ui, editor: &Editor, cmds: &mut Vec<Cmd>) {
    ui.horizontal(|ui| {
        for (tab, name) in [(Tab::Form, "Formular"), (Tab::Raw, "Rohtext")] {
            if ui
                .add(Button::selectable(editor.tab == tab, name))
                .clicked()
            {
                cmds.push(Cmd::Tab(tab));
            }
        }
    });
}

fn raw_body(ui: &mut Ui, editor: &mut Editor) {
    let palette = theme::palette();
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let text = match editor.target {
            Target::Rule(_) => {
                "Rohtext des Blocks. Diese Regeln lassen sich nur als Text bearbeiten."
            }
            _ => "Rohtext des Blocks, so wie er in der Datei steht.",
        };
        ui.label(RichText::new(text).color(palette.text_dim));
        ui.add_space(4.0);
        ui.add(
            TextEdit::multiline(&mut editor.raw.text)
                .font(TextStyle::Monospace)
                .desired_width(f32::INFINITY)
                .desired_rows(16)
                .lock_focus(true)
                .id_salt("hosts_raw"),
        );
    });
}

/// A label on the left, the content on the right.
fn labelled(ui: &mut Ui, label: &str, content: impl FnOnce(&mut Ui, egui::Id)) {
    let palette = theme::palette();
    ui.horizontal_top(|ui| {
        let name = ui
            .allocate_ui_with_layout(
                vec2(LABEL_WIDTH, 24.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(LABEL_WIDTH);
                    ui.label(RichText::new(label).color(palette.text_dim))
                },
            )
            .inner;
        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            content(ui, name.id);
        });
    });
    ui.add_space(2.0);
}

/// Problems, the "overridden" hint and inherited values below a field.
fn notes(ui: &mut Ui, row: Option<&Row>, issues: &[Issue], inherited: &Inherited, unset: bool) {
    let palette = theme::palette();
    if let Some(row) = row {
        for issue in issues.iter().filter(|i| i.field == Field::Row(row.id)) {
            let color = if issue.blocking {
                palette.error
            } else {
                palette.warning
            };
            ui.label(RichText::new(&issue.text).color(color));
        }
        if let Some(hint) = &row.hint {
            ui.label(RichText::new(hint).size(12.0).color(palette.warning));
        }
    }
    if unset {
        for (value, place) in inherited {
            ui.label(
                RichText::new(format!("gilt aus {place}: {value}"))
                    .size(12.0)
                    .color(palette.text_dim),
            );
        }
    }
}

fn text_field(
    ui: &mut Ui,
    label: &str,
    row: &mut Row,
    example: &str,
    issues: &[Issue],
    inherited: &Inherited,
) {
    labelled(ui, label, |ui, name| {
        let hint = match inherited.first() {
            Some((value, _)) if row.text.is_empty() => value.as_str(),
            _ => example,
        };
        let edit = TextEdit::singleline(&mut row.text)
            .hint_text(hint)
            .desired_width(ui.available_width())
            .id_salt(row.id);
        let _ = ui.add(edit).labelled_by(name);
        notes(ui, Some(row), issues, inherited, row.text.is_empty());
    });
}

fn yes_no_field(ui: &mut Ui, label: &str, row: &mut Row, issues: &[Issue], inherited: &Inherited) {
    labelled(ui, label, |ui, name| {
        let shown = match row.text.to_ascii_lowercase().as_str() {
            "" => "Nicht gesetzt".to_owned(),
            "yes" => "Ja".to_owned(),
            "no" => "Nein".to_owned(),
            _ => row.text.clone(),
        };
        let combo = ComboBox::from_id_salt(row.id)
            .selected_text(shown)
            .show_ui(ui, |ui| {
                let was = row.text.to_ascii_lowercase();
                for (value, name) in [("", "Nicht gesetzt"), ("yes", "Ja"), ("no", "Nein")] {
                    if ui.selectable_label(was == value, name).clicked() {
                        row.text = value.to_owned();
                    }
                }
            });
        let _ = combo.response.labelled_by(name);
        notes(ui, Some(row), issues, inherited, row.text.is_empty());
    });
}

fn card_title(ui: &mut Ui, title: &str) {
    theme::section_label(ui, title);
    ui.add_space(6.0);
}

fn form_body(ui: &mut Ui, core: &Core, editor: &mut Editor, issues: &[Issue]) {
    let palette = theme::palette();
    let store = &core.store;
    let rel = relative(store);
    let is_new = editor.target == Target::New;
    let alias = match &editor.target {
        Target::Host(alias) => Some(alias.clone()),
        _ => editor
            .form
            .as_ref()
            .and_then(|form| form.aliases().into_iter().next()),
    };
    let effective = alias.as_ref().map(|alias| store.tree.effective(alias));
    let block = match &editor.target {
        Target::Host(alias) => store
            .tree
            .hosts()
            .into_iter()
            .find(|entry| &entry.alias == alias)
            .and_then(|entry| {
                let file = &store.tree.files()[entry.file];
                let lines = file.doc.blocks().into_iter().nth(entry.block)?.lines;
                Some((file.path.clone(), lines))
            }),
        _ => None,
    };
    let inherited = |keyword: &str| -> Inherited {
        effective.as_ref().map_or_else(Vec::new, |effective| {
            let block = block
                .as_ref()
                .map(|(path, lines)| (path.as_path(), lines.clone()));
            catalog::inherited(effective, keyword, block, &rel)
        })
    };
    let local = &mut editor.local;
    let Some(form) = &mut editor.form else {
        return;
    };
    if is_new {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_title(ui, "Speichern in");
            ui.radio_value(
                local,
                false,
                "~/.ssh/config (wird mit der Cloud abgeglichen)",
            );
            ui.radio_value(local, true, "Nur auf diesem Rechner (config.local)");
        });
        ui.add_space(10.0);
    }
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_title(ui, "Verbindung");
        names_field(ui, form, issues);
        with_row(form, HOST_NAME, |row| {
            let hint = "Rechnername oder IP-Adresse";
            text_field(ui, "HostName", row, hint, issues, &inherited("hostname"));
        });
        with_row(form, USER, |row| {
            text_field(ui, "User", row, "Benutzername", issues, &inherited("user"));
        });
        with_row(form, PORT, |row| {
            text_field(ui, "Port", row, "22", issues, &inherited("port"));
        });
        with_row(form, PROXY_JUMP, |row| {
            let hint = "Sprungrechner, z. B. bastion";
            text_field(ui, "ProxyJump", row, hint, issues, &inherited("proxyjump"));
        });
        with_row(form, FORWARD_AGENT, |row| {
            yes_no_field(ui, "ForwardAgent", row, issues, &inherited("forwardagent"));
        });
    });
    ui.add_space(10.0);
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_title(ui, "Schlüssel");
        identity_rows(ui, store, form, issues, &inherited("identityfile"));
        with_row(form, IDENTITIES_ONLY, |row| {
            let found = inherited("identitiesonly");
            yes_no_field(ui, "IdentitiesOnly", row, issues, &found);
        });
    });
    ui.add_space(10.0);
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_title(ui, "Weitere Optionen");
        extra_rows(ui, form, issues);
        if form.extra.is_empty() {
            ui.label(RichText::new("Keine weiteren Optionen.").color(palette.text_dim));
        }
        ui.add_space(4.0);
        if theme::quiet(ui, "Option hinzufügen").clicked() {
            form.add_extra();
        }
    });
}

/// Runs `show` for the fixed row `index`.
fn with_row(form: &mut HostForm, index: usize, show: impl FnOnce(&mut Row)) {
    if let Some(row) = form.fixed.get_mut(index) {
        show(row);
    }
}

fn names_field(ui: &mut Ui, form: &mut HostForm, issues: &[Issue]) {
    labelled(ui, "Namen", |ui, name| {
        let edit = TextEdit::singleline(&mut form.names)
            .hint_text("z. B. web oder web web-alt")
            .desired_width(ui.available_width())
            .id_salt("hosts_names");
        let _ = ui.add(edit).labelled_by(name);
        let palette = theme::palette();
        for issue in issues.iter().filter(|issue| issue.field == Field::Names) {
            let color = if issue.blocking {
                palette.error
            } else {
                palette.warning
            };
            ui.add(egui::Label::new(RichText::new(&issue.text).color(color)).wrap());
        }
        ui.label(
            RichText::new("Mehrere Namen mit Leerzeichen trennen, * und ? stehen für Muster.")
                .size(12.0)
                .color(palette.text_dim),
        );
    });
}

fn identity_rows(
    ui: &mut Ui,
    store: &crate::store::Store,
    form: &mut HostForm,
    issues: &[Issue],
    inherited: &Inherited,
) {
    let palette = theme::palette();
    let mut remove = None;
    let count = form.identities.len();
    for (index, row) in form.identities.iter_mut().enumerate() {
        let first = index == 0;
        labelled(ui, if first { "IdentityFile" } else { "" }, |ui, name| {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 120.0).max(80.0);
                let edit = TextEdit::singleline(&mut row.text)
                    .hint_text("~/.ssh/id_ed25519")
                    .desired_width(width)
                    .id_salt(row.id);
                let response = ui.add(edit);
                if first {
                    let _ = response.labelled_by(name);
                }
                key_menu(ui, store, row, ("Schlüssel", row.id));
                if ui
                    .add(Button::new("×"))
                    .on_hover_text("Entfernen")
                    .clicked()
                {
                    remove = Some(index);
                }
            });
            notes(ui, Some(row), issues, &Vec::new(), false);
        });
    }
    if count == 0 {
        labelled(ui, "IdentityFile", |ui, _| {
            ui.label(RichText::new("Keine Schlüsseldatei angegeben.").color(palette.text_dim));
        });
    }
    if let Some(index) = remove {
        form.remove_identity(index);
    }
    if !inherited.is_empty() {
        labelled(ui, "", |ui, _| {
            for (value, place) in inherited {
                ui.label(
                    RichText::new(format!("zusätzlich aus {place}: {value}"))
                        .size(12.0)
                        .color(palette.text_dim),
                );
            }
        });
    }
    labelled(ui, "", |ui, _| {
        ui.horizontal(|ui| {
            if theme::quiet(ui, "Schlüsseldatei hinzufügen").clicked() {
                form.add_identity("");
            }
            let mut picked = None;
            MenuButton::from_button(
                Button::new("Schlüssel wählen")
                    .fill(egui::Color32::TRANSPARENT)
                    .stroke(egui::Stroke::new(1.0, palette.card_stroke)),
            )
            .ui(ui, |ui| picked = key_choice(ui, store));
            if let Some(path) = picked {
                form.add_identity(&path);
            }
        });
    });
}

/// The menu of known keys; returns the chosen path.
fn key_choice(ui: &mut Ui, store: &crate::store::Store) -> Option<String> {
    let mut picked = None;
    if store.keys.is_empty() {
        ui.label("Keine Schlüssel in ~/.ssh.");
    }
    for key in &store.keys {
        if ui
            .button(format!("{}  ({})", key.name, key.algorithm))
            .clicked()
        {
            picked = Some(model::join_args(&[format!("~/.ssh/{}", key.name)]));
        }
    }
    picked
}

fn key_menu(ui: &mut Ui, store: &crate::store::Store, row: &mut Row, salt: (&str, u64)) {
    let mut picked = None;
    ui.push_id(salt, |ui| {
        MenuButton::new("Auswahl").ui(ui, |ui| picked = key_choice(ui, store));
    });
    if let Some(path) = picked {
        row.text = path;
    }
}

fn extra_rows(ui: &mut Ui, form: &mut HostForm, issues: &[Issue]) {
    let mut remove = None;
    for (index, row) in form.extra.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            let keyword = TextEdit::singleline(&mut row.keyword)
                .hint_text("Option")
                .desired_width(160.0)
                .id_salt(("keyword", row.id));
            ui.add(keyword);
            let width = (ui.available_width() - 40.0).max(80.0);
            let value = TextEdit::singleline(&mut row.text)
                .hint_text("Wert")
                .desired_width(width)
                .id_salt(row.id);
            ui.add(value);
            if ui
                .add(Button::new("×"))
                .on_hover_text("Entfernen")
                .clicked()
            {
                remove = Some(index);
            }
        });
        notes(ui, Some(row), issues, &Vec::new(), false);
    }
    if let Some(index) = remove {
        form.remove_extra(index);
    }
}

fn meta_card(ui: &mut Ui, editor: &mut Editor) {
    let Some(form) = &mut editor.form else {
        return;
    };
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_title(ui, "Einordnung (wird synchronisiert)");
        let meta = &mut form.meta;
        labelled(ui, "Gruppe", |ui, name| {
            let edit = TextEdit::singleline(&mut meta.group)
                .hint_text("z. B. Kunden")
                .desired_width(ui.available_width())
                .id_salt("hosts_group");
            let _ = ui.add(edit).labelled_by(name);
        });
        labelled(ui, "Tags", |ui, name| {
            let edit = TextEdit::singleline(&mut meta.tags)
                .hint_text("mit Komma getrennt")
                .desired_width(ui.available_width())
                .id_salt("hosts_tags");
            let _ = ui.add(edit).labelled_by(name);
        });
        labelled(ui, "Notizen", |ui, name| {
            let edit = TextEdit::multiline(&mut meta.notes)
                .desired_rows(3)
                .desired_width(ui.available_width())
                .id_salt("hosts_notes");
            let _ = ui.add(edit).labelled_by(name);
        });
        labelled(ui, "Favorit", |ui, _| {
            ui.checkbox(&mut meta.favorite, "oben in der Liste zeigen");
        });
        labelled(ui, "Startart-Vorgabe", |ui, name| {
            let shown = meta.launch.map_or("Standard der App", |mode| {
                MODES
                    .iter()
                    .find(|(candidate, _)| *candidate == mode)
                    .map_or("", |(_, label)| *label)
            });
            let combo = ComboBox::from_id_salt("hosts_launch")
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(meta.launch.is_none(), "Standard der App")
                        .clicked()
                    {
                        meta.launch = None;
                    }
                    for (mode, label) in MODES {
                        if ui
                            .selectable_label(meta.launch == Some(mode), label)
                            .clicked()
                        {
                            meta.launch = Some(mode);
                        }
                    }
                });
            let _ = combo.response.labelled_by(name);
        });
    });
}
