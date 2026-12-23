//! `ssh-add` as async calls with parsed results.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

use crate::askpass::{AskSource, AskpassServer};
use crate::exe::{SshError, find_tool};

/// One identity held by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentKey {
    /// Key size in bits.
    pub bits: u32,
    /// Fingerprint, e.g. `SHA256:...`.
    pub fingerprint: String,
    /// Comment, usually the key's file name or user@host.
    pub comment: String,
    /// Algorithm, e.g. `ED25519`.
    pub key_type: String,
}

/// What `ssh-add -l` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentState {
    /// No agent is reachable (exit status 2).
    NoAgent,
    /// The agent runs without keys (exit status 1).
    Empty,
    /// The agent holds these keys.
    Keys(Vec<AgentKey>),
}

/// Handle to `ssh-add`.
#[derive(Clone)]
pub struct Agent {
    ssh_add: PathBuf,
    auth_sock: Option<PathBuf>,
    askpass: AskpassServer,
}

impl Agent {
    /// Uses `ssh-add` from `PATH` and the agent from `SSH_AUTH_SOCK`.
    pub fn discover(askpass: AskpassServer) -> Result<Self, SshError> {
        Ok(Self::new(find_tool("ssh-add")?, askpass))
    }

    /// Uses the given `ssh-add` program.
    pub fn new(ssh_add: PathBuf, askpass: AskpassServer) -> Self {
        Self {
            ssh_add,
            auth_sock: None,
            askpass,
        }
    }

    /// Talks to the agent at `socket` instead of `SSH_AUTH_SOCK`.
    pub fn with_auth_sock(mut self, socket: PathBuf) -> Self {
        self.auth_sock = Some(socket);
        self
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.ssh_add);
        if let Some(socket) = &self.auth_sock {
            cmd.env("SSH_AUTH_SOCK", socket);
        }
        cmd.stdin(Stdio::null()).kill_on_drop(true);
        cmd
    }

    /// Lists the loaded keys.
    pub async fn list(&self) -> Result<AgentState, SshError> {
        let output = self.command().arg("-l").output().await?;
        match output.status.code() {
            Some(0) => Ok(AgentState::Keys(parse_list(&String::from_utf8_lossy(
                &output.stdout,
            )))),
            Some(1) => Ok(AgentState::Empty),
            Some(2) => Ok(AgentState::NoAgent),
            _ => Err(failed(&output.stderr)),
        }
    }

    /// Loads a private key. An encrypted key asks for its passphrase through
    /// the askpass channel.
    pub async fn add(&self, key: &Path) -> Result<(), SshError> {
        let session = self.askpass.session(AskSource::Purpose("ssh-add".into()));
        let mut cmd = self.command();
        session.apply(&mut cmd);
        let output = cmd.args(["--"]).arg(absolute(key)?).output().await?;
        self.finish(output)
    }

    /// Removes a key; the file may be the private or the public key.
    pub async fn remove(&self, key: &Path) -> Result<(), SshError> {
        let output = self
            .command()
            .args(["-d", "--"])
            .arg(absolute(key)?)
            .output()
            .await?;
        self.finish(output)
    }

    /// `ssh-add` exits with 2 only when it cannot reach the agent.
    fn finish(&self, output: std::process::Output) -> Result<(), SshError> {
        match output.status.code() {
            Some(0) => Ok(()),
            Some(2) => Err(SshError::NoAgent),
            _ => Err(failed(&output.stderr)),
        }
    }
}

fn absolute(path: &Path) -> Result<&Path, SshError> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(SshError::Invalid(format!(
            "key path must be absolute: {}",
            path.display()
        )))
    }
}

fn failed(stderr: &[u8]) -> SshError {
    SshError::Failed {
        program: "ssh-add".into(),
        message: String::from_utf8_lossy(stderr).trim().to_owned(),
    }
}

/// Parses the lines `256 SHA256:xxx comment (ED25519)`.
pub fn parse_list(output: &str) -> Vec<AgentKey> {
    output.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<AgentKey> {
    let (bits, rest) = line.split_once(' ')?;
    let (fingerprint, rest) = rest.split_once(' ')?;
    let (comment, key_type) = rest.rsplit_once(" (")?;
    Some(AgentKey {
        bits: bits.parse().ok()?,
        fingerprint: fingerprint.to_owned(),
        comment: comment.to_owned(),
        key_type: key_type.strip_suffix(')')?.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agent_listing() {
        let keys = parse_list(
            "256 SHA256:abc/+d my laptop key (ED25519)\n3072 SHA256:xyz  (RSA)\nThe agent has no identities.\n",
        );
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].bits, 256);
        assert_eq!(keys[0].fingerprint, "SHA256:abc/+d");
        assert_eq!(keys[0].comment, "my laptop key");
        assert_eq!(keys[0].key_type, "ED25519");
        assert_eq!(keys[1].comment, "");
        assert_eq!(keys[1].key_type, "RSA");
    }

    #[test]
    fn relative_paths_are_refused() {
        assert!(absolute(Path::new("id_ed25519")).is_err());
        // `/tmp/x` has no drive letter and is not absolute on Windows.
        let abs = std::env::temp_dir().join("id_ed25519");
        assert!(absolute(&abs).is_ok());
    }
}
