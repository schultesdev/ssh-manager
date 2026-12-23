//! Settings of this machine and the global launch mode.

mod text;

use egui::{Response, RichText, ScrollArea, Ui};
use sc_ssh::launch::ExternalTerminal;
use sc_sshdir::config::Document;
use sc_sshdir::files::BackupEntry;
use sc_sshdir::meta::LaunchMode;
use text::{Choice, Preview};

use super::terminals::FONT_SIZES;
use super::theme;
use crate::autostart::Autostart;
use crate::core::{Action, Core};
use crate::store::Change;

/// Range of the scrollback in lines.
const SCROLLBACK: std::ops::RangeInclusive<usize> = 100..=200_000;

/// Most versions of a file listed for restoring.
const VERSIONS_SHOWN: usize = 8;

/// A change of a number field that is saved once the field is let go.
#[derive(Default)]
struct PendingSave(bool);

impl PendingSave {
    /// Remembers a change and returns whether to save now: not while the value
    /// is dragged or typed, only when the user is done.
    fn settle(&mut self, response: &Response) -> bool {
        self.0 |= response.changed();
        let done = !response.dragged() && !response.has_focus();
        done && std::mem::take(&mut self.0)
    }
}

/// A backup that is about to be restored.
struct Restore {
    entry: BackupEntry,
    change: Change,
    preview: Preview,
}

/// The page "Einstellungen".
#[derive(Default)]
pub struct SettingsView {
    /// Pass number of the last drawn frame, to notice that the page was hidden.
    last_pass: u64,
    loaded: bool,
    installed: Vec<&'static str>,
    custom: String,
    autostart: bool,
    backups: Vec<BackupEntry>,
    /// The file whose versions are listed.
    restore_file: Option<String>,
    /// The version (id) picked for restoring.
    restore_pick: Option<String>,
    restore: Option<Restore>,
    confirm_purge: bool,
    font: PendingSave,
    scrollback: PendingSave,
}

impl SettingsView {
    /// Draws the page.
    pub fn ui(&mut self, core: &mut Core, ui: &mut Ui) {
        let pass = ui.ctx().cumulative_pass_nr();
        if !self.loaded || pass > self.last_pass + 1 {
            self.refresh(core);
        }
        self.last_pass = pass;
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::content_column(ui, |ui| {
                    ui.add_space(4.0);
                    theme::heading(ui, "Einstellungen");
                    ui.add_space(8.0);
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.launch_card(core, ui);
                    });
                    ui.add_space(10.0);
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.terminal_card(core, ui);
                    });
                    ui.add_space(10.0);
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.program_card(core, ui);
                    });
                    ui.add_space(10.0);
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.backup_card(core, ui);
                    });
                    ui.add_space(10.0);
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        info_card(core, ui);
                    });
                    ui.add_space(16.0);
                });
            });
        let ctx = ui.ctx().clone();
        self.restore_dialog(core, &ctx);
        self.purge_dialog(core, &ctx);
    }

    /// Reads everything that is not kept in memory by the core.
    fn refresh(&mut self, core: &mut Core) {
        self.loaded = true;
        self.installed = text::installed_terminals(|name| sc_ssh::find_tool(name).is_ok());
        if let ExternalTerminal::Custom { argv } = &core.settings.external_terminal {
            self.custom = text::join_command_line(argv);
        }
        self.autostart = autostart(core).is_enabled(&current_exe());
        self.refresh_backups(core);
    }

    fn refresh_backups(&mut self, core: &mut Core) {
        match core.store.backups().list_all() {
            Ok(list) => self.backups = list,
            Err(err) => {
                self.backups.clear();
                core.error(crate::messages::Message::message(&err));
            }
        }
        let files = backup_files(&self.backups);
        if !self
            .restore_file
            .as_ref()
            .is_some_and(|file| files.contains(file))
        {
            self.restore_file = files.first().cloned();
        }
        self.restore_pick = None;
    }

    fn launch_card(&mut self, core: &mut Core, ui: &mut Ui) {
        theme::section_label(ui, "Startart");
        ui.add_space(4.0);
        let before = core.store.meta.launch;
        let mut mode = before;
        let modes = [
            (
                LaunchMode::Direct,
                "Direkt",
                "ssh läuft unmittelbar im Tab.",
            ),
            (
                LaunchMode::LocalShell,
                "Lokale Shell im Tab",
                "Deine Shell startet ssh und bleibt nach dem Trennen offen.",
            ),
            (
                LaunchMode::ExternalTerminal,
                "Externes Terminal",
                "ssh läuft in einem eigenen Fenster, unabhängig von SSH-Connect.",
            ),
        ];
        for (value, label, hint) in modes {
            ui.radio_value(&mut mode, value, label);
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                dim(ui, hint);
            });
        }
        ui.add_space(4.0);
        dim(
            ui,
            "Vorgabe für alle Hosts ohne eigene Startart. Sie wird mit den Verbindungen \
             synchronisiert.",
        );
        if mode != before
            && let Err(err) = core.store.update_meta(|meta| meta.launch = mode)
        {
            core.error(err.to_string());
        }
        theme::divider(ui);
        self.external_terminal(core, ui);
    }

    fn external_terminal(&mut self, core: &mut Core, ui: &mut Ui) {
        ui.label(RichText::new("Terminal-Programm").strong());
        let before = Choice::of(&core.settings.external_terminal);
        let mut choice = before.clone();
        let shown = match &choice {
            Choice::Auto => "Automatisch".to_owned(),
            Choice::Program(name) => name.clone(),
            Choice::Custom => "Eigene Befehlszeile".to_owned(),
        };
        egui::ComboBox::from_id_salt("external-terminal")
            .selected_text(shown)
            .width(260.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut choice, Choice::Auto, "Automatisch");
                let mut names: Vec<String> =
                    self.installed.iter().map(|n| (*n).to_owned()).collect();
                if let Choice::Program(current) = &before
                    && !names.contains(current)
                {
                    names.push(current.clone());
                }
                for name in names {
                    ui.selectable_value(&mut choice, Choice::Program(name.clone()), name);
                }
                ui.selectable_value(&mut choice, Choice::Custom, "Eigene Befehlszeile");
            });
        if choice != before {
            core.settings.external_terminal = match choice.clone() {
                Choice::Auto => ExternalTerminal::Auto,
                Choice::Program(program) => ExternalTerminal::Program { program },
                Choice::Custom => {
                    if text::parse_custom(&self.custom).is_err() {
                        self.custom = text::CUSTOM_EXAMPLE.to_owned();
                    }
                    ExternalTerminal::Custom {
                        argv: text::parse_custom(&self.custom).unwrap_or_default(),
                    }
                }
            };
            core.save_settings();
        }
        match choice {
            Choice::Auto => dim(
                ui,
                "SSH-Connect nimmt das erste installierte Terminal: unter Linux zum Beispiel \
                 xdg-terminal-exec, GNOME Terminal oder Konsole, unter macOS Terminal.app, \
                 unter Windows das Windows Terminal oder ein Konsolenfenster.",
            ),
            Choice::Program(_) => dim(
                ui,
                "Nur Terminals, die auf diesem Rechner gefunden wurden, stehen zur Auswahl. \
                 Für andere Programme die eigene Befehlszeile nutzen.",
            ),
            Choice::Custom => self.custom_line(core, ui),
        }
    }

    fn custom_line(&mut self, core: &mut Core, ui: &mut Ui) {
        let edit = ui.add(
            egui::TextEdit::singleline(&mut self.custom)
                .hint_text(text::CUSTOM_EXAMPLE)
                .desired_width(f32::INFINITY),
        );
        let parsed = text::parse_custom(&self.custom);
        if edit.lost_focus()
            && let Ok(argv) = &parsed
        {
            let setting = ExternalTerminal::Custom { argv: argv.clone() };
            if core.settings.external_terminal != setting {
                core.settings.external_terminal = setting;
                core.save_settings();
            }
        }
        match &parsed {
            Err(err) => {
                ui.label(RichText::new(err).color(theme::palette().warning));
            }
            Ok(_) => dim(ui, "Gespeichert wird beim Verlassen des Feldes."),
        }
        dim(
            ui,
            "Das Programm und seine Argumente, getrennt durch Leerzeichen; Angaben mit \
             Leerzeichen in Anführungszeichen. {ssh} wird durch den ssh-Aufruf ersetzt, \
             zum Beispiel: alacritty -e {ssh}",
        );
    }

    fn terminal_card(&mut self, core: &mut Core, ui: &mut Ui) {
        theme::section_label(ui, "Terminal-Tabs");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Schriftgröße");
            let size = ui.add(
                egui::DragValue::new(&mut core.settings.font_size)
                    .range(FONT_SIZES)
                    .speed(0.1)
                    .max_decimals(1)
                    .suffix(" pt"),
            );
            if self.font.settle(&size) {
                core.save_settings();
            }
            ui.add_space(16.0);
            ui.label("Scrollback");
            let lines = ui.add(
                egui::DragValue::new(&mut core.settings.scrollback)
                    .range(SCROLLBACK)
                    .speed(50.0)
                    .suffix(" Zeilen"),
            );
            if self.scrollback.settle(&lines) {
                core.save_settings();
            }
        });
        dim(
            ui,
            "Die Schriftgröße gilt sofort, auch mit Strg+Plus, Strg+Umschalt+Minus und Strg+0 \
             im Terminal. Der Scrollback gilt für neue Tabs.",
        );
    }

    fn program_card(&mut self, core: &mut Core, ui: &mut Ui) {
        theme::section_label(ui, "Programm");
        ui.add_space(4.0);
        if ui
            .checkbox(
                &mut core.settings.close_to_tray,
                "Beim Schließen im Hintergrund weiterlaufen",
            )
            .changed()
        {
            core.save_settings();
        }
        ui.horizontal(|ui| {
            ui.add_space(24.0);
            dim(
                ui,
                "Das Fenster wird nur versteckt, Tunnel bleiben aktiv. Beenden geht über das \
                 Symbol im Infobereich.",
            );
        });
        ui.add_space(6.0);
        let mut on = self.autostart;
        if ui.checkbox(&mut on, "Mit dem System starten").changed() {
            let target = autostart(core);
            let result = if on {
                target.enable(&current_exe())
            } else {
                target.disable()
            };
            match result {
                Ok(()) => self.autostart = on,
                Err(err) => core.error(format!("Autostart nicht geändert: {err}")),
            }
        }
    }

    fn backup_card(&mut self, core: &mut Core, ui: &mut Ui) {
        theme::section_label(ui, "Backups");
        ui.add_space(4.0);
        let files = backup_files(&self.backups);
        if self.backups.is_empty() {
            dim(
                ui,
                "Noch keine Backups. Sie entstehen, wenn SSH-Connect eine Datei in ~/.ssh \
                 ändert oder löscht.",
            );
            return;
        }
        let size: u64 = self.backups.iter().map(|entry| entry.size).sum();
        ui.label(format!(
            "{} von {} Dateien, zusammen {}.",
            text::count_versions(self.backups.len()),
            files.len(),
            text::format_size(size)
        ));
        dim(ui, "Backups älter als 30 Tage werden automatisch gelöscht.");
        ui.add_space(8.0);
        self.restore_picker(core, ui, &files);
        ui.add_space(8.0);
        if theme::danger(ui, "Backups löschen").clicked() {
            self.confirm_purge = true;
        }
    }

    fn restore_picker(&mut self, core: &mut Core, ui: &mut Ui, files: &[String]) {
        ui.label(RichText::new("Datei wiederherstellen").strong());
        ui.horizontal(|ui| {
            let shown = self.restore_file.clone().unwrap_or_default();
            egui::ComboBox::from_id_salt("restore-file")
                .selected_text(shown)
                .width(260.0)
                .show_ui(ui, |ui| {
                    for file in files {
                        let picked = ui
                            .selectable_label(self.restore_file.as_ref() == Some(file), file)
                            .clicked();
                        if picked {
                            self.restore_file = Some(file.clone());
                            self.restore_pick = None;
                        }
                    }
                });
        });
        let Some(file) = self.restore_file.clone() else {
            return;
        };
        let mut versions: Vec<&BackupEntry> = self
            .backups
            .iter()
            .filter(|entry| entry.rel == file)
            .collect();
        versions.reverse();
        versions.truncate(VERSIONS_SHOWN);
        let picked_id = self
            .restore_pick
            .clone()
            .filter(|id| versions.iter().any(|entry| &entry.id == id))
            .or_else(|| versions.first().map(|entry| entry.id.clone()));
        for entry in &versions {
            let label = format!(
                "{} · {} · {}",
                text::format_time(entry.created),
                entry.reason.replace('-', " ").trim(),
                text::format_size(entry.size)
            );
            if ui
                .selectable_label(picked_id.as_deref() == Some(&entry.id), label)
                .clicked()
            {
                self.restore_pick = Some(entry.id.clone());
            }
        }
        let picked = versions
            .iter()
            .find(|entry| Some(&entry.id) == picked_id.as_ref())
            .map(|entry| (*entry).clone());
        ui.add_space(4.0);
        if let Some(entry) = picked
            && theme::quiet(ui, "Wiederherstellen …").clicked()
        {
            self.prepare_restore(core, entry);
        }
    }

    /// Builds the change that puts a backup in place of the file.
    fn prepare_restore(&mut self, core: &mut Core, entry: BackupEntry) {
        let bytes = match core.store.backups().restore(&entry) {
            Ok(bytes) => bytes,
            Err(err) => return core.error(crate::messages::Message::message(&err)),
        };
        let prepared = core.store.prepare_path(&entry.rel, |doc| {
            *doc = Document::parse(&bytes);
            Ok(())
        });
        match prepared {
            Ok(change) => {
                let preview = Preview::of_change(&bytes, &change.diff());
                self.restore = Some(Restore {
                    entry,
                    change,
                    preview,
                });
            }
            Err(err) => core.error(err.to_string()),
        }
    }

    fn restore_dialog(&mut self, core: &mut Core, ctx: &egui::Context) {
        let Some(restore) = &self.restore else {
            return;
        };
        let mut confirmed = false;
        let modal = egui::Modal::new(egui::Id::unique("restore-backup")).show(ctx, |ui| {
            ui.set_width(520.0);
            theme::heading(ui, format!("„{}“ wiederherstellen?", restore.entry.rel));
            ui.label(format!(
                "Stand vom {}. Der aktuelle Stand wird vorher als Backup gesichert.",
                text::format_time(restore.entry.created)
            ));
            ui.add_space(8.0);
            let noop = restore.change.is_noop();
            if noop {
                dim(ui, "Die Datei hat schon genau diesen Inhalt.");
            } else {
                match restore.preview {
                    Preview::Text => {
                        dim(ui, "Rot wird entfernt, grün kommt aus dem Backup dazu.");
                        diff_view(ui, &restore.change.diff());
                    }
                    Preview::Secret => dim(
                        ui,
                        "Der Inhalt ist ein privater Schlüssel und wird nicht angezeigt.",
                    ),
                    Preview::Binary => {
                        dim(ui, "Der Inhalt ist kein Text und wird nicht angezeigt.")
                    }
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if !noop && theme::primary(ui, "Wiederherstellen").clicked() {
                    confirmed = true;
                }
                if theme::quiet(ui, if noop { "Schließen" } else { "Abbrechen" }).clicked() {
                    ui.close();
                }
            });
        });
        if confirmed {
            if let Some(restore) = self.restore.take() {
                self.finish_restore(core, &restore);
            }
        } else if modal.should_close() {
            self.restore = None;
        }
    }

    fn finish_restore(&mut self, core: &mut Core, restore: &Restore) {
        match core.store.commit(&restore.change, "Wiederherstellung") {
            Ok(()) => {
                core.success(format!("„{}“ wurde wiederhergestellt.", restore.entry.rel));
                core.act(Action::SyncNow);
            }
            Err(err) => core.error(err.to_string()),
        }
        self.refresh_backups(core);
    }

    fn purge_dialog(&mut self, core: &mut Core, ctx: &egui::Context) {
        if !self.confirm_purge {
            return;
        }
        let files = backup_files(&self.backups);
        let mut confirmed = false;
        let modal = egui::Modal::new(egui::Id::unique("purge-backups")).show(ctx, |ui| {
            theme::heading(ui, "Alle Backups löschen?");
            ui.label(format!(
                "{} von {} Dateien werden endgültig gelöscht. Danach lässt sich keine frühere \
                 Fassung mehr wiederherstellen.",
                text::count_versions(self.backups.len()),
                files.len()
            ));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                confirmed = theme::danger(ui, "Endgültig löschen").clicked();
                if theme::quiet(ui, "Abbrechen").clicked() {
                    ui.close();
                }
            });
        });
        if confirmed {
            self.confirm_purge = false;
            let mut removed = 0;
            for file in &files {
                match core.store.backups().purge(file) {
                    Ok(count) => removed += count,
                    Err(err) => core.error(crate::messages::Message::message(&err)),
                }
            }
            core.success(format!("{} gelöscht.", text::count_versions(removed)));
            self.refresh_backups(core);
        } else if modal.should_close() {
            self.confirm_purge = false;
        }
    }
}

/// The distinct files that have backups, sorted.
fn backup_files(backups: &[BackupEntry]) -> Vec<String> {
    let mut files: Vec<String> = backups.iter().map(|entry| entry.rel.clone()).collect();
    files.sort();
    files.dedup();
    files
}

/// Where the autostart entry goes: the real place, or below the sandbox home.
fn autostart(core: &Core) -> Autostart {
    if core.paths.is_default_ssh_dir() {
        Autostart::system(core.paths.home.clone())
    } else {
        Autostart::sandbox(core.paths.home.clone())
    }
}

/// The running executable; empty if the system does not tell.
fn current_exe() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_default()
}

/// A dimmed explanation.
fn dim(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(12.5)
            .color(theme::palette().text_dim),
    );
}

/// A unified diff in color, in a box of limited height.
fn diff_view(ui: &mut Ui, diff: &str) {
    let palette = theme::palette();
    egui::Frame::NONE
        .fill(palette.input)
        .corner_radius(8)
        .inner_margin(8)
        .show(ui, |ui| {
            ScrollArea::both()
                .max_height(260.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for line in diff.lines().take(500) {
                        let color = match line.chars().next() {
                            Some('+') => palette.success,
                            Some('-') => palette.error,
                            Some('@') => palette.accent,
                            _ => palette.text_dim,
                        };
                        ui.label(RichText::new(line).monospace().size(12.5).color(color));
                    }
                });
        });
}

/// Version and the places the app uses, each with a button that copies it.
fn info_card(core: &Core, ui: &mut Ui) {
    theme::section_label(ui, "Info");
    ui.add_space(4.0);
    ui.label(format!("SSH-Connect {}", env!("CARGO_PKG_VERSION")));
    ui.add_space(4.0);
    let paths = &core.paths;
    let rows = [
        ("SSH-Ordner", paths.ssh_dir.clone()),
        ("Einstellungen", paths.settings_file()),
        ("Daten", paths.data_dir.clone()),
        ("Backups", paths.backups_dir()),
        ("Logs", paths.log_dir()),
    ];
    let all = rows
        .iter()
        .map(|(name, path)| format!("{name}: {}", path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    for (name, path) in rows {
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(100.0, 20.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_size(egui::vec2(100.0, 20.0));
                    ui.label(RichText::new(name).color(theme::palette().text_dim))
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::quiet(ui, "Kopieren")
                    .on_hover_text(format!("{name} kopieren"))
                    .clicked()
                {
                    ui.ctx().copy_text(path.display().to_string());
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    theme::ellipsis(ui, path.display().to_string());
                });
            });
        });
    }
    ui.add_space(4.0);
    if theme::quiet(ui, "Alle Pfade kopieren").clicked() {
        ui.ctx().copy_text(all);
    }
}

#[cfg(test)]
mod tests {
    use sc_sshdir::files::Backups;

    use super::*;

    #[test]
    fn files_with_backups_are_listed_once_and_sorted() {
        let dir = tempfile::tempdir().unwrap();
        let backups = Backups::new(dir.path().to_path_buf());
        backups.save("config", b"a", "x").unwrap();
        backups.save("config", b"b", "y").unwrap();
        backups.save("authorized_keys", b"c", "z").unwrap();
        let list = backups.list_all().unwrap();
        assert_eq!(backup_files(&list), ["authorized_keys", "config"]);
    }
}
