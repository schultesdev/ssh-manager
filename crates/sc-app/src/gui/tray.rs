//! Tray icon with status tooltip and a small menu.
//!
//! The icon is only created if the desktop really shows one: with
//! `close_to_tray` the window is hidden, and without a tray it could never
//! be shown again. On Linux the icon is a StatusNotifier item (no GTK main
//! loop); [`dbus::host_available`] checks beforehand that a watcher exists,
//! because the `ksni` backend would report success without one.

use std::sync::{Arc, mpsc};

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[cfg(target_os = "linux")]
mod dbus;

/// Title of the tray entry.
const APP_NAME: &str = "SSH-Connect";
/// Menu id of "Fenster zeigen".
const SHOW_ID: &str = "show";
/// Menu id of "Beenden".
const QUIT_ID: &str = "quit";

/// What a click in the tray asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Show and focus the window.
    Show,
    /// Quit the app.
    Quit,
}

/// What the tooltip summarizes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrayStatus {
    /// Running terminals.
    pub terminals: usize,
    /// Active tunnels.
    pub tunnels: usize,
    /// Sync status.
    pub sync: Option<String>,
}

impl TrayStatus {
    /// The tooltip, e.g. `SSH-Connect — 2 Terminals · 1 Tunnel aktiv · Sync: aktuell`.
    fn tooltip(&self) -> String {
        let mut parts = Vec::new();
        match self.terminals {
            0 => {}
            1 => parts.push("1 Terminal".to_owned()),
            count => parts.push(format!("{count} Terminals")),
        }
        if self.tunnels > 0 {
            parts.push(format!("{} Tunnel aktiv", self.tunnels));
        }
        if let Some(sync) = self.sync.as_deref().filter(|text| !text.is_empty()) {
            parts.push(format!("Sync: {sync}"));
        }
        if parts.is_empty() {
            APP_NAME.to_owned()
        } else {
            format!("{APP_NAME} — {}", parts.join(" · "))
        }
    }
}

/// The tray icon; it disappears when dropped.
pub struct Tray {
    icon: TrayIcon,
    actions: mpsc::Receiver<TrayAction>,
    tooltip: Option<String>,
}

impl Tray {
    /// Builds the icon; `None` if the desktop has no tray.
    pub fn new(ctx: &egui::Context) -> Option<Self> {
        #[cfg(target_os = "linux")]
        if !dbus::host_available() {
            tracing::info!("no StatusNotifier watcher on the session bus: running without tray");
            return None;
        }
        let (menu, _items) = build_menu()?;
        let pixels = crate::icon::rgba(crate::icon::SIZE);
        let icon = tray_icon::Icon::from_rgba(pixels, crate::icon::SIZE, crate::icon::SIZE).ok()?;
        let (sender, actions) = mpsc::channel();
        set_handlers(sender, ctx.clone());
        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_title(APP_NAME)
            .with_tooltip(APP_NAME)
            .with_icon(icon);
        #[cfg(windows)]
        let builder = builder.with_menu_on_left_click(false);
        match builder.build() {
            Ok(icon) => Some(Self {
                icon,
                actions,
                tooltip: None,
            }),
            Err(err) => {
                tracing::warn!("tray icon: {err}");
                clear_handlers();
                None
            }
        }
    }

    /// Updates the tooltip; an unchanged text is not sent again.
    pub fn set_status(&mut self, status: &TrayStatus) {
        let tooltip = status.tooltip();
        if self.tooltip.as_deref() != Some(tooltip.as_str()) {
            let _ = self.icon.set_tooltip(Some(&tooltip));
            self.tooltip = Some(tooltip);
        }
    }

    /// Takes the clicks since the last call.
    pub fn poll(&mut self) -> Vec<TrayAction> {
        self.actions.try_iter().collect()
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        clear_handlers();
    }
}

/// The menu and its items (which must outlive the build).
fn build_menu() -> Option<(Menu, [MenuItem; 2])> {
    let show = MenuItem::with_id(SHOW_ID, "Fenster zeigen", true, None);
    let quit = MenuItem::with_id(QUIT_ID, "Beenden", true, None);
    let menu = Menu::new();
    menu.append(&show).ok()?;
    menu.append(&PredefinedMenuItem::separator()).ok()?;
    menu.append(&quit).ok()?;
    Some((menu, [show, quit]))
}

/// Forwards clicks to `sender` and wakes the GUI, which may be hidden and
/// would otherwise not look at the channel.
fn set_handlers(sender: mpsc::Sender<TrayAction>, ctx: egui::Context) {
    let menu_sender = sender.clone();
    let menu_ctx = ctx.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if let Some(action) = menu_action(event.id.as_ref()) {
            let _ = menu_sender.send(action);
            menu_ctx.request_repaint();
        }
    })));
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if is_left_click(&event) {
            let _ = sender.send(TrayAction::Show);
            ctx.request_repaint();
        }
    }));
}

fn clear_handlers() {
    MenuEvent::set_event_handler(None);
    TrayIconEvent::set_event_handler(None::<fn(TrayIconEvent)>);
}

fn menu_action(id: &str) -> Option<TrayAction> {
    match id {
        SHOW_ID => Some(TrayAction::Show),
        QUIT_ID => Some(TrayAction::Quit),
        _ => None,
    }
}

/// A left click, once (not its press and not a double click).
fn is_left_click(event: &TrayIconEvent) -> bool {
    matches!(
        event,
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_lists_only_what_there_is() {
        assert_eq!(TrayStatus::default().tooltip(), "SSH-Connect");
        let status = TrayStatus {
            terminals: 1,
            tunnels: 0,
            sync: None,
        };
        assert_eq!(status.tooltip(), "SSH-Connect — 1 Terminal");
        let status = TrayStatus {
            terminals: 2,
            tunnels: 1,
            sync: Some("aktuell".into()),
        };
        assert_eq!(
            status.tooltip(),
            "SSH-Connect — 2 Terminals · 1 Tunnel aktiv · Sync: aktuell"
        );
        let status = TrayStatus {
            terminals: 0,
            tunnels: 3,
            sync: Some(String::new()),
        };
        assert_eq!(status.tooltip(), "SSH-Connect — 3 Tunnel aktiv");
    }

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(menu_action(SHOW_ID), Some(TrayAction::Show));
        assert_eq!(menu_action(QUIT_ID), Some(TrayAction::Quit));
        assert_eq!(menu_action("other"), None);
    }
}
