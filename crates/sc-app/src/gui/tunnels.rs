//! Tunnel profiles: editor, start/stop, status.
//!
//! The profiles live in `ssh-connect.yaml` (and are synced); what runs is
//! kept by a [`TunnelManager`]. Profiles that listen on non-loopback
//! addresses only start on their own if this machine confirmed them, because
//! the sync may bring a profile from another machine.

mod editor;
mod forwards;
mod status;
mod trust;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use egui::{Align, Id, Layout, Popup, RichText, ScrollArea, Ui};
use sc_ssh::SshError;
use sc_ssh::tunnel::{TunnelEvent, TunnelEventKind, TunnelManager, TunnelSpec, TunnelState};
use sc_sshdir::meta::{Forward, TunnelProfile};

use self::editor::{Busy, Checked, Editor, Outcome};
use super::askpass::{escaped, sanitize};
use super::icons::{self, Icon};
use super::theme;
use crate::core::{Action, Core};
use crate::messages::Message;
use crate::task::Task;

/// Lines of ssh output kept per tunnel.
const LOG_LINES: usize = 300;
/// Longest line of the log that is kept.
const LOG_LINE: usize = 400;
/// Redraw rate of the countdown.
const COUNTDOWN: Duration = Duration::from_millis(500);

/// What a tunnel does right now, as far as the GUI knows.
struct Live {
    state: TunnelState,
    retry_at: Option<Instant>,
    problem: Option<String>,
    log: VecDeque<String>,
    /// Host and forwardings of the last start; only meaningful while active.
    running: Option<(String, Vec<Forward>)>,
}

impl Live {
    fn new() -> Self {
        Self {
            state: TunnelState::Stopped,
            retry_at: None,
            problem: None,
            log: VecDeque::new(),
            running: None,
        }
    }

    fn is_active(&self) -> bool {
        status::is_active(&self.state)
    }

    fn set_state(&mut self, state: TunnelState, now: Instant) {
        self.retry_at = match &state {
            TunnelState::Retrying { delay, .. } => Some(now + *delay),
            _ => None,
        };
        if state == TunnelState::Up {
            self.problem = None;
        }
        self.state = state;
    }

    fn push_log(&mut self, line: &str) {
        if let Some(problem) = line.strip_suffix("; retrying") {
            self.problem = Some(sanitize(problem, LOG_LINE, false));
        }
        if self.log.len() >= LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(sanitize(line, LOG_LINE, false));
    }
}

/// What a card asks for.
enum Do {
    Start(String),
    Stop(String),
    Restart(String),
    Edit(String),
    Delete(String),
}

/// The tunnel profiles in the side panel and their dialogs.
pub struct TunnelsView {
    manager: Option<Arc<TunnelManager>>,
    events: Option<mpsc::Receiver<TunnelEvent>>,
    live: BTreeMap<String, Live>,
    stopping: HashSet<String>,
    autostart_pending: bool,
    editor: Option<Editor>,
    delete: Option<String>,
    confirm_start: Option<String>,
    restarts: Vec<(String, Task<Result<(), SshError>>)>,
}

impl TunnelsView {
    /// Creates the tunnel manager and starts the autostart profiles.
    pub fn new(core: &mut Core) -> Self {
        let mut view = Self {
            manager: None,
            events: None,
            live: BTreeMap::new(),
            stopping: HashSet::new(),
            autostart_pending: true,
            editor: None,
            delete: None,
            confirm_start: None,
            restarts: Vec::new(),
        };
        view.ensure_manager(core);
        view
    }

    /// Creates the manager once `ssh` is usable; the autostart runs then.
    fn ensure_manager(&mut self, core: &mut Core) {
        if self.manager.is_some() {
            return;
        }
        let Ok(context) = &core.ssh else {
            return;
        };
        let _guard = core.runtime().enter();
        let (manager, mut stream) = TunnelManager::new(context.clone());
        let (sender, receiver) = mpsc::channel();
        let ctx = core.ctx.clone();
        core.runtime().spawn(async move {
            while let Some(event) = stream.recv().await {
                if sender.send(event).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        self.manager = Some(Arc::new(manager));
        self.events = Some(receiver);
        if std::mem::take(&mut self.autostart_pending) {
            self.autostart(core);
        }
    }

    fn autostart(&mut self, core: &mut Core) {
        let ids: Vec<String> = core
            .store
            .meta
            .tunnels
            .iter()
            .filter(|(_, profile)| profile.autostart)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(profile) = core.store.meta.tunnels.get(&id) else {
                continue;
            };
            let name = sanitize(&profile.name, 60, false);
            if !forwards::open_binds(&profile.forwards).is_empty() && !self.is_confirmed(core, &id)
            {
                core.warn(format!(
                    "Der Tunnel „{name}“ wurde nicht automatisch gestartet: Er ist für andere \
                     Rechner erreichbar und auf diesem Rechner noch nicht bestätigt."
                ));
                continue;
            }
            if let Err(problem) = self.start(core, &id) {
                core.warn(format!("Der Tunnel „{name}“ startet nicht: {problem}"));
            }
        }
    }

    fn is_confirmed(&self, core: &Core, id: &str) -> bool {
        core.store.meta.tunnels.get(id).is_some_and(|profile| {
            trust::is_confirmed(
                &core.settings,
                id,
                &forwards::signature(&profile.host, &profile.forwards),
            )
        })
    }

    /// Collects tunnel events; also runs while the window is hidden.
    pub fn logic(&mut self, core: &mut Core) {
        self.ensure_manager(core);
        let now = Instant::now();
        while let Some(event) = self.events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            let live = self.live.entry(event.id.clone()).or_insert_with(Live::new);
            match event.kind {
                TunnelEventKind::State(state) => {
                    if state == TunnelState::Stopped {
                        self.stopping.remove(&event.id);
                    }
                    live.set_state(state, now);
                }
                TunnelEventKind::Log(line) => live.push_log(&line),
            }
        }
        self.reconcile(core, now);
        self.collect_restarts(core);
    }

    /// Fixes what events cannot: a late `Stopped` of the old process after a
    /// quick restart, and tunnels whose profile was deleted (also by sync).
    fn reconcile(&mut self, core: &mut Core, now: Instant) {
        let Some(manager) = self.manager.clone() else {
            return;
        };
        for (id, live) in &mut self.live {
            if !live.is_active() {
                let truth = manager.state(id);
                if status::is_active(&truth) {
                    live.set_state(truth, now);
                }
            }
        }
        let gone: Vec<String> = self
            .live
            .iter()
            .filter(|(id, live)| live.is_active() && !core.store.meta.tunnels.contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            if self.stopping.insert(id.clone()) {
                self.stop(core, &id);
            }
        }
        let tunnels = &core.store.meta.tunnels;
        self.live
            .retain(|id, live| live.is_active() || tunnels.contains_key(id));
    }

    fn collect_restarts(&mut self, core: &mut Core) {
        let mut index = 0;
        while index < self.restarts.len() {
            match self.restarts[index].1.poll() {
                None => index += 1,
                Some(result) => {
                    let (id, _) = self.restarts.remove(index);
                    let name = self.name_of(core, &id);
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => {
                            if let Some(live) = self.live.get_mut(&id) {
                                live.set_state(TunnelState::Stopped, Instant::now());
                            }
                            core.error(format!(
                                "Der Tunnel „{name}“ startet nicht: {}",
                                err.message()
                            ));
                        }
                        Err(err) => core.error(err.to_string()),
                    }
                }
            }
        }
    }

    fn name_of(&self, core: &Core, id: &str) -> String {
        core.store
            .meta
            .tunnels
            .get(id)
            .map(|profile| sanitize(&profile.name, 60, false))
            .unwrap_or_else(|| id.to_owned())
    }

    /// Shows the editor for a new profile.
    pub fn edit_new(&mut self, host: &str, forwards: Vec<Forward>) {
        self.editor = Some(Editor::new(host, &forwards));
    }

    /// Number of tunnels that are up or connecting.
    pub fn active_count(&self) -> usize {
        self.live.values().filter(|live| live.is_active()).count()
    }

    /// Number of tunnels that gave up.
    pub fn failed_count(&self) -> usize {
        self.live
            .values()
            .filter(|live| matches!(live.state, TunnelState::Failed { .. }))
            .count()
    }

    /// Stops all tunnels.
    pub async fn shutdown(&mut self) {
        if let Some(manager) = self.manager.take() {
            manager.stop_all().await;
        }
    }

    fn busy(&self, core: &Core, except: Option<&str>) -> Vec<Busy> {
        self.live
            .iter()
            .filter(|(id, live)| live.is_active() && Some(id.as_str()) != except)
            .filter_map(|(id, live)| {
                let (_, forwards) = live.running.clone()?;
                Some(Busy {
                    name: self.name_of(core, id),
                    forwards,
                })
            })
            .collect()
    }

    /// Starts a profile; the error is a German sentence.
    fn start(&mut self, core: &mut Core, id: &str) -> Result<(), String> {
        let spec = self.prepare(core, id)?;
        let manager = self.manager.clone().ok_or_else(ssh_missing)?;
        let _guard = core.runtime().enter();
        manager
            .start(id, spec.clone())
            .map_err(|err| err.message())?;
        self.mark_started(id, &spec);
        Ok(())
    }

    fn mark_started(&mut self, id: &str, spec: &TunnelSpec) {
        let live = self.live.entry(id.to_owned()).or_insert_with(Live::new);
        live.log.clear();
        live.problem = None;
        live.running = Some((spec.host().to_owned(), spec.forwards().to_vec()));
        live.set_state(TunnelState::Connecting, Instant::now());
    }

    /// Checks everything that can be checked before `ssh` starts.
    fn prepare(&self, core: &Core, id: &str) -> Result<TunnelSpec, String> {
        let profile = core
            .store
            .meta
            .tunnels
            .get(id)
            .ok_or("Das Profil gibt es nicht mehr.")?;
        if profile.forwards.is_empty() {
            return Err("Das Profil hat keine Weiterleitung.".into());
        }
        if !host_exists(core, &profile.host) {
            return Err(format!(
                "Der Host „{}“ gibt es nicht mehr in der SSH-Konfiguration.",
                sanitize(&profile.host, 60, false)
            ));
        }
        let clashes: Vec<String> = self
            .busy(core, Some(id))
            .iter()
            .flat_map(|other| {
                forwards::clashes_with(&profile.forwards, &other.name, &other.forwards)
            })
            .collect();
        if let Some(first) = clashes.first() {
            return Err(first.clone());
        }
        TunnelSpec::from_profile(profile).map_err(|err| err.message())
    }

    fn stop(&self, core: &Core, id: &str) {
        if let Some(manager) = self.manager.clone() {
            let id = id.to_owned();
            // The result is not needed; the task runs on when dropped.
            drop(core.spawn(async move { manager.stop(&id).await }));
        }
    }

    fn restart(&mut self, core: &mut Core, id: &str) {
        let spec = match self.prepare(core, id) {
            Ok(spec) => spec,
            Err(problem) => {
                core.error(problem);
                return;
            }
        };
        let Some(manager) = self.manager.clone() else {
            return;
        };
        self.mark_started(id, &spec);
        let key = id.to_owned();
        let task = core.spawn(async move {
            manager.stop(&key).await;
            manager.start(&key, spec)
        });
        self.restarts.push((id.to_owned(), task));
    }

    /// Start button: asks first if the profile is reachable from outside and
    /// not yet confirmed here.
    fn request_start(&mut self, core: &mut Core, id: &str) {
        if self.needs_confirmation(core, id) {
            self.confirm_start = Some(id.to_owned());
            return;
        }
        if let Err(problem) = self.start(core, id) {
            core.error(problem);
        }
    }

    /// Restart button: the new version may listen on other addresses than
    /// the one that was confirmed, so it is asked like a start.
    fn request_restart(&mut self, core: &mut Core, id: &str) {
        if self.needs_confirmation(core, id) {
            self.confirm_start = Some(id.to_owned());
        } else {
            self.restart(core, id);
        }
    }

    fn needs_confirmation(&self, core: &Core, id: &str) -> bool {
        !self.is_confirmed(core, id)
            && core
                .store
                .meta
                .tunnels
                .get(id)
                .is_some_and(|profile| !forwards::open_binds(&profile.forwards).is_empty())
    }

    fn save(&mut self, core: &mut Core, id: Option<String>, checked: Checked) -> bool {
        let id = id.unwrap_or_else(random_id);
        let profile = checked.clone();
        let key = id.clone();
        let result = core.store.update_meta(|meta| {
            let entry = meta.tunnels.entry(key).or_insert_with(|| TunnelProfile {
                name: String::new(),
                host: String::new(),
                autostart: false,
                forwards: Vec::new(),
                extra: BTreeMap::new(),
            });
            entry.name = profile.name;
            entry.host = profile.host;
            entry.autostart = profile.autostart;
            entry.forwards = profile.forwards;
        });
        if let Err(err) = result {
            core.error(err.to_string());
            return false;
        }
        if !checked.open_binds().is_empty() {
            let signature = forwards::signature(&checked.host, &checked.forwards);
            if trust::confirm(&mut core.settings, &id, &signature) {
                core.save_settings();
            }
        }
        core.act(Action::SyncNow);
        core.success("Das Tunnel-Profil ist gespeichert.");
        true
    }

    fn delete(&mut self, core: &mut Core, id: &str) {
        let key = id.to_owned();
        if let Err(err) = core.store.update_meta(|meta| {
            meta.tunnels.remove(&key);
        }) {
            core.error(err.to_string());
            return;
        }
        if trust::forget(&mut core.settings, id) {
            core.save_settings();
        }
        if self.live.get(id).is_some_and(Live::is_active) && self.stopping.insert(id.to_owned()) {
            self.stop(core, id);
        }
        core.act(Action::SyncNow);
        core.success("Das Tunnel-Profil ist gelöscht.");
    }

    /// Draws the profiles into the side panel.
    pub fn panel_ui(&mut self, core: &mut Core, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut todo = None;
        self.header(core, ui);
        if core.store.meta.tunnels.is_empty() {
            self.empty(core, ui);
        } else {
            todo = self.cards(core, ui);
        }
        if self
            .live
            .values()
            .any(|live| matches!(live.state, TunnelState::Retrying { .. }))
        {
            ctx.request_repaint_after(COUNTDOWN);
        }
        match todo {
            Some(Do::Start(id)) => self.request_start(core, &id),
            Some(Do::Stop(id)) => self.stop(core, &id),
            Some(Do::Restart(id)) => self.request_restart(core, &id),
            Some(Do::Edit(id)) => {
                self.editor = core
                    .store
                    .meta
                    .tunnels
                    .get(&id)
                    .map(|profile| Editor::edit(&id, profile));
            }
            Some(Do::Delete(id)) => self.delete = Some(id),
            None => {}
        }
    }

    fn header(&mut self, core: &Core, ui: &mut Ui) {
        ui.add_space(4.0);
        if !core.store.meta.tunnels.is_empty() && theme::primary(ui, "Neues Profil").clicked() {
            self.new_profile(core);
        }
        if let Err(reason) = &core.ssh {
            ui.add_space(6.0);
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Tunnel können nicht gestartet werden").strong());
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "Profile lassen sich anlegen, laufen aber erst, wenn ssh \
                             verfügbar ist. {reason}"
                        ))
                        .color(theme::palette().text_dim),
                    )
                    .wrap(),
                );
            });
        }
        ui.add_space(8.0);
    }

    /// Opens the editor for a profile of the first host.
    fn new_profile(&mut self, core: &Core) {
        let hosts = core.store.tree.hosts();
        let host = hosts.first().map(|entry| entry.alias.clone());
        self.editor = Some(Editor::new(&host.unwrap_or_default(), &[]));
    }

    fn empty(&mut self, core: &Core, ui: &mut Ui) {
        let palette = theme::palette();
        if theme::empty_state(
            ui,
            "Noch keine Tunnel",
            palette.text,
            "Ein Profil öffnet Weiterleitungen zu einem Host, zum Beispiel zu einer Datenbank.",
            Some("Neues Profil"),
        ) {
            self.new_profile(core);
        }
    }

    fn cards(&mut self, core: &mut Core, ui: &mut Ui) -> Option<Do> {
        let mut profiles: Vec<(String, TunnelProfile)> = core
            .store
            .meta
            .tunnels
            .iter()
            .map(|(id, profile)| (id.clone(), profile.clone()))
            .collect();
        profiles.sort_by_cached_key(|(id, profile)| (profile.name.to_lowercase(), id.clone()));
        let mut todo = None;
        ScrollArea::vertical()
            .id_salt("tunnel_list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (id, profile) in &profiles {
                    if let Some(chosen) = self.card(core, ui, id, profile) {
                        todo = Some(chosen);
                    }
                    ui.add_space(8.0);
                }
            });
        todo
    }

    fn card(&mut self, core: &Core, ui: &mut Ui, id: &str, profile: &TunnelProfile) -> Option<Do> {
        let palette = theme::palette();
        let now = Instant::now();
        let mut todo = None;
        let idle = Live::new();
        let live = self.live.get(id).unwrap_or(&idle);
        let host_known = host_exists(core, &profile.host);
        let active = live.is_active();
        let changed = active
            && live.running.as_ref() != Some(&(profile.host.clone(), profile.forwards.clone()));
        let startable = core.ssh.is_ok() && host_known;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let name = sanitize(&profile.name, 80, false);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (_, rect) = ui.allocate_space(egui::Vec2::splat(28.0));
                    let more = icons::button_at(
                        ui,
                        rect,
                        Id::unique(("tunnel-more", id)),
                        Icon::More,
                        &format!("Weitere Aktionen: {name}"),
                        "Weitere Aktionen",
                    );
                    Popup::menu(&more).show(|ui| {
                        if ui.button("Bearbeiten").clicked() {
                            todo = Some(Do::Edit(id.to_owned()));
                        }
                        let delete = RichText::new("Löschen").color(palette.error);
                        if ui.button(delete).clicked() {
                            todo = Some(Do::Delete(id.to_owned()));
                        }
                        // A click closes the menu by itself, the keyboard
                        // does not.
                        if todo.is_some() {
                            ui.close();
                        }
                    });
                    if active {
                        if theme::quiet(ui, "Stoppen").clicked() {
                            todo = Some(Do::Stop(id.to_owned()));
                        }
                    } else {
                        let label = if matches!(live.state, TunnelState::Failed { .. }) {
                            "Erneut starten"
                        } else {
                            "Starten"
                        };
                        let button = ui.add_enabled(startable, egui::Button::new(label));
                        let button = if core.ssh.is_err() {
                            button.on_disabled_hover_text("ssh ist nicht verfügbar.")
                        } else if !host_known {
                            button.on_disabled_hover_text("Der Host fehlt.")
                        } else {
                            button
                        };
                        if button.clicked() {
                            todo = Some(Do::Start(id.to_owned()));
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        theme::ellipsis(ui, RichText::new(&name).size(15.0).strong())
                            .on_hover_text(&name);
                    });
                });
            });
            ui.horizontal_wrapped(|ui| {
                let wait = live.retry_at.map(|at| at.saturating_duration_since(now));
                let (text, color) = status::pill(&live.state, wait);
                theme::pill(ui, color, text);
                ui.label(
                    RichText::new(format!("Host {}", sanitize(&profile.host, 80, false)))
                        .color(palette.text_dim),
                );
                if !host_known {
                    theme::tag(ui, palette.error, "Host fehlt");
                }
                if profile.autostart {
                    theme::tag(ui, palette.accent, "Autostart");
                }
                if !forwards::open_binds(&profile.forwards).is_empty() {
                    theme::tag(ui, palette.warning, "Von außen erreichbar");
                }
            });
            ui.add_space(4.0);
            for forward in &profile.forwards {
                ui.label(
                    RichText::new(forwards::describe(forward))
                        .monospace()
                        .size(13.0),
                );
            }
            if profile.forwards.is_empty() {
                ui.label(RichText::new("Keine Weiterleitung eingetragen.").color(palette.warning));
            }
            let config = forwards::config_forwards(&core.store.tree.effective(&profile.host));
            if host_known && !config.is_empty() {
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "Die SSH-Konfiguration öffnet zusätzlich {} Weiterleitung{}.",
                            config.count(),
                            if config.count() == 1 { "" } else { "en" }
                        ))
                        .color(palette.warning)
                        .size(12.5),
                    )
                    .wrap(),
                );
            }
            self.card_messages(ui, id, live, changed, &mut todo);
        });
        todo
    }

    fn card_messages(
        &self,
        ui: &mut Ui,
        id: &str,
        live: &Live,
        changed: bool,
        todo: &mut Option<Do>,
    ) {
        let palette = theme::palette();
        if changed {
            ui.add_space(6.0);
            let text =
                "Das Profil wurde geändert, der laufende Tunnel nutzt noch die alte Fassung.";
            ui.add(egui::Label::new(RichText::new(text).color(palette.warning)).wrap());
            if theme::quiet(ui, "Neu starten").clicked() {
                *todo = Some(Do::Restart(id.to_owned()));
            }
        }
        if let TunnelState::Failed { kind, message } = &live.state {
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(RichText::new(status::failure_text(*kind)).color(palette.error))
                    .wrap(),
            );
            let detail = sanitize(message, LOG_LINE, false);
            if !detail.is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(detail)
                            .monospace()
                            .size(12.0)
                            .color(palette.text_dim),
                    )
                    .wrap(),
                );
            }
        } else if let (TunnelState::Retrying { .. }, Some(problem)) = (&live.state, &live.problem) {
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    RichText::new(format!("Letzter Fehler: {problem}"))
                        .size(12.0)
                        .color(palette.text_dim),
                )
                .wrap(),
            );
        }
        if !live.log.is_empty() {
            ui.add_space(4.0);
            egui::CollapsingHeader::new(format!(
                "Protokoll ({} {})",
                live.log.len(),
                if live.log.len() == 1 {
                    "Zeile"
                } else {
                    "Zeilen"
                }
            ))
            .id_salt(("tunnel-log", id))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .max_height(180.0)
                    .stick_to_bottom(true)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for line in &live.log {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(line)
                                        .monospace()
                                        .size(12.0)
                                        .color(palette.text_dim),
                                )
                                .wrap(),
                            );
                        }
                    });
            });
        }
    }

    /// Draws the dialogs. They belong to no panel, so this is called in every
    /// frame: the editor also opens from the menu of a connection.
    pub fn dialogs(&mut self, core: &mut Core, ctx: &egui::Context) {
        self.editor_dialog(core, ctx);
        self.delete_dialog(core, ctx);
        self.start_dialog(core, ctx);
    }

    fn editor_dialog(&mut self, core: &mut Core, ctx: &egui::Context) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let hosts = host_aliases(core);
        let busy: Vec<Busy> = {
            let except = editor.id.clone();
            self.busy(core, except.as_deref())
        };
        let Some(editor) = &mut self.editor else {
            return;
        };
        match editor.show(ctx, &core.store.tree, &hosts, &busy) {
            Outcome::Open => {}
            Outcome::Cancel => self.editor = None,
            Outcome::Save(checked) => {
                let id = editor.id.clone();
                if self.save(core, id, checked) {
                    self.editor = None;
                }
            }
        }
    }

    fn delete_dialog(&mut self, core: &mut Core, ctx: &egui::Context) {
        let Some(id) = self.delete.clone() else {
            return;
        };
        let name = self.name_of(core, &id);
        let mut decision = None;
        let modal = theme::modal(ctx, "tunnel-delete").show(ctx, |ui| {
            ui.set_width(380.0);
            theme::heading(ui, "Tunnel-Profil löschen?");
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(format!(
                    "Das Profil „{name}“ wird gelöscht, ein laufender Tunnel wird beendet. \
                     Auf anderen Rechnern verschwindet es mit dem nächsten Sync."
                ))
                .wrap(),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if theme::danger(ui, "Löschen").clicked() {
                    decision = Some(true);
                }
                if theme::quiet(ui, "Abbrechen").clicked() {
                    decision = Some(false);
                }
            });
        });
        if decision.is_none() && escaped(&modal) {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                self.delete = None;
                self.delete(core, &id);
            }
            Some(false) => self.delete = None,
            None => {}
        }
    }

    fn start_dialog(&mut self, core: &mut Core, ctx: &egui::Context) {
        let Some(id) = self.confirm_start.clone() else {
            return;
        };
        let Some(profile) = core.store.meta.tunnels.get(&id).cloned() else {
            self.confirm_start = None;
            return;
        };
        let mut decision = None;
        let modal = theme::modal(ctx, "tunnel-confirm-start").show(ctx, |ui| {
            ui.set_width(440.0);
            theme::heading(ui, "Tunnel für andere Rechner öffnen?");
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(format!(
                    "Das Profil „{}“ lauscht nicht nur auf diesem Rechner. Es ist hier noch \
                     nicht bestätigt, vielleicht stammt es von einem anderen Rechner:",
                    sanitize(&profile.name, 60, false)
                ))
                .wrap(),
            );
            for line in forwards::open_binds(&profile.forwards) {
                ui.label(
                    RichText::new(line)
                        .monospace()
                        .color(theme::palette().warning),
                );
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if theme::primary(ui, "Bestätigen und starten").clicked() {
                    decision = Some(true);
                }
                if theme::quiet(ui, "Abbrechen").clicked() {
                    decision = Some(false);
                }
            });
        });
        if decision.is_none() && escaped(&modal) {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                self.confirm_start = None;
                let signature = forwards::signature(&profile.host, &profile.forwards);
                if trust::confirm(&mut core.settings, &id, &signature) {
                    core.save_settings();
                }
                if self.live.get(&id).is_some_and(Live::is_active) {
                    self.restart(core, &id);
                } else if let Err(problem) = self.start(core, &id) {
                    core.error(problem);
                }
            }
            Some(false) => self.confirm_start = None,
            None => {}
        }
    }
}

fn ssh_missing() -> String {
    "ssh ist nicht verfügbar.".into()
}

/// The aliases of the ssh config, sorted and without repeats.
fn host_aliases(core: &Core) -> Vec<String> {
    let mut aliases: Vec<String> = core
        .store
        .tree
        .hosts()
        .into_iter()
        .map(|entry| entry.alias)
        .collect();
    aliases.sort();
    aliases.dedup();
    aliases
}

fn host_exists(core: &Core, alias: &str) -> bool {
    core.store
        .tree
        .hosts()
        .iter()
        .any(|entry| entry.alias == alias)
}

/// A random 128-bit id as hex. The seeds of [`std::hash::RandomState`] come
/// from the operating system.
fn random_id() -> String {
    let parts: Vec<String> = (0..2)
        .map(|_| {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_nanos())
                    .unwrap_or_default(),
            );
            format!("{:016x}", hasher.finish())
        })
        .collect();
    parts.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_random_hex() {
        let (a, b) = (random_id(), random_id());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn the_log_is_bounded_and_clean() {
        let mut live = Live::new();
        for index in 0..(LOG_LINES + 50) {
            live.push_log(&format!("line {index}\u{1b}[0m"));
        }
        assert_eq!(live.log.len(), LOG_LINES);
        assert_eq!(live.log[0], "line 50[0m");
        live.push_log("Connection refused; retrying");
        assert_eq!(live.problem.as_deref(), Some("Connection refused"));
    }

    #[test]
    fn a_countdown_starts_with_the_retry_state() {
        let mut live = Live::new();
        let now = Instant::now();
        live.set_state(
            TunnelState::Retrying {
                attempt: 2,
                delay: Duration::from_secs(8),
            },
            now,
        );
        assert_eq!(live.retry_at, Some(now + Duration::from_secs(8)));
        assert!(live.is_active());
        live.set_state(TunnelState::Stopped, now);
        assert!(live.retry_at.is_none() && !live.is_active());
    }
}
