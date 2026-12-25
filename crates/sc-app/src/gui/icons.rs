//! Icons painted with lines, so that they look the same everywhere and do
//! not depend on the glyphs of a font, and the buttons made from them.
//!
//! An icon carries no text. Every button therefore has a name for screen
//! readers and a tooltip.

use egui::accesskit::Role;
use egui::{Color32, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, WidgetInfo};
use egui::{pos2, vec2};

use super::theme;

/// Side length of the button of the rail.
const RAIL_BUTTON: f32 = 40.0;

/// The icons of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// Two stacked servers: the connections.
    Hosts,
    /// Arrows in both directions: the tunnels.
    Tunnels,
    /// A gear: the menu of the rarely used pages.
    Menu,
    /// A triangle: connect.
    Connect,
    /// A pencil: edit.
    Edit,
    /// Three dots: more actions.
    More,
}

/// A mark in the corner of an icon of the rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Nothing to report.
    None,
    /// So many things are running.
    Count(usize),
    /// Something needs attention.
    Attention,
    /// Something failed.
    Failed,
}

/// Paints `icon` into the square `rect`.
pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    // Coordinates from 0 to 1 inside of the square.
    let at = |x: f32, y: f32| -> Pos2 { rect.min + rect.size() * vec2(x, y) };
    let unit = rect.width();
    let stroke = Stroke::new((unit * 0.085).max(1.2), color);
    let line = |points: Vec<Pos2>| painter.add(Shape::line(points, stroke));
    match icon {
        Icon::Hosts => {
            for top in [0.12, 0.54] {
                let body = Rect::from_min_max(at(0.06, top), at(0.94, top + 0.34));
                painter.rect_stroke(body, unit * 0.08, stroke, egui::StrokeKind::Middle);
                painter.circle_filled(at(0.25, top + 0.17), unit * 0.055, color);
                line(vec![at(0.5, top + 0.17), at(0.76, top + 0.17)]);
            }
        }
        Icon::Tunnels => {
            line(vec![at(0.06, 0.32), at(0.92, 0.32)]);
            line(vec![at(0.7, 0.1), at(0.92, 0.32), at(0.7, 0.54)]);
            line(vec![at(0.94, 0.7), at(0.08, 0.7)]);
            line(vec![at(0.3, 0.48), at(0.08, 0.7), at(0.3, 0.92)]);
        }
        Icon::Menu => {
            let center = rect.center();
            let (inner, outer) = (unit * 0.3, unit * 0.46);
            painter.circle_stroke(center, inner, stroke);
            painter.circle_stroke(center, unit * 0.1, stroke);
            for tooth in 0..8 {
                let direction = egui::Vec2::angled(std::f32::consts::TAU * tooth as f32 / 8.0);
                painter.line_segment(
                    [center + direction * inner, center + direction * outer],
                    Stroke::new(unit * 0.15, color),
                );
            }
        }
        Icon::Connect => {
            let points = vec![at(0.24, 0.12), at(0.86, 0.5), at(0.24, 0.88)];
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }
        Icon::Edit => {
            line(vec![
                at(0.08, 0.92),
                at(0.15, 0.65),
                at(0.7, 0.1),
                at(0.9, 0.3),
                at(0.35, 0.85),
                at(0.08, 0.92),
            ]);
            line(vec![at(0.56, 0.24), at(0.76, 0.44)]);
        }
        Icon::More => {
            for x in [0.14, 0.5, 0.86] {
                painter.circle_filled(at(x, 0.5), unit * 0.1, color);
            }
        }
    }
}

/// A button of the rail. `name` is what screen readers say, `state` describes
/// the mark in words; the tooltip shows both.
pub fn rail_button(
    ui: &mut Ui,
    icon: Icon,
    name: &str,
    state: Option<&str>,
    selected: bool,
    mark: Mark,
) -> Response {
    let palette = theme::palette();
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(RAIL_BUTTON), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, name));
    if let Some(state) = state {
        ui.ctx()
            .accesskit_node_builder(response.id, |node| node.set_description(state));
    }
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 8, palette.accent_dim);
    } else if response.hovered() {
        painter.rect_filled(rect, 8, palette.card);
    }
    focus_ring(painter, rect, &response);
    let color = if selected {
        palette.accent
    } else if response.hovered() {
        palette.text
    } else {
        palette.text_dim
    };
    paint(painter, rect.shrink(10.0), icon, color);
    let corner = pos2(rect.right() - 7.0, rect.top() + 8.0);
    let dot = |color| {
        painter.circle_filled(corner, 6.0, palette.panel);
        painter.circle_filled(corner, 4.5, color);
    };
    match mark {
        Mark::None => {}
        Mark::Attention => dot(palette.warning),
        Mark::Failed => dot(palette.error),
        Mark::Count(count) => {
            painter.circle_filled(corner, 8.0, palette.success);
            let text = if count > 9 {
                "9+".to_owned()
            } else {
                count.to_string()
            };
            painter.text(
                corner,
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(10.5),
                palette.panel,
            );
        }
    }
    response.on_hover_text(match state {
        Some(state) => format!("{name}: {state}"),
        None => name.to_owned(),
    })
}

/// A small button at a fixed place, on top of a row. `name` says also which
/// row is meant, `tooltip` only what happens.
pub fn button_at(ui: &Ui, rect: Rect, id: Id, icon: Icon, name: &str, tooltip: &str) -> Response {
    let palette = theme::palette();
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, 6, palette.card_stroke);
    }
    focus_ring(painter, rect, &response);
    let color = match icon {
        Icon::Connect => palette.success,
        _ if response.hovered() => palette.text,
        _ => palette.text_dim,
    };
    paint(painter, rect.shrink(rect.width() * 0.25), icon, color);
    response.on_hover_text(tooltip)
}

/// Shows the keyboard focus of a widget that is painted by hand.
pub fn focus_ring(painter: &Painter, rect: Rect, response: &Response) {
    if response.has_focus() {
        let stroke = Stroke::new(1.0, theme::palette().accent);
        painter.rect_stroke(rect, 8, stroke, egui::StrokeKind::Inside);
    }
}
