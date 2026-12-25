//! Terminal tabs, the main area of the window, and the three launch modes.
//!
//! The terminals of hidden tabs keep running, also behind other pages; only the
//! visible one is drawn. Dropping a [`Terminal`] does not block (see its docs).

mod spec;

use egui::{
    Align, Color32, Layout, Rect, RichText, Sense, Stroke, Ui, WidgetInfo, accesskit::Role, pos2,
    vec2,
};
use sc_ssh::launch;
use sc_sshdir::meta::LaunchMode;
use sc_term::{CommandSpec, Status, TermOptions, Terminal};

use super::theme;
use crate::core::{Action, Core};
use crate::messages::Message;

pub use spec::FONT_SIZES;
use spec::{
    Shortcut, command_spec, exit_text, is_running, step_tab, tab_label, take_shortcuts,
    with_config_file, zoomed,
};

/// Title of the tab of a local shell.
const LOCAL_SHELL: &str = "Lokale Shell";

/// Height of the tab strip.
const TAB_HEIGHT: f32 = 30.0;

/// One open terminal.
struct Tab {
    id: u64,
    /// Title while the program sets none.
    title: String,
    /// The host the tab connects to; `None` for shells and other commands.
    host: Option<String>,
    /// What runs, for "Neu verbinden".
    command: CommandSpec,
    term: Terminal,
}

impl Tab {
    fn label(&self) -> String {
        tab_label(
            &self.title,
            self.host.as_deref(),
            self.term.title().as_deref(),
        )
    }

    fn running(&self) -> bool {
        is_running(self.term.status())
    }
}

/// What a click in the tab strip asks for.
#[derive(Default)]
struct StripEvents {
    select: Option<usize>,
    close: Option<usize>,
    connect: Option<String>,
    local_shell: bool,
}

/// The terminal tabs.
#[derive(Default)]
pub struct TerminalsView {
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    /// The active terminal gets the keyboard focus in the next frame.
    focus_pending: bool,
    /// Pass number of the last drawn frame, to notice that the page was hidden.
    last_pass: u64,
    /// The tab (by id) that is to be closed after a confirmation.
    confirm_close: Option<u64>,
    focused: bool,
}

impl TerminalsView {
    /// Opens a session. Returns whether a tab was opened (not for an
    /// external terminal or after an error, which is reported here).
    pub fn connect(&mut self, core: &mut Core, alias: &str, mode: Option<LaunchMode>) -> bool {
        let mode = mode.unwrap_or_else(|| core.store.meta.launch_mode(alias));
        let (ssh, config_file) = match &core.ssh {
            Ok(context) => (context.ssh.clone(), context.config_file.clone()),
            Err(err) => {
                core.error(err.clone());
                return false;
            }
        };
        let built = match mode {
            LaunchMode::Direct => launch::direct(&ssh, alias).map(|mut command| {
                with_config_file(&mut command, config_file.as_deref());
                command
            }),
            LaunchMode::LocalShell => launch::local_shell(&ssh, alias, &launch::detect_shell()),
            LaunchMode::ExternalTerminal => {
                self.open_external(core, &ssh, alias);
                return false;
            }
        };
        let command = match built {
            Ok(command) => command,
            Err(err) => {
                core.error(err.message());
                return false;
            }
        };
        match command_spec(&command, Some(core.paths.home.clone()), cfg!(windows)) {
            Ok(spec) => self.open(core, alias, Some(alias.to_owned()), spec),
            Err(text) => {
                core.error(text);
                false
            }
        }
    }

    /// Runs a command in a new tab; returns whether it started.
    pub fn run(&mut self, core: &mut Core, title: &str, command: CommandSpec) -> bool {
        self.open(core, title, None, command)
    }

    /// Whether the visible terminal has the keyboard focus. Never true while
    /// a dialog is open.
    pub fn has_focus(&self) -> bool {
        self.focused
    }

    /// Gives the active terminal the keyboard focus in the next frame.
    pub fn focus(&mut self) {
        self.focus_pending = true;
    }

    /// Number of tabs whose program is still running.
    pub fn open_count(&self) -> usize {
        self.tabs.iter().filter(|tab| tab.running()).count()
    }

    fn open_external(&self, core: &mut Core, ssh: &std::path::Path, alias: &str) {
        let command = match launch::external(ssh, alias, &core.settings.external_terminal) {
            Ok(command) => command,
            Err(err) => return core.error(err.message()),
        };
        match launch::spawn_external(&command) {
            Ok(()) => core.success(format!(
                "„{alias}“ wurde in einem externen Terminal geöffnet."
            )),
            Err(err) => core.error(format!(
                "Das externe Terminal konnte nicht gestartet werden: {err}"
            )),
        }
    }

    fn open_local_shell(&mut self, core: &mut Core) -> bool {
        let command = CommandSpec {
            program: launch::detect_shell(),
            cwd: Some(core.paths.home.clone()),
            ..CommandSpec::default()
        };
        self.open(core, LOCAL_SHELL, None, command)
    }

    fn options(core: &Core) -> TermOptions {
        TermOptions {
            scrollback: core.settings.scrollback,
            font_size: core.settings.font_size,
            ..TermOptions::default()
        }
    }

    fn open(
        &mut self,
        core: &mut Core,
        title: &str,
        host: Option<String>,
        command: CommandSpec,
    ) -> bool {
        match Terminal::spawn(&core.ctx, command.clone(), Self::options(core)) {
            Ok(term) => {
                self.next_id += 1;
                self.tabs.push(Tab {
                    id: self.next_id,
                    title: title.to_owned(),
                    host,
                    command,
                    term,
                });
                self.select(self.tabs.len() - 1);
                true
            }
            Err(err) => {
                core.error(format!("„{title}“ konnte nicht gestartet werden: {err}"));
                false
            }
        }
    }

    fn select(&mut self, index: usize) {
        self.active = index.min(self.tabs.len().saturating_sub(1));
        self.focus_pending = true;
    }

    /// Starts the program of a tab again; its old output is dropped.
    fn reconnect(&mut self, core: &mut Core, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        match Terminal::spawn(&core.ctx, tab.command.clone(), Self::options(core)) {
            Ok(term) => {
                tab.term = term;
                self.select(index);
            }
            Err(err) => core.error(format!("Neu verbinden fehlgeschlagen: {err}")),
        }
    }

    /// Closes at once if the program ended, otherwise after a question.
    fn request_close(&mut self, index: usize) {
        match self.tabs.get(index) {
            Some(tab) if tab.running() => self.confirm_close = Some(tab.id),
            Some(_) => self.remove(index),
            None => {}
        }
    }

    fn remove(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if index < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.focus_pending = true;
    }

    fn apply(&mut self, core: &mut Core, shortcut: Shortcut) {
        let count = self.tabs.len();
        match shortcut {
            Shortcut::NewTab => match self.tabs.get(self.active) {
                // Same host, same way of starting (launch mode, config file).
                Some(Tab {
                    host: Some(alias),
                    command,
                    ..
                }) => {
                    let (alias, command) = (alias.clone(), command.clone());
                    self.open(core, &alias.clone(), Some(alias), command);
                }
                Some(_) => {
                    self.open_local_shell(core);
                }
                None => {}
            },
            Shortcut::CloseTab => self.request_close(self.active),
            Shortcut::NextTab => self.select(step_tab(self.active, count, 1)),
            Shortcut::PreviousTab => self.select(step_tab(self.active, count, -1)),
            Shortcut::ZoomIn | Shortcut::ZoomOut | Shortcut::ZoomReset => {
                let default = crate::settings::Settings::default().font_size;
                let size = zoomed(core.settings.font_size, default, shortcut);
                if size != core.settings.font_size {
                    core.settings.font_size = size;
                    core.save_settings();
                }
            }
        }
    }

    /// Draws the tabs. `hosts_shown` tells whether the list of connections is
    /// visible beside them.
    pub fn ui(&mut self, core: &mut Core, ui: &mut Ui, hosts_shown: bool) {
        let ctx = ui.ctx().clone();
        let pass = ctx.cumulative_pass_nr();
        if pass > self.last_pass + 1 {
            // Hidden meanwhile: egui forgot the focus.
            self.focus_pending = true;
        }
        self.last_pass = pass;
        let interactive = ctx.memory(|memory| memory.allows_interaction(ui.layer_id()));
        if !interactive {
            // Only the focus of the terminal itself: the field of the dialog
            // (a password for ssh, say) may have it already.
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.term.surrender_focus(&ctx);
            }
            self.focused = false;
            self.focus_pending = true;
        }
        for tab in &mut self.tabs {
            tab.term.set_font_size(core.settings.font_size);
        }
        let nothing_else_focused = ctx.memory(|memory| memory.focused().is_none());
        if interactive && !self.tabs.is_empty() && (self.focused || nothing_else_focused) {
            for shortcut in ui.input_mut(|input| take_shortcuts(&mut input.events)) {
                self.apply(core, shortcut);
            }
        }

        let events = self.tab_strip(core, ui);
        self.handle_strip(core, events);
        ui.add_space(4.0);

        if self.tabs.is_empty() {
            self.focused = false;
            self.empty_state(core, ui, hosts_shown);
        } else {
            self.active = self.active.min(self.tabs.len() - 1);
            self.exit_bar(core, ui);
            self.terminal(ui, interactive);
        }
        self.close_dialog(&ctx);
    }

    fn handle_strip(&mut self, core: &mut Core, events: StripEvents) {
        if let Some(index) = events.select {
            self.select(index);
        }
        if let Some(index) = events.close {
            self.request_close(index);
        }
        if let Some(alias) = events.connect {
            self.connect(core, &alias, None);
        }
        if events.local_shell {
            self.open_local_shell(core);
        }
    }

    fn tab_strip(&self, core: &Core, ui: &mut Ui) -> StripEvents {
        let mut events = StripEvents::default();
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 44.0).max(60.0);
            egui::ScrollArea::horizontal()
                .id_salt("terminal-tabs")
                .max_width(width)
                .auto_shrink([true, true])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (index, tab) in self.tabs.iter().enumerate() {
                            let reveal = index == self.active && self.focus_pending;
                            let response = tab_button(ui, tab, index == self.active, reveal);
                            if response.select {
                                events.select = Some(index);
                            }
                            if response.close {
                                events.close = Some(index);
                            }
                        }
                    });
                });
            ui.menu_button(RichText::new("+").size(16.0).strong(), |ui| {
                new_tab_menu(ui, core, &mut events);
            });
        });
        events
    }

    fn empty_state(&mut self, core: &mut Core, ui: &mut Ui, hosts_shown: bool) {
        let palette = theme::palette();
        let hint = if core.store.tree.hosts().is_empty() {
            "Lege eine Verbindung an oder starte eine lokale Shell."
        } else if hosts_shown {
            "Doppelklicke links eine Verbindung oder starte eine lokale Shell."
        } else {
            "Öffne eine Verbindung oder starte eine lokale Shell."
        };
        let clicked = theme::empty_state(
            ui,
            "Kein Terminal geöffnet",
            palette.text,
            hint,
            (!hosts_shown).then_some("Verbindungen anzeigen"),
        );
        if clicked {
            core.act(Action::ShowHosts);
        }
        ui.vertical_centered(|ui| {
            ui.add_space(8.0);
            if theme::quiet(ui, "Lokale Shell starten").clicked() {
                self.open_local_shell(core);
            }
        });
    }

    /// The bar above an ended terminal; its output stays readable below.
    fn exit_bar(&mut self, core: &mut Core, ui: &mut Ui) {
        let palette = theme::palette();
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let Status::Exited(code) = tab.term.status() else {
            return;
        };
        let color = if code == Some(0) {
            palette.text_dim
        } else {
            palette.warning
        };
        let (mut reconnect, mut close) = (false, false);
        theme::card()
            .inner_margin(egui::Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::dot(ui, color, 4.0);
                    ui.label(RichText::new(exit_text(code)).color(palette.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = theme::quiet(ui, "Schließen").clicked();
                        reconnect = theme::primary(ui, "Neu verbinden").clicked();
                    });
                });
            });
        ui.add_space(4.0);
        if reconnect {
            self.reconnect(core, self.active);
        } else if close {
            self.remove(self.active);
        }
    }

    fn terminal(&mut self, ui: &mut Ui, interactive: bool) {
        let ctx = ui.ctx().clone();
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if interactive && std::mem::take(&mut self.focus_pending) {
            tab.term.request_focus();
        }
        let response = tab.term.ui(ui);
        response.context_menu(|ui| {
            let selection = tab.term.selection_text();
            if ui
                .add_enabled(selection.is_some(), egui::Button::new("Kopieren"))
                .clicked()
            {
                if let Some(text) = selection {
                    ctx.copy_text(text);
                }
                tab.term.request_focus();
                ui.close();
            }
            if ui.button("Einfügen").clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                tab.term.request_focus();
                ui.close();
            }
        });
        self.focused = interactive && tab.term.has_focus();
    }

    fn close_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_close else {
            return;
        };
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            self.confirm_close = None;
            return;
        };
        let label = self.tabs[index].label();
        let mut close = false;
        let modal = theme::modal(ctx, "close-terminal").show(ctx, |ui| {
            theme::heading(ui, format!("„{label}“ schließen?"));
            ui.label("Die Sitzung läuft noch und wird beendet.");
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                close = theme::danger(ui, "Sitzung beenden").clicked();
                if theme::quiet(ui, "Abbrechen").clicked() {
                    ui.close();
                }
            });
        });
        if close {
            self.confirm_close = None;
            self.remove(index);
        } else if modal.should_close() {
            self.confirm_close = None;
            self.focus_pending = true;
        }
    }
}

/// What happened to a tab button.
struct TabResponse {
    select: bool,
    close: bool,
}

/// Dot color of a tab: running, ended normally, ended abnormally.
fn state_color(status: Status) -> Color32 {
    let palette = theme::palette();
    match status {
        Status::Running => palette.success,
        Status::Exited(Some(0)) => palette.text_dim,
        Status::Exited(_) => palette.warning,
    }
}

/// A tab: state dot, title and a close button, painted by hand. A click on the
/// tab selects it, a middle click closes it.
fn tab_button(ui: &mut Ui, tab: &Tab, selected: bool, reveal: bool) -> TabResponse {
    let palette = theme::palette();
    let status = tab.term.status();
    let label = tab.label();
    let color = if selected {
        palette.text
    } else {
        palette.text_dim
    };
    let galley =
        ui.painter()
            .layout_no_wrap(label.clone(), egui::FontId::proportional(13.5), color);
    let width = 12.0 + 8.0 + 8.0 + galley.size().x + 8.0 + 18.0 + 6.0;
    let (rect, response) = ui.allocate_exact_size(vec2(width, TAB_HEIGHT), Sense::click());
    let close_rect =
        Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(18.0, 18.0));
    let close = ui.interact(close_rect, response.id.with("close"), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, selected, &label));
    close
        .widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Tab schließen: {label}")));

    if reveal {
        response.scroll_to_me(None);
    }
    let painter = ui.painter();
    let radius = egui::CornerRadius {
        nw: 8,
        ne: 8,
        sw: 0,
        se: 0,
    };
    if selected {
        painter.rect_filled(rect, radius, palette.card);
        let line = Rect::from_min_max(
            pos2(rect.left() + 6.0, rect.bottom() - 2.0),
            rect.right_bottom() - vec2(6.0, 0.0),
        );
        painter.rect_filled(line, 1.0, palette.accent);
    } else if response.hovered() {
        painter.rect_filled(rect, radius, palette.accent_dim);
    }
    let center = pos2(rect.left() + 12.0 + 4.0, rect.center().y);
    painter.circle_filled(center, 4.0, state_color(status));
    painter.galley(
        pos2(
            center.x + 4.0 + 8.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    let cross = if close.hovered() {
        painter.rect_filled(
            close_rect,
            5.0,
            Color32::from_rgba_unmultiplied(235, 100, 105, 50),
        );
        palette.error
    } else {
        palette.text_dim
    };
    let c = close_rect.center();
    let stroke = Stroke::new(1.4, cross);
    painter.line_segment([c + vec2(-3.5, -3.5), c + vec2(3.5, 3.5)], stroke);
    painter.line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, -3.5)], stroke);

    let full = match tab.term.title() {
        Some(title) if !title.is_empty() && title != label => format!("{label}: {title}"),
        _ => label,
    };
    let response = response.on_hover_text(full);
    TabResponse {
        select: response.clicked() && !close.hovered(),
        close: close.clicked() || response.middle_clicked(),
    }
}

/// The content of the "+" menu: local shell and every host.
fn new_tab_menu(ui: &mut Ui, core: &Core, events: &mut StripEvents) {
    ui.set_min_width(190.0);
    if ui.button(LOCAL_SHELL).clicked() {
        events.local_shell = true;
        ui.close();
    }
    ui.separator();
    let mut aliases: Vec<String> = core
        .store
        .tree
        .hosts()
        .into_iter()
        .map(|host| host.alias)
        .collect();
    aliases.sort();
    aliases.dedup();
    if aliases.is_empty() {
        ui.label(RichText::new("Keine Hosts vorhanden").color(theme::palette().text_dim));
        return;
    }
    egui::ScrollArea::vertical()
        .max_height(320.0)
        .show(ui, |ui| {
            for alias in aliases {
                if ui.button(&alias).clicked() {
                    events.connect = Some(alias);
                    ui.close();
                }
            }
        });
}
