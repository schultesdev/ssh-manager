//! Parts of the terminal page that need no GUI: command lines, shortcuts and
//! texts.

use std::path::{Path, PathBuf};

use egui::{Event, Key, Modifiers};
use sc_ssh::launch::LaunchCommand;
use sc_term::{CommandSpec, Status};

/// Smallest and largest font size of a terminal in points.
pub const FONT_SIZES: std::ops::RangeInclusive<f32> = 8.0..=32.0;

/// Change of the font size per zoom step.
const ZOOM_STEP: f32 = 1.0;

/// Longest tab title in characters.
const LABEL_MAX: usize = 22;

/// A command line for `sc_term`.
///
/// `sc_term` hands the arguments to the pseudo terminal, which quotes each of
/// them on Windows. That is wrong for `raw_args`, which only `cmd.exe` needs
/// (its own quoting rules), so such a command cannot be run in a tab there.
pub fn command_spec(
    launch: &LaunchCommand,
    cwd: Option<PathBuf>,
    windows: bool,
) -> Result<CommandSpec, String> {
    if windows && !launch.raw_args.is_empty() {
        return Err(
            "Die Eingabeaufforderung (cmd.exe) kann nicht im Tab laufen. \
             Bitte PowerShell installieren oder die Startart „Direkt“ wählen."
                .into(),
        );
    }
    let mut args = launch.args.clone();
    if !windows {
        args.extend(launch.raw_args.iter().cloned());
    }
    Ok(CommandSpec {
        program: launch.program.clone(),
        args,
        env: Vec::new(),
        cwd,
    })
}

/// Makes `ssh` read `file` instead of the default config: `-F <file>` goes in
/// front of the `--` that ends the options.
pub fn with_config_file(launch: &mut LaunchCommand, file: Option<&Path>) {
    let Some(file) = file else {
        return;
    };
    let at = launch.args.iter().position(|a| a == "--").unwrap_or(0);
    let option = ["-F".to_owned(), file.to_string_lossy().into_owned()];
    launch.args.splice(at..at, option);
}

/// Shortens `text` to `max` characters with an ellipsis.
pub fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", kept.trim_end())
}

/// The title on the tab: the alias of a host, otherwise the title the program
/// set, otherwise the fixed title.
pub fn tab_label(title: &str, host: Option<&str>, terminal_title: Option<&str>) -> String {
    let text = match (host, terminal_title.map(str::trim)) {
        (None, Some(set)) if !set.is_empty() => set,
        _ => title,
    };
    shorten(text, LABEL_MAX)
}

/// Text for the bar of an ended program.
pub fn exit_text(code: Option<i32>) -> String {
    match code {
        Some(code) => format!("Beendet mit Exit-Code {code}."),
        None => "Beendet (ohne Exit-Code, vermutlich durch ein Signal).".into(),
    }
}

/// Whether the program of a tab still runs.
pub fn is_running(status: Status) -> bool {
    status == Status::Running
}

/// Keyboard commands of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    /// A new tab for the same host.
    NewTab,
    /// Close the tab.
    CloseTab,
    /// The next tab.
    NextTab,
    /// The previous tab.
    PreviousTab,
    /// Larger font.
    ZoomIn,
    /// Smaller font.
    ZoomOut,
    /// Default font size.
    ZoomReset,
}

/// The command for a key press, or `None` if the key belongs to the shell.
///
/// Plain Ctrl combinations are the shell's (`Ctrl+T` transposes, `Ctrl+W`
/// deletes a word, `Ctrl+-` is undo), hence Ctrl+Shift for tabs and for
/// zooming out. Ctrl+Plus and Ctrl+0 send nothing to a shell and are free. On
/// macOS Cmd does the same without Shift.
pub fn shortcut_of(key: Key, m: Modifiers) -> Option<Shortcut> {
    let cmd = m.mac_cmd && !m.ctrl && !m.alt;
    let ctrl = m.ctrl && !m.alt && !m.mac_cmd;
    let ctrl_shift = ctrl && m.shift;
    match key {
        Key::T if ctrl_shift || cmd => Some(Shortcut::NewTab),
        Key::W if ctrl_shift || cmd => Some(Shortcut::CloseTab),
        Key::PageUp if ctrl && !m.shift => Some(Shortcut::PreviousTab),
        Key::PageDown if ctrl && !m.shift => Some(Shortcut::NextTab),
        Key::Plus | Key::Equals if ctrl || cmd => Some(Shortcut::ZoomIn),
        Key::Minus if ctrl_shift || cmd => Some(Shortcut::ZoomOut),
        Key::Num0 if ctrl || cmd => Some(Shortcut::ZoomReset),
        _ => None,
    }
}

/// Removes the key presses of shortcuts from `events` and returns them in
/// order, so that the terminal does not send them to the program.
pub fn take_shortcuts(events: &mut Vec<Event>) -> Vec<Shortcut> {
    let mut found = Vec::new();
    events.retain(|event| {
        let Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } = event
        else {
            return true;
        };
        match shortcut_of(*key, *modifiers) {
            Some(shortcut) => {
                found.push(shortcut);
                false
            }
            None => true,
        }
    });
    found
}

/// The font size after a zoom shortcut, kept within [`FONT_SIZES`].
pub fn zoomed(size: f32, default: f32, shortcut: Shortcut) -> f32 {
    let next = match shortcut {
        Shortcut::ZoomIn => size + ZOOM_STEP,
        Shortcut::ZoomOut => size - ZOOM_STEP,
        Shortcut::ZoomReset => default,
        _ => size,
    };
    next.clamp(*FONT_SIZES.start(), *FONT_SIZES.end())
}

/// The tab to show after moving `by` tabs from `current`, wrapping around.
pub fn step_tab(current: usize, count: usize, by: isize) -> usize {
    if count == 0 {
        return 0;
    }
    (current as isize + by).rem_euclid(count as isize) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(args: &[&str], raw: &[&str]) -> LaunchCommand {
        LaunchCommand {
            program: PathBuf::from("/bin/x"),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            raw_args: raw.iter().map(|a| (*a).to_owned()).collect(),
            new_console: false,
        }
    }

    #[test]
    fn arguments_are_passed_one_by_one() {
        let spec = command_spec(&launch(&["--", "web"], &[]), None, true).unwrap();
        assert_eq!(spec.args, ["--", "web"]);
        assert_eq!(spec.program, PathBuf::from("/bin/x"));
        assert!(spec.env.is_empty(), "sc-term sets TERM and COLORTERM");
    }

    #[test]
    fn raw_arguments_cannot_be_quoted_on_windows() {
        let cmd = launch(&["/S", "/K"], &["\"\"C:\\ssh.exe\" -- web\""]);
        assert!(command_spec(&cmd, None, true).is_err());
        let spec = command_spec(&cmd, Some(PathBuf::from("/home")), false).unwrap();
        assert_eq!(spec.args.len(), 3);
        assert_eq!(spec.cwd, Some(PathBuf::from("/home")));
    }

    #[test]
    fn config_file_goes_before_the_double_dash() {
        let mut cmd = launch(&["--", "web"], &[]);
        with_config_file(&mut cmd, None);
        assert_eq!(cmd.args, ["--", "web"]);
        with_config_file(&mut cmd, Some(Path::new("/s/config")));
        assert_eq!(cmd.args, ["-F", "/s/config", "--", "web"]);
    }

    #[test]
    fn labels() {
        assert_eq!(tab_label("web", Some("web"), Some("user@web: ~")), "web");
        assert_eq!(tab_label("Lokale Shell", None, None), "Lokale Shell");
        assert_eq!(tab_label("Lokale Shell", None, Some(" vim ")), "vim");
        assert_eq!(tab_label("Lokale Shell", None, Some("  ")), "Lokale Shell");
        let long = tab_label("x", None, Some("ein sehr langer Titel mit vielen Wörtern"));
        assert_eq!(long.chars().count(), LABEL_MAX);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn exit_texts() {
        assert!(exit_text(Some(255)).contains("255"));
        assert!(exit_text(None).contains("Signal"));
        assert!(is_running(Status::Running));
        assert!(!is_running(Status::Exited(Some(0))));
    }

    const CTRL: Modifiers = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    const CTRL_SHIFT: Modifiers = Modifiers {
        shift: true,
        ..CTRL
    };

    #[test]
    fn shell_keys_stay_with_the_shell() {
        for key in [Key::T, Key::W, Key::C, Key::R, Key::L] {
            assert_eq!(shortcut_of(key, CTRL), None, "{key:?}");
        }
        assert_eq!(shortcut_of(Key::Minus, CTRL), None, "Ctrl+- is undo");
        assert_eq!(shortcut_of(Key::T, Modifiers::NONE), None);
        let alt_gr = Modifiers {
            alt: true,
            ..CTRL_SHIFT
        };
        assert_eq!(shortcut_of(Key::T, alt_gr), None);
    }

    #[test]
    fn shortcuts() {
        assert_eq!(shortcut_of(Key::T, CTRL_SHIFT), Some(Shortcut::NewTab));
        assert_eq!(shortcut_of(Key::W, CTRL_SHIFT), Some(Shortcut::CloseTab));
        assert_eq!(shortcut_of(Key::PageUp, CTRL), Some(Shortcut::PreviousTab));
        assert_eq!(shortcut_of(Key::PageDown, CTRL), Some(Shortcut::NextTab));
        assert_eq!(shortcut_of(Key::PageDown, Modifiers::SHIFT), None);
        assert_eq!(shortcut_of(Key::Plus, CTRL_SHIFT), Some(Shortcut::ZoomIn));
        assert_eq!(shortcut_of(Key::Equals, CTRL), Some(Shortcut::ZoomIn));
        assert_eq!(shortcut_of(Key::Minus, CTRL_SHIFT), Some(Shortcut::ZoomOut));
        assert_eq!(shortcut_of(Key::Num0, CTRL), Some(Shortcut::ZoomReset));
        let cmd = Modifiers {
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        assert_eq!(shortcut_of(Key::T, cmd), Some(Shortcut::NewTab));
        assert_eq!(shortcut_of(Key::Minus, cmd), Some(Shortcut::ZoomOut));
    }

    #[test]
    fn taken_shortcuts_leave_other_events() {
        let key = |key, modifiers| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let mut events = vec![
            key(Key::A, Modifiers::NONE),
            key(Key::T, CTRL_SHIFT),
            Event::Text("x".into()),
            key(Key::T, CTRL),
        ];
        assert_eq!(take_shortcuts(&mut events), [Shortcut::NewTab]);
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn zoom_stays_in_range() {
        assert_eq!(zoomed(14.0, 14.0, Shortcut::ZoomIn), 15.0);
        assert_eq!(zoomed(32.0, 14.0, Shortcut::ZoomIn), 32.0);
        assert_eq!(zoomed(8.0, 14.0, Shortcut::ZoomOut), 8.0);
        assert_eq!(zoomed(20.0, 14.0, Shortcut::ZoomReset), 14.0);
        assert_eq!(zoomed(20.0, 14.0, Shortcut::NewTab), 20.0);
    }

    #[test]
    fn tabs_wrap_around() {
        assert_eq!(step_tab(0, 3, -1), 2);
        assert_eq!(step_tab(2, 3, 1), 0);
        assert_eq!(step_tab(1, 3, 1), 2);
        assert_eq!(step_tab(0, 0, 1), 0);
    }
}
