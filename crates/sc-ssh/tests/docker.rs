//! Tunnels, askpass, key deployment and cleanup against a real sshd in Docker.
//!
//! Skipped (with a printed reason) without Docker or with `SC_SKIP_DOCKER` set.
//! ssh always runs with `-F <temp config>`, its own known_hosts and no agent.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::time::Duration;

use sc_ssh::SshContext;
use sc_ssh::askpass::{AskKind, AskpassServer};
use sc_ssh::deploy::{Deployed, deploy_public_key};
use sc_ssh::tunnel::{
    Backoff, FailureKind, TunnelEvent, TunnelEventKind, TunnelManager, TunnelSpec, TunnelState,
};
use sc_sshdir::meta::Forward;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener as AsyncListener, TcpStream};
use tokio::sync::mpsc::UnboundedReceiver;

const IMAGE: &str = "sc-ssh-test-sshd:1";

fn skip_reason() -> Option<String> {
    if std::env::var_os("SC_SKIP_DOCKER").is_some() {
        return Some("SC_SKIP_DOCKER is set".into());
    }
    match Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
    {
        Ok(out) if out.status.success() => None,
        Ok(_) => Some("docker daemon is not reachable".into()),
        Err(err) => Some(format!("docker is not installed ({err})")),
    }
}

macro_rules! docker_test {
    () => {
        if let Some(reason) = skip_reason() {
            println!("SKIPPED: {reason}");
            return;
        }
    };
}

fn docker(args: &[&str]) -> std::process::Output {
    Command::new("docker")
        .args(args)
        .output()
        .expect("run docker")
}

fn build_image() {
    static BUILD: Mutex<bool> = Mutex::new(false);
    let mut built = BUILD.lock().unwrap();
    if !*built {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sshd");
        let out = docker(&["build", "-q", "-t", IMAGE, dir.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "docker build failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        *built = true;
    }
}

/// A free port that no other test of this process gets. The range lies below
/// the ephemeral ports, from which Docker and outgoing connections are served.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = 20_000 + (std::process::id() % 100) as u16 * 100;
    (0..100)
        .map(|_| start + NEXT.fetch_add(1, Ordering::Relaxed) % 100)
        .find(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .unwrap()
}

/// A running sshd container, removed on drop (also when the test fails).
struct Sshd {
    name: String,
    port: u16,
    dir: tempfile::TempDir,
    key: PathBuf,
    config: PathBuf,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &self.name]);
    }
}

impl Sshd {
    /// `authorize`: install the test key for the user `tester`.
    async fn start(authorize: bool) -> Sshd {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        build_image();
        let dir = tempfile::tempdir().unwrap();
        let key = common::keygen(dir.path(), "id_test", "");
        let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
        let port = free_port();
        let name = format!(
            "sc-ssh-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let mut run = Command::new("docker");
        run.args([
            "run",
            "-d",
            "--name",
            &name,
            "-p",
            &format!("127.0.0.1:{port}:22"),
        ]);
        if authorize {
            run.args(["-e", &format!("AUTHORIZED_KEY={}", public.trim())]);
        }
        let out = run.arg(IMAGE).output().unwrap();
        assert!(
            out.status.success(),
            "docker run failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let sshd = Sshd {
            name,
            port,
            config: dir.path().join("config"),
            key,
            dir,
        };
        sshd.wait_ready().await;
        sshd.write_config();
        sshd
    }

    async fn wait_ready(&self) {
        for _ in 0..200 {
            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", self.port)).await {
                let mut banner = [0u8; 4];
                if stream.read_exact(&mut banner).await.is_ok() && &banner == b"SSH-" {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("sshd did not come up");
    }

    fn write_config(&self) {
        let common = format!(
            "  HostName 127.0.0.1\n  Port {port}\n  User tester\n  IdentityFile {key}\n  IdentitiesOnly yes\n  \
             IdentityAgent none\n  UserKnownHostsFile {kh}\n  GlobalKnownHostsFile /dev/null\n  CheckHostIP no\n  \
             VerifyHostKeyDNS no\n  NumberOfPasswordPrompts 1\n",
            port = self.port,
            key = self.key.display(),
            kh = self.dir.path().join("known_hosts").display(),
        );
        let config = format!(
            "Host srv\n{common}  StrictHostKeyChecking accept-new\n  PreferredAuthentications publickey\n\n\
             Host pw\n{common}  StrictHostKeyChecking accept-new\n  PubkeyAuthentication no\n  PreferredAuthentications password\n\n\
             Host ask\n{common}  PreferredAuthentications publickey\n\n\
             Host jump\n{common}  StrictHostKeyChecking accept-new\n  PreferredAuthentications publickey\n\n\
             Host target\n  HostName 127.0.0.1\n  Port 22\n  User tester\n  IdentityFile {key}\n  IdentitiesOnly yes\n  \
             IdentityAgent none\n  UserKnownHostsFile {kh}\n  GlobalKnownHostsFile /dev/null\n  CheckHostIP no\n  \
             StrictHostKeyChecking accept-new\n  PreferredAuthentications publickey\n  ProxyJump jump\n",
            key = self.key.display(),
            kh = self.dir.path().join("known_hosts").display(),
        );
        std::fs::write(&self.config, config).unwrap();
    }

    fn exec(&self, script: &str) -> String {
        let out = docker(&["exec", &self.name, "sh", "-c", script]);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

struct Harness {
    manager: TunnelManager,
    events: UnboundedReceiver<TunnelEvent>,
    ctx: SshContext,
    prompts: common::Answers,
    logs: Vec<String>,
}

fn harness(sshd: &Sshd, secret: &'static str, accept_host_key: bool) -> Harness {
    let (askpass, prompts) =
        AskpassServer::start_in(Some(sshd.dir.path()), common::helper()).unwrap();
    let prompts = common::answer_prompts(prompts, secret, accept_host_key);
    let ctx = SshContext {
        ssh: sc_ssh::find_ssh().unwrap(),
        helper: common::helper(),
        config_file: Some(sshd.config.clone()),
        askpass,
    };
    let (manager, events) = TunnelManager::new(ctx.clone());
    let manager = manager.with_backoff(Backoff {
        base: Duration::from_millis(200),
        max: Duration::from_secs(1),
    });
    Harness {
        manager,
        events,
        ctx,
        prompts,
        logs: Vec::new(),
    }
}

impl Harness {
    /// Waits for a state matching `pred`; returns all states seen up to it.
    async fn wait_state(&mut self, pred: impl Fn(&TunnelState) -> bool) -> Vec<TunnelState> {
        let mut states = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
        loop {
            let event = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("timeout; states {states:?}; log:\n{}", self.logs.join("\n"))
                })
                .expect("event channel closed");
            match event.kind {
                TunnelEventKind::Log(line) => self.logs.push(line),
                TunnelEventKind::State(state) => {
                    let done = pred(&state);
                    states.push(state);
                    if done {
                        return states;
                    }
                }
            }
        }
    }

    async fn up(&mut self) {
        self.wait_state(|s| matches!(s, TunnelState::Up)).await;
    }
}

fn local_forward(port: u16) -> Forward {
    Forward::Local {
        bind: "127.0.0.1".into(),
        port,
        target_host: "127.0.0.1".into(),
        target_port: 7000,
    }
}

async fn assert_echo(port: u16) {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .expect("connect timed out")
    .expect("connect");
    stream.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 5];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut buf))
        .await
        .expect("echo timed out")
        .unwrap();
    assert_eq!(&buf, b"hello");
}

#[tokio::test]
async fn local_forward_carries_traffic() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let mut h = harness(&sshd, "", true);
    let port = free_port();
    h.manager
        .start(
            "t",
            TunnelSpec::new("srv", vec![local_forward(port)]).unwrap(),
        )
        .unwrap();
    let states = h.wait_state(|s| matches!(s, TunnelState::Up)).await;
    assert_eq!(states.first(), Some(&TunnelState::Connecting));
    assert_eq!(h.manager.state("t"), TunnelState::Up);
    assert_echo(port).await;

    h.manager.stop("t").await;
    assert_eq!(h.manager.state("t"), TunnelState::Stopped);
    h.wait_state(|s| matches!(s, TunnelState::Stopped)).await;
    assert!(
        TcpStream::connect(("127.0.0.1", port)).await.is_err(),
        "listener is gone after stop"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_forward_carries_traffic() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let mut h = harness(&sshd, "", true);
    // Echo service on this machine, reached from the server.
    let echo = AsyncListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = echo.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = stream.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    let forward = Forward::Remote {
        bind: "127.0.0.1".into(),
        port: 7100,
        target_host: "127.0.0.1".into(),
        target_port: echo_port,
    };
    h.manager
        .start("t", TunnelSpec::new("srv", vec![forward]).unwrap())
        .unwrap();
    h.up().await;
    let reply = sshd.exec("echo hello | socat -t 2 - TCP:127.0.0.1:7100");
    assert_eq!(reply.trim(), "hello");
    h.manager.stop_all().await;
}

#[tokio::test]
async fn dynamic_forward_is_a_socks_proxy() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let mut h = harness(&sshd, "", true);
    let port = free_port();
    let forward = Forward::Dynamic {
        bind: "127.0.0.1".into(),
        port,
    };
    h.manager
        .start("t", TunnelSpec::new("srv", vec![forward]).unwrap())
        .unwrap();
    h.up().await;
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(&[5, 1, 0]).await.unwrap();
    let mut method = [0u8; 2];
    stream.read_exact(&mut method).await.unwrap();
    assert_eq!(method, [5, 0]);
    // CONNECT 127.0.0.1:7000, resolved on the server side.
    stream
        .write_all(&[5, 1, 0, 1, 127, 0, 0, 1, 0x1B, 0x58])
        .await
        .unwrap();
    let mut reply = [0u8; 10];
    stream.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[..2], [5, 0], "SOCKS reply {reply:?}");
    stream.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 5];
    stream.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hello");
    h.manager.stop_all().await;
}

#[tokio::test]
async fn password_is_asked_through_askpass() {
    docker_test!();
    let sshd = Sshd::start(false).await;
    let mut h = harness(&sshd, "secret", true);
    let port = free_port();
    h.manager
        .start(
            "t",
            TunnelSpec::new("pw", vec![local_forward(port)]).unwrap(),
        )
        .unwrap();
    h.up().await;
    assert_echo(port).await;
    let seen = h.prompts.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|(kind, prompt)| *kind == AskKind::Secret && prompt.contains("password")),
        "{seen:?}"
    );
    h.manager.stop_all().await;
}

#[tokio::test]
async fn wrong_password_fails_without_retry() {
    docker_test!();
    let sshd = Sshd::start(false).await;
    let mut h = harness(&sshd, "wrong", true);
    h.manager
        .start(
            "t",
            TunnelSpec::new("pw", vec![local_forward(free_port())]).unwrap(),
        )
        .unwrap();
    let states = h
        .wait_state(|s| matches!(s, TunnelState::Failed { .. }))
        .await;
    assert!(
        matches!(
            states.last(),
            Some(TunnelState::Failed {
                kind: FailureKind::Auth,
                ..
            })
        ),
        "{states:?}"
    );
    assert!(
        !states
            .iter()
            .any(|s| matches!(s, TunnelState::Retrying { .. }))
    );
}

#[tokio::test]
async fn host_key_can_be_accepted() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let mut h = harness(&sshd, "", true);
    h.manager
        .start(
            "t",
            TunnelSpec::new("ask", vec![local_forward(free_port())]).unwrap(),
        )
        .unwrap();
    h.up().await;
    let seen = h.prompts.seen.lock().unwrap().clone();
    let Some((AskKind::HostKey { fingerprint }, _)) = seen.first() else {
        panic!("no host key prompt: {seen:?}")
    };
    assert!(
        fingerprint
            .as_deref()
            .is_some_and(|f| f.starts_with("SHA256:"))
    );
    let known = std::fs::read_to_string(sshd.dir.path().join("known_hosts")).unwrap();
    assert!(known.contains("ssh-ed25519"));
    h.manager.stop_all().await;
}

#[tokio::test]
async fn host_key_can_be_rejected() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let mut h = harness(&sshd, "", false);
    h.manager
        .start(
            "t",
            TunnelSpec::new("ask", vec![local_forward(free_port())]).unwrap(),
        )
        .unwrap();
    let states = h
        .wait_state(|s| matches!(s, TunnelState::Failed { .. }))
        .await;
    assert!(
        matches!(
            states.last(),
            Some(TunnelState::Failed {
                kind: FailureKind::HostKeyRejected,
                ..
            })
        ),
        "{states:?}"
    );
    assert!(!sshd.dir.path().join("known_hosts").exists());
}

#[tokio::test]
async fn busy_local_port_fails_without_retry() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let mut h = harness(&sshd, "", true);
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    h.manager
        .start(
            "t",
            TunnelSpec::new("srv", vec![local_forward(port)]).unwrap(),
        )
        .unwrap();
    let states = h
        .wait_state(|s| matches!(s, TunnelState::Failed { .. }))
        .await;
    let Some(TunnelState::Failed { kind, message }) = states.last() else {
        panic!("{states:?}")
    };
    assert_eq!(*kind, FailureKind::LocalBind, "{message}");
    assert!(
        !states
            .iter()
            .any(|s| matches!(s, TunnelState::Retrying { .. })),
        "{states:?}"
    );
    assert!(matches!(h.manager.state("t"), TunnelState::Failed { .. }));
    // A failed tunnel can be started again.
    drop(blocker);
    h.manager
        .start(
            "t",
            TunnelSpec::new("srv", vec![local_forward(port)]).unwrap(),
        )
        .unwrap();
    h.up().await;
    h.manager.stop_all().await;
}

#[tokio::test]
async fn tunnel_reconnects_after_the_server_was_killed() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let mut h = harness(&sshd, "", true);
    let port = free_port();
    h.manager
        .start(
            "t",
            TunnelSpec::new("srv", vec![local_forward(port)]).unwrap(),
        )
        .unwrap();
    h.up().await;
    assert!(docker(&["kill", &sshd.name]).status.success());
    h.wait_state(|s| matches!(s, TunnelState::Retrying { .. }))
        .await;
    assert!(docker(&["start", &sshd.name]).status.success());
    sshd.wait_ready().await;
    h.up().await;
    assert_echo(port).await;
    h.manager.stop_all().await;
}

#[tokio::test]
async fn proxy_jump_is_honoured() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let mut h = harness(&sshd, "", true);
    let port = free_port();
    h.manager
        .start(
            "t",
            TunnelSpec::new("target", vec![local_forward(port)]).unwrap(),
        )
        .unwrap();
    h.up().await;
    assert_echo(port).await;
    h.manager.stop_all().await;
}

#[tokio::test]
async fn starting_a_running_tunnel_twice_is_refused() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let h = harness(&sshd, "", true);
    let spec = TunnelSpec::new("srv", vec![local_forward(free_port())]).unwrap();
    h.manager.start("t", spec.clone()).unwrap();
    assert!(h.manager.start("t", spec).is_err());
    h.manager.stop_all().await;
}

#[tokio::test]
async fn key_deployment_twice_adds_one_line() {
    docker_test!();
    let sshd = Sshd::start(false).await;
    let h = harness(&sshd, "secret", true);
    let other = common::keygen(sshd.dir.path(), "id_other", "");
    let public = std::fs::read_to_string(other.with_extension("pub")).unwrap();
    let public = public.trim();

    assert_eq!(
        deploy_public_key(&h.ctx, "pw", public).await.unwrap(),
        Deployed::Added
    );
    assert_eq!(
        deploy_public_key(&h.ctx, "pw", public).await.unwrap(),
        Deployed::AlreadyPresent
    );
    let file = sshd.exec("cat /home/tester/.ssh/authorized_keys");
    assert_eq!(file.lines().filter(|l| *l == public).count(), 1, "{file}");
    assert_eq!(sshd.exec("stat -c '%a' /home/tester/.ssh").trim(), "700");
    assert_eq!(
        sshd.exec("stat -c '%a' /home/tester/.ssh/authorized_keys")
            .trim(),
        "600"
    );

    // An existing file without trailing newline keeps its entry.
    sshd.exec("printf 'ssh-ed25519 AAAAexisting old' > /home/tester/.ssh/authorized_keys; chmod 666 /home/tester/.ssh/authorized_keys");
    assert_eq!(
        deploy_public_key(&h.ctx, "pw", public).await.unwrap(),
        Deployed::Added
    );
    let file = sshd.exec("cat /home/tester/.ssh/authorized_keys");
    assert_eq!(
        file.lines().collect::<Vec<_>>(),
        ["ssh-ed25519 AAAAexisting old", public]
    );
    assert_eq!(
        sshd.exec("stat -c '%a' /home/tester/.ssh/authorized_keys")
            .trim(),
        "600"
    );

    // The deployed key now works on its own.
    let login = Command::new(&h.ctx.ssh)
        .args(["-F"])
        .arg(&sshd.config)
        .args([
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "PubkeyAuthentication=yes",
            "-o",
            "PreferredAuthentications=publickey",
            "-i",
        ])
        .arg(&other)
        .args(["-o", "BatchMode=yes", "srv", "echo", "ok"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&login.stdout).trim(),
        "ok",
        "{}",
        String::from_utf8_lossy(&login.stderr)
    );
}

fn processes_mentioning(marker: &str) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let text = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if text.contains(marker) {
            found.push(text);
        }
    }
    found
}

/// Runs inside the child process of `killed_app_leaves_no_ssh_process`.
#[tokio::test]
async fn child_app_holding_a_tunnel() {
    let Some(config) = std::env::var_os("SC_TEST_CHILD_CONFIG") else {
        return;
    };
    let dir = PathBuf::from(&config).parent().unwrap().to_path_buf();
    let helper = PathBuf::from(std::env::var_os("SC_TEST_CHILD_HELPER").unwrap());
    let port: u16 = std::env::var("SC_TEST_CHILD_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let (askpass, _prompts) = AskpassServer::start_in(Some(&dir), helper.clone()).unwrap();
    let ctx = SshContext {
        ssh: sc_ssh::find_ssh().unwrap(),
        helper,
        config_file: Some(PathBuf::from(config)),
        askpass,
    };
    let (manager, mut events) = TunnelManager::new(ctx);
    manager
        .start(
            "t",
            TunnelSpec::new("srv", vec![local_forward(port)]).unwrap(),
        )
        .unwrap();
    while let Some(event) = events.recv().await {
        if event.kind == TunnelEventKind::State(TunnelState::Up) {
            println!("CHILD_UP");
            break;
        }
    }
    tokio::time::sleep(Duration::from_secs(120)).await;
}

#[tokio::test]
async fn killed_app_leaves_no_ssh_process() {
    docker_test!();
    let sshd = Sshd::start(true).await;
    let marker = sshd.dir.path().to_string_lossy().into_owned();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "child_app_holding_a_tunnel",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("SC_TEST_CHILD_CONFIG", &sshd.config)
        .env("SC_TEST_CHILD_HELPER", common::helper())
        .env("SC_TEST_CHILD_PORT", free_port().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let up = tokio::task::spawn_blocking(move || {
        use std::io::BufRead;
        std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .any(|l| l.contains("CHILD_UP"))
    });
    let reached = tokio::time::timeout(Duration::from_secs(40), up).await;
    let running = processes_mentioning(&format!("-F {marker}"));
    child.kill().unwrap(); // SIGKILL: no chance to clean up
    child.wait().unwrap();
    assert!(
        matches!(reached, Ok(Ok(true))),
        "child never reported the tunnel as up"
    );
    assert!(
        running.iter().any(|p| p.contains("ssh-connect-helper")),
        "{running:?}"
    );
    assert!(running.iter().any(|p| p.contains(" -N ")), "{running:?}");

    let mut left = Vec::new();
    for _ in 0..100 {
        left = processes_mentioning(&format!("-F {marker}"));
        if left.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("processes survived the app: {left:?}");
}
