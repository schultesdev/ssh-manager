//! Askpass program and tunnel supervisor started by ssh-connect.
//!
//! - `ssh-connect-helper "<prompt>"`: used as `SSH_ASKPASS` by ssh; forwards the
//!   prompt to the app and prints the answer. Exits non-zero if cancelled.
//! - `ssh-connect-helper --sc-supervise <program> <args...>` (Unix): runs the
//!   program and stops it when stdin closes or on SIGTERM.

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else {
        eprintln!("ssh-connect-helper: started by ssh-connect, not meant to be run by hand");
        return ExitCode::from(2);
    };
    #[cfg(unix)]
    if first == "--sc-supervise" {
        let argv: Vec<OsString> = args.collect();
        let code = sc_ssh::supervise::run(&argv);
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    askpass(&first)
}

fn askpass(prompt: &OsString) -> ExitCode {
    match sc_ssh::askpass::client_from_env(&prompt.to_string_lossy()) {
        Ok(Some(answer)) => {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{}", answer.as_str())
                .and_then(|()| out.flush())
                .is_ok()
            {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Ok(None) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("ssh-connect-helper: {err}");
            ExitCode::FAILURE
        }
    }
}
