//! The main window: navigation, messages, closing, and routing of
//! [`Action`]s between the views.

pub mod askpass;
pub mod hosts;
pub mod keys;
pub mod settings;
pub mod sync;
pub mod terminals;
pub mod theme;
pub mod tray;
pub mod tunnels;

use std::time::{Duration, Instant};

use egui::{Align2, CentralPanel, Panel, RichText, Ui, ViewportCommand};

use crate::core::{Action, Core, Page, ToastKind};
use crate::paths::AppPaths;

/// Navigation entries in display order.
const PAGES: [(Page, &str); 6] = [
    (Page::Hosts, "Verbindungen"),
    (Page::Terminals, "Terminals"),
    (Page::Tunnels, "Tunnel"),
    (Page::Keys, "Schlüssel"),
    (Page::Sync, "Sync"),
    (Page::Settings, "Einstellungen"),
];

/// How often `~/.ssh` is checked for changes by other programs.
const RELOAD_INTERVAL: Duration = Duration::from_secs(2);

/// The application.
pub struct App {
    /// Shared state.
    pub core: Core,
    page: Page,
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
            page: Page::Hosts,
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

    /// The page "Sync", for tests and the tray.
    pub fn sync_view(&self) -> &sync::SyncView {
        &self.sync
    }

    fn navigation(&mut self, ui: &mut Ui) {
        let palette = theme::palette();
        ui.add_space(10.0);
        ui.label(RichText::new("SSH-Connect").size(17.0).strong());
        ui.add_space(12.0);
        for (page, label) in PAGES {
            let count = match page {
                Page::Terminals => self.terminals.open_count(),
                Page::Tunnels => self.tunnels.active_count(),
                Page::Sync => self.sync.attention_count(),
                _ => 0,
            };
            let color = if page == Page::Sync {
                palette.warning
            } else {
                palette.success
            };
            ui.horizontal(|ui| {
                let width = ui.available_width() - if count > 0 { 34.0 } else { 0.0 };
                let button =
                    egui::Button::selectable(self.page == page, (label, egui::Atom::grow()))
                        .min_size(egui::vec2(width, 32.0));
                if ui.add(button).clicked() {
                    self.page = page;
                }
                if count > 0 {
                    theme::badge(ui, count as u64, color);
                }
            });
        }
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
                Action::Go(page) => self.page = page,
                Action::Connect { alias, mode } => {
                    if self.terminals.connect(&mut self.core, &alias, mode) {
                        self.page = Page::Terminals;
                    }
                }
                Action::RunInTab { title, command } => {
                    if self.terminals.run(&mut self.core, &title, command) {
                        self.page = Page::Terminals;
                    }
                }
                Action::NewTunnel { host, forwards } => {
                    self.tunnels.edit_new(&host, forwards);
                    self.page = Page::Tunnels;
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
        Panel::left("navigation")
            .resizable(false)
            .exact_size(170.0)
            .show(ui, |ui| self.navigation(ui));
        CentralPanel::default().show(ui, |ui| {
            self.banners(ui);
            let core = &mut self.core;
            match self.page {
                Page::Hosts => self.hosts.ui(core, ui),
                Page::Terminals => self.terminals.ui(core, ui),
                Page::Tunnels => self.tunnels.ui(core, ui),
                Page::Keys => self.keys.ui(core, ui),
                Page::Sync => self.sync.ui(core, ui),
                Page::Settings => self.settings.ui(core, ui),
            }
        });
        let ctx = ui.ctx().clone();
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
        let focused = self.page == Page::Terminals && self.terminals.has_focus();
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
