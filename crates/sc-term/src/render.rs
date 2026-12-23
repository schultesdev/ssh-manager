//! Palette, grid snapshot and drawing. The snapshot is taken under the terminal lock, runs are
//! built and drawn without it.

use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{TermMode, point_to_viewport};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, Context, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2, vec2};

/// Colours of a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Default text colour.
    pub foreground: Color32,
    /// Default background colour.
    pub background: Color32,
    /// Cursor colour.
    pub cursor: Color32,
    /// Background of selected cells.
    pub selection: Color32,
    /// The 16 ANSI colours: 8 normal, then 8 bright.
    pub ansi: [Color32; 16],
}

impl Default for Palette {
    fn default() -> Self {
        let c = |r, g, b| Color32::from_rgb(r, g, b);
        Self {
            foreground: c(0xd4, 0xd4, 0xd4),
            background: c(0x1e, 0x1e, 0x1e),
            cursor: c(0xe0, 0xe0, 0xe0),
            selection: c(0x26, 0x4f, 0x78),
            ansi: [
                c(0x1e, 0x1e, 0x1e),
                c(0xcd, 0x31, 0x31),
                c(0x0d, 0xbc, 0x79),
                c(0xe5, 0xe5, 0x10),
                c(0x24, 0x72, 0xc8),
                c(0xbc, 0x3f, 0xbc),
                c(0x11, 0xa8, 0xcd),
                c(0xe5, 0xe5, 0xe5),
                c(0x66, 0x66, 0x66),
                c(0xf1, 0x4c, 0x4c),
                c(0x23, 0xd1, 0x8b),
                c(0xf5, 0xf5, 0x43),
                c(0x3b, 0x8e, 0xea),
                c(0xd6, 0x70, 0xd6),
                c(0x29, 0xb8, 0xdb),
                c(0xff, 0xff, 0xff),
            ],
        }
    }
}

impl Palette {
    /// Colour of an alacritty colour index (see `alacritty_terminal::term::color`).
    pub(crate) fn indexed(&self, index: usize) -> Color32 {
        match index {
            0..=15 => self.ansi[index],
            16..=231 => {
                let i = index - 16;
                let level = |n: usize| [0u8, 95, 135, 175, 215, 255][n];
                Color32::from_rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
            }
            232..=255 => {
                let v = 8 + 10 * (index - 232) as u8;
                Color32::from_rgb(v, v, v)
            }
            257 => self.background,
            268 => dim(self.foreground),
            258 => self.cursor,
            259..=266 => dim(self.ansi[index - 259]),
            _ => self.foreground,
        }
    }

    /// Colour for a `ColorRequest` (OSC 4/10/11/12 queries).
    pub(crate) fn rgb(&self, index: usize) -> Rgb {
        let c = self.indexed(index);
        Rgb {
            r: c.r(),
            g: c.g(),
            b: c.b(),
        }
    }
}

fn dim(c: Color32) -> Color32 {
    let scale = |v: u8| (u16::from(v) * 2 / 3) as u8;
    Color32::from_rgb(scale(c.r()), scale(c.g()), scale(c.b()))
}

fn from_rgb(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

/// Resolves a cell colour. Bold turns the first eight ANSI foreground colours bright.
fn resolve(
    color: Color,
    colors: &Colors,
    palette: &Palette,
    flags: Flags,
    foreground: bool,
) -> Color32 {
    let bright = |i: usize| {
        if foreground && flags.contains(Flags::BOLD) && i < 8 {
            i + 8
        } else {
            i
        }
    };
    let index = match color {
        Color::Spec(rgb) => return from_rgb(rgb),
        Color::Indexed(i) => bright(usize::from(i)),
        Color::Named(NamedColor::BrightForeground) => 256,
        Color::Named(name) => bright(name as usize),
    };
    let resolved = colors[index]
        .map(from_rgb)
        .unwrap_or_else(|| palette.indexed(index));
    if foreground && flags.contains(Flags::DIM) && !flags.contains(Flags::BOLD) {
        dim(resolved)
    } else {
        resolved
    }
}

/// One cell of the visible grid with resolved colours.
#[derive(Debug, Clone)]
pub(crate) struct CellSnap {
    pub ch: char,
    pub zerowidth: Option<Box<[char]>>,
    pub fg: Color32,
    pub bg: Color32,
    pub flags: Flags,
}

/// The visible grid, copied out of the terminal.
#[derive(Debug)]
pub(crate) struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<CellSnap>,
    /// Viewport position and shape of a visible cursor.
    pub cursor: Option<(usize, usize, CursorShape)>,
    pub display_offset: usize,
    pub history: usize,
    pub mode: TermMode,
}

impl Snapshot {
    pub(crate) fn row(&self, row: usize) -> &[CellSnap] {
        &self.cells[row * self.cols..(row + 1) * self.cols]
    }
}

/// Copies the visible cells. A block cursor of a focused terminal is applied to the cell colours.
pub(crate) fn capture<T: EventListener>(
    term: &Term<T>,
    palette: &Palette,
    focused: bool,
) -> Snapshot {
    let cols = term.columns();
    let rows = term.screen_lines();
    let content = term.renderable_content();
    let blank = CellSnap {
        ch: ' ',
        zerowidth: None,
        fg: palette.foreground,
        bg: palette.background,
        flags: Flags::empty(),
    };
    let mut cells = vec![blank; cols * rows];
    for cell in content.display_iter {
        let Some(at) = point_to_viewport(content.display_offset, cell.point) else {
            continue;
        };
        if at.column.0 >= cols || at.line >= rows {
            continue;
        }
        let flags = cell.flags;
        let mut fg = resolve(cell.fg, content.colors, palette, flags, true);
        let mut bg = resolve(cell.bg, content.colors, palette, flags, false);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if content
            .selection
            .is_some_and(|range| range.contains(cell.point))
        {
            bg = palette.selection;
            fg = palette.foreground;
        }
        if flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        cells[at.line * cols + at.column.0] = CellSnap {
            ch: cell.c,
            zerowidth: cell.zerowidth().map(Box::from),
            fg,
            bg,
            flags,
        };
    }
    let cursor = point_to_viewport(content.display_offset, content.cursor.point)
        .filter(|at| at.column.0 < cols && at.line < rows)
        .filter(|_| content.cursor.shape != CursorShape::Hidden)
        .map(|at| {
            let shape = if content.cursor.shape == CursorShape::Block && !focused {
                CursorShape::HollowBlock
            } else {
                content.cursor.shape
            };
            (at.column.0, at.line, shape)
        });
    if let Some((col, row, CursorShape::Block)) = cursor {
        let wide = cells[row * cols + col].flags.contains(Flags::WIDE_CHAR);
        for cell in cells[row * cols + col..]
            .iter_mut()
            .take(if wide { 2 } else { 1 })
        {
            cell.bg = palette.cursor;
            cell.fg = palette.background;
        }
    }
    Snapshot {
        cols,
        rows,
        cells,
        cursor,
        display_offset: content.display_offset,
        history: term.history_size(),
        mode: content.mode,
    }
}

/// A horizontal span of cells with one background colour.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BgRun {
    pub col: usize,
    pub len: usize,
    pub color: Color32,
}

/// Text starting at cell `col`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TextRun {
    pub col: usize,
    pub text: String,
    pub color: Color32,
    pub italic: bool,
}

fn is_spacer(flags: Flags) -> bool {
    flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
}

/// Builds background and text runs of one row.
///
/// Plain ASCII cells of equal style share a run, as the font advance equals the cell width. Wide,
/// zero-width and non-ASCII cells get a run of their own at their exact column, because their
/// glyph advance may differ from the cell grid.
pub(crate) fn layout_row(row: &[CellSnap], default_bg: Color32) -> (Vec<BgRun>, Vec<TextRun>) {
    let mut backgrounds: Vec<BgRun> = Vec::new();
    for (col, cell) in row.iter().enumerate() {
        if cell.bg == default_bg {
            continue;
        }
        match backgrounds.last_mut() {
            Some(run) if run.color == cell.bg && run.col + run.len == col => run.len += 1,
            _ => backgrounds.push(BgRun {
                col,
                len: 1,
                color: cell.bg,
            }),
        }
    }

    let mut runs: Vec<TextRun> = Vec::new();
    let mut open: Option<TextRun> = None;
    for (col, cell) in row.iter().enumerate() {
        if is_spacer(cell.flags) {
            continue;
        }
        let italic = cell.flags.contains(Flags::ITALIC);
        let blank = cell.ch.is_control() || (cell.ch == ' ' && cell.zerowidth.is_none());
        let plain = cell.ch.is_ascii()
            && !cell.flags.contains(Flags::WIDE_CHAR)
            && cell.zerowidth.is_none();
        if plain {
            let continues = open.as_ref().is_some_and(|run| {
                run.color == cell.fg && run.italic == italic && run.col + run.text.len() == col
            });
            if !continues {
                close(&mut open, &mut runs);
                if blank {
                    continue;
                }
                open = Some(TextRun {
                    col,
                    text: String::new(),
                    color: cell.fg,
                    italic,
                });
            }
            if let Some(run) = open.as_mut() {
                run.text.push(if blank { ' ' } else { cell.ch });
            }
        } else {
            close(&mut open, &mut runs);
            let mut text = cell.ch.to_string();
            text.extend(cell.zerowidth.iter().flat_map(|z| z.iter()));
            runs.push(TextRun {
                col,
                text,
                color: cell.fg,
                italic,
            });
        }
    }
    close(&mut open, &mut runs);
    (backgrounds, runs)
}

fn close(open: &mut Option<TextRun>, runs: &mut Vec<TextRun>) {
    if let Some(mut run) = open.take() {
        run.text.truncate(run.text.trim_end().len());
        if !run.text.is_empty() {
            runs.push(run);
        }
    }
}

/// Everything [`paint`] needs besides the snapshot.
pub(crate) struct PaintParams<'a> {
    pub rect: Rect,
    pub cell: Vec2,
    /// See [`cell_size`].
    pub letter_spacing: f32,
    pub font: &'a FontId,
    pub palette: &'a Palette,
    pub preedit: &'a str,
}

/// Draws the snapshot into `params.rect`.
pub(crate) fn paint(painter: &Painter, snap: &Snapshot, params: &PaintParams<'_>) {
    let PaintParams {
        rect,
        cell,
        letter_spacing,
        font,
        palette,
        preedit,
    } = *params;
    painter.rect_filled(rect, 0.0, palette.background);
    let x_of = |col: usize| rect.min.x + col as f32 * cell.x;
    let y_of = |row: usize| rect.min.y + row as f32 * cell.y;

    for row in 0..snap.rows {
        let cells = snap.row(row);
        let (backgrounds, runs) = layout_row(cells, palette.background);
        for run in backgrounds {
            let min = pos2(x_of(run.col), y_of(row));
            painter.rect_filled(
                Rect::from_min_size(min, vec2(cell.x * run.len as f32, cell.y)),
                0.0,
                run.color,
            );
        }
        for run in runs {
            text(
                painter,
                pos2(x_of(run.col), y_of(row)),
                &run,
                font,
                letter_spacing,
            );
        }
        decorations(painter, cells, row, rect.min, cell);
    }

    if let Some((col, row, shape)) = snap.cursor {
        cursor(painter, shape, col, row, snap, params);
    }
    if !preedit.is_empty()
        && let Some((col, row, _)) = snap.cursor
    {
        let at = pos2(x_of(col), y_of(row));
        let galley = painter.layout_no_wrap(preedit.to_owned(), font.clone(), palette.foreground);
        let area = Rect::from_min_size(at, galley.size());
        painter.rect_filled(area, 0.0, palette.background);
        painter.galley(at, galley, palette.foreground);
        let y = area.bottom() - 1.0;
        painter.line_segment(
            [pos2(area.left(), y), pos2(area.right(), y)],
            Stroke::new(1.0, palette.foreground),
        );
    }
    scrollbar(painter, snap, rect);
}

/// Size of a cell in points, a whole number of pixels, and the spacing that
/// makes text advance by exactly one cell per character.
///
/// The advance is taken from laid-out text: `Fonts::glyph_width` ignores the
/// scale of a font tweak, and the layout does not round to pixels.
pub(crate) fn cell_size(ctx: &Context, font: &FontId) -> (Vec2, f32) {
    const SAMPLE: usize = 64;
    let galley = ctx.fonts_mut(|fonts| {
        fonts.layout_no_wrap("M".repeat(SAMPLE), font.clone(), Color32::PLACEHOLDER)
    });
    let ppp = ctx.pixels_per_point();
    let snap = |v: f32| ((v * ppp).round().max(1.0)) / ppp;
    let advance = galley.size().x / SAMPLE as f32;
    let cell = vec2(snap(advance), snap(galley.size().y));
    (cell, cell.x - advance)
}

fn text(painter: &Painter, at: Pos2, run: &TextRun, font: &FontId, letter_spacing: f32) {
    let galley = painter.layout_job(job(run, font, letter_spacing));
    painter.galley(at, galley, run.color);
}

fn job(run: &TextRun, font: &FontId, letter_spacing: f32) -> LayoutJob {
    let format = TextFormat {
        font_id: font.clone(),
        color: run.color,
        italics: run.italic,
        extra_letter_spacing: letter_spacing,
        ..TextFormat::default()
    };
    let mut job = LayoutJob::default();
    job.append(&run.text, 0.0, format);
    job
}

fn decorations(painter: &Painter, cells: &[CellSnap], row: usize, origin: Pos2, cell: Vec2) {
    for (col, c) in cells.iter().enumerate() {
        let underline = c.flags.intersects(Flags::ALL_UNDERLINES);
        let strike = c.flags.contains(Flags::STRIKEOUT);
        if !underline && !strike {
            continue;
        }
        let left = origin.x + col as f32 * cell.x;
        let top = origin.y + row as f32 * cell.y;
        let stroke = Stroke::new(1.0, c.fg);
        let line = |y: f32| painter.line_segment([pos2(left, y), pos2(left + cell.x, y)], stroke);
        if underline {
            line(top + cell.y - 1.5);
            if c.flags.contains(Flags::DOUBLE_UNDERLINE) {
                line(top + cell.y - 3.5);
            }
        }
        if strike {
            line(top + cell.y * 0.5);
        }
    }
}

fn cursor(
    painter: &Painter,
    shape: CursorShape,
    col: usize,
    row: usize,
    snap: &Snapshot,
    p: &PaintParams<'_>,
) {
    let wide = snap.row(row)[col].flags.contains(Flags::WIDE_CHAR);
    let width = p.cell.x * if wide { 2.0 } else { 1.0 };
    let min = pos2(
        p.rect.min.x + col as f32 * p.cell.x,
        p.rect.min.y + row as f32 * p.cell.y,
    );
    let area = Rect::from_min_size(min, vec2(width, p.cell.y));
    let color = p.palette.cursor;
    match shape {
        CursorShape::Block | CursorShape::Hidden => {}
        CursorShape::HollowBlock => {
            painter.rect_stroke(area, 0.0, Stroke::new(1.0, color), StrokeKind::Inside);
        }
        CursorShape::Underline => {
            let bar = Rect::from_min_max(pos2(area.left(), area.bottom() - 2.0), area.max);
            painter.rect_filled(bar, 0.0, color);
        }
        CursorShape::Beam => {
            let bar = Rect::from_min_size(area.min, vec2(2.0, area.height()));
            painter.rect_filled(bar, 0.0, color);
        }
    }
}

fn scrollbar(painter: &Painter, snap: &Snapshot, rect: Rect) {
    if snap.history == 0 || snap.display_offset == 0 || snap.mode.contains(TermMode::ALT_SCREEN) {
        return;
    }
    let total = (snap.history + snap.rows) as f32;
    let height = (rect.height() * snap.rows as f32 / total)
        .max(12.0)
        .min(rect.height());
    let above = (snap.history - snap.display_offset) as f32 / total;
    let top = rect.min.y + (rect.height() * above).min(rect.height() - height);
    let thumb = Rect::from_min_size(pos2(rect.max.x - 5.0, top), vec2(4.0, height));
    painter.rect_filled(thumb, 2.0, Color32::from_white_alpha(70));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The last character of a long line must sit in its cell, whatever the
    /// font size, screen scale and font tweak.
    #[test]
    fn long_lines_stay_on_the_grid() {
        for (tweak, ppp, size) in [(1.0, 1.0, 14.0), (1.06, 1.0, 14.0), (1.06, 1.25, 13.0)] {
            let ctx = Context::default();
            let mut fonts = egui::FontDefinitions::default();
            for data in fonts.font_data.values_mut() {
                std::sync::Arc::make_mut(data).tweak.scale = tweak;
            }
            ctx.set_fonts(fonts);
            ctx.set_pixels_per_point(ppp);
            let font = FontId::monospace(size);
            for _ in 0..2 {
                let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let (cell, letter_spacing) = cell_size(ui.ctx(), &font);
                    let run = TextRun {
                        col: 0,
                        text: "m".repeat(200),
                        color: Color32::WHITE,
                        italic: false,
                    };
                    let galley = ui.painter().layout_job(job(&run, &font, letter_spacing));
                    let last = galley.rows[0].glyphs[199].pos.x;
                    let off = (last - 199.0 * cell.x).abs() * ui.ctx().pixels_per_point();
                    assert!(off <= 1.0, "off by {off} px at {tweak}, {ppp}, {size}");
                });
                output.drop_without_applying_deltas();
            }
        }
    }

    #[test]
    fn named_colour_indices() {
        let p = Palette::default();
        assert_eq!(p.indexed(256), p.foreground);
        assert_eq!(p.indexed(257), p.background);
        assert_eq!(p.indexed(268), dim(p.foreground));
        assert_ne!(p.indexed(268), p.background);
    }
}
