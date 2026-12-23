//! Mouse helpers: report encoding, click counting and pixel to cell mapping.

use alacritty_terminal::index::Side;
use egui::{Modifiers, Pos2, Vec2};

/// Button codes of the X10/SGR mouse protocols.
pub(crate) const MOTION: u8 = 32;
pub(crate) const WHEEL_UP: u8 = 64;
pub(crate) const WHEEL_DOWN: u8 = 65;
pub(crate) const NO_BUTTON: u8 = 3;

/// Encodes a mouse report for the 0-based cell `col`/`row`.
///
/// `code` is the button code including [`MOTION`]. `None` if the cell does not fit the
/// legacy encoding.
pub(crate) fn report(
    code: u8,
    m: Modifiers,
    col: usize,
    row: usize,
    release: bool,
    sgr: bool,
) -> Option<Vec<u8>> {
    let mods = 4 * u8::from(m.shift) + 8 * u8::from(m.alt) + 16 * u8::from(m.ctrl);
    if sgr {
        let end = if release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{};{};{}{end}", code | mods, col + 1, row + 1).into_bytes());
    }
    let code = if release {
        NO_BUTTON | mods
    } else {
        code | mods
    };
    let x = u8::try_from(col + 33).ok()?;
    let y = u8::try_from(row + 33).ok()?;
    Some(vec![0x1b, b'[', b'M', 32 + code, x, y])
}

/// The cell under `pos`, clamped into the grid, and the half of the cell `pos` is in.
pub(crate) fn locate(
    origin: Pos2,
    cell: Vec2,
    pos: Pos2,
    cols: usize,
    rows: usize,
) -> (usize, usize, Side) {
    let x = (pos.x - origin.x) / cell.x;
    let y = (pos.y - origin.y) / cell.y;
    let last_col = cols.saturating_sub(1);
    let col = if x <= 0.0 {
        0
    } else {
        (x as usize).min(last_col)
    };
    let row = if y <= 0.0 {
        0
    } else {
        (y as usize).min(rows.saturating_sub(1))
    };
    let side = if x <= 0.0 {
        Side::Left
    } else if x >= cols as f32 || x.fract() >= 0.5 {
        Side::Right
    } else {
        Side::Left
    };
    (col, row, side)
}

/// Counts consecutive clicks for word and line selection.
#[derive(Debug, Default)]
pub(crate) struct ClickTracker {
    time: f64,
    pos: Pos2,
    count: u8,
}

impl ClickTracker {
    const INTERVAL: f64 = 0.4;
    const DISTANCE: f32 = 4.0;

    /// Registers a click and returns 1 (single), 2 (double) or 3 (triple, then wraps).
    pub(crate) fn register(&mut self, time: f64, pos: Pos2) -> u8 {
        let near = self.count > 0
            && time - self.time <= Self::INTERVAL
            && self.pos.distance(pos) <= Self::DISTANCE;
        self.count = if near { self.count % 3 + 1 } else { 1 };
        self.time = time;
        self.pos = pos;
        self.count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    #[test]
    fn sgr_reports() {
        let none = Modifiers::NONE;
        assert_eq!(report(0, none, 0, 0, false, true).unwrap(), b"\x1b[<0;1;1M");
        assert_eq!(report(0, none, 9, 4, true, true).unwrap(), b"\x1b[<0;10;5m");
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            report(WHEEL_UP, ctrl, 1, 1, false, true).unwrap(),
            b"\x1b[<80;2;2M"
        );
        assert_eq!(
            report(MOTION | NO_BUTTON, none, 0, 0, false, true).unwrap(),
            b"\x1b[<35;1;1M"
        );
    }

    #[test]
    fn x10_reports() {
        let none = Modifiers::NONE;
        assert_eq!(
            report(0, none, 0, 0, false, false).unwrap(),
            [0x1b, b'[', b'M', 32, 33, 33]
        );
        assert_eq!(
            report(2, none, 1, 2, true, false).unwrap(),
            [0x1b, b'[', b'M', 35, 34, 35]
        );
        assert!(report(0, none, 300, 0, false, false).is_none());
        assert!(report(0, none, 300, 0, false, true).is_some());
    }

    #[test]
    fn locate_cells() {
        let origin = pos2(10.0, 20.0);
        let cell = vec2(8.0, 16.0);
        assert_eq!(
            locate(origin, cell, pos2(10.0 + 3.0, 20.0 + 1.0), 80, 24),
            (0, 0, Side::Left)
        );
        assert_eq!(
            locate(origin, cell, pos2(10.0 + 13.0, 20.0 + 17.0), 80, 24),
            (1, 1, Side::Right)
        );
        assert_eq!(
            locate(origin, cell, pos2(-50.0, -50.0), 80, 24),
            (0, 0, Side::Left)
        );
        assert_eq!(
            locate(origin, cell, pos2(5000.0, 5000.0), 80, 24),
            (79, 23, Side::Right)
        );
    }

    #[test]
    fn click_counting() {
        let mut t = ClickTracker::default();
        let p = pos2(5.0, 5.0);
        assert_eq!(t.register(0.0, p), 1);
        assert_eq!(t.register(0.2, p), 2);
        assert_eq!(t.register(0.4, p), 3);
        assert_eq!(t.register(0.6, p), 1);
        assert_eq!(t.register(2.0, p), 1);
        assert_eq!(t.register(2.1, pos2(50.0, 5.0)), 1);
    }
}
