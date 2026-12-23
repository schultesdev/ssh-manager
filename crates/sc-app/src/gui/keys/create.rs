//! The dialog "Schlüssel erzeugen".

use egui::{Id, RichText, Ui};
use sc_sshdir::files::SshDir;
use sc_sshdir::keys::{InteractiveKind, KeyKind, Passphrase};

use super::dialogs::Event;
use super::secret::{self, Secret, new_problem};
use crate::gui::theme;

/// Types of keys the dialog offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Ed25519, generated here.
    Ed25519,
    /// ECDSA P-256, generated here.
    EcdsaP256,
    /// ECDSA P-384, generated here.
    EcdsaP384,
    /// ECDSA P-521, generated here.
    EcdsaP521,
    /// RSA with 4096 bits, through `ssh-keygen`.
    Rsa4096,
    /// Ed25519 on a security key, through `ssh-keygen`.
    FidoEd25519,
    /// ECDSA on a security key, through `ssh-keygen`.
    FidoEcdsa,
}

/// How a key is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// In process, in the background.
    InProcess(KeyKind),
    /// By `ssh-keygen` in a terminal tab, which asks for the passphrase.
    Terminal(InteractiveKind),
}

impl Choice {
    /// All choices in display order.
    pub const ALL: [Choice; 7] = [
        Self::Ed25519,
        Self::EcdsaP256,
        Self::EcdsaP384,
        Self::EcdsaP521,
        Self::Rsa4096,
        Self::FidoEd25519,
        Self::FidoEcdsa,
    ];

    /// Name in the selection.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ed25519 => "Ed25519 (empfohlen)",
            Self::EcdsaP256 => "ECDSA P-256",
            Self::EcdsaP384 => "ECDSA P-384",
            Self::EcdsaP521 => "ECDSA P-521",
            Self::Rsa4096 => "RSA 4096",
            Self::FidoEd25519 => "FIDO-Sicherheitsschlüssel (Ed25519)",
            Self::FidoEcdsa => "FIDO-Sicherheitsschlüssel (ECDSA)",
        }
    }

    /// One sentence about when to pick it.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Ed25519 => {
                "Schnell, kurz und sicher. Die richtige Wahl für alle aktuellen Server."
            }
            Self::EcdsaP256 | Self::EcdsaP384 | Self::EcdsaP521 => {
                "Für Server, die Ed25519 nicht kennen. Sonst ist Ed25519 besser."
            }
            Self::Rsa4096 => {
                "Für sehr alte Server. Wird im Terminal erzeugt, dort fragt ssh-keygen die Passphrase ab."
            }
            Self::FidoEd25519 => {
                "Der geheime Teil bleibt auf dem Token (YubiKey o. Ä.). Wird im Terminal erzeugt, dort ist eine Berührung nötig."
            }
            Self::FidoEcdsa => {
                "Wie oben, für Tokens ohne Ed25519. Wird im Terminal erzeugt, dort ist eine Berührung nötig."
            }
        }
    }

    /// File name `ssh` finds on its own.
    pub fn default_name(self) -> &'static str {
        match self {
            Self::Ed25519 => "id_ed25519",
            Self::EcdsaP256 | Self::EcdsaP384 | Self::EcdsaP521 => "id_ecdsa",
            Self::Rsa4096 => "id_rsa",
            Self::FidoEd25519 => "id_ed25519_sk",
            Self::FidoEcdsa => "id_ecdsa_sk",
        }
    }

    /// How the key is made.
    pub fn method(self) -> Method {
        match self {
            Self::Ed25519 => Method::InProcess(KeyKind::Ed25519),
            Self::EcdsaP256 => Method::InProcess(KeyKind::EcdsaP256),
            Self::EcdsaP384 => Method::InProcess(KeyKind::EcdsaP384),
            Self::EcdsaP521 => Method::InProcess(KeyKind::EcdsaP521),
            Self::Rsa4096 => Method::Terminal(InteractiveKind::Rsa { bits: 4096 }),
            Self::FidoEd25519 => Method::Terminal(InteractiveKind::Fido {
                ecdsa: false,
                resident: false,
            }),
            Self::FidoEcdsa => Method::Terminal(InteractiveKind::Fido {
                ecdsa: true,
                resident: false,
            }),
        }
    }
}

/// Files of `~/.ssh` that other programs read; a key must not take their name.
const RESERVED: [&str; 9] = [
    "config",
    "config.local",
    "known_hosts",
    "known_hosts.old",
    "authorized_keys",
    "authorized_keys2",
    "environment",
    "rc",
    "ssh-connect.yaml",
];

/// Whether `name` belongs to a file that is not a key.
pub fn is_reserved(name: &str) -> bool {
    RESERVED.iter().any(|r| r.eq_ignore_ascii_case(name))
}

/// Why `name` cannot be used for a new key, if so (German).
pub fn name_problem(dir: &SshDir, name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("Bitte einen Dateinamen angeben.".into());
    }
    if name != name.trim() {
        return Some("Der Name darf nicht mit einem Leerzeichen beginnen oder enden.".into());
    }
    if name.contains(['/', '\\']) {
        return Some("Nur ein Dateiname, ohne Ordner.".into());
    }
    if name.contains(':') || name.chars().any(char::is_control) {
        return Some("Der Name enthält ungültige Zeichen.".into());
    }
    if name.starts_with(['.', '-']) {
        return Some("Der Name darf nicht mit „.“ oder „-“ beginnen.".into());
    }
    if name.ends_with(".pub") {
        return Some("Der Name darf nicht auf „.pub“ enden.".into());
    }
    if is_reserved(name) {
        return Some(format!("„{name}“ ist der Name einer anderen SSH-Datei."));
    }
    for rel in [name.to_owned(), format!("{name}.pub")] {
        match dir.path(&rel) {
            Ok(path) if path.symlink_metadata().is_ok() => {
                return Some(format!(
                    "„{rel}“ gibt es schon. Bitte einen anderen Namen wählen."
                ));
            }
            Ok(_) => {}
            Err(_) => return Some("Der Name ist als Dateiname ungültig.".into()),
        }
    }
    None
}

/// The usual name of `choice`, or the first free variation of it.
pub fn suggest_name(dir: &SshDir, choice: Choice) -> String {
    let base = choice.default_name();
    let mut candidate = base.to_owned();
    for number in 2..1000 {
        if name_problem(dir, &candidate).is_none() {
            break;
        }
        candidate = format!("{base}_{number}");
    }
    candidate
}

/// `user@computer`, with placeholders where the system tells nothing.
pub fn default_comment() -> String {
    let user = ["USER", "USERNAME", "LOGNAME"]
        .iter()
        .find_map(|var| std::env::var(var).ok())
        .filter(|name| !name.trim().is_empty());
    let host = ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|var| std::env::var(var).ok())
        .or_else(|| {
            ["/etc/hostname", "/proc/sys/kernel/hostname"]
                .iter()
                .find_map(|file| std::fs::read_to_string(file).ok())
        });
    comment_from(user.as_deref(), host.as_deref())
}

fn comment_from(user: Option<&str>, host: Option<&str>) -> String {
    let clean = |text: Option<&str>, fallback: &str| {
        let text = text.map(str::trim).filter(|t| !t.is_empty());
        text.unwrap_or(fallback)
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
    };
    format!("{}@{}", clean(user, "user"), clean(host, "computer"))
}

/// What the user asked for.
pub struct Request {
    /// File name in `~/.ssh`.
    pub name: String,
    /// Comment of the key.
    pub comment: String,
    /// How to make it.
    pub method: Method,
    /// The passphrase; `None` after the deliberate choice for no passphrase
    /// (and for the terminal methods, where `ssh-keygen` asks itself).
    pub passphrase: Option<Passphrase>,
}

/// State of the dialog.
pub struct CreateForm {
    choice: Choice,
    name: String,
    name_edited: bool,
    comment: String,
    pass: Secret,
    repeat: Secret,
    no_pass: bool,
}

impl CreateForm {
    /// A form with the recommended type and a free name.
    pub fn new(dir: &SshDir) -> Self {
        Self {
            choice: Choice::Ed25519,
            name: suggest_name(dir, Choice::Ed25519),
            name_edited: false,
            comment: default_comment(),
            pass: Secret::default(),
            repeat: Secret::default(),
            no_pass: false,
        }
    }

    fn ids() -> [Id; 2] {
        [
            Id::unique("keys-create-pass"),
            Id::unique("keys-create-repeat"),
        ]
    }

    /// Wipes the passphrase buffers and what `egui` remembers of them.
    pub fn close(&mut self, ctx: &egui::Context) {
        self.pass.clear();
        self.repeat.clear();
        for id in Self::ids() {
            secret::forget(ctx, id);
        }
    }

    fn in_process(&self) -> bool {
        matches!(self.choice.method(), Method::InProcess(_))
    }

    /// What keeps the passphrase from being accepted yet (German).
    fn passphrase_problem(&self) -> Option<&'static str> {
        if self.no_pass || !self.in_process() {
            return None;
        }
        new_problem(&self.pass, &self.repeat)
    }

    fn comment_problem(&self) -> Option<&'static str> {
        self.comment
            .chars()
            .any(char::is_control)
            .then_some("Der Kommentar darf keine Steuerzeichen enthalten.")
    }

    /// Draws the dialog content. `busy` while a key is being made; `error`
    /// is the failure of the last try.
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        dir: &SshDir,
        busy: bool,
        error: Option<&str>,
    ) -> Event<Request> {
        let palette = theme::palette();
        let mut event = Event::Idle;
        theme::heading(ui, "Neuen Schlüssel erzeugen");
        ui.add_space(8.0);
        ui.add_enabled_ui(!busy, |ui| {
            ui.label("Art des Schlüssels");
            let before = self.choice;
            egui::ComboBox::from_id_salt("keys-create-kind")
                .selected_text(self.choice.label())
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for choice in Choice::ALL {
                        ui.selectable_value(&mut self.choice, choice, choice.label());
                    }
                });
            if before != self.choice && !self.name_edited {
                self.name = suggest_name(dir, self.choice);
            }
            ui.label(RichText::new(self.choice.hint()).color(palette.text_dim));
            ui.add_space(8.0);

            ui.label("Dateiname in ~/.ssh");
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .id(Id::unique("keys-create-name"))
                    .desired_width(f32::INFINITY),
            );
            if response.changed() {
                self.name_edited = true;
            }
            if let Some(problem) = name_problem(dir, &self.name) {
                ui.label(RichText::new(problem).color(palette.error));
            } else {
                ui.label(
                    RichText::new(format!(
                        "Dazu kommt „{}.pub“ für den öffentlichen Teil.",
                        self.name
                    ))
                    .color(palette.text_dim),
                );
            }
            ui.add_space(8.0);

            ui.label("Kommentar");
            ui.add(
                egui::TextEdit::singleline(&mut self.comment)
                    .id(Id::unique("keys-create-comment"))
                    .desired_width(f32::INFINITY),
            );
            if let Some(problem) = self.comment_problem() {
                ui.label(RichText::new(problem).color(palette.error));
            }
            ui.add_space(8.0);
            self.passphrase_ui(ui);
        });
        if let Some(error) = error {
            ui.add_space(6.0);
            ui.label(RichText::new(error).color(palette.error));
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let ready = name_problem(dir, &self.name).is_none()
                && self.comment_problem().is_none()
                && self.passphrase_problem().is_none();
            let label = if self.in_process() {
                "Erzeugen"
            } else {
                "Im Terminal erzeugen"
            };
            let go = ui.add_enabled_ui(ready && !busy, |ui| theme::primary(ui, label));
            if go.inner.clicked() {
                event = Event::Submit(self.request());
            }
            if theme::quiet(ui, "Abbrechen").clicked() {
                event = Event::Cancel;
            }
            if busy {
                ui.spinner();
                ui.label(RichText::new("Der Schlüssel wird erzeugt …").color(palette.text_dim));
            }
        });
        event
    }

    fn passphrase_ui(&mut self, ui: &mut Ui) {
        let palette = theme::palette();
        if !self.in_process() {
            ui.label(
                RichText::new("Die Passphrase fragt ssh-keygen im Terminal ab.")
                    .color(palette.text_dim),
            );
            return;
        }
        let [pass_id, repeat_id] = Self::ids();
        ui.label("Passphrase");
        ui.add_enabled_ui(!self.no_pass, |ui| {
            secret::field(ui, pass_id, &mut self.pass, "Passphrase");
            secret::field(ui, repeat_id, &mut self.repeat, "Passphrase wiederholen");
        });
        if !self.no_pass
            && !self.pass.is_empty()
            && let Some(problem) = self.passphrase_problem()
        {
            ui.label(RichText::new(problem).color(palette.warning));
        }
        ui.add_space(4.0);
        let before = self.no_pass;
        ui.checkbox(
            &mut self.no_pass,
            "Ohne Passphrase anlegen (nicht empfohlen)",
        );
        if self.no_pass {
            ui.label(
                RichText::new(
                    "Wer die Datei bekommt, kann sich überall anmelden, wo der Schlüssel eingetragen ist.",
                )
                .color(palette.warning),
            );
            if !before {
                self.pass.clear();
                self.repeat.clear();
            }
        }
    }

    /// Takes the typed values; the buffers are emptied.
    fn request(&mut self) -> Request {
        let passphrase = (self.in_process() && !self.no_pass).then(|| self.pass.copy());
        self.pass.clear();
        self.repeat.clear();
        Request {
            name: self.name.clone(),
            comment: self.comment.clone(),
            method: self.choice.method(),
            passphrase,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> (tempfile::TempDir, SshDir) {
        let temp = tempfile::tempdir().unwrap();
        let dir = SshDir::new(temp.path().join(".ssh"));
        (temp, dir)
    }

    #[test]
    fn names_are_checked() {
        let (_temp, dir) = dir();
        std::fs::create_dir(dir.root()).unwrap();
        std::fs::write(dir.root().join("taken"), "x").unwrap();
        std::fs::write(dir.root().join("half.pub"), "x").unwrap();
        assert_eq!(name_problem(&dir, "fresh"), None);
        for bad in [
            "",
            " x",
            "a/b",
            "a\\b",
            "a:b",
            ".hidden",
            "-x",
            "x.pub",
            "taken",
            "half",
            "x.",
            "config",
            "Known_Hosts",
            "authorized_keys",
        ] {
            assert!(name_problem(&dir, bad).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn suggestions_skip_taken_names() {
        let (_temp, dir) = dir();
        assert_eq!(suggest_name(&dir, Choice::Ed25519), "id_ed25519");
        std::fs::create_dir(dir.root()).unwrap();
        std::fs::write(dir.root().join("id_ed25519"), "x").unwrap();
        assert_eq!(suggest_name(&dir, Choice::Ed25519), "id_ed25519_2");
        assert_eq!(suggest_name(&dir, Choice::Rsa4096), "id_rsa");
    }

    #[test]
    fn the_comment_has_a_fallback() {
        assert_eq!(comment_from(Some("anna"), Some("laptop\n")), "anna@laptop");
        assert_eq!(comment_from(None, Some("  ")), "user@computer");
    }

    #[test]
    fn only_the_recommended_choices_are_made_in_process() {
        let in_process: Vec<Choice> = Choice::ALL
            .into_iter()
            .filter(|c| matches!(c.method(), Method::InProcess(_)))
            .collect();
        assert_eq!(in_process.len(), 4);
        assert_eq!(Choice::ALL[0], Choice::Ed25519);
    }

    #[test]
    fn passphrase_rules() {
        let (_temp, dir) = dir();
        let mut form = CreateForm::new(&dir);
        assert!(form.passphrase_problem().is_some());
        for (secret, text) in [(&mut form.pass, "geheim"), (&mut form.repeat, "geheim")] {
            egui::TextBuffer::insert_text(secret, text, egui::text::CharIndex(0));
        }
        assert_eq!(form.passphrase_problem(), None);
        form.repeat.clear();
        assert!(form.passphrase_problem().is_some());
        form.no_pass = true;
        assert_eq!(form.passphrase_problem(), None);
        let request = form.request();
        assert!(request.passphrase.is_none());
        assert!(form.pass.is_empty());
    }
}
