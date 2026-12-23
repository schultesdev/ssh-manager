//! Settings of this machine (`settings.yaml` in the app config directory).
//! Never synced, never contains secrets.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;

use sc_ssh::launch::ExternalTerminal;
use serde::{Deserialize, Serialize};
use serde_norway::Value;

/// Machine-specific settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Program for the external-terminal launch mode.
    pub external_terminal: ExternalTerminal,
    /// Font size of the terminal tabs in points.
    pub font_size: f32,
    /// Lines kept in the scrollback of a terminal tab.
    pub scrollback: usize,
    /// Closing the window keeps the app (and its tunnels) in the tray.
    pub close_to_tray: bool,
    /// The sync account; `None` while the sync is not set up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<SyncAccount>,
    /// Keys unknown to this version.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            external_terminal: ExternalTerminal::default(),
            font_size: 14.0,
            scrollback: 10_000,
            close_to_tray: false,
            sync: None,
            extra: BTreeMap::new(),
        }
    }
}

/// The cloud service behind a sync account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// Nextcloud (WebDAV, app password).
    Nextcloud,
    /// OpenCloud (Graph and WebDAV, OIDC).
    OpenCloud,
}

/// Where and how this machine syncs. The login and the sync key are in the
/// system keyring under [`SyncAccount::id`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncAccount {
    /// Random id, the account name of the keyring entries.
    pub id: String,
    /// The service.
    pub provider: Provider,
    /// Base URL of the server.
    pub server_url: String,
    /// Id of the storage root (space); empty until chosen.
    #[serde(default)]
    pub root_id: String,
    /// Display name of the storage root.
    #[serde(default)]
    pub root_name: String,
    /// Folder inside the root.
    pub folder: String,
    /// Name of this machine as shown on the others.
    pub device_name: String,
    /// Also sync `authorized_keys`.
    #[serde(default)]
    pub include_authorized_keys: bool,
    /// Automatic sync is on.
    #[serde(default)]
    pub enabled: bool,
}

impl Settings {
    /// Loads the settings; a missing file yields the defaults.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_norway::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))
    }

    /// Writes the settings atomically.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_norway::to_string(self).map_err(|err| err.to_string())?;
        let write = || -> io::Result<()> {
            let dir = path.parent().unwrap_or(Path::new("."));
            std::fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(text.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(path).map_err(|err| err.error)?;
            Ok(())
        };
        write().map_err(|err| format!("{}: {err}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/settings.yaml");
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());
        let mut settings = Settings {
            close_to_tray: true,
            external_terminal: ExternalTerminal::Program {
                program: "kitty".into(),
            },
            ..Settings::default()
        };
        settings.extra.insert("future".into(), Value::from(7));
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), settings);
    }

    #[test]
    fn broken_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.yaml");
        std::fs::write(&path, "font_size: [").unwrap();
        assert!(Settings::load(&path).is_err());
    }
}
