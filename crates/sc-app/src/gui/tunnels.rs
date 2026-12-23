//! Tunnel profiles: editor, start/stop, status.

use egui::Ui;
use sc_sshdir::meta::Forward;

use crate::core::Core;

/// The page "Tunnel".
pub struct TunnelsView {}

impl TunnelsView {
    /// Creates the tunnel manager and starts the autostart profiles.
    pub fn new(_core: &mut Core) -> Self {
        Self {}
    }

    /// Collects tunnel events; also runs while the window is hidden.
    pub fn logic(&mut self, _core: &mut Core) {}

    /// Shows the editor for a new profile.
    pub fn edit_new(&mut self, _host: &str, _forwards: Vec<Forward>) {}

    /// Number of tunnels that are up or connecting.
    pub fn active_count(&self) -> usize {
        0
    }

    /// Draws the page.
    pub fn ui(&mut self, _core: &mut Core, _ui: &mut Ui) {}

    /// Stops all tunnels.
    pub async fn shutdown(&mut self) {}
}
