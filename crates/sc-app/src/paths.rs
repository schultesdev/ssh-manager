//! Where the app keeps its files. Everything here is machine-specific and
//! never synced; the synced files live in `~/.ssh`.

use std::path::PathBuf;

/// Name of the config and data directories.
const APP_DIR: &str = "ssh-connect";

/// Locations used by the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// The home directory (`~` in the ssh config).
    pub home: PathBuf,
    /// `~/.ssh`.
    pub ssh_dir: PathBuf,
    /// Settings of this machine.
    pub config_dir: PathBuf,
    /// Backups, sync state, logs.
    pub data_dir: PathBuf,
}

impl AppPaths {
    /// The standard locations; `None` if the system reports no home directory.
    pub fn discover() -> Option<Self> {
        let home = dirs::home_dir()?;
        Some(Self {
            ssh_dir: home.join(".ssh"),
            config_dir: dirs::config_dir()?.join(APP_DIR),
            data_dir: dirs::data_local_dir()?.join(APP_DIR),
            home,
        })
    }

    /// Everything below one directory, which also acts as home (tests and
    /// trying the app without touching the real `~/.ssh`).
    pub fn sandbox(root: PathBuf) -> Self {
        Self {
            ssh_dir: root.join(".ssh"),
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            home: root,
        }
    }

    /// Whether this is the real `~/.ssh`, which `ssh` finds without `-F`.
    pub fn is_default_ssh_dir(&self) -> bool {
        dirs::home_dir().is_some_and(|home| home.join(".ssh") == self.ssh_dir)
    }

    /// The settings of this machine.
    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.yaml")
    }

    /// The lock shared by the editor, the key management and the sync.
    pub fn lock_file(&self) -> PathBuf {
        self.data_dir.join("write.lock")
    }

    /// Backups of overwritten and deleted files.
    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    /// Merge base and journal of the sync.
    pub fn sync_dir(&self) -> PathBuf {
        self.data_dir.join("sync")
    }

    /// Log files.
    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }
}
