//! Terminal widget for egui on top of `alacritty_terminal`.
//!
//! The widget runs a given program in a pseudo terminal and knows nothing about ssh. Call
//! [`configure_egui`] once, and [`clipboard_hook`] from `App::raw_input_hook` when
//! `NativeOptions::clipboard_shortcuts` is `false`.

mod clipboard;
mod keys;
mod mouse;
mod render;
mod terminal;
#[cfg(test)]
mod tests;

pub use clipboard::{clipboard_hook, configure_egui};
pub use render::Palette;
pub use terminal::{CommandSpec, Error, Status, TermOptions, Terminal};
