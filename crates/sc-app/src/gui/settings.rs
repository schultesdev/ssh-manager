//! Settings of this machine and the global launch mode.

use egui::Ui;

use crate::core::Core;

/// The page "Einstellungen".
#[derive(Default)]
pub struct SettingsView {}

impl SettingsView {
    /// Draws the page.
    pub fn ui(&mut self, _core: &mut Core, _ui: &mut Ui) {}
}
