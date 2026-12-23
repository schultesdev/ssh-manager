//! Opens the user's shell in a window. Manual test for keyboard input (AltGr, Option, dead keys),
//! IME, selection and clipboard: `cargo run -p sc-term --example shell`.

use std::path::PathBuf;

use sc_term::{CommandSpec, Status, TermOptions, Terminal, clipboard_hook, configure_egui};

struct App {
    terminal: Terminal,
    focused: bool,
}

fn shell() -> PathBuf {
    let var = if cfg!(windows) { "COMSPEC" } else { "SHELL" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(if cfg!(windows) {
            r"C:\Windows\System32\cmd.exe"
        } else {
            "/bin/sh"
        })
    })
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        clipboard_hook(raw_input, self.focused, ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Status::Exited(code) = self.terminal.status() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            eprintln!("shell exited: {code:?}");
        }
        if let Some(title) = self.terminal.title() {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                self.terminal.ui(ui);
            });
        self.focused = self.terminal.has_focus();
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        clipboard_shortcuts: false,
        ..eframe::NativeOptions::default()
    };
    eframe::run_native(
        "sc-term shell",
        options,
        Box::new(|cc| {
            configure_egui(&cc.egui_ctx);
            let command = CommandSpec {
                program: shell(),
                ..CommandSpec::default()
            };
            let mut terminal = Terminal::spawn(&cc.egui_ctx, command, TermOptions::default())?;
            terminal.request_focus();
            Ok(Box::new(App {
                terminal,
                focused: true,
            }))
        }),
    )
}
