//! Tray icon with status tooltip and a small menu.

/// What a click in the tray asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Show and focus the window.
    Show,
    /// Quit the app.
    Quit,
}

/// What the tooltip summarizes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrayStatus {
    /// Running terminals.
    pub terminals: usize,
    /// Active tunnels.
    pub tunnels: usize,
    /// Sync status.
    pub sync: Option<String>,
}

/// The tray icon; it disappears when dropped.
pub struct Tray {}

impl Tray {
    /// Builds the icon; `None` if the desktop has no tray.
    pub fn new(_ctx: &egui::Context) -> Option<Self> {
        None
    }

    /// Updates the tooltip.
    pub fn set_status(&mut self, _status: &TrayStatus) {}

    /// Takes the clicks since the last call.
    pub fn poll(&mut self) -> Vec<TrayAction> {
        Vec::new()
    }
}
