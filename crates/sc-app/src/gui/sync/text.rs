//! Plain functions behind the texts of the sync page: German wording for
//! the engine's notes, conflicts and states, times, sizes and names.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use sc_sshdir::config::RiskKind;
use sc_sync::ids::DeviceId;
use sc_sync::merge::ConflictReason;
use sc_sync::plan::{ChangeKind, Warning};
use sc_sync::runner::RunState;

use crate::messages::resolution_problem;

/// How serious a note is, for its color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Good to know.
    Info,
    /// Needs a look.
    Warning,
    /// Could be harmful.
    Risk,
}

/// A note of the engine in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// Short headline.
    pub title: String,
    /// Explanation.
    pub detail: String,
    /// Color.
    pub severity: Severity,
}

/// Names of other devices, by id.
pub type DeviceNames = BTreeMap<DeviceId, String>;

/// The name of a device, or the start of its id.
pub fn device_label(names: &DeviceNames, id: &DeviceId) -> String {
    match names.get(id) {
        Some(name) if !name.is_empty() => name.clone(),
        _ => format!("Gerät {}", &id.to_string()[..8]),
    }
}

/// The wording of the engine's English reasons for skipped paths.
pub fn skip_reason(reason: &str) -> String {
    match reason {
        "symlink" => "Es ist ein symbolischer Link.".into(),
        "unreadable" => "Die Datei ist nicht lesbar.".into(),
        "larger than 1 MiB" => "Die Datei ist größer als 1 MB.".into(),
        "dangling symlink" => "Der Link zeigt ins Leere.".into(),
        "path too long or too deep" => "Der Pfad ist zu lang oder zu tief verschachtelt.".into(),
        "empty or too long name" => "Ein Name ist leer oder zu lang.".into(),
        "unsupported characters" => {
            "Der Name enthält Zeichen, die nicht auf allen Systemen funktionieren.".into()
        }
        "name ends with a dot" => "Der Name endet mit einem Punkt.".into(),
        "reserved name on Windows" => "Der Name ist unter Windows reserviert.".into(),
        "a file and a directory share this name" => {
            "Eine Datei und ein Ordner haben denselben Namen.".into()
        }
        "the local file cannot be synced right now" => {
            "Die lokale Datei kann gerade nicht abgeglichen werden.".into()
        }
        other => other.to_owned(),
    }
}

fn risk_words(kind: RiskKind) -> &'static str {
    match kind {
        RiskKind::Command => "führt beim Verbinden einen Befehl aus",
        RiskKind::Provider => "lädt eine Bibliothek oder nutzt einen frei gewählten Agent-Socket",
        RiskKind::ExternalInclude => "bindet eine Datei außerhalb von ~/.ssh ein",
        RiskKind::HostKeyCheck => "schwächt die Prüfung des Server-Schlüssels",
    }
}

/// Whether a keyword is the one macOS-only option `IgnoreUnknown` can hide.
pub fn is_use_keychain(keyword: &str) -> bool {
    keyword.eq_ignore_ascii_case("UseKeychain")
}

/// The warning in words; `names` resolves device ids.
pub fn note(warning: &Warning, names: &DeviceNames) -> Note {
    let (title, detail, severity) = match warning {
        Warning::UnencryptedKey { path } => (
            format!("Schlüssel ohne Passphrase: {path}"),
            "Der private Schlüssel ist nur durch den Sync-Schlüssel geschützt. Wer den \
             Sync-Schlüssel und Zugriff auf die Cloud hat, kann sich damit überall anmelden. \
             Eine Passphrase kannst du unter „Schlüssel“ setzen."
                .to_owned(),
            Severity::Warning,
        ),
        Warning::UnknownKeyword {
            path,
            keyword,
            platform_specific,
        } => (
            format!("Unbekannte Option „{keyword}“ in {path}"),
            if *platform_specific {
                "Diese Option kennt OpenSSH nur auf manchen Systemen. Wo sie unbekannt ist, \
                 schlägt jeder ssh-Aufruf fehl, solange die Zeile in der Konfiguration steht."
                    .to_owned()
            } else {
                "OpenSSH kennt diese Option nicht. Eine einzige solche Zeile kann jeden \
                 ssh-Aufruf blockieren."
                    .to_owned()
            },
            Severity::Warning,
        ),
        Warning::RiskyLine { path, kind, text } => (
            format!("Heikle Zeile in {path}"),
            format!(
                "Eine Zeile {}: „{}“. Sie stammt aus der synchronisierten Konfiguration. \
                 Prüfe sie, bevor du dich verbindest.",
                risk_words(*kind),
                text.trim()
            ),
            Severity::Risk,
        ),
        Warning::PeerSkipped { device, reason } => (
            format!("Stand von „{}“ nicht genutzt", device_label(names, device)),
            format!(
                "Der Stand dieses Geräts ließ sich in diesem Durchgang nicht verwenden \
                 ({reason}). Seine Dateien gelten deshalb nicht als gelöscht."
            ),
            Severity::Warning,
        ),
        Warning::KeyChanged { device } => (
            format!(
                "„{}“ nutzt einen anderen Schlüssel",
                device_label(names, device)
            ),
            "Der Stand dieses Geräts ist mit einem anderen Sync-Schlüssel verschlüsselt und \
             wird ignoriert, bis dort der aktuelle Schlüssel eingegeben ist."
                .to_owned(),
            Severity::Warning,
        ),
        Warning::CounterRegression {
            device,
            seen,
            found,
        } => (
            format!("Älterer Stand von „{}“", device_label(names, device)),
            format!(
                "Der Stand dieses Geräts ist älter als zuvor (Zähler {found} statt {seen}). \
                 Vermutlich wurde dort ein Backup zurückgespielt oder die Cloud zurückgesetzt. \
                 Er wird ignoriert."
            ),
            Severity::Warning,
        ),
        Warning::PathSkipped { path, reason } => (
            format!("{path} wird nicht synchronisiert"),
            skip_reason(reason),
            Severity::Info,
        ),
        Warning::RemoteEntryRejected {
            device,
            path,
            reason,
        } => (
            format!("{path} von „{}“ übersprungen", device_label(names, device)),
            format!(
                "Diese Datei wurde nicht übernommen. {}",
                skip_reason(reason)
            ),
            Severity::Warning,
        ),
        Warning::CaseCollision { paths } => (
            "Namen unterscheiden sich nur durch Groß-/Kleinschreibung".to_owned(),
            format!(
                "Diese Dateien werden nicht synchronisiert, weil sie auf manchen Systemen \
                 dieselbe Datei wären: {}.",
                paths.join(", ")
            ),
            Severity::Warning,
        ),
        Warning::LocalNotUpdated { path, reason } => (
            format!("{path} nicht aktualisiert"),
            format!(
                "Eine neuere Version konnte hier nicht eingespielt werden. {}",
                skip_reason(reason)
            ),
            Severity::Warning,
        ),
        Warning::InterruptedApply => (
            "Der letzte Abgleich wurde unterbrochen".to_owned(),
            "Beim letzten Mal wurde der Abgleich mitten im Schreiben beendet. Die Dateien \
             werden jetzt neu geprüft; Sicherungen liegen im Datenordner der App."
                .to_owned(),
            Severity::Info,
        ),
    };
    Note {
        title,
        detail,
        severity,
    }
}

/// Why a path is in conflict, in plain words.
pub fn conflict_reason(reason: &ConflictReason) -> String {
    match reason {
        ConflictReason::BothModified => {
            "Die Datei wurde auf beiden Seiten geändert, und die Änderungen lassen sich nicht \
             selbst zusammenführen."
                .into()
        }
        ConflictReason::DeleteVsModify => {
            "Auf einer Seite wurde die Datei gelöscht, auf der anderen geändert.".into()
        }
        ConflictReason::PrivateKey => {
            "Beide Rechner haben einen eigenen privaten Schlüssel mit diesem Namen. Schlüssel \
             werden nie vermischt."
                .into()
        }
        ConflictReason::ConfigBlocks(blocks) => format!(
            "Dieselben Einträge der Konfiguration wurden auf beiden Seiten geändert: {}.",
            blocks.join(", ")
        ),
        ConflictReason::YamlKeys => {
            "Dieselben Einstellungen in ssh-connect.yaml wurden auf beiden Seiten geändert.".into()
        }
        ConflictReason::UnitMismatch => {
            "Privater Schlüssel, öffentlicher Schlüssel und Zertifikat passen auf den beiden \
             Seiten nicht zusammen."
                .into()
        }
    }
}

/// A word for what happens to a file.
pub fn change_word(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "neu",
        ChangeKind::Modified => "geändert",
        ChangeKind::Merged => "zusammengeführt",
        ChangeKind::Deleted => "gelöscht",
    }
}

/// `n` files, singular or plural.
pub fn files(count: usize) -> String {
    if count == 1 {
        "1 Datei".to_owned()
    } else {
        format!("{count} Dateien")
    }
}

/// A size such as `1,5 KB`.
pub fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} Byte");
    }
    let (value, unit) = if bytes < 1024 * 1024 {
        (bytes as f64 / 1024.0, "KB")
    } else {
        (bytes as f64 / (1024.0 * 1024.0), "MB")
    };
    format!("{value:.1} {unit}").replace('.', ",")
}

fn plural(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// A time span such as `5 Minuten`.
pub fn span(duration: Duration) -> String {
    let secs = duration.as_secs();
    match secs {
        0..=59 => plural(secs.max(1), "Sekunde", "Sekunden"),
        60..=3599 => plural(secs / 60, "Minute", "Minuten"),
        3600..=86_399 => plural(secs / 3600, "Stunde", "Stunden"),
        _ => plural(secs / 86_400, "Tag", "Tagen"),
    }
}

/// `then` as a text relative to `now`.
pub fn relative_time(now: SystemTime, then: SystemTime) -> String {
    let ago = now.duration_since(then).unwrap_or_default();
    if ago.as_secs() < 10 {
        return "gerade eben".into();
    }
    let secs = ago.as_secs();
    match secs {
        0..=59 => format!("vor {}", plural(secs, "Sekunde", "Sekunden")),
        60..=3599 => format!("vor {}", plural(secs / 60, "Minute", "Minuten")),
        3600..=86_399 => format!("vor {}", plural(secs / 3600, "Stunde", "Stunden")),
        _ => format!("vor {}", plural(secs / 86_400, "Tag", "Tagen")),
    }
}

/// How the state is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    /// All fine.
    Good,
    /// Working or waiting.
    Busy,
    /// Needs attention.
    Attention,
    /// Broken.
    Bad,
    /// Switched off.
    Off,
}

/// Everything the status words depend on.
#[derive(Debug, Clone)]
pub struct StatusInput {
    /// Automatic sync is switched on.
    pub enabled: bool,
    /// The sync key could not be loaded.
    pub key_missing: bool,
    /// The runner is being started.
    pub starting: bool,
    /// State of the runner, `None` while it does not run.
    pub run: Option<RunState>,
    /// Conflicts, held deletions or a plan wait for a decision.
    pub waiting_for_user: bool,
    /// Time until the next attempt while offline.
    pub retry_in: Option<Duration>,
}

/// The state in words with its color.
pub fn status(input: &StatusInput) -> (StatusKind, String) {
    if input.key_missing {
        return (StatusKind::Bad, "Schlüssel fehlt".into());
    }
    if !input.enabled {
        return (StatusKind::Off, "Pausiert".into());
    }
    if input.starting {
        return (StatusKind::Busy, "Startet".into());
    }
    match input.run {
        None => (StatusKind::Busy, "Startet".into()),
        Some(RunState::Syncing) => (StatusKind::Busy, "Gleicht ab".into()),
        Some(RunState::Offline) => (
            StatusKind::Attention,
            match input.retry_in {
                Some(wait) => format!("Offline: nächster Versuch in {}", span(wait)),
                None => "Offline: nächster Versuch gleich".into(),
            },
        ),
        Some(RunState::NeedsApproval) => (StatusKind::Attention, "Wartet auf dich".into()),
        Some(RunState::AuthNeeded) => (StatusKind::Bad, "Anmeldung nötig".into()),
        Some(RunState::KeyChanged) => (StatusKind::Bad, "Schlüssel passt nicht".into()),
        Some(RunState::Error) => (StatusKind::Bad, "Fehler".into()),
        Some(RunState::Stopped) => (StatusKind::Off, "Angehalten".into()),
        Some(RunState::Idle) if input.waiting_for_user => {
            (StatusKind::Attention, "Wartet auf dich".into())
        }
        Some(RunState::Idle) => (StatusKind::Good, "Aktuell".into()),
    }
}

/// German text for the English error string of a failed round, plus the
/// original as technical detail.
pub fn round_error(text: &str) -> (String, String) {
    let german = if let Some(detail) = text.strip_prefix("invalid resolution: ") {
        resolution_problem(detail)
    } else if text.ends_with("was changed while syncing") {
        "Eine Datei wurde während des Abgleichs geändert. Der Abgleich wird neu geplant.".to_owned()
    } else if text.starts_with("storage: ") {
        "Der Zugriff auf den Server ist fehlgeschlagen. Der Abgleich wird später erneut \
         versucht."
            .to_owned()
    } else if text.starts_with("sync state") {
        "Der lokale Sync-Zustand ist nicht nutzbar.".to_owned()
    } else {
        "Beim Abgleich ist ein Fehler aufgetreten. Er wird später erneut versucht.".to_owned()
    };
    (german, text.to_owned())
}

/// Lower-case ASCII words joined by dashes, for names derived from device
/// names.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// The suggested name for the second version of a key or file: the same
/// folder, `<name>_<device>`.
pub fn suggest_name(path: &str, device_name: &str) -> String {
    let device = slug(device_name);
    let device = if device.is_empty() {
        "anderer-rechner".to_owned()
    } else {
        device
    };
    format!("{path}_{device}")
}

/// Checks the name for the second version. `existing` are the paths in
/// `~/.ssh`.
pub fn check_new_name(name: &str, existing: &[String]) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Bitte einen Namen eingeben.".into());
    }
    if name.ends_with(".pub") {
        return Err(
            "Der Name darf nicht auf „.pub“ enden; die öffentliche Datei folgt dem \
                    Namen des privaten Schlüssels."
                .into(),
        );
    }
    if sc_sync::paths::classify(name, false) != sc_sync::paths::PathClass::Synced {
        return Err(
            "Der Name enthält Zeichen oder Teile, die nicht synchronisiert werden \
                    können. Erlaubt sind Buchstaben, Ziffern und . _ - + @ = ,"
                .into(),
        );
    }
    let lower = name.to_ascii_lowercase();
    let clashes = |other: &String| {
        let other = other.to_ascii_lowercase();
        other == lower
            || other.starts_with(&format!("{lower}/"))
            || lower.starts_with(&format!("{other}/"))
            || other.starts_with(&format!("{lower}."))
    };
    if existing.iter().any(clashes) {
        return Err("Diesen Namen gibt es hier schon.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> DeviceId {
        DeviceId::from_bytes([n; 16])
    }

    #[test]
    fn relative_times() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let back = |s| now - Duration::from_secs(s);
        assert_eq!(relative_time(now, back(3)), "gerade eben");
        assert_eq!(relative_time(now, back(30)), "vor 30 Sekunden");
        assert_eq!(relative_time(now, back(60)), "vor 1 Minute");
        assert_eq!(relative_time(now, back(600)), "vor 10 Minuten");
        assert_eq!(relative_time(now, back(7300)), "vor 2 Stunden");
        assert_eq!(relative_time(now, back(86_400 * 3)), "vor 3 Tagen");
        assert_eq!(
            relative_time(now, now + Duration::from_secs(50)),
            "gerade eben"
        );
    }

    #[test]
    fn sizes() {
        assert_eq!(size(12), "12 Byte");
        assert_eq!(size(1536), "1,5 KB");
        assert_eq!(size(3 * 1024 * 1024), "3,0 MB");
    }

    #[test]
    fn status_words() {
        let base = StatusInput {
            enabled: true,
            key_missing: false,
            starting: false,
            run: Some(RunState::Idle),
            waiting_for_user: false,
            retry_in: None,
        };
        let word = |f: &dyn Fn(&mut StatusInput)| {
            let mut input = base.clone();
            f(&mut input);
            status(&input).1
        };
        assert_eq!(word(&|_| {}), "Aktuell");
        assert_eq!(word(&|i| i.waiting_for_user = true), "Wartet auf dich");
        assert_eq!(word(&|i| i.run = Some(RunState::Syncing)), "Gleicht ab");
        assert_eq!(
            word(&|i| {
                i.run = Some(RunState::Offline);
                i.retry_in = Some(Duration::from_secs(120));
            }),
            "Offline: nächster Versuch in 2 Minuten"
        );
        assert_eq!(
            word(&|i| i.run = Some(RunState::AuthNeeded)),
            "Anmeldung nötig"
        );
        assert_eq!(
            word(&|i| i.run = Some(RunState::KeyChanged)),
            "Schlüssel passt nicht"
        );
        assert_eq!(word(&|i| i.run = Some(RunState::Error)), "Fehler");
        assert_eq!(word(&|i| i.enabled = false), "Pausiert");
        assert_eq!(word(&|i| i.key_missing = true), "Schlüssel fehlt");
    }

    #[test]
    fn every_warning_has_words() {
        let mut names = DeviceNames::new();
        names.insert(id(1), "Laptop".into());
        let warnings = [
            Warning::UnencryptedKey {
                path: "id_a".into(),
            },
            Warning::UnknownKeyword {
                path: "config".into(),
                keyword: "UseKeychain".into(),
                platform_specific: true,
            },
            Warning::RiskyLine {
                path: "config".into(),
                kind: RiskKind::Command,
                text: "  ProxyCommand nc %h %p".into(),
            },
            Warning::PeerSkipped {
                device: id(1),
                reason: "x".into(),
            },
            Warning::KeyChanged { device: id(2) },
            Warning::CounterRegression {
                device: id(1),
                seen: 5,
                found: 3,
            },
            Warning::PathSkipped {
                path: "big".into(),
                reason: "larger than 1 MiB".into(),
            },
            Warning::RemoteEntryRejected {
                device: id(1),
                path: "p".into(),
                reason: "unsupported characters".into(),
            },
            Warning::CaseCollision {
                paths: vec!["A".into(), "a".into()],
            },
            Warning::LocalNotUpdated {
                path: "l".into(),
                reason: "the local file cannot be synced right now".into(),
            },
            Warning::InterruptedApply,
        ];
        for warning in &warnings {
            let note = note(warning, &names);
            assert!(!note.title.is_empty() && !note.detail.is_empty());
            assert!(!note.detail.contains("cannot be"), "{}", note.detail);
        }
        let risky = note(&warnings[2], &names);
        assert!(risky.detail.contains("ProxyCommand nc %h %p"));
        assert_eq!(risky.severity, Severity::Risk);
        assert!(note(&warnings[3], &names).title.contains("Laptop"));
        assert!(note(&warnings[4], &names).title.contains("Gerät 02020202"));
        assert!(note(&warnings[5], &names).detail.contains("3 statt 5"));
    }

    #[test]
    fn names_for_the_second_version() {
        assert_eq!(
            suggest_name("id_ed25519", "Anna's Laptop"),
            "id_ed25519_anna-s-laptop"
        );
        assert_eq!(suggest_name("k/id", ""), "k/id_anderer-rechner");
        let existing = vec!["id_ed25519".to_owned(), "id_ed25519.pub".to_owned()];
        assert!(check_new_name("id_ed25519_x", &existing).is_ok());
        assert!(check_new_name("ID_ED25519", &existing).is_err());
        assert!(check_new_name("", &existing).is_err());
        assert!(check_new_name("a b", &existing).is_err());
        assert!(check_new_name("x.pub", &existing).is_err());
        assert!(check_new_name("../x", &existing).is_err());
    }

    #[test]
    fn round_errors_are_translated() {
        let (german, raw) = round_error("invalid resolution: more than two versions: x");
        assert!(german.contains("mehr als zwei"));
        assert!(raw.starts_with("invalid"));
        assert!(round_error("storage: boom").0.contains("Server"));
    }
}
