//! The whole window, driven headlessly in a sandbox directory.
#![allow(dead_code, clippy::unwrap_used)]

use std::path::Path;

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sc_app::gui::{App, MainView, SidePanel};
use sc_app::paths::AppPaths;

/// Frames a freshly opened dialog needs until it has its final place.
pub const SETTLE: usize = 6;

/// The app on `root/.ssh`, without tray.
pub fn harness(root: &Path) -> Harness<'static, App> {
    harness_with_step(root, 0.25)
}

/// Like [`harness`], with `step` seconds between two frames. Every event gets
/// a frame of its own, so a double click needs short ones.
pub fn harness_with_step(root: &Path, step: f32) -> Harness<'static, App> {
    let paths = AppPaths::sandbox(root.to_path_buf());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    // The app needs a context to start; the harness replaces it below.
    let app = App::new(paths, &egui::Context::default(), runtime, false);
    let harness = Harness::builder()
        .with_size([1100.0, 720.0])
        .with_step_dt(step)
        .build_ui_state(
            |ui, app: &mut App| {
                let ctx = ui.ctx().clone();
                app.core.ctx = ctx.clone();
                app.tick(&ctx);
                app.draw(ui);
            },
            app,
        );
    sc_app::gui::theme::apply(&harness.ctx);
    sc_term::configure_egui(&harness.ctx);
    harness
}

/// Writes `root/.ssh/<name>`.
pub fn write_ssh(root: &Path, name: &str, text: &str) {
    let dir = root.join(".ssh");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), text).unwrap();
}

/// Reads `root/.ssh/<name>`.
pub fn read_ssh(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(".ssh").join(name)).unwrap()
}

/// Saves a picture of the window to `$SC_SHOTS/<name>.png`; does nothing
/// without that variable, so that CI needs no graphics driver.
pub fn shot(harness: &mut Harness<'static, App>, name: &str) {
    if let Some(dir) = std::env::var_os("SC_SHOTS") {
        let image = harness.render().unwrap();
        image
            .save(Path::new(&dir).join(format!("{name}.png")))
            .unwrap();
    }
}

/// Clicks a button by its exact name; a row or tab may have the same text.
pub fn click_button(harness: &mut Harness<'static, App>, name: &str) {
    harness.get_by_role_and_label(Role::Button, name).click();
    harness.run_steps(SETTLE);
}

/// Shows a list in the side panel, if it is not visible yet.
pub fn open_panel(harness: &mut Harness<'static, App>, panel: SidePanel) {
    if harness.state().side_panel() != Some(panel) {
        click_button(
            harness,
            match panel {
                SidePanel::Hosts => "Verbindungen",
                SidePanel::Tunnels => "Tunnel",
            },
        );
    }
    assert_eq!(harness.state().side_panel(), Some(panel));
}

/// Closes the side panel, if one is open.
pub fn close_panel(harness: &mut Harness<'static, App>) {
    match harness.state().side_panel() {
        Some(SidePanel::Hosts) => click_button(harness, "Verbindungen"),
        Some(SidePanel::Tunnels) => click_button(harness, "Tunnel"),
        None => {}
    }
    assert_eq!(harness.state().side_panel(), None);
}

/// Opens a page through the menu of the rail.
pub fn open_page(harness: &mut Harness<'static, App>, name: &str) {
    click_button(harness, "Menü");
    harness.get_all_by_label(name).last().unwrap().click();
    harness.run_steps(SETTLE);
    assert_ne!(harness.state().main_view(), MainView::Terminals);
}

/// Marks a host in the list.
pub fn mark_host(harness: &mut Harness<'static, App>, alias: &str) {
    click_button(harness, alias);
}

/// Opens the editor of a host.
pub fn edit_host(harness: &mut Harness<'static, App>, alias: &str) {
    mark_host(harness, alias);
    click_button(harness, &format!("Bearbeiten: {alias}"));
}

/// Chooses an entry of the menu of a host.
pub fn host_menu(harness: &mut Harness<'static, App>, alias: &str, entry: &str) {
    mark_host(harness, alias);
    click_button(harness, &format!("Weitere Aktionen: {alias}"));
    click_button(harness, entry);
}

/// `count` quick clicks at one place, every event in a frame of its own.
/// Needs a harness with short steps.
pub fn quick_clicks(harness: &mut Harness<'static, App>, pos: egui::Pos2, count: usize) {
    harness.event(egui::Event::PointerMoved(pos));
    for _ in 0..count {
        for pressed in [true, false] {
            harness.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
    }
    harness.run_steps(4);
}
