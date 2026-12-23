//! German texts for errors of the library crates (their own messages are
//! English and meant for logs).

use oc_storage::StorageError;
use sc_ssh::SshError;
use sc_sshdir::config::EditError;
use sc_sshdir::files::FileError;
use sc_sshdir::keys::KeyError;
use sc_sshdir::meta::MetaError;
use sc_sync::error::SyncError;
use sc_sync::key::KeyParseError;

/// A text for the user.
pub trait Message {
    /// The German text.
    fn message(&self) -> String;
}

impl Message for FileError {
    fn message(&self) -> String {
        match self {
            Self::Io { path, source } => format!("{path}: {source}"),
            Self::Changed(path) => format!(
                "{path} wurde inzwischen von einem anderen Programm geändert. \
                 Der aktuelle Stand ist neu geladen, bitte noch einmal versuchen."
            ),
            Self::InvalidPath(path) => format!("Ungültiger Dateiname: {path}"),
            Self::Symlink(path) => {
                format!("{path} ist ein symbolischer Link und wird nicht verändert.")
            }
        }
    }
}

impl Message for MetaError {
    fn message(&self) -> String {
        match self {
            Self::Yaml(err) => format!("ssh-connect.yaml ist nicht lesbar: {err}"),
            Self::TooNew(version) => format!(
                "ssh-connect.yaml stammt von einer neueren Programmversion (Format {version}). \
                 Bitte SSH-Connect aktualisieren."
            ),
        }
    }
}

impl Message for EditError {
    fn message(&self) -> String {
        match self {
            Self::NoSuchBlock(_) | Self::NoSuchDirective(_) => {
                "Der Eintrag ist nicht mehr vorhanden. Bitte die Ansicht neu laden.".into()
            }
            Self::NotHost => "Das ist kein Host-Eintrag.".into(),
            Self::GlobalBlock => "Der allgemeine Bereich kann nicht gelöscht werden.".into(),
            Self::NoArgs => "Es fehlt ein Wert.".into(),
            Self::LineBreak => "Werte dürfen keinen Zeilenumbruch enthalten.".into(),
            Self::BadKeyword(word) => format!("Ungültige Option: {word}"),
            Self::NotABlock => "Der Text muss mit einer Host- oder Match-Zeile beginnen.".into(),
            Self::LastPattern => {
                "Der letzte Name eines Eintrags kann nicht entfernt werden.".into()
            }
        }
    }
}

impl Message for KeyError {
    fn message(&self) -> String {
        match self {
            Self::File(err) => err.message(),
            Self::Key(detail) => format!("Der Schlüssel konnte nicht verarbeitet werden: {detail}"),
            Self::NotAKey(name) => format!("{name} ist kein privater Schlüssel."),
            Self::Exists(name) => format!("{name} gibt es schon."),
            Self::InvalidName(name) => format!("Ungültiger Name für einen Schlüssel: {name}"),
            Self::BadPassphrase => "Die Passphrase ist falsch.".into(),
            Self::PassphraseRequired => {
                "Der Schlüssel ist verschlüsselt, bitte die aktuelle Passphrase eingeben.".into()
            }
            Self::NotEncrypted => "Der Schlüssel hat keine Passphrase.".into(),
            Self::EmptyPassphrase => "Die Passphrase darf nicht leer sein.".into(),
            Self::InvalidComment => "Der Kommentar enthält Steuerzeichen.".into(),
            Self::Unsupported(name) => format!(
                "{name} liegt in einem alten Format vor. Bitte mit ssh-keygen im Terminal ändern."
            ),
            Self::Verify(detail) => {
                format!("Die Kontrolle des geschriebenen Schlüssels ist fehlgeschlagen: {detail}")
            }
        }
    }
}

impl Message for SshError {
    fn message(&self) -> String {
        match self {
            Self::NotInstalled(name) if name.starts_with("ssh-connect-helper") => {
                "Das Hilfsprogramm ssh-connect-helper fehlt neben SSH-Connect. \
                 Bitte SSH-Connect neu installieren."
                    .into()
            }
            Self::NotInstalled(name) => {
                format!("{name} wurde nicht gefunden. Bitte den OpenSSH-Client installieren.")
            }
            Self::InvalidAlias(alias) => {
                format!("Der Name „{alias}“ enthält Zeichen, die hier nicht erlaubt sind.")
            }
            Self::Invalid(detail) => format!("Ungültige Angabe: {detail}"),
            Self::Failed { program, message } => format!("{program}: {message}"),
            Self::NoAgent => "Es läuft kein SSH-Agent.".into(),
            Self::Io(err) => err.to_string(),
        }
    }
}

impl Message for StorageError {
    fn message(&self) -> String {
        match self {
            Self::Network {
                connectivity: true, ..
            } => "Der Server ist nicht erreichbar.".into(),
            Self::Network { message, .. } => format!("Netzwerkfehler: {message}"),
            Self::Auth {
                connectivity: true, ..
            } => "Der Anmeldedienst ist nicht erreichbar.".into(),
            Self::Auth { message, .. } => format!("Die Anmeldung ist fehlgeschlagen: {message}"),
            Self::Unauthorized => "Die Anmeldung ist abgelaufen oder ungültig.".into(),
            Self::Forbidden => "Dafür fehlt die Berechtigung auf dem Server.".into(),
            Self::NotFound => {
                "Der Ordner oder die Datei wurde auf dem Server nicht gefunden.".into()
            }
            Self::PreconditionFailed => {
                "Die Datei wurde inzwischen auf dem Server geändert.".into()
            }
            Self::Locked => "Die Datei ist auf dem Server gesperrt.".into(),
            Self::Throttled { .. } => {
                "Der Server bremst Anfragen. Der nächste Versuch kommt später.".into()
            }
            Self::Server { code } => format!("Der Server meldet einen Fehler ({code})."),
            Self::Status { code } => format!("Unerwartete Antwort des Servers ({code})."),
            Self::InvalidUrl { url, .. } => format!("Ungültige Adresse: {url}"),
            Self::InvalidPath { path, .. } => format!("Ungültiger Pfad: {path}"),
            Self::Protocol(detail) => format!("Unerwartete Antwort des Servers: {detail}"),
            _ => "Beim Zugriff auf den Server ist ein Fehler aufgetreten.".into(),
        }
    }
}

/// Explains in German why the engine refused a conflict resolution; `detail`
/// is its English text.
pub fn resolution_problem(detail: &str) -> String {
    if detail.contains("more than two versions") {
        "Es gibt mehr als zwei verschiedene Versionen. Entscheide dich zuerst für eine \
         von ihnen; die übrigen kannst du danach getrennt behandeln."
            .into()
    } else if detail.contains("cannot be used as a new name") {
        "Der neue Name ist nicht möglich: Er ist schon vergeben oder enthält Zeichen, \
         die nicht synchronisiert werden können."
            .into()
    } else if detail.contains("the other version is a deletion") {
        "Die andere Version ist eine Löschung, sie kann nicht unter neuem Namen \
         behalten werden."
            .into()
    } else if detail.contains("no readable vault") {
        "Von diesem Gerät liegt kein lesbarer Stand mehr in der Cloud.".into()
    } else {
        format!("Die Entscheidung geht nicht ({detail}).")
    }
}

impl Message for SyncError {
    fn message(&self) -> String {
        match self {
            Self::Storage(err) => err.message(),
            Self::Files(err) => err.message(),
            Self::Vault(err) => format!(
                "Der Stand in der Cloud ist beschädigt oder stammt von einer neueren \
                 Programmversion: {err}"
            ),
            Self::Random(_) => "Das System liefert keine Zufallszahlen.".into(),
            Self::State(detail) => format!("Der lokale Sync-Zustand ist nicht nutzbar: {detail}"),
            Self::KeyChanged => {
                "Der Sync-Schlüssel wurde auf einem anderen Rechner gewechselt.".into()
            }
            Self::ApprovalRequired => "Der Abgleich muss zuerst bestätigt werden.".into(),
            Self::Changed(path) => format!(
                "{path} wurde während des Abgleichs geändert. Der Abgleich wird neu geplant."
            ),
            Self::InvalidResolution(detail) => resolution_problem(detail),
            Self::UnknownDevice => "Zu diesem Gerät gibt es keine Daten mehr.".into(),
            Self::OwnDevice => {
                "Die Daten dieses Rechners können hier nicht entfernt werden.".into()
            }
        }
    }
}

impl Message for KeyParseError {
    fn message(&self) -> String {
        match self {
            Self::Version => "Dieser Schlüssel stammt von einer neueren Version von \
                              SSH-Connect. Bitte aktualisiere die App."
                .into(),
            Self::Format => "Das sieht nicht wie ein Sync-Schlüssel aus. Er beginnt mit \
                             „SC1-“ und besteht aus Gruppen von Buchstaben und Ziffern."
                .into(),
            Self::Checksum => "Die Prüfsumme stimmt nicht. Vermutlich hat sich ein Tippfehler \
                               eingeschlichen, bitte prüfe den Schlüssel noch einmal."
                .into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_refusals_are_explained() {
        assert!(resolution_problem("more than two versions: settle").contains("mehr als zwei"));
        assert!(resolution_problem("x cannot be used as a new name").contains("neue Name"));
        assert!(resolution_problem("the other version is a deletion").contains("Löschung"));
        assert!(resolution_problem("odd").contains("odd"));
    }

    #[test]
    fn key_parse_errors_differ() {
        let texts: Vec<String> = [
            KeyParseError::Version,
            KeyParseError::Format,
            KeyParseError::Checksum,
        ]
        .iter()
        .map(Message::message)
        .collect();
        assert!(texts[0] != texts[1] && texts[1] != texts[2]);
    }

    #[test]
    fn storage_errors_are_german() {
        let offline = StorageError::Network {
            message: "x".into(),
            connectivity: true,
        };
        assert!(offline.message().contains("nicht erreichbar"));
        assert!(SyncError::KeyChanged.message().contains("Schlüssel"));
    }
}
