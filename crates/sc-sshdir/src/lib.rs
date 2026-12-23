//! Lossless ssh_config editing, app metadata, safe writes and keys in `~/.ssh`.
//!
//! - [`config`]: line-preserving `ssh_config` model and host resolution.
//! - [`meta`]: `ssh-connect.yaml`, the app's own synced settings.
//! - [`files`]: the only write path into `~/.ssh` (atomic, permissions,
//!   change detection, backups, locking).
//! - [`keys`]: listing, creating and re-encrypting private keys.

pub mod config;
pub mod files;
pub mod keys;
pub mod meta;
