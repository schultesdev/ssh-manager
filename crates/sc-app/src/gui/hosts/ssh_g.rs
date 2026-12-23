//! `ssh -G`: the settings ssh really uses for an alias.

use std::path::PathBuf;
use std::time::Duration;

use tokio::process::Command;

/// How long `ssh -G` may take.
const TIMEOUT: Duration = Duration::from_secs(20);

/// Runs `ssh -G -- alias` (with `-F config` if given) and returns its
/// output, or a German error text. `Match exec` lines of the config run.
pub async fn run(ssh: PathBuf, config: Option<PathBuf>, alias: String) -> Result<String, String> {
    let mut command = Command::new(ssh);
    command.arg("-G");
    if let Some(config) = config {
        command.arg("-F").arg(config);
    }
    command
        .arg("--")
        .arg(&alias)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(TIMEOUT, command.output())
        .await
        .map_err(|_| "ssh -G hat nicht rechtzeitig geantwortet.".to_owned())?
        .map_err(|err| format!("ssh konnte nicht gestartet werden: {err}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        let error = error.trim();
        return Err(if error.is_empty() {
            "ssh -G ist fehlgeschlagen.".to_owned()
        } else {
            format!("ssh -G: {error}")
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn script(dir: &std::path::Path, body: &str) -> PathBuf {
        let path = dir.join("fake-ssh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn returns_the_output_and_passes_the_alias_after_dashes() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = script(dir.path(), "echo \"$@\"; echo user bob");
        let text = run(ssh, Some("/x/config".into()), "web".into())
            .await
            .unwrap();
        assert_eq!(text, "-G -F /x/config -- web\nuser bob\n");
    }

    #[tokio::test]
    async fn failures_become_german_texts() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = script(dir.path(), "echo 'kaputt' >&2; exit 255");
        assert_eq!(
            run(ssh, None, "web".into()).await.unwrap_err(),
            "ssh -G: kaputt"
        );
        let missing = run(dir.path().join("nope"), None, "web".into()).await;
        assert!(missing.unwrap_err().starts_with("ssh konnte nicht"));
    }
}
