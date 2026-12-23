//! Log files (one per day) in the app data directory. `RUST_LOG` overrides
//! the level. Secrets must never be logged.

use std::path::Path;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

/// Starts logging; keep the guard alive until the process ends.
pub fn init(log_dir: &Path) -> Option<WorkerGuard> {
    // Creates the data directory too, which must be private from the start.
    sc_sshdir::files::ensure_dir(log_dir).ok()?;
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("ssh-connect")
        .filename_suffix("log")
        .max_log_files(14)
        .build(log_dir)
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("warn,wgpu_hal=off,sc_app=info,sc_ssh=info,sc_sync=info")
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .try_init()
        .ok()?;
    Some(guard)
}
