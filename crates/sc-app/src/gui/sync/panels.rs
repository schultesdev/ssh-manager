//! The parts of the page when the sync is set up: status, alerts,
//! warnings, recent changes, devices, settings and account.

use std::time::SystemTime;

use egui::{Color32, RichText, TextEdit, Ui};
use sc_sync::engine::{DeviceInfo, DeviceStatus};
use sc_sync::runner::RunState;

use super::attention;
use super::dialogs::{Dialog, IgnoreUnknown};
use super::keyentry::Target;
use super::preview;
use super::text::{self, DeviceNames, Severity, StatusKind};
use super::{Act, JobKind, Problem, ShownPlan, SyncView};
use crate::core::Core;
use crate::gui::theme;
use crate::settings::{Provider, SyncAccount};

/// What the user clicked in an approval card.
pub(super) enum ApprovalClick {
    /// Approve the plan with this generation.
    Approve(u64),
    /// Not now (or, in the setup, cancel).
    Decline,
}

fn kind_color(kind: StatusKind) -> Color32 {
    let palette = theme::palette();
    match kind {
        StatusKind::Good => palette.success,
        StatusKind::Busy => palette.accent,
        StatusKind::Attention => palette.warning,
        StatusKind::Bad => palette.error,
        StatusKind::Off => palette.text_dim,
    }
}

fn severity_color(severity: Severity) -> Color32 {
    let palette = theme::palette();
    match severity {
        Severity::Info => palette.text_dim,
        Severity::Warning => palette.warning,
        Severity::Risk => palette.error,
    }
}

fn alert(ui: &mut Ui, color: Color32, title: &str, add: impl FnOnce(&mut Ui)) {
    theme::card()
        .stroke(egui::Stroke::new(1.0, color))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().color(color));
            add(ui);
        });
    ui.add_space(8.0);
}

fn card_heading(ui: &mut Ui, title: &str) {
    theme::heading(ui, title);
    ui.add_space(4.0);
}

fn dim(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(theme::palette().text_dim)).wrap());
}

fn provider_name(provider: Provider) -> &'static str {
    match provider {
        Provider::Nextcloud => "Nextcloud",
        Provider::OpenCloud => "OpenCloud",
    }
}

/// The counts of a plan in one line.
pub(super) fn plan_summary(shown: &ShownPlan) -> String {
    let plan = &shown.plan;
    let uploads = shown
        .view
        .as_ref()
        .map_or(plan.uploads.len(), |view| view.uploads.len());
    format!(
        "{} hochladen · {} hier neu oder geändert · {} hier gelöscht · {} Konflikte · {} \
         gehaltene Löschungen",
        uploads,
        plan.local_writes.len(),
        plan.local_deletions.len(),
        plan.conflicts.len(),
        plan.held_deletions.len()
    )
}

fn approval_body(ui: &mut Ui, shown: &ShownPlan, names: &DeviceNames) {
    let palette = theme::palette();
    dim(
        ui,
        "Das ist der erste Abgleich dieses Rechners mit der Cloud (oder ein Wiedereinstieg). \
         Es passiert nichts, bevor du bestätigst. Schlüssel werden vollständig, aber nur \
         verschlüsselt übertragen; ihr Inhalt wird hier nie gezeigt.",
    );
    ui.add_space(6.0);
    ui.label(RichText::new(plan_summary(shown)).strong());
    ui.add_space(6.0);
    let Some(view) = &shown.view else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Vorschau wird erstellt…");
        });
        return;
    };
    let section = |ui: &mut Ui, title: &str, group: &str, rows: &[preview::Row]| {
        if rows.is_empty() {
            return;
        }
        ui.add_space(4.0);
        theme::section_label(ui, title);
        for row in rows {
            preview::show_row(ui, group, row);
        }
    };
    section(ui, "Wird hochgeladen", "up", &view.uploads);
    section(
        ui,
        "Wird hier neu angelegt oder geändert",
        "in",
        &view.incoming,
    );
    section(ui, "Wird hier gelöscht", "del", &view.deletions);
    if !shown.plan.conflicts.is_empty() {
        ui.add_space(4.0);
        theme::section_label(ui, "Konflikte (danach zu entscheiden)");
        for conflict in &shown.plan.conflicts {
            ui.label(format!(
                "{} · {}",
                conflict.path,
                text::conflict_reason(&conflict.reason)
            ));
        }
    }
    if !shown.plan.held_deletions.is_empty() {
        ui.add_space(4.0);
        theme::section_label(ui, "Gehaltene Löschungen (danach zu entscheiden)");
        for file in &shown.plan.held_deletions {
            ui.label(
                RichText::new(format!(
                    "{}{}",
                    file.path,
                    if file.private_key {
                        " (privater Schlüssel)"
                    } else {
                        ""
                    }
                ))
                .color(if file.private_key {
                    palette.error
                } else {
                    palette.text
                }),
            );
        }
    }
    if !shown.notes.is_empty() {
        ui.add_space(4.0);
        theme::section_label(ui, "Hinweise");
        for note in &shown.notes {
            note_ui(ui, note);
        }
    }
    let _ = names;
}

fn note_ui(ui: &mut Ui, note: &text::Note) {
    ui.horizontal_top(|ui| {
        theme::dot(ui, severity_color(note.severity), 4.0);
        ui.vertical(|ui| {
            ui.label(RichText::new(&note.title).strong());
            dim(ui, &note.detail);
        });
    });
}

/// The plan that waits for approval, with its buttons. Used inside the
/// setup (`setup`) and in the approval dialog.
pub(super) fn approval_card(
    ui: &mut Ui,
    shown: Option<&ShownPlan>,
    names: &DeviceNames,
    run: Option<RunState>,
    error: Option<&(String, String)>,
    setup: bool,
) -> Option<ApprovalClick> {
    let palette = theme::palette();
    let mut click = None;
    let mut body = |ui: &mut Ui| {
        ui.set_width(ui.available_width());
        if setup {
            theme::step(ui, 5, "Erster Abgleich");
        }
        let Some(shown) = shown else {
            if let Some((german, _)) = error {
                ui.label(RichText::new(german).color(palette.error));
            } else {
                match run {
                    Some(RunState::Offline) => {
                        ui.label("Der Server ist nicht erreichbar. Es wird weiter versucht.");
                    }
                    Some(RunState::AuthNeeded) => {
                        ui.label("Die Anmeldung wird nicht akzeptiert.");
                    }
                    _ => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Der erste Abgleich wird vorbereitet…");
                        });
                    }
                }
            }
            if setup && theme::quiet(ui, "Einrichtung abbrechen").clicked() {
                click = Some(ApprovalClick::Decline);
            }
            return;
        };
        egui::ScrollArea::vertical()
            .id_salt("approval-scroll")
            .max_height(if setup { 420.0 } else { 440.0 })
            .auto_shrink([false, true])
            .show(ui, |ui| approval_body(ui, shown, names));
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let ready = shown.view.is_some() && run == Some(RunState::NeedsApproval);
            ui.add_enabled_ui(ready, |ui| {
                if theme::primary(ui, "Übernehmen").clicked() {
                    click = Some(ApprovalClick::Approve(shown.generation));
                }
            });
            let label = if setup {
                "Einrichtung abbrechen"
            } else {
                "Nicht jetzt"
            };
            if theme::quiet(ui, label).clicked() {
                click = Some(ApprovalClick::Decline);
            }
        });
    };
    if setup {
        theme::card().show(ui, body);
    } else {
        body(ui);
    }
    click
}

impl SyncView {
    /// The page for a set-up account.
    pub(super) fn main_page(&mut self, core: &mut Core, ui: &mut Ui, acts: &mut Vec<Act>) {
        let Some(account) = core.settings.sync.clone() else {
            return;
        };
        theme::heading(ui, "Sync");
        dim(
            ui,
            &format!(
                "{} · {} · Ordner „{}“ · dieser Rechner heißt „{}“",
                provider_name(account.provider),
                account.server_url,
                account.folder,
                account.device_name
            ),
        );
        ui.add_space(8.0);
        self.status_card(ui, acts);
        self.problem_cards(core, ui, &account, acts);
        self.alert_cards(core, ui, &account, acts);
        self.attention_cards(core, ui, acts);
        self.warning_card(core, ui, acts);
        self.history_card(ui);
        self.devices_card(ui, acts);
        self.settings_card(ui, &account, acts);
        self.account_card(ui, acts);
    }

    fn status_card(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let (kind, words) = text::status(&self.status_input());
        let palette = theme::palette();
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::status(
                    ui,
                    kind_color(kind),
                    RichText::new(words).strong().size(16.0),
                );
                if let Some(job) = &self.job {
                    ui.spinner();
                    ui.label(
                        RichText::new(match &job.kind {
                            JobKind::Start => "Wird gestartet…",
                            JobKind::Stop => "Wird angehalten…",
                            JobKind::Maintain(_) => "Wird angewendet…",
                            JobKind::RemoveAccount => "Konto wird entfernt…",
                        })
                        .color(palette.text_dim),
                    );
                }
            });
            let last = match self.live.last_sync {
                Some(at) => format!(
                    "Zuletzt abgeglichen: {}",
                    text::relative_time(SystemTime::now(), at)
                ),
                None => "Noch nicht abgeglichen.".to_owned(),
            };
            dim(ui, &last);
            if self.live.run == Some(RunState::Offline) {
                dim(
                    ui,
                    "Der Server ist nicht erreichbar. Deine Dateien bleiben, wie sie sind; \
                     der Abgleich holt alles nach, sobald es wieder geht.",
                );
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let can_sync = self.runner.is_some()
                    && self.job.is_none()
                    && self.live.run != Some(RunState::Syncing);
                ui.add_enabled_ui(can_sync, |ui| {
                    if theme::primary(ui, "Jetzt abgleichen").clicked() {
                        acts.push(Act::SyncNow);
                    }
                });
                let idle = self.job.is_none();
                if self.enabled {
                    ui.add_enabled_ui(idle, |ui| {
                        if theme::quiet(ui, "Pausieren").clicked() {
                            acts.push(Act::Pause);
                        }
                    });
                } else {
                    ui.add_enabled_ui(idle, |ui| {
                        if theme::primary(ui, "Fortsetzen").clicked() {
                            acts.push(Act::Resume);
                        }
                    });
                }
            });
        });
        ui.add_space(8.0);
    }

    fn target(&mut self, account: &SyncAccount, core: &Core) -> Option<Target> {
        let provider = self.provider_for(core)?;
        Some(Target {
            provider,
            root_id: account.root_id.clone(),
            folder: account.folder.clone(),
        })
    }

    fn problem_cards(
        &mut self,
        core: &mut Core,
        ui: &mut Ui,
        account: &SyncAccount,
        acts: &mut Vec<Act>,
    ) {
        let palette = theme::palette();
        let Some(problem) = self.problem.clone() else {
            return;
        };
        let target = self.target(account, core);
        match problem {
            Problem::NoKey | Problem::DamagedKey => {
                let title = if problem == Problem::NoKey {
                    "Auf diesem Rechner fehlt der Sync-Schlüssel"
                } else {
                    "Der gespeicherte Sync-Schlüssel ist beschädigt"
                };
                alert(ui, palette.error, title, |ui| {
                    dim(
                        ui,
                        "Der Schlüssel liegt im Schlüsselbund des Systems. Er fehlt zum Beispiel, \
                         wenn der Schlüsselbund zurückgesetzt wurde. Gib ihn noch einmal ein: Du \
                         findest ihn auf einem deiner anderen Rechner unter „Schlüssel anzeigen“ \
                         oder in deiner Sicherung. Bis dahin ist der Sync angehalten.",
                    );
                    ui.add_space(6.0);
                    if let Some(target) = &target {
                        self.recover.ui(core, ui, target);
                    }
                });
            }
            Problem::Keyring(message) => alert(
                ui,
                palette.error,
                "Der Schlüsselbund ist nicht verfügbar",
                |ui| {
                    dim(ui, &message);
                    dim(
                        ui,
                        "Starte oder entsperre den Schlüsselbund deines Systems (zum Beispiel \
                         GNOME-Schlüsselbund oder KWallet) und versuche es dann erneut. Ohne ihn \
                         gibt es keinen Sync, weil der Schlüssel nirgends sonst sicher liegen \
                         darf.",
                    );
                    ui.add_space(6.0);
                    ui.add_enabled_ui(self.job.is_none(), |ui| {
                        if theme::primary(ui, "Erneut versuchen").clicked() {
                            acts.push(Act::RetryStart);
                        }
                    });
                },
            ),
            Problem::Failed(message) => alert(
                ui,
                palette.error,
                "Der Sync konnte nicht gestartet werden",
                |ui| {
                    dim(ui, &message);
                    ui.add_space(6.0);
                    ui.add_enabled_ui(self.job.is_none(), |ui| {
                        if theme::primary(ui, "Erneut versuchen").clicked() {
                            acts.push(Act::RetryStart);
                        }
                    });
                },
            ),
        }
    }

    fn alert_cards(
        &mut self,
        core: &mut Core,
        ui: &mut Ui,
        account: &SyncAccount,
        acts: &mut Vec<Act>,
    ) {
        let palette = theme::palette();
        if self.live.auth_needed {
            alert(ui, palette.warning, "Anmeldung nötig", |ui| {
                dim(
                    ui,
                    &format!(
                        "Die Anmeldung bei {} ist abgelaufen oder wurde widerrufen. Melde dich \
                         im Browser neu an, dann geht der Abgleich weiter.",
                        account.server_url
                    ),
                );
                ui.add_space(6.0);
                if self.relogin.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Warte auf die Anmeldung im Browser…");
                    });
                    let url = self.login_url.lock().ok().and_then(|url| url.clone());
                    if let Some(url) = url {
                        dim(ui, "Öffnet sich kein Browser, öffne diese Adresse selbst:");
                        ui.add(
                            egui::Label::new(RichText::new(&url).monospace().size(12.5))
                                .selectable(true)
                                .wrap(),
                        );
                        if theme::quiet(ui, "Adresse kopieren").clicked() {
                            ui.ctx().copy_text(url);
                        }
                    }
                } else if theme::primary(ui, "Im Browser anmelden").clicked() {
                    acts.push(Act::Login);
                }
            });
        }
        if self.live.key_changed {
            let target = self.target(account, core);
            alert(
                ui,
                palette.error,
                "Der Sync-Schlüssel passt nicht mehr",
                |ui| {
                    dim(
                        ui,
                        "Auf einem anderen Rechner wurde der Schlüssel gewechselt. Gib den neuen \
                     Schlüssel ein, den du dort unter „Schlüssel anzeigen“ siehst. Bis dahin ist \
                     der Sync angehalten.",
                    );
                    ui.add_space(6.0);
                    if let Some(target) = &target {
                        self.recover.ui(core, ui, target);
                    }
                },
            );
        }
        if let Some((german, detail)) = &self.live.error {
            alert(ui, palette.error, "Fehler beim Abgleich", |ui| {
                ui.label(german);
                ui.label(
                    RichText::new(format!("Technische Angabe: {detail}"))
                        .size(12.0)
                        .color(palette.text_dim),
                );
                dim(
                    ui,
                    "Der Abgleich versucht es automatisch später noch einmal.",
                );
            });
        }
        if let Some(shown) = &self.live.plan
            && !matches!(self.dialog, Some(Dialog::Approval))
        {
            let summary = plan_summary(shown);
            alert(
                ui,
                palette.warning,
                "Ein Abgleich wartet auf deine Bestätigung",
                |ui| {
                    dim(ui, &summary);
                    if theme::primary(ui, "Vorschau ansehen").clicked() {
                        acts.push(Act::ShowPlan);
                    }
                },
            );
        }
    }

    fn attention_cards(&mut self, core: &Core, ui: &mut Ui, acts: &mut Vec<Act>) {
        if !self.live.conflicts.is_empty() {
            theme::heading(ui, format!("Konflikte ({})", self.live.conflicts.len()));
            dim(
                ui,
                "An diesen Dateien wurde auf mehreren Rechnern etwas geändert, das sich nicht \
                 selbst zusammenführen lässt. Bis du entscheidest, bleiben sie unverändert.",
            );
            ui.add_space(6.0);
            let names = self.live.names.clone();
            let keys = core.store.keys.clone();
            let dir = core.store.dir().clone();
            let list = move || {
                dir.list()
                    .map(|entries| entries.into_iter().map(|entry| entry.path).collect())
                    .unwrap_or_default()
            };
            for item in &mut self.live.conflicts {
                if let Some((path, resolution)) =
                    attention::conflict_ui(ui, item, &names, &keys, &list)
                {
                    acts.push(Act::Resolve(path, resolution));
                }
            }
        }
        if !self.live.held.is_empty()
            && let Some(choice) = attention::held_ui(ui, &self.live.held)
        {
            match choice {
                sc_sync::plan::DeletionChoice::Apply => {
                    acts.push(Act::Dialog(Dialog::ConfirmDeletions));
                }
                other => acts.push(Act::Deletions(other)),
            }
        }
    }

    fn warning_card(&mut self, core: &mut Core, ui: &mut Ui, acts: &mut Vec<Act>) {
        if self.live.notes().next().is_none() {
            return;
        }
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_heading(ui, "Hinweise");
            for warning in self.live.notes() {
                let note = text::note(warning, &self.live.names);
                note_ui(ui, &note);
                if let sc_sync::plan::Warning::UnknownKeyword { path, keyword, .. } = warning
                    && text::is_use_keychain(keyword)
                    && theme::quiet(ui, "IgnoreUnknown hinzufügen…").clicked()
                {
                    match IgnoreUnknown::prepare(core, path, keyword) {
                        Ok(dialog) => acts.push(Act::Dialog(Dialog::IgnoreUnknown(dialog))),
                        Err(err) => core.error(err),
                    }
                }
                ui.add_space(4.0);
            }
            if self.live.notes().any(super::describes_change)
                && theme::quiet(ui, "Verstanden").clicked()
            {
                acts.push(Act::Acknowledge);
            }
        });
        ui.add_space(8.0);
    }

    fn history_card(&self, ui: &mut Ui) {
        if self.live.rounds.is_empty() {
            return;
        }
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_heading(ui, "Zuletzt geändert");
            let now = SystemTime::now();
            for round in self.live.rounds.iter().rev().take(6) {
                let mut parts = Vec::new();
                if !round.written.is_empty() {
                    let names: Vec<&str> = round
                        .written
                        .iter()
                        .take(4)
                        .map(|(path, _)| path.as_str())
                        .collect();
                    let more = if round.written.len() > 4 { ", …" } else { "" };
                    parts.push(format!(
                        "{} geändert ({}{more})",
                        text::files(round.written.len()),
                        names.join(", ")
                    ));
                }
                if round.published {
                    parts.push("eigener Stand hochgeladen".to_owned());
                }
                ui.label(format!(
                    "{} · {}",
                    text::relative_time(now, round.at),
                    parts.join(" · ")
                ));
            }
        });
        ui.add_space(8.0);
    }

    fn devices_card(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let palette = theme::palette();
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::heading(ui, "Geräte");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(self.runner.is_some() && self.peek.is_none(), |ui| {
                        if theme::quiet(ui, "Aktualisieren").clicked() {
                            acts.push(Act::RefreshDevices);
                        }
                    });
                });
            });
            match &self.known.devices {
                None => dim(ui, "Die Geräteliste wird geladen, sobald der Sync läuft."),
                Some(Err(err)) => {
                    ui.label(RichText::new(err).color(palette.error));
                }
                Some(Ok(devices)) if devices.is_empty() => {
                    dim(ui, "Noch keine Geräte in der Cloud.")
                }
                Some(Ok(devices)) => {
                    for device in devices {
                        device_row(ui, device, self.job.is_none(), acts);
                    }
                }
            }
        });
        ui.add_space(8.0);
    }

    fn settings_card(&mut self, ui: &mut Ui, account: &SyncAccount, acts: &mut Vec<Act>) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_heading(ui, "Einstellungen");
            let mut include = account.include_authorized_keys;
            if ui
                .checkbox(&mut include, "Auch authorized_keys synchronisieren")
                .changed()
            {
                acts.push(Act::AuthorizedKeys(include));
            }
            dim(
                ui,
                "In dieser Datei steht, welche Schlüssel sich auf diesem Rechner anmelden \
                 dürfen. Ist die Option an, gilt auf allen Rechnern dieselbe Liste. Wer den \
                 Sync-Schlüssel hat, kann sie damit ändern. Standardmäßig bleibt die Datei \
                 auf jedem Rechner für sich.",
            );
            ui.add_space(8.0);
            let label = ui.label("Name dieses Rechners");
            let edit = self
                .name_edit
                .get_or_insert_with(|| account.device_name.clone());
            ui.add(
                TextEdit::singleline(edit)
                    .char_limit(super::wizard::MAX_DEVICE_NAME)
                    .desired_width(300.0),
            )
            .labelled_by(label.id);
            let new_name = edit.trim().to_owned();
            let changed = new_name != account.device_name && !new_name.is_empty();
            ui.add_enabled_ui(changed && self.job.is_none(), |ui| {
                if theme::quiet(ui, "Namen speichern").clicked() {
                    acts.push(Act::DeviceName(new_name));
                }
            });
            ui.add_space(8.0);
            ui.label("Nur auf diesem Rechner");
            if self.known.local_only.is_empty() {
                dim(
                    ui,
                    "Keine Dateien. Bei einem Konflikt kannst du eine Datei „nur auf diesem \
                     Rechner“ lassen; sie erscheint dann hier.",
                );
            } else {
                for path in &self.known.local_only {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(path).monospace());
                        ui.add_enabled_ui(self.job.is_none(), |ui| {
                            if theme::quiet(ui, "Wieder synchronisieren").clicked() {
                                acts.push(Act::ForgetLocalOnly(path.clone()));
                            }
                        });
                    });
                }
            }
        });
        ui.add_space(8.0);
    }

    fn account_card(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_heading(ui, "Konto und Schlüssel");
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(self.job.is_none(), |ui| {
                    if theme::quiet(ui, "Schlüssel anzeigen").clicked() {
                        acts.push(Act::Dialog(Dialog::ShowKeyWarning));
                    }
                    ui.add_enabled_ui(self.runner.is_some(), |ui| {
                        if theme::quiet(ui, "Schlüssel wechseln").clicked() {
                            acts.push(Act::Dialog(Dialog::Rotate));
                        }
                    });
                    if theme::danger(ui, "Konto entfernen…").clicked() {
                        acts.push(Act::Dialog(Dialog::RemoveAccount { also_vault: false }));
                    }
                });
            });
        });
    }
}

fn device_row(ui: &mut Ui, device: &DeviceInfo, can_act: bool, acts: &mut Vec<Act>) {
    let palette = theme::palette();
    let name = device
        .name
        .clone()
        .unwrap_or_else(|| format!("Unbekanntes Gerät {}", &device.id.to_string()[..8]));
    ui.horizontal(|ui| {
        ui.label(RichText::new(&name).strong());
        if device.is_self {
            theme::chip(palette.accent_dim).show(ui, |ui| {
                ui.label(
                    RichText::new("dieser Rechner")
                        .size(12.0)
                        .color(palette.accent),
                );
            });
        }
        let (status, color) = match &device.status {
            DeviceStatus::Ok => ("lesbar".to_owned(), palette.success),
            DeviceStatus::WrongKey => ("anderer Schlüssel".to_owned(), palette.warning),
            DeviceStatus::Unreadable(why) => (format!("nicht lesbar ({why})"), palette.error),
        };
        ui.label(RichText::new(status).size(12.5).color(color));
        if let Some(size) = device.size {
            ui.label(
                RichText::new(text::size(size))
                    .size(12.5)
                    .color(palette.text_dim),
            );
        }
        if !device.is_self {
            ui.add_enabled_ui(can_act, |ui| {
                if theme::danger(ui, "Entfernen…").clicked() {
                    acts.push(Act::Dialog(Dialog::RemoveDevice {
                        id: device.id,
                        name: name.clone(),
                    }));
                }
            });
        }
    });
}
