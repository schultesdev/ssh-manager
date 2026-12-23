//! The background task: triggers, backoff, commands in, events out.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use sc_sshdir::files::Hash;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::engine::{ApplyReport, Engine};
use crate::error::SyncError;
use crate::plan::{Conflict, DeletionChoice, HeldDeletion, Plan, PlanOptions, Resolution, Warning};

/// A burst of changes delays the sync by at most this many quiet times.
const MAX_DEBOUNCE_FACTOR: u32 = 6;

/// Timing of the triggers.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// Quiet time after a local change before syncing.
    pub debounce: Duration,
    /// Interval of the check for changes in the cloud.
    pub poll: Duration,
    /// Longest time between two complete rounds. The check only compares
    /// markers of the server, and Nextcloud keeps the ETag when a file is
    /// replaced by one of equal size within the same second.
    pub full: Duration,
    /// First wait after a failure; doubles up to `backoff_max`.
    pub backoff_min: Duration,
    /// Longest wait between retries.
    pub backoff_max: Duration,
    /// Watch the ssh directory for changes.
    pub watch: bool,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_secs(10),
            poll: Duration::from_secs(60),
            full: Duration::from_secs(15 * 60),
            backoff_min: Duration::from_secs(5),
            backoff_max: Duration::from_secs(15 * 60),
            watch: true,
        }
    }
}

/// Orders to the runner.
#[derive(Debug, Clone)]
pub enum Command {
    /// Sync now, also after an error that paused the runner.
    SyncNow,
    /// Apply the plan that was shown with this number
    /// ([`Event::PlanNeedsApproval`]). If it is outdated, a new round makes a
    /// new plan instead.
    Approve(u64),
    /// Drop the plan that waits for approval.
    Dismiss,
    /// Settle a conflict; the next round carries it out.
    Resolve {
        /// The conflict path.
        path: String,
        /// The decision.
        resolution: Resolution,
    },
    /// Decide about held deletions; the next round carries it out.
    Deletions(DeletionChoice),
    /// Stop the task.
    Stop,
}

/// What the runner is doing, for a status display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// Nothing to do.
    Idle,
    /// A round is running.
    Syncing,
    /// The cloud is unreachable; retrying with backoff.
    Offline,
    /// A plan waits for [`Command::Approve`].
    NeedsApproval,
    /// A login is needed; paused.
    AuthNeeded,
    /// The sync key was changed elsewhere; paused.
    KeyChanged,
    /// The last round failed; retrying with backoff.
    Error,
    /// The task ended.
    Stopped,
}

/// Messages from the runner.
#[derive(Debug, Clone)]
pub enum Event {
    /// The state changed.
    State(RunState),
    /// A round finished.
    Synced {
        /// When.
        at: SystemTime,
        /// What it did.
        report: ApplyReport,
    },
    /// A first sync or re-join waits for approval. Outdated as soon as the
    /// next round starts.
    PlanNeedsApproval {
        /// The number to approve it with.
        id: u64,
        /// What would happen.
        plan: Box<Plan>,
    },
    /// The conflicts that wait for a decision (the rest keeps syncing),
    /// when they changed (also to none).
    Conflicts(Vec<Conflict>),
    /// The deletions the brake holds, when they changed (also to none).
    HeldDeletions(Vec<HeldDeletion>),
    /// Notes of the last plan, when they changed (also to none).
    Warnings(Vec<Warning>),
    /// A round failed.
    Error(String),
    /// The cloud is unreachable.
    Offline {
        /// Wait until the next attempt.
        retry_in: Duration,
    },
    /// A login is needed.
    AuthNeeded,
    /// The sync key was changed on another device.
    KeyChanged,
}

/// Control and event end of a running task.
#[derive(Debug)]
pub struct RunnerHandle {
    commands: UnboundedSender<Command>,
    events: UnboundedReceiver<Event>,
    task: JoinHandle<()>,
}

impl RunnerHandle {
    /// Sends a command; ignored once the task has ended.
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// The next event; `None` after the task ended and all events were read.
    pub async fn recv(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Stops the task and waits for it. Returns the events that were not
    /// read yet: the last round may have changed files.
    pub async fn stop(mut self) -> Vec<Event> {
        let _ = self.commands.send(Command::Stop);
        let _ = self.task.await;
        let mut rest = Vec::new();
        while let Some(event) = self.events.recv().await {
            rest.push(event);
        }
        rest
    }
}

/// Starts the runner on the current tokio runtime; it syncs right away.
pub fn spawn(engine: Engine, config: RunnerConfig) -> RunnerHandle {
    let (command_tx, command_rx) = unbounded_channel();
    let (event_tx, event_rx) = unbounded_channel();
    let (watch_tx, watch_rx) = unbounded_channel();
    let watcher = config
        .watch
        .then(|| start_watcher(engine.ssh_dir().root(), watch_tx))
        .flatten();
    let runner = Runner {
        engine,
        poll_at: Instant::now() + config.poll,
        round_at: Instant::now(),
        config,
        events: event_tx,
        options: PlanOptions::default(),
        pending: None,
        last_plan_id: 0,
        failures: 0,
        retry_at: None,
        debounce_at: None,
        dirty_since: None,
        last_resolved: None,
        last_fingerprint: None,
        round_remote: None,
        local_fingerprint: None,
        round_fingerprint: None,
        own_writes: HashMap::new(),
        paused: false,
        last_warnings: Vec::new(),
        carried: Vec::new(),
        last_conflicts: Vec::new(),
        last_held: Vec::new(),
    };
    let task = tokio::spawn(runner.run(command_rx, watch_rx, watcher));
    RunnerHandle {
        commands: command_tx,
        events: event_rx,
        task,
    }
}

fn start_watcher(root: &Path, tx: UnboundedSender<Vec<String>>) -> Option<RecommendedWatcher> {
    let canonical: PathBuf = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let plain = root.to_path_buf();
    let handler = move |result: notify::Result<notify::Event>| {
        let Ok(event) = result else {
            return;
        };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        let rels: Vec<String> = event
            .paths
            .iter()
            .filter_map(|p| {
                p.strip_prefix(&canonical)
                    .or_else(|_| p.strip_prefix(&plain))
                    .ok()
            })
            .map(|rel| {
                rel.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .filter(|rel| !rel.is_empty())
            .collect();
        if !rels.is_empty() {
            let _ = tx.send(rels);
        }
    };
    let mut watcher = notify::recommended_watcher(handler)
        .inspect_err(|err| tracing::warn!("cannot watch the ssh directory: {err}"))
        .ok()?;
    watcher
        .watch(root, RecursiveMode::Recursive)
        .inspect_err(|err| tracing::warn!("cannot watch the ssh directory: {err}"))
        .ok()?;
    Some(watcher)
}

struct Runner {
    engine: Engine,
    config: RunnerConfig,
    events: UnboundedSender<Event>,
    options: PlanOptions,
    /// The plan that waits for approval and its number.
    pending: Option<(u64, Plan)>,
    last_plan_id: u64,
    failures: u32,
    retry_at: Option<Instant>,
    debounce_at: Option<Instant>,
    /// First change of the current burst; caps how long the debounce may be
    /// pushed back.
    dirty_since: Option<Instant>,
    /// The path of the last [`Command::Resolve`], dropped again if rejected.
    last_resolved: Option<String>,
    poll_at: Instant,
    /// Start of the last round.
    round_at: Instant,
    last_fingerprint: Option<String>,
    /// The cloud as the current round started.
    round_remote: Option<String>,
    /// The ssh directory as the last round started; polled in case the
    /// watcher missed a change or never started.
    local_fingerprint: Option<String>,
    round_fingerprint: Option<String>,
    own_writes: HashMap<String, Option<Hash>>,
    paused: bool,
    last_warnings: Vec<Warning>,
    /// Notes about lines that a failed round has already written. They stay
    /// until a round succeeds.
    carried: Vec<Warning>,
    last_conflicts: Vec<Conflict>,
    last_held: Vec<HeldDeletion>,
}

impl Runner {
    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    async fn run(
        mut self,
        mut commands: UnboundedReceiver<Command>,
        mut watched: UnboundedReceiver<Vec<String>>,
        watcher: Option<RecommendedWatcher>,
    ) {
        self.round().await;
        loop {
            let wake = [self.debounce_at, self.retry_at, Some(self.poll_at)]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(self.poll_at);
            tokio::select! {
                command = commands.recv() => match command {
                    None | Some(Command::Stop) => break,
                    Some(command) => self.command(command).await,
                },
                Some(paths) = watched.recv() => self.changed(&paths),
                () = tokio::time::sleep_until(wake) => self.timer().await,
            }
        }
        drop(watcher);
        self.emit(Event::State(RunState::Stopped));
    }

    async fn command(&mut self, command: Command) {
        match command {
            Command::Stop => {}
            Command::SyncNow => {
                self.paused = false;
                self.round().await;
            }
            Command::Approve(id) => match self.pending.take() {
                Some((pending, plan)) if pending == id => self.finish(plan).await,
                _ => self.round().await,
            },
            Command::Dismiss => {
                self.pending = None;
                self.emit(Event::State(RunState::Idle));
            }
            Command::Resolve { path, resolution } => {
                self.last_resolved = Some(path.clone());
                self.options.resolutions.insert(path, resolution);
                self.round().await;
            }
            Command::Deletions(choice) => {
                self.options.deletions = choice;
                self.round().await;
            }
        }
    }

    fn changed(&mut self, paths: &[String]) {
        if self.paused {
            return;
        }
        let relevant = paths.iter().any(|rel| {
            if !self.engine.is_synced_path(rel) {
                return false;
            }
            let now = match self.engine.ssh_dir().read(rel) {
                Ok(state) => Some(state.map(|s| s.hash)),
                Err(_) => None,
            };
            match (self.own_writes.get(rel), now) {
                (Some(written), Some(current)) if *written == current => false,
                (Some(_), Some(_)) => {
                    // Changed since the sync wrote it: going back to that
                    // content later is a change again.
                    self.own_writes.remove(rel);
                    true
                }
                _ => true,
            }
        });
        if relevant {
            let now = Instant::now();
            let since = *self.dirty_since.get_or_insert(now);
            let latest = since + self.config.debounce.saturating_mul(MAX_DEBOUNCE_FACTOR);
            self.debounce_at = Some((now + self.config.debounce).min(latest));
        }
    }

    async fn timer(&mut self) {
        let now = Instant::now();
        if self.retry_at.is_some_and(|t| t <= now) {
            self.retry_at = None;
            self.round().await;
        } else if self.debounce_at.is_some_and(|t| t <= now) {
            self.debounce_at = None;
            self.round().await;
        } else if self.poll_at <= now {
            self.poll_at = now + self.config.poll;
            if self.paused || self.pending.is_some() || self.retry_at.is_some() {
                return;
            }
            let local_changed = self
                .engine
                .local_fingerprint()
                .is_ok_and(|now| Some(&now) != self.local_fingerprint.as_ref());
            if local_changed || now >= self.round_at + self.config.full {
                self.round().await;
                return;
            }
            match self.engine.remote_fingerprint().await {
                Ok(fingerprint) if Some(&fingerprint) == self.last_fingerprint.as_ref() => {}
                Ok(_) => self.round().await,
                Err(err) => self.fail(&err),
            }
        }
    }

    async fn round(&mut self) {
        self.pending = None;
        self.debounce_at = None;
        self.dirty_since = None;
        self.retry_at = None;
        self.round_at = Instant::now();
        self.poll_at = self.round_at + self.config.poll;
        self.emit(Event::State(RunState::Syncing));
        self.round_fingerprint = self.engine.local_fingerprint().ok();
        // Taken before the vaults are read: what others publish from here on
        // must look new to the next poll.
        let planned = match self.engine.remote_fingerprint().await {
            Ok(fingerprint) => {
                self.round_remote = Some(fingerprint);
                self.engine.plan(&self.options).await
            }
            Err(err) => Err(err),
        };
        // A choice about held deletions covers the deletions the user saw.
        // Whatever happens to this round, it must not carry over to
        // deletions that appear later.
        self.options.deletions = DeletionChoice::default();
        match planned {
            Err(err) => self.fail(&err),
            Ok(plan) => {
                self.report(&plan);
                if plan.needs_approval() {
                    self.last_plan_id += 1;
                    let id = self.last_plan_id;
                    self.pending = Some((id, plan.clone()));
                    self.emit(Event::PlanNeedsApproval {
                        id,
                        plan: Box::new(plan),
                    });
                    self.emit(Event::State(RunState::NeedsApproval));
                } else {
                    self.finish(plan).await;
                }
            }
        }
    }

    fn report(&mut self, plan: &Plan) {
        // An empty list is sent too, when it replaces a non-empty one: a
        // front end must learn that a conflict or note is gone.
        let mut warnings = plan.warnings.clone();
        for note in &self.carried {
            if !warnings.contains(note) {
                warnings.push(note.clone());
            }
        }
        if warnings != self.last_warnings {
            self.last_warnings.clone_from(&warnings);
            self.emit(Event::Warnings(warnings));
        }
        if plan.conflicts != self.last_conflicts {
            self.last_conflicts.clone_from(&plan.conflicts);
            self.emit(Event::Conflicts(plan.conflicts.clone()));
        }
        if plan.held_deletions != self.last_held {
            self.last_held.clone_from(&plan.held_deletions);
            self.emit(Event::HeldDeletions(plan.held_deletions.clone()));
        }
    }

    async fn finish(&mut self, plan: Plan) {
        match self.engine.apply(plan, true).await {
            Err(err) => {
                let engine = &self.engine;
                self.carried =
                    self.last_warnings
                        .iter()
                        .filter(|note| match note {
                            Warning::RiskyLine { path, .. }
                            | Warning::UnknownKeyword { path, .. } => engine.is_unreported(path),
                            _ => false,
                        })
                        .cloned()
                        .collect();
                self.fail(&err);
            }
            Ok(report) => {
                self.carried.clear();
                self.local_fingerprint = if report.written.is_empty() {
                    self.round_fingerprint.clone()
                } else {
                    self.engine.local_fingerprint().ok()
                };
                self.own_writes
                    .extend(report.written.iter().map(|(p, h)| (p.clone(), *h)));
                self.options = PlanOptions::default();
                self.failures = 0;
                self.paused = false;
                self.last_fingerprint = self.round_remote.take();
                self.emit(Event::Synced {
                    at: SystemTime::now(),
                    report,
                });
                self.emit(Event::State(RunState::Idle));
            }
        }
    }

    fn backoff(&mut self) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let shift = (self.failures - 1).min(20);
        let delay = self
            .config
            .backoff_min
            .saturating_mul(1 << shift)
            .min(self.config.backoff_max);
        self.retry_at = Some(Instant::now() + delay);
        delay
    }

    fn fail(&mut self, err: &SyncError) {
        if matches!(err, SyncError::InvalidResolution(_))
            && let Some(path) = self.last_resolved.take()
        {
            // Retrying the same rejected choice would fail forever and
            // block the whole sync.
            self.options.resolutions.remove(&path);
        }
        if err.needs_login() {
            self.paused = true;
            self.emit(Event::AuthNeeded);
            self.emit(Event::State(RunState::AuthNeeded));
        } else if matches!(err, SyncError::KeyChanged) {
            self.paused = true;
            self.emit(Event::KeyChanged);
            self.emit(Event::State(RunState::KeyChanged));
        } else if err.is_offline() {
            let retry_in = self.backoff();
            self.emit(Event::Offline { retry_in });
            self.emit(Event::State(RunState::Offline));
        } else {
            self.backoff();
            self.emit(Event::Error(err.to_string()));
            self.emit(Event::State(RunState::Error));
        }
    }
}
