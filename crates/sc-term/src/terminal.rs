//! The terminal widget: a PTY child, an `alacritty_terminal` grid and the egui glue.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg, State};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{self, TermMode};
use alacritty_terminal::tty::{self, Pty, Shell};
use alacritty_terminal::vte::ansi::Processor;
use egui::{
    CursorIcon, EventFilter, FontId, IMEPurpose, Id, MouseWheelUnit, OutputCommand, PointerButton,
    Pos2, Rect, Response, Sense, Ui, Vec2, ViewportCommand, vec2,
};

use crate::keys::{self, Action, InputMode};
use crate::mouse::{self, ClickTracker};
use crate::render::{self, PaintParams, Palette};

/// A program to run in a terminal.
#[derive(Debug, Clone, Default)]
pub struct CommandSpec {
    /// Program to start. On Windows it must be an absolute path.
    pub program: PathBuf,
    /// Arguments, one entry per argument.
    pub args: Vec<String>,
    /// Extra environment variables, set after `TERM` and `COLORTERM`.
    pub env: Vec<(String, String)>,
    /// Working directory; the current one if `None`.
    pub cwd: Option<PathBuf>,
}

/// Look and limits of a terminal.
#[derive(Debug, Clone)]
pub struct TermOptions {
    /// Lines kept above the screen.
    pub scrollback: usize,
    /// Font size in points.
    pub font_size: f32,
    /// Colours.
    pub palette: Palette,
}

impl Default for TermOptions {
    fn default() -> Self {
        Self {
            scrollback: 10_000,
            font_size: 14.0,
            palette: Palette::default(),
        }
    }
}

/// State of the child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The child runs.
    Running,
    /// The child ended with this exit code; `None` if it was killed by a signal or the code is
    /// unknown.
    Exited(Option<i32>),
}

/// Errors when starting a terminal.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The pseudo terminal or the child could not be created.
    #[error("cannot start {program}: {source}")]
    Spawn {
        /// The program that was to be started.
        program: String,
        /// Underlying error.
        source: io::Error,
    },
    /// The I/O thread of the terminal could not be set up.
    #[error("cannot start the terminal event loop: {0}")]
    EventLoop(io::Error),
}

const REPAINT_DELAY: Duration = Duration::from_millis(8);
const DEFAULT_SIZE: (usize, usize) = (80, 24);

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Meta {
    title: Option<String>,
    /// Exit code reported by the I/O thread; published as `exit` once the output is drained.
    code: Option<i32>,
    exit: Option<Option<i32>>,
}

/// State shared with the I/O thread.
struct Shared {
    ctx: egui::Context,
    meta: Mutex<Meta>,
    size: Mutex<WindowSize>,
    palette: Mutex<Palette>,
    sender: OnceLock<EventLoopSender>,
    repaint_pending: AtomicBool,
}

impl Shared {
    fn write(&self, bytes: Vec<u8>) {
        if let Some(sender) = self.sender.get() {
            let _ = sender.send(Msg::Input(Cow::Owned(bytes)));
        }
    }
}

/// Receives the events of the terminal grid and the I/O thread.
#[derive(Clone)]
struct Listener(Arc<Shared>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let shared = &self.0;
        match event {
            Event::Wakeup => {
                if !shared.repaint_pending.swap(true, Ordering::AcqRel) {
                    shared.ctx.request_repaint_after(REPAINT_DELAY);
                }
            }
            Event::Title(title) => {
                lock(&shared.meta).title = Some(title);
                shared.ctx.request_repaint();
            }
            Event::ResetTitle => {
                lock(&shared.meta).title = None;
                shared.ctx.request_repaint();
            }
            Event::PtyWrite(text) => shared.write(text.into_bytes()),
            Event::ColorRequest(index, format) => {
                let rgb = lock(&shared.palette).rgb(index);
                shared.write(format(rgb).into_bytes());
            }
            Event::TextAreaSizeRequest(format) => {
                let size = *lock(&shared.size);
                shared.write(format(size).into_bytes());
            }
            Event::ChildExit(status) => {
                lock(&shared.meta).code = status.code();
            }
            Event::Exit => {
                let mut meta = lock(&shared.meta);
                meta.exit = Some(meta.code);
                drop(meta);
                shared.ctx.request_repaint();
            }
            _ => {}
        }
    }
}

type Loop = EventLoop<Pty, Listener>;

enum Drag {
    Select,
    Report(PointerButton),
}

/// A terminal widget running one program.
///
/// Call [`Terminal::ui`] every frame. Dropping the terminal hangs up the child without blocking.
pub struct Terminal {
    shared: Arc<Shared>,
    term: Arc<FairMutex<Term<Listener>>>,
    io_thread: Option<JoinHandle<(Loop, State)>>,
    id: Id,
    font_size: f32,
    grid: (usize, usize),
    cell_px: (u16, u16),
    has_focus: bool,
    reported_focus: bool,
    want_focus: bool,
    preedit: String,
    drag: Option<Drag>,
    last_report_cell: Option<(usize, usize)>,
    clicks: ClickTracker,
    scroll: f32,
    parser: Processor,
}

impl Terminal {
    /// Starts `command` in a new pseudo terminal. `ctx` is used to request repaints.
    pub fn spawn(
        ctx: &egui::Context,
        command: CommandSpec,
        options: TermOptions,
    ) -> Result<Self, Error> {
        let mut terminal = Self::detached(ctx, &options);
        let program = program_arg(&command.program, cfg!(windows));
        let mut env = HashMap::from([
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("COLORTERM".to_owned(), "truecolor".to_owned()),
        ]);
        env.extend(command.env);
        let pty_options = tty::Options {
            shell: Some(Shell::new(program.clone(), command.args)),
            working_directory: command.cwd,
            drain_on_exit: true,
            env,
            #[cfg(windows)]
            escape_args: true,
        };
        let size = *lock(&terminal.shared.size);
        let pty =
            tty::new(&pty_options, size, 0).map_err(|source| Error::Spawn { program, source })?;
        let event_loop = EventLoop::new(
            terminal.term.clone(),
            Listener(terminal.shared.clone()),
            pty,
            true,
            false,
        )
        .map_err(Error::EventLoop)?;
        let _ = terminal.shared.sender.set(event_loop.channel());
        terminal.io_thread = Some(event_loop.spawn());
        Ok(terminal)
    }

    /// A terminal without a child process.
    pub(crate) fn detached(ctx: &egui::Context, options: &TermOptions) -> Self {
        let (cols, rows) = DEFAULT_SIZE;
        let shared = Arc::new(Shared {
            ctx: ctx.clone(),
            meta: Mutex::new(Meta::default()),
            size: Mutex::new(WindowSize {
                num_lines: rows as u16,
                num_cols: cols as u16,
                cell_width: 8,
                cell_height: 16,
            }),
            palette: Mutex::new(options.palette),
            sender: OnceLock::new(),
            repaint_pending: AtomicBool::new(false),
        });
        let config = term::Config {
            scrolling_history: options.scrollback,
            osc52: term::Osc52::Disabled,
            kitty_keyboard: false,
            ..term::Config::default()
        };
        let term = Term::new(config, &TermSize::new(cols, rows), Listener(shared.clone()));
        Self {
            shared,
            term: Arc::new(FairMutex::new(term)),
            io_thread: None,
            id: Id::unique(("sc-term", NEXT_ID.fetch_add(1, Ordering::Relaxed))),
            font_size: options.font_size,
            grid: DEFAULT_SIZE,
            cell_px: (8, 16),
            has_focus: false,
            reported_focus: false,
            want_focus: false,
            preedit: String::new(),
            drag: None,
            last_report_cell: None,
            clicks: ClickTracker::default(),
            scroll: 0.0,
            parser: Processor::new(),
        }
    }

    /// Whether the terminal had keyboard focus in the last [`Terminal::ui`] call.
    pub fn has_focus(&self) -> bool {
        self.has_focus
    }

    /// Gives the terminal keyboard focus in the next [`Terminal::ui`] call.
    pub fn request_focus(&mut self) {
        self.want_focus = true;
    }

    /// Gives up the keyboard focus. Another widget that has the focus keeps it.
    pub fn surrender_focus(&mut self, ctx: &egui::Context) {
        self.want_focus = false;
        ctx.memory_mut(|memory| memory.surrender_focus(self.id));
    }

    /// Window title set by the child, if any.
    pub fn title(&self) -> Option<String> {
        lock(&self.shared.meta).title.clone()
    }

    /// Whether the child still runs.
    pub fn status(&self) -> Status {
        match lock(&self.shared.meta).exit {
            Some(code) => Status::Exited(code),
            None => Status::Running,
        }
    }

    /// The selected text.
    pub fn selection_text(&self) -> Option<String> {
        self.term
            .lock()
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    /// The visible screen as text, one line per row without trailing spaces or empty lines.
    pub fn screen_text(&self) -> String {
        let term = self.term.lock();
        let (cols, rows) = (term.columns(), term.screen_lines());
        let first = Point::new(Line(0), Column(0));
        let last = Point::new(Line(rows as i32 - 1), Column(cols - 1));
        term.bounds_to_string(first, last)
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_owned()
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self, palette: &Palette) -> render::Snapshot {
        render::capture(&*self.term.lock(), palette, false)
    }

    /// Sets the font size in points.
    pub fn set_font_size(&mut self, size: f32) {
        self.font_size = size.clamp(6.0, 72.0);
    }

    /// Replaces the colours.
    pub fn set_palette(&mut self, palette: Palette) {
        *lock(&self.shared.palette) = palette;
    }

    /// Pastes `text` as if typed, as bracketed paste if the child asked for it.
    pub fn paste(&mut self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.send(keys::paste_bytes(text, bracketed));
    }

    /// Feeds `text` to the terminal emulation as if the child had printed it. For tests.
    pub fn feed_text(&mut self, text: &str) {
        let mut term = self.term.lock();
        self.parser.advance(&mut *term, text.as_bytes());
    }

    /// Sends user input to the child and returns to the bottom of the scrollback.
    fn send(&mut self, bytes: Vec<u8>) {
        {
            let mut term = self.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        self.shared.write(bytes);
    }

    /// Draws the terminal into the available space and handles input.
    pub fn ui(&mut self, ui: &mut Ui) -> Response {
        self.shared.repaint_pending.store(false, Ordering::Release);
        let font = FontId::monospace(self.font_size);
        let (cell, letter_spacing) = render::cell_size(ui.ctx(), &font);
        let avail = ui.available_size();
        let size = vec2(finite(avail.x), finite(avail.y));
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let response = ui.interact(rect, self.id, Sense::click_and_drag());
        if std::mem::take(&mut self.want_focus) {
            response.request_focus();
        }
        let window_focused = ui.input(|i| i.focused);
        let focused = response.has_focus();
        self.has_focus = focused;
        if size.x < cell.x || size.y < cell.y {
            return response;
        }
        self.resize(ui, size, cell);
        self.report_focus(focused && window_focused);
        if focused {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    self.id,
                    EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                );
            });
            self.keyboard(ui);
        }
        self.pointer(ui, &response, rect, cell);

        let palette = *lock(&self.shared.palette);
        let snap = render::capture(&*self.term.lock(), &palette, focused && window_focused);
        let preedit = if focused { self.preedit.as_str() } else { "" };
        let painter = ui.painter_at(rect);
        let params = PaintParams {
            rect,
            cell,
            letter_spacing,
            font: &font,
            palette: &palette,
            preedit,
        };
        render::paint(&painter, &snap, &params);
        if focused && let Some((col, row, _)) = snap.cursor {
            let min = rect.min + vec2(col as f32 * cell.x, row as f32 * cell.y);
            ui.output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: IMEPurpose::Terminal,
                    rect,
                    cursor_rect: Rect::from_min_size(min, cell),
                    should_interrupt_composition: false,
                });
            });
        }
        response
    }

    fn resize(&mut self, ui: &Ui, size: Vec2, cell: Vec2) {
        let cols = ((size.x / cell.x) as usize).max(term::MIN_COLUMNS);
        let rows = ((size.y / cell.y) as usize).max(term::MIN_SCREEN_LINES);
        let ppp = ui.ctx().pixels_per_point();
        let cell_px = ((cell.x * ppp).round() as u16, (cell.y * ppp).round() as u16);
        if (cols, rows) == self.grid && cell_px == self.cell_px {
            return;
        }
        self.grid = (cols, rows);
        self.cell_px = cell_px;
        let window = WindowSize {
            num_lines: rows.min(usize::from(u16::MAX)) as u16,
            num_cols: cols.min(usize::from(u16::MAX)) as u16,
            cell_width: cell_px.0,
            cell_height: cell_px.1,
        };
        *lock(&self.shared.size) = window;
        self.term.lock().resize(TermSize::new(cols, rows));
        // Resizing the PTY of an exited child can terminate the whole process.
        if self.status() == Status::Running
            && let Some(sender) = self.shared.sender.get()
        {
            let _ = sender.send(Msg::Resize(window));
        }
    }

    fn report_focus(&mut self, focused: bool) {
        if focused == self.reported_focus {
            return;
        }
        self.reported_focus = focused;
        let mut term = self.term.lock();
        term.is_focused = focused;
        if term.mode().contains(TermMode::FOCUS_IN_OUT) {
            drop(term);
            self.shared.write(if focused {
                b"\x1b[I".to_vec()
            } else {
                b"\x1b[O".to_vec()
            });
        }
    }

    fn keyboard(&mut self, ui: &mut Ui) {
        let events = ui.input(|i| i.events.clone());
        let mode = {
            let term = self.term.lock();
            InputMode {
                app_cursor: term.mode().contains(TermMode::APP_CURSOR),
            }
        };
        let encoded = keys::encode(&events, mode);
        if encoded.consumed.contains(&true) {
            let mut index = 0;
            ui.input_mut(|i| {
                i.events.retain(|_| {
                    let taken = encoded.consumed.get(index).copied().unwrap_or(false);
                    index += 1;
                    !taken
                });
            });
        }
        for action in encoded.actions {
            match action {
                Action::Bytes(bytes) => self.send(bytes),
                Action::Copy => {
                    if let Some(text) = self.selection_text() {
                        ui.ctx().copy_text(text);
                    }
                }
                Action::RequestPaste => ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste),
                Action::Paste(text) => self.paste(&text),
                Action::ScrollPage(up) => {
                    let scroll = if up { Scroll::PageUp } else { Scroll::PageDown };
                    self.term.lock().scroll_display(scroll);
                }
                Action::Preedit(text) => self.preedit = text,
            }
        }
    }

    fn pointer(&mut self, ui: &mut Ui, response: &Response, rect: Rect, cell: Vec2) {
        let (events, time, modifiers, latest) = ui.input(|i| {
            (
                i.events.clone(),
                i.time,
                i.modifiers,
                i.pointer.latest_pos(),
            )
        });
        let mode = *self.term.lock().mode();
        let reporting = mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift;
        let sgr = mode.contains(TermMode::SGR_MOUSE);
        let hovered = response.hovered();
        if hovered && !reporting {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }
        let mut handled = vec![false; events.len()];
        for (i, event) in events.iter().enumerate() {
            match event {
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed: true,
                    modifiers,
                    ..
                } if hovered && rect.contains(*pos) => {
                    // Before the mouse report: also a click for vim or tmux
                    // means that the user wants to type here.
                    response.request_focus();
                    let (col, row, side) =
                        mouse::locate(rect.min, cell, *pos, self.grid.0, self.grid.1);
                    let shift_free = mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift;
                    if shift_free {
                        self.drag = Some(Drag::Report(*button));
                        self.last_report_cell = Some((col, row));
                        if let Some(code) = button_code(*button) {
                            self.report(code, *modifiers, col, row, false, sgr);
                        }
                    } else if *button == PointerButton::Primary {
                        let ty = match self.clicks.register(time, *pos) {
                            1 => SelectionType::Simple,
                            2 => SelectionType::Semantic,
                            _ => SelectionType::Lines,
                        };
                        let mut term = self.term.lock();
                        let point = viewport_point(col, row, term.grid().display_offset());
                        term.selection = Some(Selection::new(ty, point, side));
                        self.drag = Some(Drag::Select);
                    }
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed: false,
                    modifiers,
                    ..
                } => match self.drag.take() {
                    Some(Drag::Report(held)) if held == *button => {
                        let (col, row, _) =
                            mouse::locate(rect.min, cell, *pos, self.grid.0, self.grid.1);
                        if let Some(code) = button_code(held) {
                            self.report(code, *modifiers, col, row, true, sgr);
                        }
                    }
                    Some(Drag::Select) if *button == PointerButton::Primary => {
                        self.finish_selection(ui);
                    }
                    other => self.drag = other,
                },
                egui::Event::PointerMoved(pos) => {
                    let (col, row, _) =
                        mouse::locate(rect.min, cell, *pos, self.grid.0, self.grid.1);
                    let moved = self.last_report_cell != Some((col, row));
                    if let Some(Drag::Report(button)) = self.drag
                        && moved
                        && mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
                        && let Some(code) = button_code(button)
                    {
                        self.last_report_cell = Some((col, row));
                        self.report(code | mouse::MOTION, modifiers, col, row, false, sgr);
                    } else if self.drag.is_none()
                        && moved
                        && hovered
                        && reporting
                        && mode.contains(TermMode::MOUSE_MOTION)
                        && rect.contains(*pos)
                    {
                        self.last_report_cell = Some((col, row));
                        self.report(
                            mouse::MOTION | mouse::NO_BUTTON,
                            modifiers,
                            col,
                            row,
                            false,
                            sgr,
                        );
                    }
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers: wheel_mods,
                    ..
                } if hovered => {
                    handled[i] = true;
                    let lines = match unit {
                        MouseWheelUnit::Point => delta.y / cell.y,
                        MouseWheelUnit::Line => delta.y,
                        MouseWheelUnit::Page => delta.y * self.grid.1 as f32,
                    };
                    let at = latest.unwrap_or(rect.center());
                    self.wheel(lines, *wheel_mods, mode, rect, cell, at);
                }
                egui::Event::MiddleClickPaste { pos, text }
                    if hovered && rect.contains(*pos) && !reporting =>
                {
                    handled[i] = true;
                    self.paste(text);
                }
                _ => {}
            }
        }
        if handled.contains(&true) {
            let mut index = 0;
            ui.input_mut(|i| {
                i.events.retain(|_| {
                    let taken = handled.get(index).copied().unwrap_or(false);
                    index += 1;
                    !taken
                });
            });
        }
        if let (Some(Drag::Select), Some(pos)) = (&self.drag, latest) {
            self.extend_selection(ui, rect, cell, pos);
        }
    }

    fn report(
        &mut self,
        code: u8,
        modifiers: egui::Modifiers,
        col: usize,
        row: usize,
        release: bool,
        sgr: bool,
    ) {
        if let Some(bytes) = mouse::report(code, modifiers, col, row, release, sgr) {
            self.shared.write(bytes);
        }
    }

    fn wheel(
        &mut self,
        lines: f32,
        modifiers: egui::Modifiers,
        mode: TermMode,
        rect: Rect,
        cell: Vec2,
        at: Pos2,
    ) {
        self.scroll += lines;
        let whole = self.scroll.trunc();
        self.scroll -= whole;
        let count = whole as i32;
        if count == 0 {
            return;
        }
        let up = count > 0;
        if mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift {
            let (col, row, _) = mouse::locate(rect.min, cell, at, self.grid.0, self.grid.1);
            let code = if up {
                mouse::WHEEL_UP
            } else {
                mouse::WHEEL_DOWN
            };
            for _ in 0..count.unsigned_abs() {
                self.report(
                    code,
                    modifiers,
                    col,
                    row,
                    false,
                    mode.contains(TermMode::SGR_MOUSE),
                );
            }
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            let arrow = match (up, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => b"\x1bOA".as_slice(),
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            self.shared
                .write(arrow.repeat(count.unsigned_abs() as usize));
        } else {
            self.term.lock().scroll_display(Scroll::Delta(count));
        }
    }

    /// Extends the selection to `pos`, scrolling when the pointer is above or below the widget.
    fn extend_selection(&mut self, ui: &Ui, rect: Rect, cell: Vec2, pos: Pos2) {
        let (col, row, side) = mouse::locate(rect.min, cell, pos, self.grid.0, self.grid.1);
        let mut term = self.term.lock();
        if pos.y < rect.min.y {
            term.scroll_display(Scroll::Delta(1));
            ui.ctx().request_repaint();
        } else if pos.y > rect.max.y {
            term.scroll_display(Scroll::Delta(-1));
            ui.ctx().request_repaint();
        }
        let point = viewport_point(col, row, term.grid().display_offset());
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    fn finish_selection(&mut self, ui: &Ui) {
        let text = {
            let mut term = self.term.lock();
            if term.selection.as_ref().is_some_and(Selection::is_empty) {
                term.selection = None;
            }
            term.selection_to_string()
        };
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            ui.ctx().send_cmd(OutputCommand::TextSelectionSettled(text));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let Some(handle) = self.io_thread.take() else {
            return;
        };
        if let Some(sender) = self.shared.sender.get() {
            let _ = sender.send(Msg::Shutdown);
        }
        // Dropping the PTY waits for the child, so it must not happen on the UI thread.
        let spawned = std::thread::Builder::new()
            .name("sc-term reaper".into())
            .spawn(move || drop(handle.join()));
        if let Err(err) = spawned {
            tracing::warn!("cannot start the terminal reaper thread: {err}");
        }
    }
}

fn finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn button_code(button: PointerButton) -> Option<u8> {
    match button {
        PointerButton::Primary => Some(0),
        PointerButton::Middle => Some(1),
        PointerButton::Secondary => Some(2),
        _ => None,
    }
}

fn viewport_point(col: usize, row: usize, display_offset: usize) -> Point {
    Point::new(Line(row as i32 - display_offset as i32), Column(col))
}

/// The program as one argument for `alacritty_terminal`; quoted on Windows, where the pty
/// builds a command line from it.
pub(crate) fn program_arg(program: &Path, windows: bool) -> String {
    let text = program.to_string_lossy();
    if windows {
        format!("\"{text}\"")
    } else {
        text.into_owned()
    }
}
