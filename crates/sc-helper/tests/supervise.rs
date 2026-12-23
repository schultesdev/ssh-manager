//! The supervisor mode of the real helper binary (Unix).
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const HELPER: &str = env!("CARGO_BIN_EXE_ssh-connect-helper");

fn start(program: &[&str]) -> std::process::Child {
    Command::new(HELPER)
        .arg("--sc-supervise")
        .args(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

fn process_exists(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[test]
fn closing_stdin_stops_the_program_and_returns_its_code() {
    let mut helper = start(&["sleep", "60"]);
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    drop(helper.stdin.take());
    let status = helper.wait().unwrap();
    assert_eq!(status.code(), Some(128 + 15));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn sigterm_stops_the_program() {
    let mut helper = start(&["sleep", "60"]);
    std::thread::sleep(Duration::from_millis(300));
    Command::new("kill")
        .args(["-TERM", &helper.id().to_string()])
        .status()
        .unwrap();
    let status = helper.wait().unwrap();
    assert_eq!(
        status.code(),
        Some(128 + 15),
        "{status:?} {:?}",
        status.signal()
    );
}

#[test]
fn the_program_does_not_survive_a_killed_helper_parent() {
    // sh plays the app: it starts the helper, prints the pid of `sleep` and
    // is then killed. The helper must notice the closed pipe.
    // Background jobs get /dev/null as stdin, in dash even with `<&0`; hence
    // the detour over descriptor 3.
    let script = format!(
        "exec 3<&0; {HELPER} --sc-supervise sh -c 'echo $$; exec sleep 60' <&3 3<&- & wait"
    );
    let mut app = Command::new("sh")
        .args(["-c", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(app.stdout.take().unwrap()),
        &mut line,
    )
    .unwrap();
    let pid = line.trim().to_owned();
    assert!(!pid.is_empty(), "the helper ended early");
    assert!(process_exists(&pid));
    drop(app.stdin.take());
    let mut gone = false;
    for _ in 0..100 {
        gone = !process_exists(&pid);
        if gone {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    app.wait().unwrap();
    assert!(gone, "sleep {pid} survived");
}

#[test]
fn askpass_without_environment_fails() {
    let out = Command::new(HELPER)
        .arg("Password: ")
        .env_remove("SC_ASKPASS_ENDPOINT")
        .env_remove("SC_ASKPASS_TOKEN")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}
