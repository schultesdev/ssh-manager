//! SSH-Connect desktop application.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use sc_app::gui::App;
use sc_app::paths::AppPaths;
use sc_app::{icon, logging};

/// SSH-Verbindungen, Schlüssel und Tunnel verwalten.
#[derive(Debug, Parser)]
#[command(name = "ssh-connect", version)]
struct Args {
    /// Statt ~/.ssh einen eigenen Ordner verwenden (zum Ausprobieren).
    #[arg(long, value_name = "ORDNER")]
    sandbox: Option<PathBuf>,
}

fn run() -> Result<(), String> {
    let args = Args::parse();
    let paths = match args.sandbox {
        Some(dir) => {
            std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
            let dir = std::path::absolute(&dir).map_err(|err| err.to_string())?;
            AppPaths::sandbox(dir)
        }
        None => AppPaths::discover().ok_or("Es wurde kein Benutzerordner gefunden.")?,
    };
    let _log = logging::init(&paths.log_dir());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|err| err.to_string())?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SSH-Connect")
            .with_app_id("ssh-connect")
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([760.0, 480.0])
            .with_icon(egui::IconData {
                rgba: icon::rgba(icon::SIZE),
                width: icon::SIZE,
                height: icon::SIZE,
            }),
        // Ctrl+C belongs to the terminal; see `sc_term::clipboard_hook`.
        clipboard_shortcuts: false,
        ..eframe::NativeOptions::default()
    };
    eframe::run_native(
        "ssh-connect",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(paths, &cc.egui_ctx, runtime, true)))),
    )
    .map_err(|err| err.to_string())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ssh-connect: {err}");
            ExitCode::FAILURE
        }
    }
}
