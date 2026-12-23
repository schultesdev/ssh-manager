//! What every view gets: `~/.ssh`, settings, background tasks, messages and
//! requests to other views.

use std::time::{Duration, Instant};

use sc_ssh::SshContext;
use sc_ssh::askpass::{AskRequest, AskpassServer};
use sc_sshdir::meta::LaunchMode;
use sc_term::CommandSpec;
use tokio::sync::mpsc;

use crate::messages::Message;
use crate::paths::AppPaths;
use crate::settings::Settings;
use crate::store::Store;
use crate::task::Task;

/// The pages of the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// Host list and editor.
    Hosts,
    /// Terminal tabs.
    Terminals,
    /// Tunnel profiles.
    Tunnels,
    /// Key management.
    Keys,
    /// Cloud sync.
    Sync,
    /// Settings of this machine.
    Settings,
}

/// A request from one view to another, handled after the frame.
#[derive(Debug)]
pub enum Action {
    /// Show a page.
    Go(Page),
    /// Open a session; `None` uses the mode from the metadata.
    Connect {
        /// Host alias.
        alias: String,
        /// Launch mode for this start only.
        mode: Option<LaunchMode>,
    },
    /// Run a command in a new terminal tab (e.g. `ssh-keygen`).
    RunInTab {
        /// Tab title.
        title: String,
        /// The command.
        command: CommandSpec,
    },
    /// Show the editor for a new tunnel of this host.
    NewTunnel {
        /// Host alias.
        host: String,
        /// Forwardings to start with.
        forwards: Vec<sc_sshdir::meta::Forward>,
    },
    /// The files in `~/.ssh` were changed by the app; sync soon.
    SyncNow,
    /// Quit, including tunnels and terminals.
    Quit,
}

/// Kind of a [`Toast`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    /// Something worked.
    Success,
    /// Something needs attention.
    Warning,
    /// Something failed.
    Error,
}

/// A short message in the corner of the window.
#[derive(Debug, Clone)]
pub struct Toast {
    /// Kind, decides color and duration.
    pub kind: ToastKind,
    /// German text.
    pub text: String,
    /// When it disappears.
    pub until: Instant,
}

/// Shared state, passed to every view.
pub struct Core {
    /// File locations.
    pub paths: AppPaths,
    /// Settings of this machine; save with [`Core::save_settings`].
    pub settings: Settings,
    /// `~/.ssh`.
    pub store: Store,
    /// Tools to run `ssh`, or the reason (German) why that is impossible.
    pub ssh: Result<SshContext, String>,
    /// The GUI context.
    pub ctx: egui::Context,
    /// Visible messages.
    pub toasts: Vec<Toast>,
    actions: Vec<Action>,
    runtime: tokio::runtime::Handle,
}

impl Core {
    /// Loads settings and `~/.ssh` and starts the askpass server. Returns the
    /// stream of questions from `ssh` along with it.
    pub fn new(
        paths: AppPaths,
        ctx: egui::Context,
        runtime: tokio::runtime::Handle,
    ) -> (Self, Option<mpsc::Receiver<AskRequest>>) {
        let (settings, settings_error) = match Settings::load(&paths.settings_file()) {
            Ok(settings) => (settings, None),
            Err(err) => (Settings::default(), Some(err)),
        };
        let guard = runtime.enter();
        let started = sc_ssh::find_helper()
            .map_err(|err| err.message())
            .and_then(|helper| AskpassServer::start(helper).map_err(|err| err.to_string()))
            .and_then(|(server, requests)| {
                let mut context = SshContext::discover(server).map_err(|err| err.message())?;
                if !paths.is_default_ssh_dir() {
                    context.config_file = Some(paths.ssh_dir.join("config"));
                }
                Ok((context, requests))
            });
        drop(guard);
        let (ssh, requests) = match started {
            Ok((context, requests)) => (Ok(context), Some(requests)),
            Err(err) => (Err(err), None),
        };
        let mut core = Self {
            store: Store::open(&paths),
            paths,
            settings,
            ssh,
            ctx,
            toasts: Vec::new(),
            actions: Vec::new(),
            runtime,
        };
        if let Some(err) = settings_error {
            core.error(format!("Einstellungen nicht lesbar: {err}"));
        }
        (core, requests)
    }

    /// Runs `future` in the background; poll the task in a later frame.
    pub fn spawn<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
    ) -> Task<T> {
        Task::spawn(&self.runtime, &self.ctx, future)
    }

    /// The runtime, for code that must be called inside of it.
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    /// Queues a request to another view.
    pub fn act(&mut self, action: Action) {
        self.actions.push(action);
    }

    /// Takes the queued requests.
    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.actions)
    }

    /// Shows a success message.
    pub fn success(&mut self, text: impl Into<String>) {
        self.toast(ToastKind::Success, text.into(), 4);
    }

    /// Shows a warning.
    pub fn warn(&mut self, text: impl Into<String>) {
        self.toast(ToastKind::Warning, text.into(), 10);
    }

    /// Shows an error.
    pub fn error(&mut self, text: impl Into<String>) {
        self.toast(ToastKind::Error, text.into(), 15);
    }

    fn toast(&mut self, kind: ToastKind, text: String, seconds: u64) {
        self.toasts.retain(|toast| toast.text != text);
        self.toasts.push(Toast {
            kind,
            text,
            until: Instant::now() + Duration::from_secs(seconds),
        });
    }

    /// Saves changed settings and reports a failure.
    pub fn save_settings(&mut self) {
        if let Err(err) = self.settings.save(&self.paths.settings_file()) {
            self.error(format!("Einstellungen nicht gespeichert: {err}"));
        }
    }
}
