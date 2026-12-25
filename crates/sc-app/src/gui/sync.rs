//! Cloud sync: account, status, conflicts, further machines.
//!
//! [`SyncView`] owns the one provider of the account, the runner of the
//! sync engine and everything the page shows. All work that may block runs
//! in background tasks; the page only reads events and draws.

mod attention;
mod backend;
mod dialogs;
mod keyentry;
mod keyview;
mod panels;
mod preview;
mod text;
mod wizard;

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant, SystemTime};

use egui::Ui;
use oc_auth::LoginUrlHook;
use sc_sync::engine::DeviceInfo;
use sc_sync::ids::DeviceId;
use sc_sync::plan::{Conflict, DeletionChoice, HeldDeletion, Plan, Resolution, Warning};
use sc_sync::runner::{Command, Event, RunState, RunnerConfig, RunnerHandle};

use crate::cloud::{CloudAccess, SystemCloud};
use crate::core::Core;
use crate::gui::theme;
use crate::settings::SyncAccount;
use crate::task::{self, Task};

use attention::ConflictItem;
use backend::{Env, LoginUrl, Maintained, Op, Peek, SharedProvider, StartOutcome};
use dialogs::Dialog;
use keyentry::KeyEntry;
use preview::PlanView;
use text::DeviceNames;
use wizard::Wizard;

/// Rounds kept for the list of recent changes.
const ROUND_HISTORY: usize = 20;

/// How often the page checks whether `~/.ssh` appeared.
const SSH_DIR_CHECK: Duration = Duration::from_secs(2);

/// Where the sync gets its services from; replaced in tests.
#[derive(Clone)]
pub struct SyncOptions {
    /// The cloud and the keyring.
    pub cloud: Arc<dyn CloudAccess>,
    /// Timing of the background task.
    pub runner: RunnerConfig,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            cloud: Arc::new(SystemCloud),
            runner: RunnerConfig::default(),
        }
    }
}

/// Why the runner is not running although the sync is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Problem {
    /// No sync key on this machine.
    NoKey,
    /// The stored key is damaged.
    DamagedKey,
    /// The keyring cannot be used.
    Keyring(String),
    /// The storage or the engine could not be opened.
    Failed(String),
}

/// A plan that waits for approval, as shown.
struct ShownPlan {
    generation: u64,
    /// The runner's number of this plan.
    id: u64,
    plan: Plan,
    view: Option<PlanView>,
    building: Option<Task<PlanView>>,
    notes: Vec<text::Note>,
}

/// A finished round, for the list of recent changes.
struct Round {
    at: SystemTime,
    written: Vec<(String, bool)>,
    published: bool,
}

/// What the runner reported.
#[derive(Default)]
struct Live {
    run: Option<RunState>,
    last_sync: Option<SystemTime>,
    rounds: VecDeque<Round>,
    /// Notes of the current round.
    warnings: Vec<Warning>,
    /// Notes about changes that arrived in earlier rounds. The engine reports
    /// them once; they stay until the user has seen them.
    arrived: Vec<Warning>,
    /// Notes of a round that was still running when the runner was stopped.
    unconfirmed: Vec<Warning>,
    conflicts: Vec<ConflictItem>,
    held: Vec<HeldDeletion>,
    plan: Option<ShownPlan>,
    declined: bool,
    generation: u64,
    retry_at: Option<Instant>,
    error: Option<(String, String)>,
    auth_needed: bool,
    key_changed: bool,
    names: DeviceNames,
}

impl Live {
    /// Forgets what a runner reported that waits for a decision. A new runner
    /// reports it again if it still applies; the old answers would be stale.
    fn forget_decisions(&mut self) {
        self.run = None;
        self.unconfirmed = std::mem::take(&mut self.warnings);
        self.conflicts.clear();
        self.held.clear();
        self.plan = None;
        self.auth_needed = false;
        self.key_changed = false;
        self.error = None;
    }

    /// Everything to show: the current round and what arrived before.
    fn notes(&self) -> impl Iterator<Item = &Warning> {
        let earlier = self
            .arrived
            .iter()
            .filter(|note| !self.warnings.contains(note));
        self.warnings.iter().chain(earlier)
    }

    /// A round was carried out: its notes about changes must outlive it.
    fn keep_arrived(&mut self) {
        for note in &self.warnings {
            if describes_change(note) && !self.arrived.contains(note) {
                self.arrived.push(note.clone());
            }
        }
    }

    /// Drops notes about keywords that `unsolved` no longer finds.
    fn drop_solved(&mut self, unsolved: impl Fn(&str, &str) -> bool) {
        let open = |note: &Warning| match note {
            Warning::UnknownKeyword { path, keyword, .. } => unsolved(path, keyword),
            _ => true,
        };
        self.arrived.retain(open);
        self.warnings.retain(open);
    }

    /// The user has read the notes about changes.
    fn acknowledge(&mut self) {
        self.arrived.clear();
        self.warnings.retain(|note| !describes_change(note));
    }
}

/// Notes about a change that was just made. The others describe a state and
/// come with every round as long as it lasts.
fn describes_change(note: &Warning) -> bool {
    matches!(
        note,
        Warning::UnencryptedKey { .. }
            | Warning::UnknownKeyword { .. }
            | Warning::RiskyLine { .. }
            | Warning::InterruptedApply
    )
}

/// The running background job; at most one at a time.
enum JobKind {
    Start,
    Stop,
    Maintain(Op),
    RemoveAccount,
}

enum JobDone {
    Started(StartOutcome),
    Maintained(Maintained),
    Stopped(Vec<Event>),
    Removed(Vec<Event>, Result<(), String>),
}

struct Job {
    kind: JobKind,
    task: Task<JobDone>,
}

/// What the page learned about the devices.
#[derive(Default)]
struct Known {
    devices: Option<Result<Vec<DeviceInfo>, String>>,
    local_only: Vec<String>,
    own_device: Option<DeviceId>,
}

/// A request from the drawn page, handled after drawing.
enum Act {
    SyncNow,
    Pause,
    Resume,
    Login,
    RetryStart,
    ShowPlan,
    Resolve(String, Resolution),
    Deletions(DeletionChoice),
    Dialog(Dialog),
    AuthorizedKeys(bool),
    DeviceName(String),
    ForgetLocalOnly(String),
    RefreshDevices,
    Acknowledge,
    Setup,
}

struct RepaintWaker(egui::Context);

impl Wake for RepaintWaker {
    fn wake(self: Arc<Self>) {
        self.0.request_repaint();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.request_repaint();
    }
}

/// The page "Sync".
pub struct SyncView {
    options: SyncOptions,
    login_url: LoginUrl,
    provider: Option<Arc<SharedProvider>>,
    runner: Option<RunnerHandle>,
    job: Option<Job>,
    problem: Option<Problem>,
    recover: KeyEntry,
    saving_key: Option<Task<Result<(), String>>>,
    relogin: Option<Task<Result<(), String>>>,
    live: Live,
    wizard: Option<Wizard>,
    dialog: Option<Dialog>,
    cleanups: Vec<Task<Option<String>>>,
    peek: Option<Task<Peek>>,
    peek_wanted: bool,
    known: Known,
    name_edit: Option<String>,
    started_without_ssh: bool,
    checked: Instant,
    configured: bool,
    enabled: bool,
    sync_dir: std::path::PathBuf,
}

impl SyncView {
    /// Starts the sync if it is set up and enabled.
    pub fn new(core: &mut Core) -> Self {
        Self::with_options(core, SyncOptions::default())
    }

    /// Like [`SyncView::new`], with other services (tests).
    pub fn with_options(core: &mut Core, options: SyncOptions) -> Self {
        let mut view = Self {
            options,
            login_url: Arc::new(Mutex::new(None)),
            provider: None,
            runner: None,
            job: None,
            problem: None,
            recover: KeyEntry::new("recover"),
            saving_key: None,
            relogin: None,
            live: Live::default(),
            wizard: None,
            dialog: None,
            cleanups: Vec::new(),
            peek: None,
            peek_wanted: false,
            known: Known::default(),
            name_edit: None,
            started_without_ssh: false,
            checked: Instant::now(),
            configured: false,
            enabled: false,
            sync_dir: core.paths.sync_dir(),
        };
        view.mirror_settings(core);
        if core.settings.sync.as_ref().is_some_and(|a| a.enabled) {
            view.begin_start(core);
        }
        view
    }

    fn account(core: &Core) -> Option<&SyncAccount> {
        core.settings.sync.as_ref()
    }

    fn hook(&self, ctx: &egui::Context) -> LoginUrlHook {
        let slot = self.login_url.clone();
        let ctx = ctx.clone();
        Arc::new(move |url| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(url.to_string());
            }
            ctx.request_repaint();
        })
    }

    fn services(&self, core: &Core) -> wizard::Services {
        wizard::Services {
            cloud: self.options.cloud.clone(),
            login_url: self.login_url.clone(),
            hook: self.hook(&core.ctx),
        }
    }

    /// The provider of the account, created once.
    fn provider_for(&mut self, core: &Core) -> Option<Arc<SharedProvider>> {
        if self.provider.is_none() {
            let account = Self::account(core)?.clone();
            self.provider = Some(Arc::new(SharedProvider::new(
                self.options.cloud.clone(),
                account,
                self.hook(&core.ctx),
            )));
        }
        self.provider.clone()
    }

    fn env(&mut self, core: &Core) -> Option<Env> {
        let provider = self.provider_for(core)?;
        Some(Env {
            cloud: self.options.cloud.clone(),
            provider,
            paths: core.paths.clone(),
            account: Self::account(core)?.clone(),
            runner: self.options.runner.clone(),
        })
    }

    fn begin_start(&mut self, core: &mut Core) {
        if self.job.is_some() || self.runner.is_some() {
            return;
        }
        let Some(env) = self.env(core) else {
            return;
        };
        self.started_without_ssh = !core.paths.ssh_dir.exists();
        self.problem = None;
        self.job = Some(Job {
            kind: JobKind::Start,
            task: core.spawn(async move { JobDone::Started(backend::start(env).await) }),
        });
    }

    fn maintain(&mut self, core: &mut Core, op: Op) {
        if self.job.is_some() {
            return;
        }
        let Some(env) = self.env(core) else {
            return;
        };
        self.started_without_ssh = !core.paths.ssh_dir.exists();
        let runner = self.runner.take();
        self.live.forget_decisions();
        self.job = Some(Job {
            kind: JobKind::Maintain(op.clone()),
            task: core.spawn(async move {
                JobDone::Maintained(backend::maintain(env, runner, op).await)
            }),
        });
    }

    fn stop(&mut self, core: &mut Core) {
        if self.job.is_some() {
            return;
        }
        let runner = self.runner.take();
        self.live.forget_decisions();
        self.job = Some(Job {
            kind: JobKind::Stop,
            task: core.spawn(async move { JobDone::Stopped(backend::stop(runner).await) }),
        });
    }

    fn remove_account(&mut self, core: &mut Core, also_vault: bool) {
        if self.job.is_some() {
            return;
        }
        let Some(env) = self.env(core) else {
            return;
        };
        let runner = self.runner.take();
        self.live.forget_decisions();
        self.job = Some(Job {
            kind: JobKind::RemoveAccount,
            task: core.spawn(async move {
                let late = backend::stop(runner).await;
                JobDone::Removed(late, backend::remove_account(env, also_vault).await)
            }),
        });
    }

    /// Asks for a sync round soon (local files changed).
    pub fn sync_now(&mut self, _core: &mut Core) {
        if let Some(runner) = &self.runner {
            runner.send(Command::SyncNow);
        }
    }

    /// Number of things that wait for the user (conflicts, approvals,
    /// dangerous or broken lines that arrived).
    pub fn attention_count(&self) -> usize {
        self.live.conflicts.len()
            + self.live.held.len()
            + usize::from(self.live.plan.is_some())
            + usize::from(self.live.auth_needed)
            + self
                .live
                .notes()
                .filter(|note| {
                    matches!(
                        note,
                        Warning::RiskyLine { .. } | Warning::UnknownKeyword { .. }
                    )
                })
                .count()
    }

    /// Whether something waits for the user or keeps the sync from running
    /// until the user does something. Being offline is no such thing.
    pub fn needs_attention(&self) -> bool {
        self.attention_count() > 0 || self.problem.is_some() || self.live.key_changed
    }

    fn mirror_settings(&mut self, core: &Core) {
        self.configured = core.settings.sync.is_some();
        self.enabled = core.settings.sync.as_ref().is_some_and(|a| a.enabled);
    }

    fn status_input(&self) -> text::StatusInput {
        text::StatusInput {
            enabled: self.enabled,
            key_missing: matches!(self.problem, Some(Problem::NoKey | Problem::DamagedKey)),
            starting: matches!(
                self.job,
                Some(Job {
                    kind: JobKind::Start | JobKind::Maintain(_),
                    ..
                })
            ),
            run: self.live.run,
            waiting_for_user: !self.live.conflicts.is_empty()
                || !self.live.held.is_empty()
                || self.live.plan.is_some(),
            retry_in: self
                .live
                .retry_at
                .map(|at| at.saturating_duration_since(Instant::now())),
        }
    }

    /// Short status for the tray, `None` if the sync is not set up.
    pub fn status_text(&self) -> Option<String> {
        if !self.configured || self.wizard.is_some() {
            return None;
        }
        Some(text::status(&self.status_input()).1)
    }

    /// Stops the sync, letting a running round finish writing.
    pub async fn shutdown(&mut self) {
        let unfinished = match &mut self.wizard {
            Some(wizard) if wizard.step() != wizard::Step::Preview => wizard.leftovers(),
            _ => None,
        };
        if let Some((provider, id)) = unfinished {
            // An unfinished setup leaves nothing behind.
            let _ = backend::teardown(
                &self.options.cloud,
                Some(&provider),
                &id,
                self.sync_dir.clone(),
            )
            .await;
        }
        for mut cleanup in self.cleanups.drain(..) {
            while cleanup.poll().is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        let pending = settle(self.job.take()).await;
        for runner in pending.into_iter().chain(self.runner.take()) {
            runner.stop().await;
        }
    }

    /// Collects sync events; also runs while the window is hidden.
    pub fn logic(&mut self, core: &mut Core) {
        self.mirror_settings(core);
        self.poll_cleanups(core);
        self.poll_job(core);
        self.poll_wizard(core);
        self.poll_recover(core);
        self.poll_runner(core);
        self.poll_peek();
        self.poll_plan_view();
        self.poll_login(core);
        self.watch_ssh_dir(core);
        if let Some(retry) = self.live.retry_at
            && self.live.run == Some(RunState::Offline)
        {
            core.ctx.request_repaint_after(
                retry
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(1)),
            );
        }
    }

    fn poll_cleanups(&mut self, core: &mut Core) {
        let mut index = 0;
        while index < self.cleanups.len() {
            match self.cleanups[index].poll() {
                None => index += 1,
                Some(result) => {
                    self.cleanups.remove(index);
                    if let Ok(Some(problem)) = result {
                        core.warn(format!(
                            "Beim Aufräumen ist etwas schiefgegangen: {problem}"
                        ));
                    }
                }
            }
        }
    }

    fn spawn_teardown(&mut self, core: &Core, provider: Option<Arc<SharedProvider>>, id: String) {
        let cloud = self.options.cloud.clone();
        let sync_dir = core.paths.sync_dir();
        self.cleanups.push(core.spawn(async move {
            backend::teardown(&cloud, provider.as_deref(), &id, sync_dir).await
        }));
    }

    fn poll_job(&mut self, core: &mut Core) {
        let Some(job) = &mut self.job else {
            return;
        };
        let Some(result) = job.task.poll() else {
            return;
        };
        let kind = self.job.take().map(|job| job.kind);
        let Ok(done) = result else {
            core.error("Die Hintergrundaufgabe ist unerwartet beendet worden.");
            return;
        };
        match done {
            JobDone::Started(outcome) => self.apply_start(core, outcome),
            JobDone::Stopped(late) => self.apply_late(core, late),
            JobDone::Maintained(done) => self.apply_maintained(core, kind, done),
            JobDone::Removed(_, Ok(())) => {
                core.settings.sync = None;
                core.save_settings();
                self.reset_account();
                core.success("Das Sync-Konto wurde von diesem Rechner entfernt.");
            }
            JobDone::Removed(late, Err(problem)) => {
                self.apply_late(core, late);
                core.error(problem);
                self.begin_start(core);
            }
        }
    }

    fn reset_account(&mut self) {
        self.provider = None;
        self.runner = None;
        self.problem = None;
        self.live = Live::default();
        self.known = Known::default();
        self.peek = None;
        self.peek_wanted = false;
        self.dialog = None;
        self.name_edit = None;
        self.recover = KeyEntry::new("recover");
    }

    fn apply_start(&mut self, core: &mut Core, outcome: StartOutcome) {
        match outcome {
            StartOutcome::Running(handle) => {
                self.runner = Some(handle);
                self.problem = None;
                self.live.auth_needed = false;
                self.live.key_changed = false;
                self.live.error = None;
                self.peek_wanted = true;
            }
            StartOutcome::Paused => self.problem = None,
            StartOutcome::NoKey => self.problem = Some(Problem::NoKey),
            StartOutcome::DamagedKey => self.problem = Some(Problem::DamagedKey),
            StartOutcome::Keyring(message) => self.problem = Some(Problem::Keyring(message)),
            StartOutcome::Failed(message) => self.problem = Some(Problem::Failed(message)),
        }
        if self.runner.is_none() {
            self.live.run = None;
        }
        let _ = core;
    }

    /// Takes in what a stopped runner did last. Its open questions and states
    /// are void, but the files it changed and the notes about them are not.
    fn apply_late(&mut self, core: &mut Core, events: Vec<Event>) {
        let mut notes = std::mem::take(&mut self.live.unconfirmed);
        for event in events {
            match event {
                Event::Warnings(newer) => notes = newer,
                Event::Synced { .. } => {
                    self.live.warnings.clone_from(&notes);
                    self.apply_event(core, event);
                }
                _ => {}
            }
        }
        self.live.warnings.clear();
    }

    fn apply_maintained(&mut self, core: &mut Core, kind: Option<JobKind>, mut done: Maintained) {
        self.apply_late(core, std::mem::take(&mut done.late));
        if let Some(error) = done.error {
            core.error(error);
        } else if let Some(warning) = done.warning {
            core.warn(warning);
        } else {
            match &kind {
                Some(JobKind::Maintain(Op::RemoveDevice(_))) => {
                    core.success("Die Daten des Geräts wurden aus der Cloud entfernt.");
                }
                Some(JobKind::Maintain(Op::ForgetLocalOnly(_))) => {
                    core.success("Die Datei wird wieder synchronisiert.");
                }
                _ => {}
            }
        }
        if let Some(key) = done.key {
            let rotated = matches!(kind, Some(JobKind::Maintain(Op::Rotate)));
            self.dialog = Some(Dialog::Key(dialogs::KeyDialog::shown(
                key.to_string(),
                rotated,
            )));
        }
        self.peek_wanted = true;
        self.apply_start(core, done.started);
    }

    fn poll_wizard(&mut self, core: &mut Core) {
        let services = self.services(core);
        let Some(wizard) = &mut self.wizard else {
            return;
        };
        let events = wizard.logic(core, &services);
        self.handle_wizard_events(core, events);
    }

    fn handle_wizard_events(&mut self, core: &mut Core, events: Vec<wizard::Event>) {
        for event in events {
            match event {
                wizard::Event::Cancel => self.cancel_setup(core),
                wizard::Event::Discard(provider, id) => {
                    self.spawn_teardown(core, Some(provider), id);
                }
                wizard::Event::Configured { account, provider } => {
                    core.settings.sync = Some(account);
                    core.save_settings();
                    self.provider = Some(provider);
                    self.live = Live::default();
                    self.mirror_settings(core);
                    if let Some(wizard) = &mut self.wizard {
                        wizard.show_preview();
                    }
                    self.begin_start(core);
                }
            }
        }
    }

    /// Gives up the setup and removes everything it created: the login, the
    /// key, the account in the settings and the state of the engine.
    fn cancel_setup(&mut self, core: &mut Core) {
        let leftovers = self.wizard.as_mut().and_then(Wizard::leftovers);
        self.wizard = None;
        let runner = self.runner.take();
        let configured = core.settings.sync.take();
        if configured.is_some() {
            core.save_settings();
        }
        self.mirror_settings(core);
        let provider = leftovers
            .as_ref()
            .map(|(provider, _)| provider.clone())
            .or(self.provider.take());
        let id = leftovers
            .map(|(_, id)| id)
            .or(configured.map(|account| account.id));
        self.provider = None;
        self.live = Live::default();
        self.problem = None;
        let pending = self.job.take();
        if let Some(id) = id {
            let cloud = self.options.cloud.clone();
            let sync_dir = core.paths.sync_dir();
            self.cleanups.push(core.spawn(async move {
                // A start that is still running hands over its runner.
                for runner in settle(pending).await.into_iter().chain(runner) {
                    runner.stop().await;
                }
                backend::teardown(&cloud, provider.as_deref(), &id, sync_dir).await
            }));
        }
    }

    fn poll_recover(&mut self, core: &mut Core) {
        self.recover.logic(&core.ctx);
        if let Some(key) = self.recover.take_accepted()
            && let Some(account) = Self::account(core)
        {
            let (cloud, id) = (self.options.cloud.clone(), account.id.clone());
            self.saving_key = Some(core.spawn(async move {
                backend::save_key(&cloud, &id, &key)
                    .await
                    .map_err(|err| err.to_string())
            }));
        }
        if let Some(result) = task::take(&mut self.saving_key) {
            match result {
                Ok(Ok(())) => {
                    self.live.key_changed = false;
                    self.live.auth_needed = false;
                    core.success("Der Schlüssel wurde gespeichert.");
                    self.maintain(core, Op::Restart);
                }
                Ok(Err(err)) => core.error(err),
                Err(err) => core.error(err.to_string()),
            }
        }
    }

    fn poll_login(&mut self, core: &mut Core) {
        if let Some(result) = task::take(&mut self.relogin) {
            match result {
                Ok(Ok(())) => {
                    self.live.auth_needed = false;
                    core.success("Angemeldet.");
                    if let Some(runner) = &self.runner {
                        runner.send(Command::SyncNow);
                    }
                }
                Ok(Err(err)) => core.error(format!("Die Anmeldung hat nicht geklappt. {err}")),
                Err(err) => core.error(err.to_string()),
            }
        }
    }

    fn poll_peek(&mut self) {
        if let Some(Ok(peek)) = task::take(&mut self.peek) {
            if let Some(devices) = peek.devices {
                for device in devices.iter().flatten() {
                    if let Some(name) = &device.name {
                        self.live.names.insert(device.id, name.clone());
                    }
                }
                self.known.devices = Some(devices);
            }
            self.known.local_only = peek.local_only.into_iter().collect();
            self.known.own_device = peek.own_device;
        }
    }

    fn poll_plan_view(&mut self) {
        if let Some(shown) = &mut self.live.plan
            && let Some(result) = task::take(&mut shown.building)
        {
            shown.view = Some(result.unwrap_or_default());
        }
    }

    fn watch_ssh_dir(&mut self, core: &mut Core) {
        if self.checked.elapsed() < SSH_DIR_CHECK {
            return;
        }
        self.checked = Instant::now();
        if self.started_without_ssh
            && self.runner.is_some()
            && self.job.is_none()
            && core.paths.ssh_dir.exists()
        {
            // The watcher could not be set up on a missing folder.
            self.maintain(core, Op::Restart);
        }
    }

    fn poll_runner(&mut self, core: &mut Core) {
        let waker = Waker::from(Arc::new(RepaintWaker(core.ctx.clone())));
        loop {
            let Some(runner) = self.runner.as_mut() else {
                return;
            };
            let mut cx = Context::from_waker(&waker);
            let polled = std::pin::pin!(runner.recv()).poll(&mut cx);
            match polled {
                Poll::Ready(Some(event)) => self.apply_event(core, event),
                Poll::Ready(None) => {
                    self.runner = None;
                    self.live.run = Some(RunState::Stopped);
                    return;
                }
                Poll::Pending => return,
            }
        }
    }

    fn apply_event(&mut self, core: &mut Core, event: Event) {
        match event {
            Event::State(state) => {
                self.live.run = Some(state);
                if matches!(state, RunState::Idle | RunState::Syncing) {
                    self.live.retry_at = None;
                }
                if matches!(state, RunState::Idle | RunState::Offline | RunState::Error) {
                    for item in &mut self.live.conflicts {
                        item.pending = false;
                    }
                }
                if state == RunState::Syncing {
                    // The round makes a new plan if one is still needed.
                    self.live.plan = None;
                    self.live.error = None;
                }
            }
            Event::Synced { at, report } => {
                self.live.last_sync = Some(at);
                self.live.error = None;
                self.live.auth_needed = false;
                self.live.key_changed = false;
                self.peek_wanted = true;
                if !report.written.is_empty() || report.published {
                    self.live.rounds.push_back(Round {
                        at,
                        written: report
                            .written
                            .iter()
                            .map(|(path, hash)| (path.clone(), hash.is_none()))
                            .collect(),
                        published: report.published,
                    });
                    while self.live.rounds.len() > ROUND_HISTORY {
                        self.live.rounds.pop_front();
                    }
                }
                if !report.written.is_empty() {
                    core.store.reload();
                }
                self.live.keep_arrived();
                self.drop_solved_notes(core);
            }
            Event::PlanNeedsApproval { id, plan } => self.show_plan(core, id, *plan),
            Event::Conflicts(conflicts) => self.set_conflicts(conflicts),
            Event::HeldDeletions(held) => self.live.held = held,
            Event::Warnings(warnings) => self.live.warnings = warnings,
            Event::Error(detail) => {
                for item in &mut self.live.conflicts {
                    item.pending = false;
                }
                self.live.error = Some(text::round_error(&detail));
            }
            Event::Offline { retry_in } => {
                self.live.retry_at = Some(Instant::now() + retry_in);
            }
            Event::AuthNeeded => self.live.auth_needed = true,
            Event::KeyChanged => {
                self.live.key_changed = true;
                self.peek_wanted = true;
            }
        }
    }

    /// Drops notes about unknown keywords that are gone or ignored by now.
    fn drop_solved_notes(&mut self, core: &Core) {
        let tree = &core.store.tree;
        let unknown: Vec<(Option<String>, String)> = tree
            .unknown_keywords()
            .into_iter()
            .filter_map(|(file, found)| {
                let file = tree.files().get(file)?;
                Some((core.store.relative(&file.path), found.keyword))
            })
            .collect();
        self.live.drop_solved(|path, keyword| {
            unknown.iter().any(|(file, found)| {
                file.as_deref() == Some(path) && found.eq_ignore_ascii_case(keyword)
            })
        });
    }

    fn set_conflicts(&mut self, conflicts: Vec<Conflict>) {
        for conflict in &conflicts {
            for side in &conflict.remotes {
                if !side.device_name.is_empty() {
                    self.live
                        .names
                        .insert(side.device, side.device_name.clone());
                }
            }
        }
        let mut old: BTreeMap<String, ConflictItem> = std::mem::take(&mut self.live.conflicts)
            .into_iter()
            .map(|item| (item.conflict.path.clone(), item))
            .collect();
        self.live.conflicts = conflicts
            .into_iter()
            .map(|conflict| match old.remove(&conflict.path) {
                Some(item) if item.conflict == conflict => item,
                _ => ConflictItem::new(conflict),
            })
            .collect();
    }

    fn show_plan(&mut self, core: &Core, id: u64, plan: Plan) {
        self.live.generation += 1;
        let ssh_dir = core.paths.ssh_dir.clone();
        let for_view = plan.clone();
        let building = core.spawn(async move {
            backend::blocking(move || preview::build(&for_view, &ssh_dir))
                .await
                .unwrap_or_default()
        });
        let notes = plan
            .warnings
            .iter()
            .map(|warning| text::note(warning, &self.live.names))
            .collect();
        self.live.plan = Some(ShownPlan {
            generation: self.live.generation,
            id,
            plan,
            view: None,
            building: Some(building),
            notes,
        });
        let in_wizard = self.wizard.is_some();
        if !self.live.declined && !in_wizard && self.dialog.is_none() {
            self.dialog = Some(Dialog::Approval);
        }
    }

    /// Approves the plan the user looked at, but only if it is still the one
    /// the runner waits for: events are read first, so a newer plan replaces
    /// the shown one and nothing unseen is approved.
    fn approve(&mut self, core: &mut Core, generation: u64) {
        self.poll_runner(core);
        let id = self
            .live
            .plan
            .as_ref()
            .filter(|shown| shown.generation == generation)
            .map(|shown| shown.id);
        let (Some(id), Some(RunState::NeedsApproval)) = (id, self.live.run) else {
            core.warn("Der Plan hat sich geändert. Bitte prüfe die neue Vorschau.");
            return;
        };
        if let Some(runner) = &self.runner {
            runner.send(Command::Approve(id));
        }
        self.live.plan = None;
        self.live.declined = false;
        if matches!(self.dialog, Some(Dialog::Approval)) {
            self.dialog = None;
        }
        if self.wizard.take().is_some() {
            core.success("Der Sync ist eingerichtet, der erste Abgleich läuft.");
        }
    }

    fn decline(&mut self) {
        if let Some(runner) = &self.runner {
            runner.send(Command::Dismiss);
        }
        self.live.declined = true;
        if matches!(self.dialog, Some(Dialog::Approval)) {
            self.dialog = None;
        }
    }

    fn handle(&mut self, core: &mut Core, act: Act) {
        match act {
            Act::SyncNow => self.sync_now(core),
            Act::Pause => {
                if let Some(account) = &mut core.settings.sync {
                    account.enabled = false;
                }
                core.save_settings();
                self.stop(core);
            }
            Act::Resume => {
                if let Some(account) = &mut core.settings.sync {
                    account.enabled = true;
                }
                core.save_settings();
                self.begin_start(core);
            }
            Act::Login => self.start_login(core),
            Act::RetryStart => self.begin_start(core),
            Act::Acknowledge => self.live.acknowledge(),
            Act::ShowPlan => {
                self.live.declined = false;
                if self.live.run == Some(RunState::NeedsApproval) {
                    self.dialog = Some(Dialog::Approval);
                } else {
                    self.sync_now(core);
                }
            }
            Act::Resolve(path, resolution) => {
                if let Some(runner) = &self.runner {
                    runner.send(Command::Resolve { path, resolution });
                }
            }
            Act::Deletions(choice) => {
                if let Some(runner) = &self.runner {
                    runner.send(Command::Deletions(choice));
                }
            }
            Act::Dialog(dialog) => self.dialog = Some(dialog),
            Act::AuthorizedKeys(on) => {
                if let Some(account) = &mut core.settings.sync {
                    account.include_authorized_keys = on;
                }
                core.save_settings();
                self.maintain(core, Op::Restart);
            }
            Act::DeviceName(name) => {
                if let Some(account) = &mut core.settings.sync {
                    account.device_name = name;
                }
                core.save_settings();
                self.name_edit = None;
                self.maintain(core, Op::Restart);
            }
            Act::ForgetLocalOnly(path) => self.maintain(core, Op::ForgetLocalOnly(path)),
            Act::RefreshDevices => self.peek_wanted = true,
            Act::Setup => {
                self.wizard = Some(Wizard::new());
                self.recover = KeyEntry::new("recover");
            }
        }
    }

    fn start_login(&mut self, core: &Core) {
        if self.relogin.is_some() {
            return;
        }
        let Some(provider) = self.provider_for(core) else {
            return;
        };
        if let Ok(mut url) = self.login_url.lock() {
            *url = None;
        }
        self.relogin = Some(core.spawn(async move { backend::login(&provider).await }));
    }

    fn start_peek(&mut self, core: &Core) {
        if !self.peek_wanted || self.peek.is_some() || self.runner.is_none() || self.job.is_some() {
            return;
        }
        self.peek_wanted = false;
        let Some(env) = self.env(core) else {
            return;
        };
        self.peek = Some(core.spawn(backend::peek(env)));
    }

    /// Draws the page.
    pub fn ui(&mut self, core: &mut Core, ui: &mut Ui) {
        self.start_peek(core);
        let mut acts = Vec::new();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::content_column(ui, |ui| {
                    ui.add_space(8.0);
                    if self.wizard.is_some() {
                        self.wizard_page(core, ui);
                    } else if core.settings.sync.is_none() {
                        let clicked = theme::empty_state(
                            ui,
                            "Der Sync ist noch nicht eingerichtet",
                            theme::palette().text,
                            "Halte ~/.ssh auf allen deinen Rechnern gleich, verschlüsselt in \
                             deiner Nextcloud oder OpenCloud.",
                            Some("Sync einrichten"),
                        );
                        if clicked {
                            acts.push(Act::Setup);
                        }
                    } else {
                        self.main_page(core, ui, &mut acts);
                    }
                    ui.add_space(24.0);
                });
            });
        let ctx = ui.ctx().clone();
        let more = self.dialogs(core, &ctx);
        acts.extend(more);
        for act in acts {
            self.handle(core, act);
        }
    }

    fn wizard_page(&mut self, core: &mut Core, ui: &mut Ui) {
        let services = self.services(core);
        let mut events = Vec::new();
        let mut approval: Option<panels::ApprovalClick> = None;
        if let Some(wizard) = &mut self.wizard {
            events = wizard.ui(core, ui, &services);
            if wizard.step() == wizard::Step::Preview {
                ui.add_space(8.0);
                approval = panels::approval_card(
                    ui,
                    self.live.plan.as_ref(),
                    &self.live.names,
                    self.live.run,
                    self.live.error.as_ref(),
                    true,
                );
            }
        }
        match approval {
            Some(panels::ApprovalClick::Approve(generation)) => self.approve(core, generation),
            Some(panels::ApprovalClick::Decline) => events.push(wizard::Event::Cancel),
            None => {}
        }
        self.handle_wizard_events(core, events);
    }
}

/// Waits for a job and returns the runner it started, if any.
async fn settle(job: Option<Job>) -> Vec<RunnerHandle> {
    let Some(mut task) = job.map(|job| job.task) else {
        return Vec::new();
    };
    loop {
        match task.poll() {
            None => tokio::time::sleep(Duration::from_millis(20)).await,
            Some(Ok(JobDone::Started(StartOutcome::Running(runner)))) => return vec![runner],
            Some(Ok(JobDone::Maintained(Maintained {
                started: StartOutcome::Running(runner),
                ..
            }))) => return vec![runner],
            Some(_) => return Vec::new(),
        }
    }
}
