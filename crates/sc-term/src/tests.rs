use egui::{Context, RawInput, Vec2, pos2};

use crate::terminal::program_arg;
use crate::{TermOptions, Terminal};

fn frame(ctx: &Context, term: &mut Terminal, size: Vec2) {
    let input = RawInput {
        screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), size)),
        ..RawInput::default()
    };
    let output = ctx.run_ui(input, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.allocate_ui(size, |ui| {
                term.ui(ui);
            });
        });
    });
    output.drop_without_applying_deltas();
}

#[test]
fn renders_wide_combining_and_styled_text() {
    let ctx = Context::default();
    let mut term = Terminal::detached(&ctx, &TermOptions::default());
    term.feed_text("plain \x1b[1;31mbold red\x1b[0m \x1b[7minverse\x1b[0m \x1b[4munder\x1b[0m\r\n");
    term.feed_text("wide: \u{4e2d}\u{6587}x e\u{301} \u{1f600} \x1b[38;2;10;20;30mtrue\x1b[0m\r\n");
    term.feed_text(
        "\x1b[38;5;200m256\x1b[0m \x1b[9mstrike\x1b[0m \x1b[2mdim\x1b[0m \x1b[3mital\x1b[0m\r\n",
    );
    for size in [vec2(800.0, 400.0), vec2(120.0, 60.0), vec2(2000.0, 1000.0)] {
        frame(&ctx, &mut term, size);
    }
    assert!(term.screen_text().contains("wide: \u{4e2d}\u{6587}x"));
}

fn vec2(x: f32, y: f32) -> Vec2 {
    egui::vec2(x, y)
}

#[test]
fn survives_zero_and_tiny_areas() {
    let ctx = Context::default();
    let mut term = Terminal::detached(&ctx, &TermOptions::default());
    term.feed_text("hello\r\n");
    for size in [
        vec2(0.0, 0.0),
        vec2(1.0, 1.0),
        vec2(0.0, 300.0),
        vec2(300.0, 0.0),
    ] {
        frame(&ctx, &mut term, size);
    }
    assert_eq!(term.screen_text().lines().next(), Some("hello"));
    frame(&ctx, &mut term, vec2(20.0, 20.0));
}

#[test]
fn scrollback_and_selection_are_drawn() {
    let ctx = Context::default();
    let mut term = Terminal::detached(&ctx, &TermOptions::default());
    for i in 0..100 {
        term.feed_text(&format!("line {i}\r\n"));
    }
    frame(&ctx, &mut term, vec2(600.0, 300.0));
    assert_eq!(term.selection_text(), None);
    frame(&ctx, &mut term, vec2(600.0, 300.0));
}

#[test]
fn quotes_program_on_windows_only() {
    let path = std::path::Path::new(r"C:\Program Files\OpenSSH\ssh.exe");
    assert_eq!(
        program_arg(path, true),
        r#""C:\Program Files\OpenSSH\ssh.exe""#
    );
    assert_eq!(
        program_arg(path, false),
        r"C:\Program Files\OpenSSH\ssh.exe"
    );
}

#[cfg(unix)]
mod pty {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::CommandSpec;
    use crate::Status;

    fn sh(script: &str) -> CommandSpec {
        CommandSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            ..CommandSpec::default()
        }
    }

    fn wait_exit(term: &Terminal) -> Status {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = term.status();
            if status != Status::Running || Instant::now() > deadline {
                return status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for(term: &Terminal, needle: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if term.screen_text().contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn output_exit_code_and_last_line() {
        let ctx = Context::default();
        let script =
            "echo hello; echo \"$TERM $COLORTERM\"; printf 'last line without newline'; exit 3";
        let mut term = Terminal::spawn(&ctx, sh(script), TermOptions::default()).unwrap();
        assert_eq!(wait_exit(&term), Status::Exited(Some(3)));
        let text = term.screen_text();
        assert!(text.contains("hello"), "{text}");
        assert!(text.contains("xterm-256color truecolor"), "{text}");
        assert!(text.ends_with("last line without newline"), "{text}");
        frame(&ctx, &mut term, vec2(800.0, 400.0));
    }

    #[test]
    fn exited_means_all_output_is_drained() {
        let ctx = Context::default();
        for _ in 0..20 {
            let script =
                "i=0; while [ $i -lt 3000 ]; do echo line$i; i=$((i+1)); done; printf END; exit 0";
            let term = Terminal::spawn(&ctx, sh(script), TermOptions::default()).unwrap();
            while term.status() == Status::Running {
                std::thread::yield_now();
            }
            assert_eq!(term.status(), Status::Exited(Some(0)));
            let text = term.screen_text();
            assert!(text.ends_with("END"), "{text}");
        }
    }

    #[test]
    fn input_reaches_the_child() {
        let ctx = Context::default();
        let mut term = Terminal::spawn(
            &ctx,
            sh("read x; echo got:$x; exit 0"),
            TermOptions::default(),
        )
        .unwrap();
        term.paste("abc\n");
        assert!(wait_for(&term, "got:abc"), "{}", term.screen_text());
        assert_eq!(wait_exit(&term), Status::Exited(Some(0)));
    }

    #[test]
    fn title_is_reported() {
        let ctx = Context::default();
        let term = Terminal::spawn(
            &ctx,
            sh("printf '\\033]0;my title\\007'; sleep 1"),
            TermOptions::default(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while term.title().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(term.title().as_deref(), Some("my title"));
    }

    #[test]
    fn resize_after_exit_does_not_kill_the_process() {
        let ctx = Context::default();
        let mut term = Terminal::spawn(&ctx, sh("exit 0"), TermOptions::default()).unwrap();
        assert_eq!(wait_exit(&term), Status::Exited(Some(0)));
        for size in [vec2(800.0, 400.0), vec2(300.0, 200.0), vec2(1000.0, 700.0)] {
            frame(&ctx, &mut term, size);
        }
    }

    #[test]
    fn missing_program_is_an_error() {
        let ctx = Context::default();
        let command = CommandSpec {
            program: "/nonexistent/program".into(),
            ..CommandSpec::default()
        };
        assert!(Terminal::spawn(&ctx, command, TermOptions::default()).is_err());
    }

    #[test]
    fn drop_does_not_wait_for_the_child() {
        let ctx = Context::default();
        let term =
            Terminal::spawn(&ctx, sh("trap '' HUP; sleep 3"), TermOptions::default()).unwrap();
        let start = Instant::now();
        drop(term);
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}

#[test]
fn layout_runs_split_at_wide_and_non_ascii_cells() {
    use crate::render::{TextRun, layout_row};
    let ctx = Context::default();
    let mut term = Terminal::detached(&ctx, &TermOptions::default());
    term.feed_text("ab \u{4e2d}cd\u{e4}e\x1b[31mf\x1b[0m");
    let palette = crate::Palette::default();
    let snap = term.snapshot(&palette);
    let (_, runs) = layout_row(snap.row(0), palette.background);
    let summary: Vec<(usize, &str)> = runs
        .iter()
        .map(|r: &TextRun| (r.col, r.text.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            (0, "ab"),
            (3, "\u{4e2d}"),
            (5, "cd"),
            (7, "\u{e4}"),
            (8, "e"),
            (9, "f")
        ]
    );
    assert_ne!(runs[5].color, runs[4].color);
}
