//! Key management.

use egui::Ui;

use crate::core::Core;

/// The page "Schlüssel".
#[derive(Default)]
pub struct KeysView {}

impl KeysView {
    /// Draws the page.
    pub fn ui(&mut self, _core: &mut Core, _ui: &mut Ui) {}
}
