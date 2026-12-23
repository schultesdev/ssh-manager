//! Translation of egui input events into terminal input. Pure, no egui context needed.

use egui::{Event, ImeEvent, Key, Modifiers};

/// Terminal modes that change how keys are encoded.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct InputMode {
    /// DECCKM: arrows, Home and End use `ESC O` instead of `ESC [`.
    pub app_cursor: bool,
}

/// What the terminal has to do for an input event.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Bytes for the child process.
    Bytes(Vec<u8>),
    /// Copy the selection to the clipboard.
    Copy,
    /// Ask the platform for the clipboard contents (answered by `Event::Paste`).
    RequestPaste,
    /// Text to paste.
    Paste(String),
    /// Scroll back one page (`true`) or forward (`false`).
    ScrollPage(bool),
    /// Current IME composition; empty when there is none.
    Preedit(String),
}

/// Result of [`encode`].
#[derive(Debug, Default)]
pub(crate) struct Encoded {
    /// Actions in event order.
    pub actions: Vec<Action>,
    /// Per input event: whether the terminal took it and egui must not see it.
    pub consumed: Vec<bool>,
}

/// Encodes one frame of events.
///
/// A key press that produces text (AltGr, macOS Option) arrives as a `Key` event followed by a
/// `Text` event. Only the text is sent then, except for Alt+letter on layouts where the text is
/// the plain letter, which becomes an ESC prefix.
pub(crate) fn encode(events: &[Event], mode: InputMode) -> Encoded {
    let mut out = Encoded {
        actions: Vec::new(),
        consumed: vec![false; events.len()],
    };
    for (i, event) in events.iter().enumerate() {
        if out.consumed[i] {
            continue;
        }
        match event {
            Event::Text(text) => {
                out.consumed[i] = true;
                if !text.is_empty() {
                    out.actions.push(Action::Bytes(text.clone().into_bytes()));
                }
            }
            Event::Ime(ImeEvent::Commit(text)) => {
                out.consumed[i] = true;
                out.actions.push(Action::Preedit(String::new()));
                if !text.is_empty() {
                    out.actions.push(Action::Bytes(text.clone().into_bytes()));
                }
            }
            Event::Ime(ImeEvent::Preedit { text, .. }) => {
                out.consumed[i] = true;
                out.actions.push(Action::Preedit(text.clone()));
            }
            Event::Paste(text) => {
                out.consumed[i] = true;
                out.actions.push(Action::Paste(text.clone()));
            }
            Event::Copy => {
                out.consumed[i] = true;
                out.actions.push(Action::Copy);
            }
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => key_press(events, i, *key, *modifiers, mode, &mut out),
            _ => {}
        }
    }
    out
}

fn key_press(
    events: &[Event],
    index: usize,
    key: Key,
    m: Modifiers,
    mode: InputMode,
    out: &mut Encoded,
) {
    if let Some(action) = shortcut(key, m) {
        out.consumed[index] = true;
        out.actions.push(action);
        return;
    }
    if m.mac_cmd {
        return;
    }
    if let Some(bytes) = named_key(key, m, mode) {
        out.consumed[index] = true;
        out.actions.push(Action::Bytes(bytes));
        return;
    }
    let Some(ch) = key_char(key) else {
        return;
    };
    if !m.ctrl && !m.alt {
        // The Text event of this press carries the character.
        out.consumed[index] = true;
        return;
    }
    let text_at = events
        .iter()
        .enumerate()
        .skip(index + 1)
        .find_map(|(j, e)| match e {
            Event::Text(t) if !out.consumed[j] => Some((j, t.as_str())),
            _ => None,
        });
    let bytes = if m.ctrl && m.alt {
        // AltGr on Windows is reported as Ctrl+Alt; the text wins.
        match (text_at, ctrl_byte(key)) {
            (Some(_), _) => None,
            (None, Some(byte)) => Some(vec![0x1b, byte]),
            (None, None) => return,
        }
    } else if m.ctrl {
        match ctrl_byte(key) {
            Some(byte) => Some(vec![byte]),
            None => return,
        }
    } else {
        match text_at {
            Some((j, text)) if is_plain(text, ch) => {
                out.consumed[j] = true;
                let mut bytes = vec![0x1b];
                bytes.extend_from_slice(text.as_bytes());
                Some(bytes)
            }
            Some(_) => None,
            None => {
                let ch = if m.shift { ch.to_ascii_uppercase() } else { ch };
                let mut bytes = vec![0x1b];
                bytes.extend_from_slice(ch.to_string().as_bytes());
                Some(bytes)
            }
        }
    };
    out.consumed[index] = true;
    if let Some(bytes) = bytes {
        out.actions.push(Action::Bytes(bytes));
    }
}

fn is_plain(text: &str, ch: char) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.eq_ignore_ascii_case(&ch)) && chars.next().is_none()
}

/// Copy, paste and page scrolling shortcuts of the terminal itself.
fn shortcut(key: Key, m: Modifiers) -> Option<Action> {
    let cmd_only = m.mac_cmd && !m.ctrl && !m.alt && !m.shift;
    let ctrl_shift = m.ctrl && m.shift && !m.alt && !m.mac_cmd;
    match key {
        Key::C if cmd_only || ctrl_shift => Some(Action::Copy),
        Key::V if cmd_only || ctrl_shift => Some(Action::RequestPaste),
        Key::Insert if m.shift && !m.ctrl && !m.alt && !m.mac_cmd => Some(Action::RequestPaste),
        Key::PageUp if m.shift && !m.ctrl && !m.alt && !m.mac_cmd => Some(Action::ScrollPage(true)),
        Key::PageDown if m.shift && !m.ctrl && !m.alt && !m.mac_cmd => {
            Some(Action::ScrollPage(false))
        }
        _ => None,
    }
}

/// xterm modifier parameter: 1 plus shift 1, alt 2, ctrl 4.
fn modifier_param(m: Modifiers) -> u8 {
    1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl)
}

fn csi_key(param: u8, final_byte: u8, app_cursor: bool) -> Vec<u8> {
    match (param, app_cursor) {
        (1, true) => vec![0x1b, b'O', final_byte],
        (1, false) => vec![0x1b, b'[', final_byte],
        _ => format!("\x1b[1;{param}{}", final_byte as char).into_bytes(),
    }
}

fn csi_tilde(param: u8, code: u8) -> Vec<u8> {
    if param == 1 {
        format!("\x1b[{code}~").into_bytes()
    } else {
        format!("\x1b[{code};{param}~").into_bytes()
    }
}

fn with_alt(m: Modifiers, mut bytes: Vec<u8>) -> Vec<u8> {
    if m.alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

/// Keys that do not produce text. `None` for everything else, and for keys left to the app.
fn named_key(key: Key, m: Modifiers, mode: InputMode) -> Option<Vec<u8>> {
    let param = modifier_param(m);
    let app = mode.app_cursor;
    Some(match key {
        Key::ArrowUp => csi_key(param, b'A', app),
        Key::ArrowDown => csi_key(param, b'B', app),
        Key::ArrowRight => csi_key(param, b'C', app),
        Key::ArrowLeft => csi_key(param, b'D', app),
        Key::Home => csi_key(param, b'H', app),
        Key::End => csi_key(param, b'F', app),
        Key::Insert => csi_tilde(param, 2),
        Key::Delete => csi_tilde(param, 3),
        Key::PageUp => csi_tilde(param, 5),
        Key::PageDown => csi_tilde(param, 6),
        Key::F1 => csi_key(param, b'P', true),
        Key::F2 => csi_key(param, b'Q', true),
        Key::F3 => csi_key(param, b'R', true),
        Key::F4 => csi_key(param, b'S', true),
        Key::F5 => csi_tilde(param, 15),
        Key::F6 => csi_tilde(param, 17),
        Key::F7 => csi_tilde(param, 18),
        Key::F8 => csi_tilde(param, 19),
        Key::F9 => csi_tilde(param, 20),
        Key::F10 => csi_tilde(param, 21),
        Key::F11 => csi_tilde(param, 23),
        Key::F12 => csi_tilde(param, 24),
        Key::Enter => with_alt(m, vec![b'\r']),
        Key::Escape => with_alt(m, vec![0x1b]),
        Key::Backspace => with_alt(m, vec![if m.ctrl { 0x08 } else { 0x7f }]),
        Key::Tab if m.ctrl => return None,
        Key::Tab if m.shift => vec![0x1b, b'[', b'Z'],
        Key::Tab => with_alt(m, vec![b'\t']),
        _ => return None,
    })
}

/// The character a key types without modifiers, for keys that produce text.
fn key_char(key: Key) -> Option<char> {
    Some(match key {
        Key::Space => ' ',
        Key::Colon => ':',
        Key::Comma => ',',
        Key::Backslash => '\\',
        Key::Slash => '/',
        Key::Pipe => '|',
        Key::Questionmark => '?',
        Key::Exclamationmark => '!',
        Key::OpenBracket => '[',
        Key::CloseBracket => ']',
        Key::OpenCurlyBracket => '{',
        Key::CloseCurlyBracket => '}',
        Key::Backtick => '`',
        Key::Minus => '-',
        Key::Period => '.',
        Key::Plus => '+',
        Key::Equals => '=',
        Key::Semicolon => ';',
        Key::Quote => '\'',
        Key::Num0 => '0',
        Key::Num1 => '1',
        Key::Num2 => '2',
        Key::Num3 => '3',
        Key::Num4 => '4',
        Key::Num5 => '5',
        Key::Num6 => '6',
        Key::Num7 => '7',
        Key::Num8 => '8',
        Key::Num9 => '9',
        other => return letter(other),
    })
}

fn letter(key: Key) -> Option<char> {
    let name = key.name();
    let mut chars = name.chars();
    let c = chars.next()?;
    (chars.next().is_none() && c.is_ascii_uppercase()).then(|| c.to_ascii_lowercase())
}

/// The control character for Ctrl plus a key.
fn ctrl_byte(key: Key) -> Option<u8> {
    match key {
        Key::Space => Some(0),
        Key::OpenBracket => Some(27),
        Key::Backslash => Some(28),
        Key::CloseBracket => Some(29),
        Key::Slash | Key::Minus => Some(31),
        other => letter(other).map(|c| c as u8 - b'a' + 1),
    }
}

/// Bytes for pasting `text`.
pub(crate) fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    const END: &str = "\x1b[201~";
    if !bracketed {
        return text.replace("\r\n", "\r").replace('\n', "\r").into_bytes();
    }
    let mut text = text.to_owned();
    while text.contains(END) {
        text = text.replace(END, "");
    }
    format!("\x1b[200~{text}{END}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers::NONE;

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn mods(shift: bool, alt: bool, ctrl: bool) -> Modifiers {
        Modifiers {
            shift,
            alt,
            ctrl,
            command: ctrl,
            ..Modifiers::NONE
        }
    }

    fn bytes(events: &[Event]) -> Vec<u8> {
        bytes_mode(events, InputMode::default())
    }

    fn bytes_mode(events: &[Event], mode: InputMode) -> Vec<u8> {
        encode(events, mode)
            .actions
            .into_iter()
            .flat_map(|a| match a {
                Action::Bytes(b) => b,
                _ => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn control_letters() {
        let ctrl = mods(false, false, true);
        assert_eq!(bytes(&[key(Key::C, ctrl)]), [3]);
        assert_eq!(bytes(&[key(Key::V, ctrl)]), [22]);
        assert_eq!(bytes(&[key(Key::X, ctrl)]), [24]);
        assert_eq!(bytes(&[key(Key::A, ctrl)]), [1]);
        assert_eq!(bytes(&[key(Key::Z, ctrl)]), [26]);
        assert_eq!(bytes(&[key(Key::Space, ctrl)]), [0]);
        assert_eq!(bytes(&[key(Key::OpenBracket, ctrl)]), [27]);
        assert_eq!(bytes(&[key(Key::Backslash, ctrl)]), [28]);
        assert_eq!(bytes(&[key(Key::CloseBracket, ctrl)]), [29]);
        assert_eq!(bytes(&[key(Key::Num1, ctrl)]), []);
    }

    #[test]
    fn copy_and_paste_shortcuts() {
        let ctrl_shift = mods(true, false, true);
        let enc = encode(&[key(Key::C, ctrl_shift)], InputMode::default());
        assert_eq!(enc.actions, [Action::Copy]);
        assert_eq!(enc.consumed, [true]);
        let cmd = Modifiers {
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            encode(&[key(Key::C, cmd)], InputMode::default()).actions,
            [Action::Copy]
        );
        assert_eq!(
            encode(&[key(Key::V, cmd)], InputMode::default()).actions,
            [Action::RequestPaste]
        );
        assert_eq!(
            encode(&[key(Key::V, ctrl_shift)], InputMode::default()).actions,
            [Action::RequestPaste]
        );
        let shift = mods(true, false, false);
        assert_eq!(
            encode(&[key(Key::Insert, shift)], InputMode::default()).actions,
            [Action::RequestPaste]
        );
        assert_eq!(
            encode(&[key(Key::PageUp, shift)], InputMode::default()).actions,
            [Action::ScrollPage(true)]
        );
    }

    #[test]
    fn other_command_shortcuts_stay_with_the_app() {
        let cmd = Modifiers {
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        let enc = encode(&[key(Key::T, cmd)], InputMode::default());
        assert!(enc.actions.is_empty());
        assert_eq!(enc.consumed, [false]);
        let enc = encode(
            &[key(Key::Tab, mods(false, false, true))],
            InputMode::default(),
        );
        assert_eq!(enc.consumed, [false]);
    }

    #[test]
    fn alt_prefix() {
        let alt = mods(false, true, false);
        let events = [key(Key::B, alt), Event::Text("b".into())];
        let enc = encode(&events, InputMode::default());
        assert_eq!(enc.actions, [Action::Bytes(vec![0x1b, b'b'])]);
        assert_eq!(enc.consumed, [true, true]);
        assert_eq!(bytes(&[key(Key::B, alt)]), [0x1b, b'b']);
        assert_eq!(bytes(&[key(Key::Enter, alt)]), [0x1b, b'\r']);
        assert_eq!(bytes(&[key(Key::Backspace, alt)]), [0x1b, 0x7f]);
    }

    #[test]
    fn text_wins_over_key_for_altgr_and_option() {
        // Windows AltGr: Ctrl+Alt, text "@".
        let altgr = mods(false, true, true);
        let events = [key(Key::Q, altgr), Event::Text("@".into())];
        assert_eq!(bytes(&events), b"@");
        // macOS Option+L: Alt, text "@".
        let option = mods(false, true, false);
        let events = [key(Key::L, option), Event::Text("@".into())];
        assert_eq!(bytes(&events), b"@");
        // Linux AltGr: no modifiers.
        let events = [key(Key::Q, NONE), Event::Text("@".into())];
        assert_eq!(bytes(&events), b"@");
        let events = [key(Key::Num7, altgr), Event::Text("{".into())];
        assert_eq!(bytes(&events), b"{");
    }

    #[test]
    fn plain_text_is_sent_once() {
        let events = [key(Key::A, NONE), Event::Text("a".into())];
        assert_eq!(bytes(&events), b"a");
        let events = [Event::Text("äö€".into())];
        assert_eq!(bytes(&events), "äö€".as_bytes());
    }

    #[test]
    fn cursor_keys() {
        let app = InputMode { app_cursor: true };
        assert_eq!(bytes(&[key(Key::ArrowUp, NONE)]), b"\x1b[A");
        assert_eq!(bytes_mode(&[key(Key::ArrowUp, NONE)], app), b"\x1bOA");
        assert_eq!(bytes(&[key(Key::Home, NONE)]), b"\x1b[H");
        assert_eq!(bytes_mode(&[key(Key::End, NONE)], app), b"\x1bOF");
        assert_eq!(
            bytes_mode(&[key(Key::ArrowRight, mods(false, false, true))], app),
            b"\x1b[1;5C"
        );
        assert_eq!(
            bytes(&[key(Key::ArrowLeft, mods(true, true, false))]),
            b"\x1b[1;4D"
        );
        assert_eq!(bytes(&[key(Key::Delete, NONE)]), b"\x1b[3~");
        assert_eq!(
            bytes(&[key(Key::PageDown, mods(false, false, true))]),
            b"\x1b[6;5~"
        );
        assert_eq!(bytes(&[key(Key::Insert, NONE)]), b"\x1b[2~");
    }

    #[test]
    fn function_keys() {
        assert_eq!(bytes(&[key(Key::F1, NONE)]), b"\x1bOP");
        assert_eq!(bytes(&[key(Key::F4, NONE)]), b"\x1bOS");
        assert_eq!(bytes(&[key(Key::F5, NONE)]), b"\x1b[15~");
        assert_eq!(bytes(&[key(Key::F10, NONE)]), b"\x1b[21~");
        assert_eq!(bytes(&[key(Key::F12, NONE)]), b"\x1b[24~");
        assert_eq!(
            bytes(&[key(Key::F2, mods(true, false, false))]),
            b"\x1b[1;2Q"
        );
        assert_eq!(
            bytes(&[key(Key::F5, mods(false, false, true))]),
            b"\x1b[15;5~"
        );
    }

    #[test]
    fn editing_keys() {
        assert_eq!(bytes(&[key(Key::Backspace, NONE)]), [0x7f]);
        assert_eq!(bytes(&[key(Key::Enter, NONE)]), b"\r");
        assert_eq!(bytes(&[key(Key::Escape, NONE)]), [0x1b]);
        assert_eq!(bytes(&[key(Key::Tab, NONE)]), b"\t");
        assert_eq!(bytes(&[key(Key::Tab, mods(true, false, false))]), b"\x1b[Z");
    }

    #[test]
    fn ime() {
        let events = [
            Event::Ime(ImeEvent::Preedit {
                text: "に".into(),
                active_range_chars: None,
            }),
            Event::Ime(ImeEvent::Commit("日本".into())),
        ];
        let enc = encode(&events, InputMode::default());
        assert_eq!(
            enc.actions,
            [
                Action::Preedit("に".into()),
                Action::Preedit(String::new()),
                Action::Bytes("日本".as_bytes().to_vec()),
            ]
        );
    }

    #[test]
    fn release_events_are_left_alone() {
        let release = Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: NONE,
        };
        assert_eq!(encode(&[release], InputMode::default()).consumed, [false]);
    }

    #[test]
    fn paste() {
        assert_eq!(paste_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(paste_bytes("hi", true), b"\x1b[200~hi\x1b[201~");
        assert_eq!(
            paste_bytes("x\x1b[201~y", true),
            b"\x1b[200~xy\x1b[201~".to_vec()
        );
        assert_eq!(
            paste_bytes("x\x1b[2\x1b[201~01~y", true),
            b"\x1b[200~xy\x1b[201~".to_vec()
        );
    }
}
