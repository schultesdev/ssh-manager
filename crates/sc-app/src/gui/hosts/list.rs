//! The left side: search, hosts by group, general rules, notes.

use egui::text::LayoutJob;
use egui::{FontId, Response, Sense, TextEdit, Ui, vec2};

use super::catalog::{self, HostRow};
use super::{Cmd, HostsView, Open, Target};
use crate::core::Core;
use crate::gui::theme;

/// Height of a host row.
const ROW_HEIGHT: f32 = 46.0;

impl HostsView {
    /// Draws the list pane.
    pub(super) fn list_ui(&mut self, _core: &mut Core, ui: &mut Ui, cmds: &mut Vec<Cmd>) {
        let palette = theme::palette();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 108.0).max(80.0);
            ui.add(
                TextEdit::singleline(&mut self.query)
                    .hint_text("Suchen …")
                    .desired_width(width),
            );
            if theme::primary(ui, "Neu").clicked() {
                cmds.push(Cmd::Open(Open::New(None)));
            }
        });
        ui.add_space(6.0);
        let selected_alias = self.selected_alias().map(str::to_owned);
        let selected_rule = match self.editor.as_ref().map(|editor| &editor.target) {
            Some(Target::Rule(rule)) => Some(rule.clone()),
            _ => None,
        };
        let Some(cache) = &self.cache else {
            return;
        };
        let sections = catalog::sections(&cache.rows, &self.query);
        egui::ScrollArea::vertical()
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
                        let selected = selected_alias.as_deref() == Some(row.alias.as_str());
                        let response = host_row(ui, row, selected);
                        if response.clicked() || response.double_clicked() {
                            cmds.push(Cmd::Open(Open::Host(row.alias.clone())));
                        }
                        if response.double_clicked() {
                            cmds.push(Cmd::ConnectTo(row.alias.clone()));
                        }
                    }
                }
                if !cache.rules.is_empty() {
                    ui.add_space(10.0);
                    let open = selected_rule.is_some().then_some(true);
                    egui::CollapsingHeader::new("Allgemeine Regeln")
                        .open(open)
                        .show(ui, |ui| {
                            for entry in &cache.rules {
                                let selected = selected_rule.as_ref() == Some(&entry.rule);
                                let text = if entry.file.is_empty() {
                                    entry.label.clone()
                                } else {
                                    format!("{}  ({})", entry.label, entry.file)
                                };
                                let button = egui::Button::selectable(selected, text)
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
fn host_row(ui: &mut Ui, row: &HostRow, selected: bool) -> Response {
    let palette = theme::palette();
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, true, selected, row.alias.as_str())
    });
    let painter = ui.painter();
    if selected {
        painter.rect(
            rect,
            8,
            palette.accent_dim,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    } else if response.hovered() {
        painter.rect_filled(rect, 8, palette.card);
    }
    let left = rect.left() + 12.0;
    let right = rect.right() - 12.0 - if row.favorite { 14.0 } else { 0.0 };
    let title = clipped(
        ui,
        &row.alias,
        FontId::proportional(14.5),
        palette.text,
        right - left,
    );
    let summary = clipped(
        ui,
        &row.summary,
        FontId::proportional(12.5),
        palette.text_dim,
        right - left,
    );
    let painter = ui.painter();
    painter.galley(egui::pos2(left, rect.top() + 6.0), title, palette.text);
    painter.galley(
        egui::pos2(left, rect.top() + 25.0),
        summary,
        palette.text_dim,
    );
    if row.favorite {
        painter.circle_filled(
            egui::pos2(rect.right() - 14.0, rect.top() + 14.0),
            4.0,
            palette.warning,
        );
    }
    response.on_hover_text(if row.tags.is_empty() {
        row.summary.clone()
    } else {
        format!("{}\nTags: {}", row.summary, row.tags.join(", "))
    })
}
