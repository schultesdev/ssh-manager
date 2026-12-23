//! Unix supervisor run by `ssh-connect-helper --sc-supervise`.
//!
//! It starts a program in its own process group and stops that group when its
//! stdin reaches end-of-file or it receives SIGTERM/SIGINT/SIGHUP. The app
//! keeps the write end of the stdin pipe, so the group is stopped even if
//! the app is killed with SIGKILL.

use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, ExitStatus};
use std::sync::mpsc;
use std::time::Duration;

use nix::sys::signal::{SigSet, Signal, killpg};
use nix::unistd::Pid;

/// Time between SIGTERM and SIGKILL.
pub const GRACE: Duration = Duration::from_secs(3);

enum Event {
    Stop,
    Exited(std::io::Result<ExitStatus>),
}

/// Runs `argv` supervised and returns the exit code for the helper process.
///
/// Stdin of this process is the stop signal; the child gets no stdin and
/// inherits stdout and stderr.
pub fn run(argv: &[std::ffi::OsString]) -> i32 {
    let Some((program, args)) = argv.split_first() else {
        eprintln!("ssh-connect-helper: nothing to supervise");
        return 2;
    };
    let mut command = Command::new(program);
    command.args(args).stdin(std::process::Stdio::null());
    // Block the signals before any thread exists so that all inherit the mask.
    let mut signals = SigSet::empty();
    for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        signals.add(signal);
    }
    if let Err(err) = signals.thread_block() {
        eprintln!("ssh-connect-helper: cannot block signals: {err}");
        return 2;
    }
    supervise(command, std::io::stdin(), Some(signals), GRACE)
}

/// Waits for the exit of the program; further stop requests (a signal and
/// the closed pipe often come together) do not cut the grace time short.
fn wait_for_exit(
    inbox: &mpsc::Receiver<Event>,
    grace: Duration,
) -> Option<std::io::Result<ExitStatus>> {
    let deadline = std::time::Instant::now() + grace;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match inbox.recv_timeout(left) {
            Ok(Event::Exited(status)) => return Some(status),
            Ok(Event::Stop) => {}
            Err(_) => return None,
        }
    }
}

/// Core of [`run`]: `stop` ends on EOF, `signals` (already blocked) are
/// waited for in a thread.
pub(crate) fn supervise(
    mut command: Command,
    mut stop: impl Read + Send + 'static,
    signals: Option<SigSet>,
    grace: Duration,
) -> i32 {
    let (events, inbox) = mpsc::channel();
    // std does not reset the signal mask for the child, so spawn from a thread
    // that unblocks the signals first; the child then keeps default handling.
    let spawned = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                if let Some(signals) = &signals {
                    let _ = signals.thread_unblock();
                }
                command.process_group(0).spawn()
            })
            .join()
    });
    let mut child = match spawned {
        Ok(Ok(child)) => child,
        Ok(Err(err)) => {
            eprintln!(
                "ssh-connect-helper: cannot start {:?}: {err}",
                command.get_program()
            );
            return 127;
        }
        Err(_) => return 127,
    };
    let group = Pid::from_raw(child.id() as i32);

    let tx = events.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        while matches!(stop.read(&mut buf), Ok(n) if n > 0) {}
        let _ = tx.send(Event::Stop);
    });
    if let Some(signals) = signals {
        let tx = events.clone();
        std::thread::spawn(move || {
            if signals.wait().is_ok() {
                let _ = tx.send(Event::Stop);
            }
        });
    }
    std::thread::spawn(move || {
        let _ = events.send(Event::Exited(child.wait()));
    });

    let status = loop {
        match inbox.recv() {
            Ok(Event::Exited(status)) => break status,
            Ok(Event::Stop) => {
                let _ = killpg(group, Signal::SIGTERM);
                match wait_for_exit(&inbox, grace) {
                    Some(status) => break status,
                    None => {
                        let _ = killpg(group, Signal::SIGKILL);
                    }
                }
            }
            Err(_) => return 1,
        }
    };
    // Whatever the program left behind in its group (a ProxyCommand).
    let _ = killpg(group, Signal::SIGKILL);
    match status {
        Ok(status) => status
            .code()
            .or_else(|| status.signal().map(|s| 128 + s))
            .unwrap_or(1),
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::PipeWriter;
    use std::time::Instant;

    fn pipe() -> (std::io::PipeReader, PipeWriter) {
        std::io::pipe().unwrap()
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn exit_code_of_the_child_is_returned() {
        let (reader, _writer) = pipe();
        assert_eq!(supervise(sh("exit 7"), reader, None, GRACE), 7);
    }

    #[test]
    fn closing_the_pipe_terminates_the_group() {
        let (reader, writer) = pipe();
        let start = Instant::now();
        let handle = std::thread::spawn(move || supervise(sh("sleep 30"), reader, None, GRACE));
        std::thread::sleep(Duration::from_millis(200));
        drop(writer);
        assert_eq!(handle.join().unwrap(), 128 + 15);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn stubborn_child_is_killed_after_the_grace_time() {
        let (reader, writer) = pipe();
        let handle = std::thread::spawn(move || {
            supervise(
                sh("trap '' TERM; sleep 30; sleep 30"),
                reader,
                None,
                Duration::from_millis(300),
            )
        });
        // The shell must have run `trap` before the stop request arrives.
        std::thread::sleep(Duration::from_millis(800));
        drop(writer);
        assert_eq!(handle.join().unwrap(), 128 + 9);
    }

    #[test]
    fn a_second_stop_request_does_not_cut_the_grace_time_short() {
        let (tx, rx) = mpsc::channel();
        tx.send(Event::Stop).unwrap();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = tx.send(Event::Exited(Ok(ExitStatus::from_raw(0))));
        });
        assert!(wait_for_exit(&rx, Duration::from_secs(5)).is_some());
        sender.join().unwrap();
        let (_tx, rx) = mpsc::channel::<Event>();
        assert!(wait_for_exit(&rx, Duration::from_millis(50)).is_none());
    }

    #[test]
    fn missing_program_fails_cleanly() {
        let (reader, _writer) = pipe();
        let cmd = Command::new("/nonexistent/ssh");
        assert_eq!(supervise(cmd, reader, None, GRACE), 127);
        assert_eq!(run(&[]), 2);
    }
}
