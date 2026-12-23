//! `ssh-connect.yaml`: the app's own settings next to the ssh config.
//!
//! The file is synced between machines and must never contain secrets.
//! Unknown keys (written by a newer version) survive a round trip;
//! comments do not.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_norway::Value;

/// File name inside `~/.ssh`.
pub const META_FILE: &str = "ssh-connect.yaml";

/// Schema version written by this build.
pub const META_VERSION: u32 = 1;

/// Errors reading or writing the metadata file.
#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    /// The YAML could not be parsed or serialized.
    #[error("invalid {META_FILE}: {0}")]
    Yaml(#[from] serde_norway::Error),
    /// The file was written by a newer, incompatible version.
    #[error("{META_FILE} has version {0}, this build supports up to {META_VERSION}")]
    TooNew(u32),
}

/// Content of `ssh-connect.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    /// Schema version.
    pub version: u32,
    /// How connections are opened unless a host overrides it.
    #[serde(default)]
    pub launch: LaunchMode,
    /// Per-host settings, keyed by the host alias.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hosts: BTreeMap<String, HostMeta>,
    /// Tunnel profiles, keyed by a stable random id (merge key of the sync).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tunnels: BTreeMap<String, TunnelProfile>,
    /// Keys unknown to this version.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for Meta {
    fn default() -> Self {
        Self {
            version: META_VERSION,
            launch: LaunchMode::default(),
            hosts: BTreeMap::new(),
            tunnels: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl Meta {
    /// Parses the file content; empty content yields the defaults.
    pub fn parse(text: &str) -> Result<Self, MetaError> {
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let meta: Self = serde_norway::from_str(text)?;
        if meta.version > META_VERSION {
            return Err(MetaError::TooNew(meta.version));
        }
        Ok(meta)
    }

    /// Serializes the settings, with a header explaining the file.
    pub fn to_yaml(&self) -> Result<String, MetaError> {
        Ok(format!(
            "# Verwaltet von SSH-Connect. Kommentare gehen beim Speichern verloren.\n{}",
            serde_norway::to_string(self)?
        ))
    }

    /// The launch mode for a host: its own setting or the global default.
    pub fn launch_mode(&self, alias: &str) -> LaunchMode {
        self.hosts
            .get(alias)
            .and_then(|host| host.launch)
            .unwrap_or(self.launch)
    }
}

/// How a terminal session is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchMode {
    /// `ssh` runs directly in an app tab.
    #[default]
    Direct,
    /// The user's local shell runs in an app tab and starts `ssh`; it stays
    /// open after the connection ends.
    LocalShell,
    /// An external terminal program runs `ssh`.
    ExternalTerminal,
}

/// Additional settings of one host.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HostMeta {
    /// Group shown in the host list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Free-form tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Notes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// Pinned to the top of the list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub favorite: bool,
    /// Overrides [`Meta::launch`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<LaunchMode>,
    /// Keys unknown to this version.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// A set of port forwardings opened by one ssh process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TunnelProfile {
    /// Display name.
    pub name: String,
    /// Host alias from the ssh config.
    pub host: String,
    /// Start together with the app.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub autostart: bool,
    /// The forwardings.
    #[serde(default)]
    pub forwards: Vec<Forward>,
    /// Keys unknown to this version.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// One port forwarding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Forward {
    /// `-L`: listens locally, connects from the server.
    Local {
        /// Local bind address.
        #[serde(default = "loopback")]
        bind: String,
        /// Local port.
        port: u16,
        /// Target host as seen from the server.
        target_host: String,
        /// Target port.
        target_port: u16,
    },
    /// `-R`: listens on the server, connects from this machine.
    Remote {
        /// Bind address on the server.
        #[serde(default = "loopback")]
        bind: String,
        /// Port on the server.
        port: u16,
        /// Target host as seen from this machine.
        target_host: String,
        /// Target port.
        target_port: u16,
    },
    /// `-D`: local SOCKS proxy.
    Dynamic {
        /// Local bind address.
        #[serde(default = "loopback")]
        bind: String,
        /// Local port.
        port: u16,
    },
}

fn loopback() -> String {
    "127.0.0.1".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
version: 1
launch: local_shell
future_key: 7
hosts:
  web:
    group: Kunden
    tags: [prod]
    launch: direct
    color: red
tunnels:
  a1b2:
    name: Datenbank
    host: web
    autostart: true
    forwards:
      - { type: local, port: 5432, target_host: db, target_port: 5432 }
      - { type: dynamic, bind: 127.0.0.1, port: 1080 }
"#;

    #[test]
    fn round_trip_keeps_unknown_keys() {
        let meta = Meta::parse(SAMPLE).unwrap();
        assert_eq!(meta.extra["future_key"], Value::from(7));
        assert_eq!(meta.hosts["web"].extra["color"], Value::from("red"));
        assert_eq!(Meta::parse(&meta.to_yaml().unwrap()).unwrap(), meta);
    }

    #[test]
    fn launch_mode_falls_back_to_the_global_default() {
        let meta = Meta::parse(SAMPLE).unwrap();
        assert_eq!(meta.launch_mode("web"), LaunchMode::Direct);
        assert_eq!(meta.launch_mode("other"), LaunchMode::LocalShell);
    }

    #[test]
    fn bind_defaults_to_loopback() {
        let meta = Meta::parse(SAMPLE).unwrap();
        let Forward::Local { bind, .. } = &meta.tunnels["a1b2"].forwards[0] else {
            panic!("expected a local forward");
        };
        assert_eq!(bind, "127.0.0.1");
    }

    #[test]
    fn empty_file_is_default_and_newer_version_is_rejected() {
        assert_eq!(Meta::parse("\n").unwrap(), Meta::default());
        assert!(matches!(
            Meta::parse("version: 99"),
            Err(MetaError::TooNew(99))
        ));
    }
}
