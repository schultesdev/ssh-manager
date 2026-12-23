//! Tunnel profiles run as supervised `ssh -N` processes.
//!
//! [`TunnelManager`] starts one ssh process per tunnel, reports
//! [`TunnelEvent`]s over a channel and reconnects with backoff. Cleanup
//! survives an app crash: on Unix `ssh-connect-helper` supervises ssh and stops
//! it when the stdin pipe closes, on Windows a job object kills it.

use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use sc_sshdir::meta::{Forward, TunnelProfile};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::askpass::AskSource;
use crate::exe::{SshContext, SshError, validate_alias};

/// Why a tunnel failed or is being retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// A local port is in use or cannot be bound. Final.
    LocalBind,
    /// The server refused a remote forward (port in use). Retried a few times,
    /// because the old session often lingers after a drop.
    RemoteBind,
    /// Authentication failed. Final.
    Auth,
    /// The host key differs from `known_hosts`. Final.
    HostKeyChanged,
    /// The host key was not accepted. Final.
    HostKeyRejected,
    /// The host name does not resolve. Retried a few times.
    UnknownHost,
    /// Connection refused, timed out or dropped. Retried without limit.
    ConnectionLost,
    /// `ssh` could not be started. Final.
    Spawn,
}

impl FailureKind {
    /// Failed attempts in a row after which the tunnel gives up (`None`: never).
    fn retry_limit(self) -> Option<u32> {
        match self {
            Self::ConnectionLost => None,
            Self::RemoteBind => Some(5),
            Self::UnknownHost => Some(3),
            _ => Some(0),
        }
    }
}

/// Lifecycle of one tunnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelState {
    /// `ssh` is starting or authenticating.
    Connecting,
    /// All forwardings are established.
    Up,
    /// Waiting before the next attempt.
    Retrying {
        /// Number of failed attempts in a row.
        attempt: u32,
        /// Time until the next attempt (the spec calls this field `in`).
        delay: Duration,
    },
    /// Gave up.
    Failed {
        /// Cause.
        kind: FailureKind,
        /// Most relevant line of ssh's output.
        message: String,
    },
    /// Stopped by the user or not started.
    Stopped,
}

/// What happened to a tunnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelEventKind {
    /// New state.
    State(TunnelState),
    /// One line of ssh output (stdout and stderr).
    Log(String),
}

/// A state change or log line of the tunnel `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelEvent {
    /// Tunnel id given to [`TunnelManager::start`].
    pub id: String,
    /// What happened.
    pub kind: TunnelEventKind,
}

/// A validated set of forwardings for one host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelSpec {
    host: String,
    forwards: Vec<Forward>,
}

impl TunnelSpec {
    /// Validates a profile from `ssh-connect.yaml`.
    pub fn from_profile(profile: &TunnelProfile) -> Result<Self, SshError> {
        Self::new(&profile.host, profile.forwards.clone())
    }

    /// Validates alias and forwardings.
    pub fn new(host: &str, forwards: Vec<Forward>) -> Result<Self, SshError> {
        validate_alias(host)?;
        if forwards.is_empty() {
            return Err(SshError::Invalid(
                "a tunnel needs at least one forwarding".into(),
            ));
        }
        for forward in &forwards {
            validate_forward(forward)?;
        }
        Ok(Self {
            host: host.to_owned(),
            forwards,
        })
    }

    /// Whether every bind address is a loopback address; if not, the UI must
    /// ask for confirmation.
    pub fn is_loopback_only(&self) -> bool {
        self.forwards.iter().all(|f| is_loopback(forward_bind(f)))
    }

    /// Host alias.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The forwardings.
    pub fn forwards(&self) -> &[Forward] {
        &self.forwards
    }

    fn remote_count(&self) -> usize {
        self.forwards
            .iter()
            .filter(|f| matches!(f, Forward::Remote { .. }))
            .count()
    }

    /// Arguments of the ssh process, without `-F`.
    pub fn ssh_args(&self) -> Vec<String> {
        let mut args: Vec<String> = [
            "-N",
            "-T",
            "-v",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ForkAfterAuthentication=no",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ConnectTimeout=15",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "PermitLocalCommand=yes",
            "-o",
            "LocalCommand=echo SC_READY",
        ]
        .map(str::to_owned)
        .into();
        for forward in &self.forwards {
            let (flag, value) = match forward {
                Forward::Local {
                    bind,
                    port,
                    target_host,
                    target_port,
                } => ("-L", format!("{bind}:{port}:{target_host}:{target_port}")),
                Forward::Remote {
                    bind,
                    port,
                    target_host,
                    target_port,
                } => ("-R", format!("{bind}:{port}:{target_host}:{target_port}")),
                Forward::Dynamic { bind, port } => ("-D", format!("{bind}:{port}")),
            };
            args.push(flag.to_owned());
            args.push(value);
        }
        args.push("--".into());
        args.push(self.host.clone());
        args
    }
}

fn forward_bind(forward: &Forward) -> &str {
    match forward {
        Forward::Local { bind, .. }
        | Forward::Remote { bind, .. }
        | Forward::Dynamic { bind, .. } => bind,
    }
}

/// Whether a bind address only accepts connections from the same machine.
pub fn is_loopback(bind: &str) -> bool {
    if bind.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Some(inner) = bind.strip_prefix('[').and_then(|b| b.strip_suffix(']')) {
        return inner.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback());
    }
    bind.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// Checks a bind address or target host: no whitespace, control characters or
/// leading `-`; IPv6 only in brackets.
pub fn validate_endpoint(value: &str) -> Result<(), SshError> {
    let bad = |why: &str| SshError::Invalid(format!("invalid address {value:?}: {why}"));
    if value.is_empty() || value.len() > 255 {
        return Err(bad("empty or too long"));
    }
    if value.starts_with('-') {
        return Err(bad("must not start with '-'"));
    }
    if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return inner
            .parse::<Ipv6Addr>()
            .map(drop)
            .map_err(|_| bad("not an IPv6 address"));
    }
    if value.contains(':') {
        return Err(bad("IPv6 addresses need brackets"));
    }
    let name_ok = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if value == "*" || name_ok {
        Ok(())
    } else {
        Err(bad("unsupported character"))
    }
}

fn validate_forward(forward: &Forward) -> Result<(), SshError> {
    validate_endpoint(forward_bind(forward))?;
    let (port, target) = match forward {
        Forward::Local {
            port,
            target_host,
            target_port,
            ..
        }
        | Forward::Remote {
            port,
            target_host,
            target_port,
            ..
        } => {
            validate_endpoint(target_host)?;
            if target_host == "*" {
                return Err(SshError::Invalid("'*' is not a target host".into()));
            }
            (*port, Some(*target_port))
        }
        Forward::Dynamic { port, .. } => (*port, None),
    };
    if port == 0 || target == Some(0) {
        return Err(SshError::Invalid("port 0 is not allowed".into()));
    }
    Ok(())
}

/// Tracks the two conditions of "ready": `SC_READY` and one
/// `remote forward success` per remote forward.
#[derive(Debug)]
struct Readiness {
    command_ran: bool,
    remote_pending: usize,
}

impl Readiness {
    fn new(remote_forwards: usize) -> Self {
        Self {
            command_ran: false,
            remote_pending: remote_forwards,
        }
    }

    fn stdout_line(&mut self, line: &str) {
        if line.trim() == "SC_READY" {
            self.command_ran = true;
        }
    }

    fn stderr_line(&mut self, line: &str) {
        if line.contains("remote forward success") {
            self.remote_pending = self.remote_pending.saturating_sub(1);
        }
    }

    fn is_ready(&self) -> bool {
        self.command_ran && self.remote_pending == 0
    }
}

/// Failure kind and the line that shows it, from the output of one attempt.
pub fn classify_output(lines: &[String]) -> (FailureKind, String) {
    const RULES: &[(FailureKind, &[&str])] = &[
        (
            FailureKind::HostKeyChanged,
            &["REMOTE HOST IDENTIFICATION HAS CHANGED"],
        ),
        (
            FailureKind::HostKeyRejected,
            &["Host key verification failed", "requested strict checking"],
        ),
        (
            FailureKind::LocalBind,
            &[
                "cannot listen to port",
                "Could not request local forwarding",
            ],
        ),
        (FailureKind::RemoteBind, &["remote port forwarding failed"]),
        (
            FailureKind::Auth,
            &[
                "Permission denied (",
                "Too many authentication failures",
                "No more authentication methods",
            ],
        ),
        (FailureKind::UnknownHost, &["Could not resolve hostname"]),
    ];
    for (kind, needles) in RULES {
        if let Some(line) = lines.iter().find(|l| needles.iter().any(|n| l.contains(n))) {
            let detail = match kind {
                // The line naming the address is more useful than the generic one.
                FailureKind::LocalBind => lines
                    .iter()
                    .rfind(|l| l.starts_with("bind ["))
                    .unwrap_or(line),
                _ => line,
            };
            return (*kind, detail.clone());
        }
    }
    let last = lines
        .iter()
        .rfind(|l| !l.is_empty() && !l.starts_with("debug"))
        .cloned()
        .unwrap_or_else(|| "connection ended".to_owned());
    (FailureKind::ConnectionLost, last)
}

/// Failed attempts in a row including the one that just ended. Retry limits
/// count failures of the same kind, so that a long outage does not use up the
/// budget of an unrelated one; a tunnel that was up starts again at one.
fn failures_in_a_row(
    before: u32,
    last: Option<FailureKind>,
    reached_up: bool,
    kind: FailureKind,
) -> u32 {
    if reached_up || last != Some(kind) {
        1
    } else {
        before.saturating_add(1)
    }
}

/// Reconnect delays: `base`, doubled per failed attempt, at most `max`.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    /// Delay after the first failure.
    pub base: Duration,
    /// Upper limit.
    pub max: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            base: Duration::from_secs(1),
            max: Duration::from_secs(30),
        }
    }
}

impl Backoff {
    fn delay(&self, attempt: u32) -> Duration {
        let factor = 1u32
            .checked_shl(attempt.saturating_sub(1))
            .unwrap_or(u32::MAX);
        self.base.saturating_mul(factor).min(self.max)
    }
}

struct Running {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
    state: watch::Receiver<TunnelState>,
}

/// Runs tunnels and reports their progress.
pub struct TunnelManager {
    ctx: SshContext,
    backoff: Backoff,
    events: mpsc::UnboundedSender<TunnelEvent>,
    running: Mutex<HashMap<String, Running>>,
}

impl TunnelManager {
    /// Manager and the receiver of all events. Must be used inside a tokio runtime.
    pub fn new(ctx: SshContext) -> (Self, mpsc::UnboundedReceiver<TunnelEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        let manager = Self {
            ctx,
            backoff: Backoff::default(),
            events,
            running: Mutex::new(HashMap::new()),
        };
        (manager, rx)
    }

    /// Replaces the reconnect delays.
    pub fn with_backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    /// Starts the tunnel `id`. Fails if it is already active.
    pub fn start(&self, id: &str, spec: TunnelSpec) -> Result<(), SshError> {
        let mut running = self
            .running
            .lock()
            .map_err(|_| SshError::Invalid("lock poisoned".into()))?;
        if running.get(id).is_some_and(|r| !r.task.is_finished()) {
            return Err(SshError::Invalid(format!("tunnel {id} is already running")));
        }
        let (stop_tx, stop_rx) = oneshot::channel();
        let (state_tx, state_rx) = watch::channel(TunnelState::Connecting);
        let job = Job {
            ctx: self.ctx.clone(),
            backoff: self.backoff,
            id: id.to_owned(),
            spec,
            events: self.events.clone(),
            state: state_tx,
        };
        let task = tokio::spawn(job.run(stop_rx));
        running.insert(
            id.to_owned(),
            Running {
                stop: Some(stop_tx),
                task,
                state: state_rx,
            },
        );
        Ok(())
    }

    /// Current state; `Stopped` for unknown ids.
    pub fn state(&self, id: &str) -> TunnelState {
        self.running
            .lock()
            .ok()
            .and_then(|r| r.get(id).map(|r| r.state.borrow().clone()))
            .unwrap_or(TunnelState::Stopped)
    }

    /// Stops the tunnel and waits until its processes are gone.
    pub async fn stop(&self, id: &str) {
        let entry = self.running.lock().ok().and_then(|mut r| r.remove(id));
        if let Some(mut entry) = entry {
            drop(entry.stop.take());
            let _ = entry.task.await;
        }
    }

    /// Stops all tunnels; call before the app exits.
    pub async fn stop_all(&self) {
        let ids: Vec<String> = self
            .running
            .lock()
            .map(|r| r.keys().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            self.stop(&id).await;
        }
    }
}

impl Drop for TunnelManager {
    /// Signals every tunnel to stop; use [`stop_all`](Self::stop_all) to wait.
    fn drop(&mut self) {
        if let Ok(mut running) = self.running.lock() {
            for entry in running.values_mut() {
                drop(entry.stop.take());
            }
        }
    }
}

struct Job {
    ctx: SshContext,
    backoff: Backoff,
    id: String,
    spec: TunnelSpec,
    events: mpsc::UnboundedSender<TunnelEvent>,
    state: watch::Sender<TunnelState>,
}

enum Attempt {
    Stopped,
    Ended {
        reached_up: bool,
        kind: FailureKind,
        message: String,
    },
}

impl Job {
    fn set(&self, state: TunnelState) {
        self.state.send_replace(state.clone());
        self.emit(TunnelEventKind::State(state));
    }

    fn emit(&self, kind: TunnelEventKind) {
        let _ = self.events.send(TunnelEvent {
            id: self.id.clone(),
            kind,
        });
    }

    async fn run(self, mut stop: oneshot::Receiver<()>) {
        let mut failures = 0u32;
        let mut last_kind = None;
        loop {
            self.set(TunnelState::Connecting);
            let (kind, message) = match self.attempt(&mut stop).await {
                Attempt::Stopped => {
                    self.set(TunnelState::Stopped);
                    return;
                }
                Attempt::Ended {
                    reached_up,
                    kind,
                    message,
                } => {
                    failures = failures_in_a_row(failures, last_kind, reached_up, kind);
                    (kind, message)
                }
            };
            last_kind = Some(kind);
            if kind.retry_limit().is_some_and(|limit| failures > limit) {
                self.set(TunnelState::Failed { kind, message });
                return;
            }
            let delay = self.backoff.delay(failures);
            self.emit(TunnelEventKind::Log(format!("{message}; retrying")));
            self.set(TunnelState::Retrying {
                attempt: failures,
                delay,
            });
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = &mut stop => {
                    self.set(TunnelState::Stopped);
                    return;
                }
            }
        }
    }

    async fn attempt(&self, stop: &mut oneshot::Receiver<()>) -> Attempt {
        let session = self.ctx.askpass.session(AskSource::Tunnel(self.id.clone()));
        let mut ssh_args = self.ctx.config_args();
        ssh_args.extend(self.spec.ssh_args());
        let mut command = build_command(&self.ctx, ssh_args);
        session.apply(&mut command);
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                return Attempt::Ended {
                    reached_up: false,
                    kind: FailureKind::Spawn,
                    message: format!("cannot start ssh: {err}"),
                };
            }
        };
        let guard = match Guard::attach(&mut child) {
            Ok(guard) => guard,
            Err(err) => {
                let _ = child.kill().await;
                return Attempt::Ended {
                    reached_up: false,
                    kind: FailureKind::Spawn,
                    message: format!("cannot supervise ssh: {err}"),
                };
            }
        };

        let (lines_tx, mut lines) = mpsc::unbounded_channel();
        if let Some(out) = child.stdout.take() {
            tokio::spawn(read_lines(out, false, lines_tx.clone()));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(read_lines(err, true, lines_tx.clone()));
        }
        drop(lines_tx);

        let mut ready = Readiness::new(self.spec.remote_count());
        let mut reached_up = false;
        let mut tail: VecDeque<String> = VecDeque::new();
        let mut guard = Some(guard);
        let status = loop {
            tokio::select! {
                _ = &mut *stop => {
                    // Dropping the guard ends the supervisor (Unix) or the job (Windows).
                    drop(guard.take());
                    wait_or_kill(&mut child).await;
                    return Attempt::Stopped;
                }
                status = child.wait() => break status,
                Some((is_stderr, line)) = lines.recv() => {
                    if is_stderr { ready.stderr_line(&line) } else { ready.stdout_line(&line) }
                    if !reached_up && ready.is_ready() {
                        reached_up = true;
                        self.set(TunnelState::Up);
                    }
                    self.emit(TunnelEventKind::Log(line.clone()));
                    if tail.len() >= 300 {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            }
        };
        drop(guard);
        // Collect what ssh wrote last; a ProxyCommand may keep the pipes open.
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            while let Some((_, line)) = lines.recv().await {
                self.emit(TunnelEventKind::Log(line.clone()));
                tail.push_back(line);
            }
        })
        .await;
        let lines: Vec<String> = tail.into();
        let (kind, mut message) = classify_output(&lines);
        if kind == FailureKind::ConnectionLost && lines.is_empty() {
            message = match status {
                Ok(status) => format!("ssh ended with {status}"),
                Err(err) => format!("ssh ended: {err}"),
            };
        }
        Attempt::Ended {
            reached_up,
            kind,
            message,
        }
    }
}

/// Stdin of the supervisor (Unix) or the job object (Windows): dropping it
/// ends ssh and everything it started.
#[cfg(unix)]
struct Guard(#[allow(dead_code)] Option<tokio::process::ChildStdin>);

#[cfg(unix)]
impl Guard {
    fn attach(child: &mut Child) -> std::io::Result<Self> {
        Ok(Self(child.stdin.take()))
    }
}

#[cfg(windows)]
struct Guard(#[allow(dead_code)] win32job::Job);

#[cfg(windows)]
impl Guard {
    fn attach(child: &mut Child) -> std::io::Result<Self> {
        let mut info = win32job::ExtendedLimitInfo::new();
        info.limit_kill_on_job_close();
        let job = win32job::Job::create_with_limit_info(&info).map_err(std::io::Error::other)?;
        let handle = child
            .raw_handle()
            .ok_or_else(|| std::io::Error::other("process already exited"))?;
        job.assign_process(handle as isize)
            .map_err(std::io::Error::other)?;
        Ok(Self(job))
    }
}

#[cfg(unix)]
fn build_command(ctx: &SshContext, ssh_args: Vec<String>) -> Command {
    let mut command = Command::new(&ctx.helper);
    command.arg("--sc-supervise").arg(&ctx.ssh).args(ssh_args);
    command.stdin(Stdio::piped());
    command
}

#[cfg(windows)]
fn build_command(ctx: &SshContext, ssh_args: Vec<String>) -> Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(&ctx.ssh);
    command
        .args(ssh_args)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command
}

/// Waits for the supervisor to finish its SIGTERM/SIGKILL sequence, then
/// kills the process itself as a last resort.
async fn wait_or_kill(child: &mut Child) {
    if tokio::time::timeout(crate::SUPERVISOR_PATIENCE, child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
}

async fn read_lines<R: AsyncRead + Unpin>(
    reader: R,
    is_stderr: bool,
    out: mpsc::UnboundedSender<(bool, String)>,
) {
    const LIMIT: u64 = 16 * 1024;
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match (&mut reader).take(LIMIT).read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf).trim_end().to_owned();
                if out.send((is_stderr, line)).is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(bind: &str, port: u16) -> Forward {
        Forward::Local {
            bind: bind.into(),
            port,
            target_host: "db".into(),
            target_port: 5432,
        }
    }

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn argv_matches_the_plan() {
        let spec = TunnelSpec::new(
            "web",
            vec![
                local("127.0.0.1", 5432),
                Forward::Remote {
                    bind: "127.0.0.1".into(),
                    port: 8080,
                    target_host: "localhost".into(),
                    target_port: 80,
                },
                Forward::Dynamic {
                    bind: "[::1]".into(),
                    port: 1080,
                },
            ],
        )
        .unwrap();
        let expected = "-N -T -v -o ExitOnForwardFailure=yes -o ForkAfterAuthentication=no \
            -o ControlMaster=no -o ControlPath=none -o ConnectTimeout=15 -o ServerAliveInterval=15 \
            -o ServerAliveCountMax=3 -o PermitLocalCommand=yes -o LocalCommand=echo SC_READY \
            -L 127.0.0.1:5432:db:5432 -R 127.0.0.1:8080:localhost:80 -D [::1]:1080 -- web";
        // `LocalCommand=echo SC_READY` is one argument, so compare token-wise.
        assert_eq!(spec.ssh_args().join(" "), expected);
        assert!(
            spec.ssh_args()
                .contains(&"LocalCommand=echo SC_READY".to_owned())
        );
        assert_eq!(spec.remote_count(), 1);
    }

    #[test]
    fn endpoint_validation() {
        for ok in [
            "127.0.0.1",
            "localhost",
            "db.internal",
            "*",
            "[::1]",
            "[fe80::1]",
            "my_host-1",
        ] {
            assert!(validate_endpoint(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "-x", "a b", "a\tb", "a\nb", "a\u{7f}", "::1", "a:b", "[::1", "[nope]", "a;b",
            "a,b", "a$b", "é", "[::1]x", "a/b",
        ] {
            assert!(validate_endpoint(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn spec_validation() {
        assert!(TunnelSpec::new("web", vec![]).is_err());
        assert!(TunnelSpec::new("-oFoo", vec![local("127.0.0.1", 1)]).is_err());
        assert!(TunnelSpec::new("web", vec![local("127.0.0.1", 0)]).is_err());
        assert!(TunnelSpec::new("web", vec![local("a b", 1)]).is_err());
        let bad_target = Forward::Local {
            bind: "127.0.0.1".into(),
            port: 1,
            target_host: "-x".into(),
            target_port: 1,
        };
        assert!(TunnelSpec::new("web", vec![bad_target]).is_err());
        let no_target_port = Forward::Local {
            bind: "127.0.0.1".into(),
            port: 1,
            target_host: "x".into(),
            target_port: 0,
        };
        assert!(TunnelSpec::new("web", vec![no_target_port]).is_err());
    }

    #[test]
    fn loopback_detection() {
        for yes in ["127.0.0.1", "127.1.2.3", "localhost", "LocalHost", "[::1]"] {
            assert!(is_loopback(yes), "{yes}");
        }
        for no in [
            "0.0.0.0",
            "*",
            "192.168.1.5",
            "[::]",
            "example.com",
            "[fe80::1]",
        ] {
            assert!(!is_loopback(no), "{no}");
        }
        let open =
            TunnelSpec::new("web", vec![local("127.0.0.1", 1), local("0.0.0.0", 2)]).unwrap();
        assert!(!open.is_loopback_only());
        let closed = TunnelSpec::new("web", vec![local("127.0.0.1", 1)]).unwrap();
        assert!(closed.is_loopback_only());
    }

    #[test]
    fn profile_conversion_uses_host_and_forwards() {
        let profile = TunnelProfile {
            name: "n".into(),
            host: "web".into(),
            autostart: false,
            forwards: vec![local("127.0.0.1", 9)],
            extra: Default::default(),
        };
        let spec = TunnelSpec::from_profile(&profile).unwrap();
        assert_eq!(spec.host(), "web");
        assert_eq!(spec.forwards().len(), 1);
    }

    #[test]
    fn readiness_needs_command_and_every_remote_forward() {
        let mut ready = Readiness::new(2);
        ready.stdout_line("SC_READY\n");
        assert!(!ready.is_ready());
        ready.stderr_line("debug1: remote forward success for: listen 1, connect a:1");
        assert!(!ready.is_ready());
        ready.stderr_line("debug1: remote forward success for: listen 2, connect a:2");
        assert!(ready.is_ready());

        let mut order = Readiness::new(1);
        order.stderr_line("debug1: remote forward success for: listen 1, connect a:1");
        assert!(!order.is_ready());
        order.stdout_line("SC_READY");
        assert!(order.is_ready());
        let mut none = Readiness::new(0);
        none.stdout_line("not SC_READY at all");
        assert!(!none.is_ready());
    }

    #[test]
    fn classification_of_ssh_output() {
        let cases: &[(&[&str], FailureKind)] = &[
            (
                &[
                    "debug1: x",
                    "bind [127.0.0.1]:5432: Address already in use",
                    "channel_setup_fwd_listener_tcpip: cannot listen to port: 5432",
                    "Could not request local forwarding.",
                ],
                FailureKind::LocalBind,
            ),
            (
                &["Error: remote port forwarding failed for listen port 8080"],
                FailureKind::RemoteBind,
            ),
            (
                &["tester@127.0.0.1: Permission denied (publickey,password)."],
                FailureKind::Auth,
            ),
            (
                &["Received disconnect: Too many authentication failures"],
                FailureKind::Auth,
            ),
            (
                &[
                    "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @",
                    "Host key verification failed.",
                ],
                FailureKind::HostKeyChanged,
            ),
            (
                &["Host key verification failed."],
                FailureKind::HostKeyRejected,
            ),
            (
                &["No ED25519 host key is known for h and you have requested strict checking."],
                FailureKind::HostKeyRejected,
            ),
            (
                &["ssh: Could not resolve hostname nope: Name or service not known"],
                FailureKind::UnknownHost,
            ),
            (
                &["ssh: connect to host h port 22: Connection refused"],
                FailureKind::ConnectionLost,
            ),
            (
                &["client_loop: send disconnect: Broken pipe"],
                FailureKind::ConnectionLost,
            ),
            (&[], FailureKind::ConnectionLost),
        ];
        for (output, expected) in cases {
            assert_eq!(classify_output(&lines(output)).0, *expected, "{output:?}");
        }
        let (kind, message) = classify_output(&lines(&[
            "bind [127.0.0.1]:5432: Address already in use",
            "channel_setup_fwd_listener_tcpip: cannot listen to port: 5432",
        ]));
        assert_eq!(kind, FailureKind::LocalBind);
        assert!(message.contains("Address already in use"));
        let (_, message) = classify_output(&lines(&[
            "debug1: noise",
            "ssh: connect to host h port 22: Connection refused",
            "debug1: more noise",
        ]));
        assert!(message.contains("Connection refused"));
    }

    #[test]
    fn failures_are_counted_per_kind() {
        use FailureKind::{ConnectionLost, UnknownHost};
        let mut n = 0;
        let mut last = None;
        for _ in 0..10 {
            n = failures_in_a_row(n, last, false, ConnectionLost);
            last = Some(ConnectionLost);
        }
        assert_eq!(n, 10);
        n = failures_in_a_row(n, last, false, UnknownHost);
        assert_eq!(n, 1, "a new kind of failure gets its own retries");
        assert_eq!(
            failures_in_a_row(n, Some(UnknownHost), false, UnknownHost),
            2
        );
        assert_eq!(
            failures_in_a_row(7, Some(UnknownHost), true, UnknownHost),
            1
        );
    }

    #[test]
    fn retry_policy_and_backoff() {
        assert_eq!(FailureKind::LocalBind.retry_limit(), Some(0));
        assert_eq!(FailureKind::Auth.retry_limit(), Some(0));
        assert_eq!(FailureKind::RemoteBind.retry_limit(), Some(5));
        assert_eq!(FailureKind::ConnectionLost.retry_limit(), None);
        let b = Backoff::default();
        let secs: Vec<u64> = (1..=8).map(|a| b.delay(a).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(b.delay(200), Duration::from_secs(30));
    }
}
