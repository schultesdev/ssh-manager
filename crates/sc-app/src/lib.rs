//! SSH-Connect desktop application: GUI, background tasks, sync wiring.
//!
//! - [`paths`], [`settings`]: machine-specific locations and settings.
//! - [`store`]: everything the GUI knows about `~/.ssh`, and its only write path.
//! - [`cloud`]: accounts and the system keyring.
//! - [`core`]: what every view gets: store, settings, tasks, toasts, actions.
//! - [`gui`]: the window and its views.
//! - [`autostart`]: start with the system.

pub mod autostart;
pub mod cloud;
pub mod core;
pub mod gui;
pub mod icon;
pub mod logging;
pub mod messages;
pub mod paths;
pub mod settings;
pub mod store;
pub mod task;
