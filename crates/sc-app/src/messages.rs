//! German texts for errors of the library crates (their own messages are
//! English and meant for logs).

use sc_ssh::SshError;
use sc_sshdir::config::EditError;
use sc_sshdir::files::FileError;
use sc_sshdir::keys::KeyError;
use sc_sshdir::meta::MetaError;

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
