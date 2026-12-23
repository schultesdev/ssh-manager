//! Shared helpers of the integration tests: helper binary, private temp
//! environments. Nothing here touches the real `~/.ssh`, keyring or agent.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use sc_ssh::askpass::{AskKind, AskRequest};
use tokio::sync::mpsc;

/// Path of `ssh-connect-helper`, built on first use.
pub fn helper() -> PathBuf {
    static HELPER: OnceLock<PathBuf> = OnceLock::new();
    HELPER
        .get_or_init(|| {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut build = Command::new(cargo);
            build.args([
                "build",
                "-p",
                "sc-helper",
                "--locked",
                "--message-format=json",
            ]);
            if !cfg!(debug_assertions) {
                build.arg("--release");
            }
            let output = build
                .stderr(Stdio::inherit())
                .output()
                .expect("run cargo build");
            assert!(
                output.status.success(),
                "building ssh-connect-helper failed"
            );
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|msg| {
                    msg["reason"] == "compiler-artifact"
                        && msg["target"]["name"] == "ssh-connect-helper"
                })
                .find_map(|msg| msg["executable"].as_str().map(PathBuf::from))
                .expect("cargo reported the helper executable")
        })
        .clone()
}

/// Generates an unencrypted (or encrypted) ed25519 key in `dir`.
pub fn keygen(dir: &Path, name: &str, passphrase: &str) -> PathBuf {
    let file = dir.join(name);
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-C", name, "-N", passphrase, "-f"])
        .arg(&file)
        .status()
        .expect("run ssh-keygen");
    assert!(status.success());
    file
}

/// Answers prompts and records their kinds.
pub struct Answers {
    pub seen: std::sync::Arc<std::sync::Mutex<Vec<(AskKind, String)>>>,
}

/// Spawns a task that answers every prompt: host keys with `accept_host_key`,
/// secrets with `secret`.
pub fn answer_prompts(
    mut rx: mpsc::Receiver<AskRequest>,
    secret: &'static str,
    accept_host_key: bool,
) -> Answers {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let mut notices = Vec::new();
        while let Some(request) = rx.recv().await {
            log.lock()
                .unwrap()
                .push((request.kind.clone(), request.prompt.clone()));
            match request.kind {
                AskKind::HostKey { .. } if accept_host_key => request.reply.accept(),
                AskKind::HostKey { .. } => request.reply.reject(),
                AskKind::Secret => request.reply.secret(secret.to_owned()),
                AskKind::Confirm => request.reply.accept(),
                AskKind::Notice => notices.push(request),
            }
        }
    });
    Answers { seen }
}
