//! The side panel: search, hosts by group, general rules, notes.

use egui::text::LayoutJob;
use egui::{
    Button, FontId, Id, Popup, Rect, RichText, Sense, SetOpenCommand, TextEdit, Ui, pos2, vec2,
};

use super::catalog::{self, HostRow};
use super::detail::MODES;
use super::{Cmd, HostsView, Open, Target, file_of};
use crate::core::Core;
use crate::gui::icons::{self, Icon};
use crate::gui::theme;

/// Height of a host row, marked or not: a row that grows would move the
/// others away from the pointer between the two clicks of a double click.
const ROW_HEIGHT: f32 = 46.0;
/// Side length of the buttons of a row.
const ROW_BUTTON: f32 = 26.0;

impl HostsView {
    /// Draws the list.
    pub(super) fn list_ui(&mut self, core: &Core, ui: &mut Ui, cmds: &mut Vec<Cmd>) {
        let palette = theme::palette();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 66.0).max(80.0);
            ui.add(
                TextEdit::singleline(&mut self.query)
                    .hint_text("Suchen …")
                    .desired_width(width),
            );
            if theme::primary(ui, "Neu").clicked() {
                cmds.push(Cmd::Open(Open::New {
                    form: None,
                    local: false,
                }));
            }
        });
        ui.add_space(6.0);
        let busy = self.ssh_g.is_some();
        let Some(cache) = &self.cache else {
            return;
        };
        let sections = catalog::sections(&cache.rows, &self.query);
        egui::ScrollArea::vertical()
            .id_salt("hosts_list")
            .auto_shrink(false)
            .show(ui, |ui| {
                if sections.is_empty() {
                    ui.add_space(12.0);
                    let text = if cache.rows.is_empty() {
                        "Noch keine Hosts."
                    } else {
                        "Nichts gefunden."
                    };
                    ui.label(egui::RichText::new(text).color(palette.text_dim));
                }
                let grouped = sections.iter().any(|section| section.group.is_some());
                for section in &sections {
                    if grouped {
                        ui.add_space(8.0);
                        theme::section_label(ui, section.group.as_deref().unwrap_or("Ohne Gruppe"));
                        ui.add_space(2.0);
                    }
                    for &index in &section.rows {
                        let row = &cache.rows[index];
                        let selected = self.selected.as_deref() == Some(row.alias.as_str());
                        host_row(ui, row, selected, cmds, |ui, cmds| {
                            row_menu(ui, core, &row.alias, busy, cmds);
                        });
                    }
                }
                if !cache.rules.is_empty() {
                    ui.add_space(10.0);
                    egui::CollapsingHeader::new("Allgemeine Regeln").show(ui, |ui| {
                        for entry in &cache.rules {
                            let text = if entry.file.is_empty() {
                                entry.label.clone()
                            } else {
                                format!("{}  ({})", entry.label, entry.file)
                            };
                            let button = egui::Button::selectable(false, text)
                                .min_size(vec2(ui.available_width(), 26.0));
                            if ui.add(button).clicked() {
                                cmds.push(Cmd::Open(Open::Rule(entry.rule.clone())));
                            }
                        }
                    });
                }
                if !cache.notes.is_empty() {
                    ui.add_space(6.0);
                    let title = format!("Hinweise zur Konfiguration ({})", cache.notes.len());
                    egui::CollapsingHeader::new(egui::RichText::new(title).color(palette.text_dim))
                        .show(ui, |ui| {
                            for note in &cache.notes {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(note)
                                            .size(12.0)
                                            .color(palette.text_dim),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                }
            });
    }
}

/// A one-line galley that ends with an ellipsis when it does not fit.
fn clipped(
    ui: &Ui,
    text: &str,
    font: FontId,
    color: egui::Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap.max_width = width;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.painter().layout_job(job)
}

/// One host: alias and `user@host:port`, favourites marked by a dot.
///
/// A click marks the row, a double click connects. The buttons show up under
/// the pointer already, not only after the click that marks the row:
/// otherwise the second click of a double click could hit a button that was
/// not there before the first.
fn host_row(
    ui: &mut Ui,
    row: &HostRow,
    selected: bool,
    cmds: &mut Vec<Cmd>,
    menu: impl Fn(&mut Ui, &mut Vec<Cmd>),
) {
    let palette = theme::palette();
    let alias = &row.alias;
    // The id depends on the alias only, so that an open menu survives changes
    // of the rows above.
    let id = Id::unique(("host-row", alias));
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW_HEIGHT));
    let ids = [id.with("connect"), id.with("edit"), id.with("more")];
    // Before the row reacts: on Tab it hands the focus on right away, and the
    // buttons have to be there to receive it.
    let focused = ui.memory(|memory| {
        memory.has_focus(id) || ids.iter().any(|button| memory.has_focus(*button))
    });
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::accesskit::Role::Button, true, selected, alias)
    });
    let menu_open = Popup::is_id_open(ui.ctx(), ids[2].with("popup"));
    let active = selected || focused || menu_open || ui.rect_contains_pointer(rect);

    let painter = ui.painter();
    if selected {
        painter.rect(
            rect,
            8,
            palette.accent_dim,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    } else if active {
        painter.rect_filled(rect, 8, palette.card);
    }
    icons::focus_ring(painter, rect, &response);
    let left = rect.left() + 12.0;
    let buttons = if active { 3.0 * ROW_BUTTON + 6.0 } else { 0.0 };
    let right = rect.right() - 8.0 - buttons;
    let title_left = left + if row.favorite { 14.0 } else { 0.0 };
    let title = clipped(
        ui,
        alias,
        FontId::proportional(14.5),
        palette.text,
        right - title_left,
    );
    let summary = clipped(
        ui,
        &row.summary,
        FontId::proportional(12.5),
        palette.text_dim,
        right - left,
    );
    if row.favorite {
        let center = pos2(left + 4.0, rect.top() + 6.0 + title.size().y / 2.0);
        painter.circle_filled(center, 4.0, palette.warning);
    }
    painter.galley(pos2(title_left, rect.top() + 6.0), title, palette.text);
    painter.galley(pos2(left, rect.top() + 25.0), summary, palette.text_dim);

    let mut secondary = response.secondary_clicked();
    if active {
        let place = |index: f32| {
            let center = pos2(
                rect.right() - 6.0 - ROW_BUTTON * (2.5 - index),
                rect.center().y,
            );
            Rect::from_center_size(center, vec2(ROW_BUTTON, ROW_BUTTON))
        };
        let button = |index: usize, icon, tooltip: &str| {
            let name = format!("{tooltip}: {alias}");
            icons::button_at(ui, place(index as f32), ids[index], icon, &name, tooltip)
        };
        let connect = button(0, Icon::Connect, "Verbinden");
        let edit = button(1, Icon::Edit, "Bearbeiten");
        let more = button(2, Icon::More, "Weitere Aktionen");
        // Quick further clicks do not start further sessions.
        let again = connect.double_clicked() || connect.triple_clicked();
        if connect.clicked() && !again {
            cmds.push(Cmd::Select(alias.clone()));
            cmds.push(Cmd::Connect(alias.clone(), None));
        }
        if edit.clicked() {
            cmds.push(Cmd::Select(alias.clone()));
            cmds.push(Cmd::Open(Open::Host(alias.clone())));
        }
        if more.clicked() {
            cmds.push(Cmd::Select(alias.clone()));
        }
        Popup::menu(&more).show(|ui| menu(ui, cmds));
        secondary |= [connect, edit, more]
            .iter()
            .any(egui::Response::secondary_clicked);
    }
    if response.clicked() || secondary {
        cmds.push(Cmd::Select(alias.clone()));
    }
    if response.double_clicked() {
        cmds.push(Cmd::Connect(alias.clone(), None));
    }
    let mut popup = Popup::context_menu(&response);
    if secondary {
        popup = popup.open_memory(Some(SetOpenCommand::Bool(true)));
    }
    popup.show(|ui| menu(ui, cmds));
    response.on_hover_text(if row.tags.is_empty() {
        row.summary.clone()
    } else {
        format!("{}\nTags: {}", row.summary, row.tags.join(", "))
    });
}

/// The menu of a host, behind its button and the right mouse button.
fn row_menu(ui: &mut Ui, core: &Core, alias: &str, busy: bool, cmds: &mut Vec<Cmd>) {
    let own = || alias.to_owned();
    let before = cmds.len();
    ui.set_min_width(200.0);
    if ui.button("Verbinden").clicked() {
        cmds.push(Cmd::Connect(own(), None));
    }
    let default = core.store.meta.launch_mode(alias);
    ui.menu_button("Startart", |ui| {
        ui.label(RichText::new("Nur dieser Start").color(theme::palette().text_dim));
        for (mode, name) in MODES {
            if ui.add(Button::selectable(mode == default, name)).clicked() {
                cmds.push(Cmd::Connect(own(), Some(mode)));
            }
        }
    });
    ui.separator();
    if ui.button("Bearbeiten").clicked() {
        cmds.push(Cmd::Open(Open::Host(own())));
    }
    if ui.button("Duplizieren").clicked() {
        cmds.push(Cmd::Duplicate(own()));
    }
    if ui.button("Tunnel anlegen").clicked() {
        cmds.push(Cmd::NewTunnel(own()));
    }
    let label = if busy {
        "ssh -G läuft …"
    } else {
        "Effektive Einstellungen (ssh -G)"
    };
    if ui.add_enabled(!busy, Button::new(label)).clicked() {
        cmds.push(Cmd::SshG(own()));
    }
    ui.separator();
    let writable = file_of(&core.store, alias).is_some();
    let delete = Button::new(RichText::new("Löschen").color(theme::palette().error));
    if ui
        .add_enabled(writable, delete)
        .on_disabled_hover_text("Die Datei liegt außerhalb von ~/.ssh und wird nicht verändert.")
        .clicked()
    {
        cmds.push(Cmd::Delete(Target::Host(own())));
    }
    // A click closes the menu by itself, the keyboard does not.
    if cmds.len() > before {
        ui.close();
    }
}
