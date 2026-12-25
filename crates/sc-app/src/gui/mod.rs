//! The main window: rail, side panel, main area, messages, closing, and
//! routing of [`Action`]s between the views.
//!
//! The terminals are the main area. The rail on the left opens a list beside
//! them (connections or tunnels) and has a menu with the pages that are
//! needed rarely; those take the place of list and terminals.

pub mod askpass;
pub mod hosts;
pub mod icons;
pub mod keys;
pub mod settings;
pub mod sync;
pub mod terminals;
pub mod theme;
pub mod tray;
pub mod tunnels;

use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Button, CentralPanel, Layout, Panel, Popup, RectAlign, RichText, Ui,
    ViewportCommand,
};

use crate::core::{Action, Core, ToastKind};
use crate::paths::AppPaths;
use icons::{Icon, Mark};

/// What the main area shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainView {
    /// Terminal tabs.
    Terminals,
    /// Key management.
    Keys,
    /// Cloud sync.
    Sync,
    /// Settings of this machine.
    Settings,
}

/// The list in the side panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidePanel {
    /// Connections.
    Hosts,
    /// Tunnel profiles.
    Tunnels,
}

/// The pages behind the menu of the rail, in display order.
const PAGES: [(MainView, &str); 3] = [
    (MainView::Keys, "Schlüssel"),
    (MainView::Sync, "Sync"),
    (MainView::Settings, "Einstellungen"),
];

/// Width of the rail.
const RAIL_WIDTH: f32 = 52.0;

/// How often `~/.ssh` is checked for changes by other programs.
const RELOAD_INTERVAL: Duration = Duration::from_secs(2);

/// The application.
pub struct App {
    /// Shared state.
    pub core: Core,
    main: MainView,
    /// The list that is or was shown last.
    panel: SidePanel,
    panel_open: bool,
    hosts: hosts::HostsView,
    terminals: terminals::TerminalsView,
    tunnels: tunnels::TunnelsView,
    keys: keys::KeysView,
    sync: sync::SyncView,
    settings: settings::SettingsView,
    askpass: askpass::AskpassDialogs,
    tray: Option<tray::Tray>,
    checked: Instant,
    confirm_quit: bool,
    quitting: bool,
    runtime: Option<tokio::runtime::Runtime>,
}

impl App {
    /// Builds the app. `with_tray` is off in tests.
    pub fn new(
        paths: AppPaths,
        ctx: &egui::Context,
        runtime: tokio::runtime::Runtime,
        with_tray: bool,
    ) -> Self {
        Self::with_sync(paths, ctx, runtime, with_tray, sync::SyncOptions::default())
    }

    /// Like [`App::new`], with other cloud services for the sync (tests).
    pub fn with_sync(
        paths: AppPaths,
        ctx: &egui::Context,
        runtime: tokio::runtime::Runtime,
        with_tray: bool,
        sync_options: sync::SyncOptions,
    ) -> Self {
        theme::apply(ctx);
        sc_term::configure_egui(ctx);
        let (mut core, requests) = Core::new(paths, ctx.clone(), runtime.handle().clone());
        let tunnels = tunnels::TunnelsView::new(&mut core);
        let sync = sync::SyncView::with_options(&mut core, sync_options);
        Self {
            main: MainView::Terminals,
            panel: SidePanel::Hosts,
            panel_open: true,
            hosts: hosts::HostsView::default(),
            terminals: terminals::TerminalsView::default(),
            tunnels,
            keys: keys::KeysView::default(),
            sync,
            settings: settings::SettingsView::default(),
            askpass: askpass::AskpassDialogs::new(requests),
            tray: with_tray.then(|| tray::Tray::new(ctx)).flatten(),
            checked: Instant::now(),
            confirm_quit: false,
            quitting: false,
            runtime: Some(runtime),
            core,
        }
    }

    /// The tunnels, for tests.
    pub fn tunnels_view(&self) -> &tunnels::TunnelsView {
        &self.tunnels
    }

    /// The page "Sync", for tests and the tray.
    pub fn sync_view(&self) -> &sync::SyncView {
        &self.sync
    }

    /// What the main area shows.
    pub fn main_view(&self) -> MainView {
        self.main
    }

    /// The visible list, if any. The pages of the menu hide it.
    pub fn side_panel(&self) -> Option<SidePanel> {
        (self.panel_open && self.main == MainView::Terminals).then_some(self.panel)
    }

    fn show_panel(&mut self, panel: SidePanel) {
        self.main = MainView::Terminals;
        self.panel = panel;
        self.panel_open = true;
    }

    /// A click on an icon of the rail: closes the list if it is the visible
    /// one, otherwise shows it.
    fn toggle_panel(&mut self, panel: SidePanel) {
        if self.side_panel() == Some(panel) {
            self.panel_open = false;
            self.terminals.focus();
        } else {
            self.show_panel(panel);
        }
    }

    fn rail(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.add_space(8.0);
        let shown = self.side_panel();
        let hosts = icons::rail_button(
            ui,
            Icon::Hosts,
            "Verbindungen",
            None,
            shown == Some(SidePanel::Hosts),
            Mark::None,
        );
        if hosts.clicked() {
            self.toggle_panel(SidePanel::Hosts);
        }
        let (active, failed) = (self.tunnels.active_count(), self.tunnels.failed_count());
        let (mark, state) = match (active, failed) {
            (0, 0) => (Mark::None, None),
            (_, 0) => (Mark::Count(active), Some(format!("{active} aktiv"))),
            (0, _) => (Mark::Failed, Some(format!("{failed} fehlgeschlagen"))),
            _ => (
                Mark::Failed,
                Some(format!("{failed} fehlgeschlagen, {active} aktiv")),
            ),
        };
        let tunnels = icons::rail_button(
            ui,
            Icon::Tunnels,
            "Tunnel",
            state.as_deref(),
            shown == Some(SidePanel::Tunnels),
            mark,
        );
        if tunnels.clicked() {
            self.toggle_panel(SidePanel::Tunnels);
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(8.0);
            self.menu(ui);
        });
    }

    /// The gear and its menu.
    fn menu(&mut self, ui: &mut Ui) {
        let attention = self.sync.needs_attention();
        let (mark, state) = if attention {
            (
                Mark::Attention,
                Some("Der Sync braucht deine Aufmerksamkeit"),
            )
        } else {
            (Mark::None, None)
        };
        let on_page = self.main != MainView::Terminals;
        let gear = icons::rail_button(ui, Icon::Menu, "Menü", state, on_page, mark);
        Popup::menu(&gear)
            .align(RectAlign::RIGHT_END)
            .gap(6.0)
            .show(|ui| {
                ui.set_min_width(170.0);
                for (page, name) in PAGES {
                    let button = ui.add(Button::selectable(self.main == page, name));
                    if attention && page == MainView::Sync {
                        let center = button.rect.right_center() - egui::vec2(12.0, 0.0);
                        ui.painter()
                            .circle_filled(center, 4.5, theme::palette().warning);
                    }
                    if button.clicked() {
                        self.main = page;
                        // A click closes the menu by itself, the keyboard
                        // does not.
                        ui.close();
                    }
                }
            });
    }

    fn banners(&mut self, ui: &mut Ui) {
        let palette = theme::palette();
        let mut lines: Vec<&str> = Vec::new();
        if let Err(err) = &self.core.ssh {
            lines.push(err);
        }
        lines.extend(self.core.store.problems.iter().map(String::as_str));
        for line in lines {
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(line).color(palette.error));
            });
            ui.add_space(6.0);
        }
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.core.toasts.retain(|toast| toast.until > now);
        let Some(next) = self.core.toasts.iter().map(|toast| toast.until).min() else {
            return;
        };
        ctx.request_repaint_after(next - now);
        let palette = theme::palette();
        let mut dismissed = None;
        egui::Area::new(egui::Id::unique("toasts"))
            .order(egui::Order::Tooltip)
            .anchor(Align2::RIGHT_BOTTOM, [-16.0, -16.0])
            .show(ctx, |ui| {
                for (index, toast) in self.core.toasts.iter().enumerate() {
                    let color = match toast.kind {
                        ToastKind::Success => palette.success,
                        ToastKind::Warning => palette.warning,
                        ToastKind::Error => palette.error,
                    };
                    let card = theme::card().fill(palette.window).show(ui, |ui| {
                        ui.set_max_width(380.0);
                        ui.horizontal(|ui| {
                            theme::dot(ui, color, 4.0);
                            ui.add(egui::Label::new(&toast.text).wrap());
                        });
                    });
                    if card.response.interact(egui::Sense::click()).clicked() {
                        dismissed = Some(index);
                    }
                    ui.add_space(6.0);
                }
            });
        if let Some(index) = dismissed {
            self.core.toasts.remove(index);
        }
    }

    fn dispatch(&mut self) {
        for action in self.core.take_actions() {
            match action {
                Action::ShowHosts => self.show_panel(SidePanel::Hosts),
                Action::Connect { alias, mode } => {
                    if self.terminals.connect(&mut self.core, &alias, mode) {
                        self.main = MainView::Terminals;
                    }
                }
                Action::RunInTab { title, command } => {
                    if self.terminals.run(&mut self.core, &title, command) {
                        self.main = MainView::Terminals;
                    }
                }
                Action::NewTunnel { host, forwards } => {
                    self.tunnels.edit_new(&host, forwards);
                    self.show_panel(SidePanel::Tunnels);
                }
                Action::SyncNow => self.sync.sync_now(&mut self.core),
                Action::Quit => {
                    self.quitting = true;
                    self.core.ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }

    fn show_window(&self) {
        let ctx = &self.core.ctx;
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if self.quitting || !ctx.input(|input| input.viewport().close_requested()) {
            return;
        }
        let open = self.terminals.open_count() + self.tunnels.active_count();
        if self.core.settings.close_to_tray && self.tray.is_some() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        } else if open > 0 {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.confirm_quit = true;
        }
    }

    fn quit_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_quit {
            return;
        }
        let modal = theme::modal(ctx, "quit").show(ctx, |ui| {
            theme::heading(ui, "SSH-Connect beenden?");
            ui.label(format!(
                "Offene Terminals: {} · aktive Tunnel: {}. Sie werden getrennt.",
                self.terminals.open_count(),
                self.tunnels.active_count()
            ));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if theme::danger(ui, "Beenden").clicked() {
                    self.confirm_quit = false;
                    self.core.act(Action::Quit);
                }
                if theme::quiet(ui, "Abbrechen").clicked() {
                    self.confirm_quit = false;
                }
            });
        });
        if modal.should_close() {
            self.confirm_quit = false;
        }
    }

    /// Everything that must also run while the window is hidden.
    pub fn tick(&mut self, ctx: &egui::Context) {
        if self.checked.elapsed() >= RELOAD_INTERVAL {
            self.checked = Instant::now();
            self.core.store.reload_if_changed();
        }
        ctx.request_repaint_after(RELOAD_INTERVAL);
        self.hosts.logic(&mut self.core);
        self.tunnels.logic(&mut self.core);
        self.keys.logic(&mut self.core, ctx);
        self.sync.logic(&mut self.core);
        if self.askpass.logic(&mut self.core) {
            self.show_window();
        }
        if let Some(tray) = &mut self.tray {
            tray.set_status(&tray::TrayStatus {
                terminals: self.terminals.open_count(),
                tunnels: self.tunnels.active_count(),
                sync: self.sync.status_text(),
            });
            for action in tray.poll() {
                match action {
                    tray::TrayAction::Show => self.show_window(),
                    tray::TrayAction::Quit => self.core.act(Action::Quit),
                }
            }
        }
        self.handle_close(ctx);
        self.dispatch();
    }

    /// Draws the window.
    pub fn draw(&mut self, ui: &mut Ui) {
        let rail = egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::same(5));
        Panel::left("rail")
            .resizable(false)
            .exact_size(RAIL_WIDTH)
            .frame(rail)
            .show(ui, |ui| self.rail(ui));
        let shown = self.side_panel();
        if let Some(panel) = shown {
            // Without the sliding animation: it would send a new window size
            // to the programs in the terminals with every frame.
            Panel::left("side_panel")
                .resizable(true)
                .default_size(300.0)
                .size_range(230.0..=460.0)
                .show(ui, |ui| match panel {
                    SidePanel::Hosts => self.hosts.panel_ui(&mut self.core, ui),
                    SidePanel::Tunnels => self.tunnels.panel_ui(&mut self.core, ui),
                });
        } else {
            // Keeps the ids of what follows, with their state.
            ui.skip_ahead_auto_ids(1);
        }
        CentralPanel::default().show(ui, |ui| {
            self.banners(ui);
            if self.main != MainView::Terminals {
                if theme::quiet(ui, "Zurück zu den Terminals").clicked() {
                    self.main = MainView::Terminals;
                }
                ui.add_space(6.0);
            }
            let core = &mut self.core;
            match self.main {
                MainView::Terminals => {
                    self.terminals.ui(core, ui, shown == Some(SidePanel::Hosts));
                }
                MainView::Keys => self.keys.ui(core, ui),
                MainView::Sync => self.sync.ui(core, ui),
                MainView::Settings => self.settings.ui(core, ui),
            }
        });
        let ctx = ui.ctx().clone();
        self.hosts.dialogs(&mut self.core, &ctx);
        self.tunnels.dialogs(&mut self.core, &ctx);
        self.askpass.ui(&mut self.core, &ctx);
        self.quit_dialog(&ctx);
        self.toasts(&ctx);
        self.dispatch();
    }

    /// Stops tunnels and background work.
    pub fn shutdown(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.block_on(async {
                let stop = async {
                    self.sync.shutdown().await;
                    self.tunnels.shutdown().await;
                };
                let _ = tokio::time::timeout(Duration::from_secs(8), stop).await;
            });
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let focused = self.main == MainView::Terminals && self.terminals.has_focus();
        sc_term::clipboard_hook(raw_input, focused, ctx);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn on_exit(&mut self) {
        self.shutdown();
    }
}
