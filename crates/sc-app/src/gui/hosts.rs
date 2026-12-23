//! Host list and editor.

use egui::Ui;

use crate::core::Core;

/// The page "Verbindungen".
#[derive(Debug, Default)]
pub struct HostsView {}

impl HostsView {
    /// Draws the page.
    pub fn ui(&mut self, _core: &mut Core, _ui: &mut Ui) {}
}
