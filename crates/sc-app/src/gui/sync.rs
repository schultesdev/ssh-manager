//! Cloud sync: account, status, conflicts, further machines.

use egui::Ui;

use crate::core::Core;

/// The page "Sync".
pub struct SyncView {}

impl SyncView {
    /// Starts the sync if it is set up and enabled.
    pub fn new(_core: &mut Core) -> Self {
        Self {}
    }

    /// Collects sync events; also runs while the window is hidden.
    pub fn logic(&mut self, _core: &mut Core) {}

    /// Asks for a sync round soon (local files changed).
    pub fn sync_now(&mut self, _core: &mut Core) {}

    /// Number of things that wait for the user (conflicts, approvals).
    pub fn attention_count(&self) -> usize {
        0
    }

    /// Short status for the tray, `None` if the sync is not set up.
    pub fn status_text(&self) -> Option<String> {
        None
    }

    /// Draws the page.
    pub fn ui(&mut self, _core: &mut Core, ui: &mut Ui) {
        ui.label("Der Sync ist noch nicht eingerichtet.");
    }

    /// Stops the sync, letting a running round finish writing.
    pub async fn shutdown(&mut self) {}
}
