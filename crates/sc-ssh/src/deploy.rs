//! Installs a public key on a host, as a replacement for `ssh-copy-id`.
//!
//! The key travels on stdin to a fixed POSIX script, never on a command line.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::askpass::AskSource;
use crate::exe::{SshContext, SshError, validate_alias};

/// Result of [`deploy_public_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deployed {
    /// The key was appended to `authorized_keys`.
    Added,
    /// The key was already there; nothing changed except permissions.
    AlreadyPresent,
}

/// Time allowed for connecting, answering prompts and running the script.
const TIMEOUT: Duration = Duration::from_secs(180);

/// Remote script. It avoids `'` and `\` except `\n` so that the single-quoted
/// form below is understood by POSIX shells and fish alike; `sh -c` makes the
/// script independent of the login shell.
pub(crate) const REMOTE_SCRIPT: &str = r#"umask 077; d="$HOME/.ssh"; f="$d/authorized_keys"; IFS= read -r key || [ -n "$key" ] || exit 4; [ -n "$key" ] || exit 4; mkdir -p "$d" && chmod 700 "$d" || exit 3; touch "$f" && chmod 600 "$f" || exit 3; if grep -qxF -- "$key" "$f"; then echo SC_PRESENT; else if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then printf "\n" >> "$f" || exit 3; fi; printf "%s\n" "$key" >> "$f" || exit 3; echo SC_ADDED; fi; if command -v restorecon >/dev/null 2>&1; then restorecon -R "$d" >/dev/null 2>&1; fi; exit 0"#;

/// The remote command line: the script as one single-quoted word.
pub(crate) fn remote_command() -> String {
    format!("exec sh -c '{REMOTE_SCRIPT}'")
}

/// Checks that `line` is one public key line (`type base64 [comment]`).
pub fn validate_public_key_line(line: &str) -> Result<(), SshError> {
    let line = line.trim_end_matches(['\n', '\r']);
    let bad = || SshError::Invalid("not a public key line".into());
    if line.chars().any(char::is_control) {
        return Err(bad());
    }
    let mut fields = line.split(' ');
    let (kind, data) = (
        fields.next().ok_or_else(bad)?,
        fields.next().ok_or_else(bad)?,
    );
    let known =
        kind.starts_with("ssh-") || kind.starts_with("ecdsa-sha2-") || kind.starts_with("sk-");
    let base64 = !data.is_empty()
        && data
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='));
    if known && base64 { Ok(()) } else { Err(bad()) }
}

/// Appends `public_key` to `~/.ssh/authorized_keys` of `alias`, creating the
/// directory with mode 0700 and fixing modes. Adds nothing if the line is
/// already there. Passwords and host key questions go through the askpass
/// channel.
pub async fn deploy_public_key(
    ctx: &SshContext,
    alias: &str,
    public_key: &str,
) -> Result<Deployed, SshError> {
    validate_alias(alias)?;
    validate_public_key_line(public_key)?;
    let session = ctx
        .askpass
        .session(AskSource::Purpose(format!("deploy-key:{alias}")));
    let mut cmd = Command::new(&ctx.ssh);
    cmd.args(ctx.config_args())
        .args([
            "-T",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ConnectTimeout=15",
            "--",
        ])
        .arg(alias)
        .arg(remote_command())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    session.apply(&mut cmd);
    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut line = public_key.trim_end_matches(['\n', '\r']).to_owned();
        line.push('\n');
        // The remote side may exit before reading everything; its status tells why.
        let _ = stdin.write_all(line.as_bytes()).await;
    }
    let output = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| SshError::Failed {
            program: "ssh".into(),
            message: "timed out".into(),
        })??;
    let stdout = String::from_utf8_lossy(&output.stdout);
    match (
        output.status.success(),
        stdout.lines().any(|l| l == "SC_ADDED"),
        stdout.lines().any(|l| l == "SC_PRESENT"),
    ) {
        (true, true, _) => Ok(Deployed::Added),
        (true, _, true) => Ok(Deployed::AlreadyPresent),
        _ => Err(SshError::Failed {
            program: "ssh".into(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_is_safe_inside_single_quotes() {
        assert!(!REMOTE_SCRIPT.contains('\''));
        assert_eq!(
            REMOTE_SCRIPT.matches('\\').count(),
            REMOTE_SCRIPT.matches("\\n").count()
        );
        assert!(remote_command().starts_with("exec sh -c '"));
        assert!(!REMOTE_SCRIPT.contains('\n'));
    }

    #[test]
    fn key_line_validation() {
        let ok = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMq user@host";
        assert!(validate_public_key_line(ok).is_ok());
        assert!(validate_public_key_line(&format!("{ok}\n")).is_ok());
        assert!(validate_public_key_line("sk-ssh-ed25519@openssh.com AAAA+/= x").is_ok());
        for bad in [
            "",
            "ssh-ed25519",
            "command=\"rm -rf /\" ssh-ed25519 AAAA x",
            "ssh-ed25519 AAAA x\nssh-ed25519 BBBB y",
            "ssh-ed25519 AA$A x",
            "rsa AAAA x",
            "ssh-ed25519 AAAA x\u{0}",
        ] {
            assert!(validate_public_key_line(bad).is_err(), "{bad:?}");
        }
    }
}
