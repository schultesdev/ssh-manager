//! Terminal tabs and the three launch modes.

use egui::Ui;
use sc_sshdir::meta::LaunchMode;
use sc_term::CommandSpec;

use crate::core::Core;

/// The page "Terminals".
#[derive(Default)]
pub struct TerminalsView {}

impl TerminalsView {
    /// Opens a session. Returns whether a tab was opened (not for an
    /// external terminal or after an error, which is reported here).
    pub fn connect(&mut self, _core: &mut Core, _alias: &str, _mode: Option<LaunchMode>) -> bool {
        false
    }

    /// Runs a command in a new tab; returns whether it started.
    pub fn run(&mut self, _core: &mut Core, _title: &str, _command: CommandSpec) -> bool {
        false
    }

    /// Whether the visible terminal has the keyboard focus.
    pub fn has_focus(&self) -> bool {
        false
    }

    /// Number of tabs whose program is still running.
    pub fn open_count(&self) -> usize {
        0
    }

    /// Draws the page.
    pub fn ui(&mut self, _core: &mut Core, _ui: &mut Ui) {}
}
