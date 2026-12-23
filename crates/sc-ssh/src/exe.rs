//! Locating programs, alias validation and the shared process context.

use std::io;
use std::path::{Path, PathBuf};

use crate::askpass::AskpassServer;

/// Errors of this crate.
#[derive(Debug, thiserror::Error)]
pub enum SshError {
    /// A required OpenSSH program is missing.
    #[error("`{0}` was not found: install the OpenSSH client")]
    NotInstalled(String),
    /// The host alias contains characters that are not allowed.
    #[error("invalid host alias {0:?}")]
    InvalidAlias(String),
    /// Some other input was rejected before reaching a command line.
    #[error("{0}")]
    Invalid(String),
    /// A program ran but reported failure.
    #[error("{program} failed: {message}")]
    Failed {
        /// Program name.
        program: String,
        /// Its error output.
        message: String,
    },
    /// No ssh agent is reachable.
    #[error("no ssh agent is running")]
    NoAgent,
    /// Starting or talking to a process failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Everything needed to start `ssh` on behalf of the app.
#[derive(Clone)]
pub struct SshContext {
    /// Absolute path of `ssh`.
    pub ssh: PathBuf,
    /// Absolute path of `ssh-connect-helper`.
    pub helper: PathBuf,
    /// Passed as `-F`; `None` uses the user's default config.
    pub config_file: Option<PathBuf>,
    /// Receives the prompts of every spawned `ssh`.
    pub askpass: AskpassServer,
}

impl SshContext {
    /// Context with `ssh` and the helper found automatically.
    pub fn discover(askpass: AskpassServer) -> Result<Self, SshError> {
        Ok(Self {
            ssh: find_ssh()?,
            helper: find_helper()?,
            config_file: None,
            askpass,
        })
    }

    /// `-F <file>` arguments, if a config override is set.
    pub(crate) fn config_args(&self) -> Vec<String> {
        match &self.config_file {
            Some(file) => vec!["-F".into(), file.to_string_lossy().into_owned()],
            None => Vec::new(),
        }
    }
}

/// Checks that an alias can safely appear on a command line and inside a shell.
pub fn validate_alias(alias: &str) -> Result<(), SshError> {
    let ok = !alias.is_empty()
        && alias.len() <= 255
        && !alias.starts_with('-')
        && alias.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | ':' | '%' | '+')
        });
    if ok {
        Ok(())
    } else {
        Err(SshError::InvalidAlias(alias.to_owned()))
    }
}

/// Finds the OpenSSH client.
pub fn find_ssh() -> Result<PathBuf, SshError> {
    find_tool("ssh")
}

/// Finds an OpenSSH program (`ssh`, `ssh-add`, ...) by absolute path.
///
/// On Windows `System32\OpenSSH` is searched first. Relative `PATH` entries
/// (including the current directory) are ignored.
pub fn find_tool(name: &str) -> Result<PathBuf, SshError> {
    let mut dirs = Vec::new();
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        dirs.push(Path::new(&root).join("System32").join("OpenSSH"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    locate(name, dirs).ok_or_else(|| SshError::NotInstalled(name.to_owned()))
}

/// First executable called `name` in the absolute directories of `dirs`.
pub(crate) fn locate(name: &str, dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    let file = if cfg!(windows) && Path::new(name).extension().is_none() {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&file))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        // App execution aliases (`wt.exe` in WindowsApps) are reparse points
        // that `metadata` cannot follow; they only show up without following.
        path.is_file() || path.symlink_metadata().is_ok_and(|m| !m.is_dir())
    }
}

/// Finds `ssh-connect-helper` next to the running executable.
pub fn find_helper() -> Result<PathBuf, SshError> {
    let exe = std::env::current_exe()?;
    let name = format!("ssh-connect-helper{}", std::env::consts::EXE_SUFFIX);
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    locate(&name, [dir]).ok_or(SshError::NotInstalled(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_rules() {
        for ok in ["web", "web-1.example.com", "user@host:22", "a_b%c+d", "0x"] {
            assert!(validate_alias(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "a b",
            "a;b",
            "a$b",
            "a'b",
            "a\nb",
            "a`b",
            "ä",
            "a/b",
            "a\\b",
            "a\"b",
            "a&b",
            "a|b",
        ] {
            assert!(validate_alias(bad).is_err(), "{bad:?}");
        }
        assert!(validate_alias(&"a".repeat(256)).is_err());
    }

    #[test]
    fn locate_ignores_relative_dirs_and_non_executables() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir
            .path()
            .join(if cfg!(windows) { "tool.exe" } else { "tool" });
        std::fs::write(&tool, "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(locate("tool", [dir.path().to_path_buf()]), None);
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(locate("tool", [dir.path().to_path_buf()]), Some(tool));
        assert_eq!(
            locate("tool", [PathBuf::from(""), PathBuf::from(".")]),
            None
        );
    }

    #[test]
    fn missing_tool_says_not_installed() {
        let err = find_tool("definitely-not-an-ssh-tool").unwrap_err();
        assert!(err.to_string().contains("not found: install"));
    }
}
