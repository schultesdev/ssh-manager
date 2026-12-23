//! `ssh-add` against a private ssh-agent started in a temp directory.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use sc_ssh::agent::{Agent, AgentState};
use sc_ssh::askpass::AskpassServer;
use sc_ssh::{SshError, find_tool};

struct PrivateAgent {
    child: Child,
    dir: tempfile::TempDir,
}

impl Drop for PrivateAgent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl PrivateAgent {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let child = Command::new(find_tool("ssh-agent").unwrap())
            .args(["-D", "-a"])
            .arg(dir.path().join("agent.sock"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        for _ in 0..100 {
            if dir.path().join("agent.sock").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Self { child, dir }
    }

    fn handle(&self, askpass: AskpassServer) -> Agent {
        Agent::discover(askpass)
            .unwrap()
            .with_auth_sock(self.dir.path().join("agent.sock"))
    }
}

#[tokio::test]
async fn states_are_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let (askpass, _rx) = AskpassServer::start_in(Some(dir.path()), common::helper()).unwrap();
    let missing = Agent::discover(askpass.clone())
        .unwrap()
        .with_auth_sock(dir.path().join("nope.sock"));
    assert_eq!(missing.list().await.unwrap(), AgentState::NoAgent);

    let agent = PrivateAgent::start();
    let handle = agent.handle(askpass);
    assert_eq!(handle.list().await.unwrap(), AgentState::Empty);

    let key = common::keygen(dir.path(), "plain", "");
    handle.add(&key).await.unwrap();
    let AgentState::Keys(keys) = handle.list().await.unwrap() else {
        panic!("expected keys")
    };
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].key_type, "ED25519");
    assert!(keys[0].fingerprint.starts_with("SHA256:"));
    assert_eq!(keys[0].comment, "plain");

    handle.remove(&key).await.unwrap();
    assert_eq!(handle.list().await.unwrap(), AgentState::Empty);
    assert!(matches!(
        handle.remove(&key).await,
        Err(SshError::Failed { .. })
    ));
    assert!(matches!(
        handle.add(std::path::Path::new("relative")).await,
        Err(SshError::Invalid(_))
    ));
}

#[tokio::test]
async fn adding_without_agent_reports_no_agent() {
    let dir = tempfile::tempdir().unwrap();
    let (askpass, _rx) = AskpassServer::start_in(Some(dir.path()), common::helper()).unwrap();
    let missing = Agent::discover(askpass)
        .unwrap()
        .with_auth_sock(dir.path().join("nope.sock"));
    let key = common::keygen(dir.path(), "plain", "");
    assert!(matches!(missing.add(&key).await, Err(SshError::NoAgent)));
}

#[tokio::test]
async fn encrypted_key_asks_for_its_passphrase_through_askpass() {
    let dir = tempfile::tempdir().unwrap();
    let (askpass, rx) = AskpassServer::start_in(Some(dir.path()), common::helper()).unwrap();
    let prompts = common::answer_prompts(rx, "s3cret pass", true);
    let agent = PrivateAgent::start();
    let handle = agent.handle(askpass);
    let key = common::keygen(dir.path(), "locked", "s3cret pass");
    handle.add(&key).await.unwrap();
    let seen = prompts.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|(kind, p)| *kind == sc_ssh::askpass::AskKind::Secret && p.contains("passphrase")),
        "{seen:?}"
    );
    assert!(matches!(handle.list().await.unwrap(), AgentState::Keys(k) if k.len() == 1));

    // ssh-add asks again after a wrong passphrase until the user cancels.
    let (askpass, mut rx) = AskpassServer::start_in(Some(dir.path()), common::helper()).unwrap();
    let wrong = agent.handle(askpass);
    let other = common::keygen(dir.path(), "locked2", "right");
    let add = tokio::spawn(async move { wrong.add(&other).await });
    rx.recv().await.unwrap().reply.secret("wrong".into());
    rx.recv().await.unwrap().reply.cancel();
    assert!(add.await.unwrap().is_err());
}
