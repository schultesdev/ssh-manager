//! Clipboard shortcuts for apps that run with `NativeOptions::clipboard_shortcuts = false`, and
//! egui options that clash with a terminal.

use egui::{Context, Event, Key, Modifiers, RawInput, ViewportCommand};

/// A clipboard operation triggered by a platform shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clip {
    Cut,
    Copy,
    Paste,
}

/// Same shortcuts as the private `is_cut_command`, `is_copy_command` and `is_paste_command` of
/// `egui-winit`.
fn clip_command(m: Modifiers, key: Key, windows: bool) -> Option<Clip> {
    if key == Key::Cut
        || (m.command_only() && key == Key::X)
        || (windows && m.shift && key == Key::Delete)
    {
        Some(Clip::Cut)
    } else if key == Key::Copy
        || (m.command_only() && key == Key::C)
        || (windows && m.ctrl && key == Key::Insert)
    {
        Some(Clip::Copy)
    } else if key == Key::Paste
        || (m.command_only() && key == Key::V)
        || (windows && m.shift && key == Key::Insert)
    {
        Some(Clip::Paste)
    } else {
        None
    }
}

/// Call from `App::raw_input_hook` when `NativeOptions::clipboard_shortcuts` is `false`.
///
/// While a terminal has focus the keys stay untouched for it. Otherwise the platform shortcuts
/// become `Cut`/`Copy` events, or a paste request that egui answers with a `Paste` event, so
/// ordinary text fields keep working.
pub fn clipboard_hook(raw_input: &mut RawInput, terminal_focused: bool, ctx: &Context) {
    if terminal_focused {
        return;
    }
    raw_input.events = std::mem::take(&mut raw_input.events)
        .into_iter()
        .filter_map(|event| {
            let Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = &event
            else {
                return Some(event);
            };
            match clip_command(*modifiers, *key, cfg!(target_os = "windows")) {
                Some(Clip::Cut) => Some(Event::Cut),
                Some(Clip::Copy) => Some(Event::Copy),
                Some(Clip::Paste) => {
                    ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
                    None
                }
                None => Some(event),
            }
        })
        .collect();
}

/// Disables egui shortcuts a terminal needs for itself: the quit shortcut (Ctrl+Q) and zooming
/// with Ctrl and plus/minus.
pub fn configure_egui(ctx: &Context) {
    ctx.options_mut(|options| {
        options.quit_shortcuts.clear();
        options.zoom_with_keyboard = false;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctrl() -> Modifiers {
        Modifiers {
            ctrl: true,
            command: true,
            ..Modifiers::NONE
        }
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn commands() {
        assert_eq!(clip_command(ctrl(), Key::C, false), Some(Clip::Copy));
        assert_eq!(clip_command(ctrl(), Key::X, false), Some(Clip::Cut));
        assert_eq!(clip_command(ctrl(), Key::V, false), Some(Clip::Paste));
        assert_eq!(
            clip_command(Modifiers::NONE, Key::Copy, false),
            Some(Clip::Copy)
        );
        assert_eq!(clip_command(Modifiers::NONE, Key::C, false), None);
        let ctrl_shift = Modifiers {
            shift: true,
            ..ctrl()
        };
        assert_eq!(clip_command(ctrl_shift, Key::C, false), None);
    }

    #[test]
    fn windows_variants() {
        let shift = Modifiers {
            shift: true,
            ..Modifiers::NONE
        };
        assert_eq!(clip_command(shift, Key::Insert, true), Some(Clip::Paste));
        assert_eq!(clip_command(shift, Key::Insert, false), None);
        assert_eq!(clip_command(shift, Key::Delete, true), Some(Clip::Cut));
        let ctrl_only = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        assert_eq!(clip_command(ctrl_only, Key::Insert, true), Some(Clip::Copy));
    }

    #[test]
    fn hook_translates_without_terminal_focus() {
        let ctx = Context::default();
        let mut input = RawInput {
            events: vec![key(Key::C, ctrl()), key(Key::A, Modifiers::NONE)],
            ..RawInput::default()
        };
        clipboard_hook(&mut input, false, &ctx);
        assert_eq!(input.events[0], Event::Copy);
        assert!(matches!(input.events[1], Event::Key { key: Key::A, .. }));

        let mut input = RawInput {
            events: vec![key(Key::V, ctrl())],
            ..RawInput::default()
        };
        clipboard_hook(&mut input, false, &ctx);
        assert!(input.events.is_empty());
    }

    #[test]
    fn hook_leaves_keys_to_a_focused_terminal() {
        let ctx = Context::default();
        let mut input = RawInput {
            events: vec![key(Key::C, ctrl())],
            ..RawInput::default()
        };
        clipboard_hook(&mut input, true, &ctx);
        assert!(matches!(input.events[0], Event::Key { key: Key::C, .. }));
    }

    #[test]
    fn configure_disables_shortcuts() {
        let ctx = Context::default();
        configure_egui(&ctx);
        ctx.options(|o| {
            assert!(o.quit_shortcuts.is_empty());
            assert!(!o.zoom_with_keyboard);
        });
    }
}
