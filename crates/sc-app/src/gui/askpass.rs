//! Dialogs for questions asked by background `ssh` processes.

use sc_ssh::askpass::AskRequest;
use tokio::sync::mpsc;

use crate::core::Core;

/// Shows one question after the other.
pub struct AskpassDialogs {}

impl AskpassDialogs {
    /// `requests` is `None` if `ssh` is not available.
    pub fn new(_requests: Option<mpsc::Receiver<AskRequest>>) -> Self {
        Self {}
    }

    /// Collects questions; returns whether a new one needs the window shown.
    pub fn logic(&mut self, _core: &mut Core) -> bool {
        false
    }

    /// Draws the current dialog on top of every page.
    pub fn ui(&mut self, _core: &mut Core, _ctx: &egui::Context) {}
}
