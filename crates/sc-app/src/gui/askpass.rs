//! Dialogs for questions asked by background `ssh` processes.
//!
//! The texts come from `ssh` and from the remote server, so they are shown as
//! plain text only, stripped of control and bidi characters and cut to a
//! limit, and every dialog says which tunnel or action asks.

use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use egui::{Align, Id, Key, Layout, RichText, TextEdit};
use sc_ssh::askpass::{AskKind, AskRequest, AskSource};
use sc_sshdir::meta::TunnelProfile;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::theme;
use crate::core::Core;

/// Longest text of a prompt that is shown.
const MAX_PROMPT: usize = 700;
/// Longest fingerprint or name that is shown.
const MAX_SHORT: usize = 120;
/// How often a waiting dialog checks whether `ssh` still waits.
const POLL: Duration = Duration::from_millis(250);

/// Makes untrusted text safe to show: no control characters (new lines stay
/// when `multiline`), no bidi overrides or invisible format characters, at
/// most `max` characters.
pub fn sanitize(text: &str, max: usize, multiline: bool) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut cut = false;
    let text = text.replace("\r\n", "\n");
    for c in text.chars() {
        let c = match c {
            '\n' | '\r' if multiline => '\n',
            '\n' | '\r' | '\t' => ' ',
            c => c,
        };
        if c != '\n' && (c.is_control() || is_invisible(c)) {
            continue;
        }
        if c == '\n' && out.ends_with("\n\n") {
            continue;
        }
        if count == max {
            cut = true;
            break;
        }
        out.push(c);
        count += 1;
    }
    let mut out = out.trim().to_owned();
    if cut {
        out.push('…');
    }
    out
}

fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Whether the topmost modal was asked to close with Escape. Unlike
/// [`egui::ModalResponse::should_close`] a click on the backdrop does not
/// count, because it would throw away typed text.
pub(super) fn escaped<T>(modal: &egui::ModalResponse<T>) -> bool {
    modal.is_top_modal
        && !modal.any_popup_open
        && modal
            .response
            .ctx
            .input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape))
}

/// Who asks: a title and, for tunnels, the host.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asker {
    title: String,
    host: Option<String>,
}

fn asker(source: &AskSource, tunnels: &BTreeMap<String, TunnelProfile>) -> Asker {
    match source {
        AskSource::Tunnel(id) => match tunnels.get(id) {
            Some(profile) => Asker {
                title: format!("Tunnel „{}“", sanitize(&profile.name, MAX_SHORT, false)),
                host: Some(sanitize(&profile.host, MAX_SHORT, false)),
            },
            None => Asker {
                title: "Ein Tunnel".into(),
                host: None,
            },
        },
        AskSource::Purpose(purpose) => Asker {
            title: match purpose.as_str() {
                "deploy-key" => "Schlüssel auf einen Host übertragen".into(),
                "ssh-add" => "Schlüssel in den SSH-Agenten laden".into(),
                other => sanitize(other, MAX_SHORT, false),
            },
            host: None,
        },
    }
}

struct Pending {
    request: AskRequest,
    asker: Asker,
    prompt: String,
    fingerprint: Option<String>,
}

/// Shows one question after the other.
pub struct AskpassDialogs {
    source: Option<mpsc::Receiver<AskRequest>>,
    incoming: Option<std_mpsc::Receiver<AskRequest>>,
    queue: VecDeque<Pending>,
    input: Zeroizing<String>,
    reveal: bool,
    fresh: bool,
}

impl AskpassDialogs {
    /// `requests` is `None` if `ssh` is not available.
    pub fn new(requests: Option<mpsc::Receiver<AskRequest>>) -> Self {
        Self {
            source: requests,
            incoming: None,
            queue: VecDeque::new(),
            input: Zeroizing::new(String::new()),
            reveal: false,
            fresh: true,
        }
    }

    /// Collects questions; returns whether a new one needs the window shown.
    pub fn logic(&mut self, core: &mut Core) -> bool {
        if let Some(mut source) = self.source.take() {
            let (tx, rx) = std_mpsc::channel();
            let ctx = core.ctx.clone();
            core.runtime().spawn(async move {
                while let Some(request) = source.recv().await {
                    if tx.send(request).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
            self.incoming = Some(rx);
        }
        let mut arrived = false;
        while let Some(request) = self.incoming.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.queue.push_back(Self::pending(core, request));
            arrived = true;
        }
        let before = self.queue.len();
        self.queue
            .retain(|pending| !pending.request.reply.is_closed());
        if arrived || self.queue.len() != before {
            self.next_dialog();
        }
        if !self.queue.is_empty() {
            core.ctx.request_repaint_after(POLL);
        }
        arrived
    }

    fn pending(core: &Core, request: AskRequest) -> Pending {
        let fingerprint = match &request.kind {
            AskKind::HostKey { fingerprint } => fingerprint
                .as_deref()
                .map(|text| sanitize(text, MAX_SHORT, false))
                .filter(|text| !text.is_empty()),
            _ => None,
        };
        Pending {
            asker: asker(&request.source, &core.store.meta.tunnels),
            prompt: sanitize(&request.prompt, MAX_PROMPT, true),
            fingerprint,
            request,
        }
    }

    /// Resets the input when another question comes to the front.
    fn next_dialog(&mut self) {
        self.input.clear();
        self.reveal = false;
        self.fresh = true;
    }

    fn finish(&mut self, ctx: &egui::Context) {
        self.queue.pop_front();
        self.clear_input(ctx);
        self.next_dialog();
    }

    fn clear_input(&mut self, ctx: &egui::Context) {
        self.input.clear();
        // The undo history of the text field would keep the typed text.
        ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(input_id()));
    }

    /// Draws the current dialog on top of every page.
    pub fn ui(&mut self, _core: &mut Core, ctx: &egui::Context) {
        let Some(front) = self.queue.front() else {
            return;
        };
        if front.request.reply.is_closed() {
            self.finish(ctx);
            return;
        }
        let kind = front.request.kind.clone();
        let mut choice = Choice::None;
        let modal = theme::modal(ctx, "askpass-dialog").show(ctx, |ui| {
            ui.set_width(440.0);
            choice = self.content(ui, &kind);
        });
        if matches!(choice, Choice::None) && escaped(&modal) {
            choice = Choice::Cancel;
        }
        self.apply(choice, ctx);
    }

    fn content(&mut self, ui: &mut egui::Ui, kind: &AskKind) -> Choice {
        let Some(front) = self.queue.front() else {
            return Choice::None;
        };
        let palette = theme::palette();
        let mut choice = Choice::None;
        let title = match kind {
            AskKind::HostKey { .. } => "Unbekannter Host-Schlüssel",
            AskKind::Secret => "Eingabe erforderlich",
            AskKind::Confirm => "Rückfrage von ssh",
            AskKind::Notice => "Hinweis von ssh",
        };
        theme::heading(ui, title);
        ui.add_space(2.0);
        let mut who = format!("Gefragt von: {}", front.asker.title);
        if let Some(host) = &front.asker.host {
            who.push_str(&format!(" (Host {host})"));
        }
        ui.add(egui::Label::new(RichText::new(who).color(palette.text_dim)).wrap());
        ui.add_space(8.0);
        match kind {
            AskKind::HostKey { .. } => {
                choice = self.host_key(ui);
            }
            AskKind::Secret => choice = self.secret(ui),
            AskKind::Confirm => {
                prompt_text(ui, &front.prompt);
                ui.add_space(10.0);
                choice = self.buttons(ui, "Ja", "Nein", Choice::Accept, Choice::Reject);
            }
            AskKind::Notice => {
                prompt_text(ui, &front.prompt);
                ui.add_space(10.0);
                if theme::quiet(ui, "Schließen").clicked() {
                    choice = Choice::Cancel;
                }
            }
        }
        if self.queue.len() > 1 {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Weitere Fragen warten: {}", self.queue.len() - 1))
                    .color(palette.text_dim)
                    .size(12.0),
            );
        }
        choice
    }

    fn host_key(&mut self, ui: &mut egui::Ui) -> Choice {
        let palette = theme::palette();
        let Some(front) = self.queue.front() else {
            return Choice::None;
        };
        ui.add(
            egui::Label::new(
                "Dieser Server ist noch nicht bekannt. Vertraue ihm nur, wenn der \
                 Fingerabdruck mit dem übereinstimmt, den du vom Betreiber kennst.",
            )
            .wrap(),
        );
        ui.add_space(8.0);
        if let Some(fingerprint) = &front.fingerprint {
            theme::section_label(ui, "Fingerabdruck");
            let mut copy = false;
            theme::card().fill(palette.input).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(RichText::new(fingerprint).monospace().size(13.0)).wrap(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        copy = theme::quiet(ui, "Kopieren").clicked();
                    });
                });
            });
            if copy {
                ui.ctx().copy_text(fingerprint.clone());
            }
        } else {
            ui.label(RichText::new("ssh hat keinen Fingerabdruck genannt.").color(palette.warning));
        }
        if !front.prompt.is_empty() {
            ui.add_space(6.0);
            egui::CollapsingHeader::new("Meldung von ssh")
                .id_salt("askpass-prompt")
                .default_open(front.asker.host.is_none())
                .show(ui, |ui| prompt_text(ui, &front.prompt));
        }
        ui.add_space(10.0);
        // The default is the safe answer: Enter on the focused button rejects.
        self.buttons(
            ui,
            "Vertrauen und verbinden",
            "Ablehnen",
            Choice::Accept,
            Choice::Reject,
        )
    }

    /// Two buttons, the safe one (`no`) first and focused; Enter never
    /// reaches the unsafe one.
    fn buttons(
        &mut self,
        ui: &mut egui::Ui,
        yes_label: &str,
        no_label: &str,
        yes: Choice,
        no: Choice,
    ) -> Choice {
        let mut choice = Choice::None;
        ui.horizontal(|ui| {
            let reject = ui.button(no_label);
            if self.fresh {
                reject.request_focus();
                self.fresh = false;
            }
            if reject.clicked() {
                choice = no;
            }
            if theme::quiet(ui, yes_label).clicked() {
                choice = yes;
            }
        });
        choice
    }

    fn secret(&mut self, ui: &mut egui::Ui) -> Choice {
        let Some(front) = self.queue.front() else {
            return Choice::None;
        };
        prompt_text(ui, &front.prompt);
        ui.add_space(6.0);
        let field = ui.add(
            TextEdit::singleline(&mut *self.input)
                .id(input_id())
                .password(!self.reveal)
                .desired_width(f32::INFINITY),
        );
        if self.fresh {
            field.request_focus();
            self.fresh = false;
        }
        let submitted = field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
        if submitted {
            field.request_focus();
        }
        ui.checkbox(&mut self.reveal, "Eingabe anzeigen");
        ui.add_space(8.0);
        let mut choice = Choice::None;
        ui.horizontal(|ui| {
            if theme::primary(ui, "OK").clicked() || submitted {
                choice = Choice::Submit;
            }
            if theme::quiet(ui, "Abbrechen").clicked() {
                choice = Choice::Cancel;
            }
        });
        choice
    }

    fn apply(&mut self, choice: Choice, ctx: &egui::Context) {
        if matches!(choice, Choice::None) {
            return;
        }
        let Some(front) = self.queue.front() else {
            return;
        };
        let secret = matches!(front.request.kind, AskKind::Secret);
        let text = if matches!(choice, Choice::Submit) && secret {
            Some(std::mem::take(&mut *self.input))
        } else {
            None
        };
        let Some(Pending { request, .. }) = self.queue.pop_front() else {
            return;
        };
        match (choice, text) {
            (Choice::Submit, Some(text)) => request.reply.secret(text),
            (Choice::Accept, _) => request.reply.accept(),
            (Choice::Reject, _) => request.reply.reject(),
            _ => request.reply.cancel(),
        }
        self.clear_input(ctx);
        self.next_dialog();
    }
}

/// What the user did in a dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    None,
    Submit,
    Accept,
    Reject,
    Cancel,
}

fn input_id() -> Id {
    Id::unique("askpass-input")
}

/// The prompt of `ssh` as plain text in a quiet box.
fn prompt_text(ui: &mut egui::Ui, text: &str) {
    if text.is_empty() {
        return;
    }
    ui.add(egui::Label::new(text).wrap());
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use sc_ssh::askpass::{AskpassServer, client_request};

    use super::*;
    use crate::gui::terminals::TerminalsView;
    use crate::paths::AppPaths;

    #[test]
    fn control_and_bidi_characters_are_removed() {
        let text = "Pass\u{1b}[31mword\u{0}\u{7}: \u{202e}evil\u{2066}\u{200b}x";
        assert_eq!(sanitize(text, 100, false), "Pass[31mword: evilx");
        assert_eq!(sanitize("a\nb\r\nc\td", 100, false), "a b c d");
        assert_eq!(sanitize("a\r\nb\n\n\n\nc", 100, true), "a\nb\n\nc");
    }

    #[test]
    fn long_text_is_cut() {
        let long = "x".repeat(5000);
        let short = sanitize(&long, 700, true);
        assert_eq!(short.chars().count(), 701);
        assert!(short.ends_with('…'));
        assert_eq!(sanitize("äöü", 3, false), "äöü");
    }

    #[test]
    fn askers_are_named_from_the_profile() {
        let mut tunnels = BTreeMap::new();
        tunnels.insert(
            "t1".to_owned(),
            TunnelProfile {
                name: "Daten\u{202e}bank".into(),
                host: "db".into(),
                autostart: false,
                forwards: Vec::new(),
                extra: BTreeMap::new(),
            },
        );
        let known = asker(&AskSource::Tunnel("t1".into()), &tunnels);
        assert_eq!(known.title, "Tunnel „Datenbank“");
        assert_eq!(known.host.as_deref(), Some("db"));
        assert_eq!(
            asker(&AskSource::Tunnel("x".into()), &tunnels).title,
            "Ein Tunnel"
        );
        let purpose = asker(&AskSource::Purpose("ssh-add".into()), &tunnels);
        assert!(purpose.title.contains("Agenten"));
    }

    /// The dialogs, a real askpass server and the window around them.
    struct Rig {
        harness: Harness<'static, State>,
        server: AskpassServer,
        _dir: tempfile::TempDir,
    }

    struct State {
        core: Core,
        dialogs: AskpassDialogs,
        _runtime: tokio::runtime::Runtime,
        arrived: bool,
        /// Drawn below the dialogs once it has a tab.
        terminals: TerminalsView,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let paths = AppPaths::sandbox(dir.path().to_path_buf());
        let (core, _) = Core::new(paths, egui::Context::default(), runtime.handle().clone());
        let (server, requests) = {
            let _guard = runtime.enter();
            AskpassServer::start_in(Some(dir.path()), dir.path().join("helper")).unwrap()
        };
        let state = State {
            core,
            dialogs: AskpassDialogs::new(Some(requests)),
            _runtime: runtime,
            arrived: false,
            terminals: TerminalsView::default(),
        };
        let harness = Harness::builder().with_size([700.0, 460.0]).build_ui_state(
            |ui, state: &mut State| {
                let ctx = ui.ctx().clone();
                state.core.ctx = ctx.clone();
                state.arrived |= state.dialogs.logic(&mut state.core);
                if state.terminals.open_count() > 0 {
                    state.terminals.ui(&mut state.core, ui, true);
                }
                state.dialogs.ui(&mut state.core, &ctx);
                ui.label("Seite darunter");
            },
            state,
        );
        crate::gui::theme::apply(&harness.ctx);
        Rig {
            harness,
            server,
            _dir: dir,
        }
    }

    impl Rig {
        /// Starts a fake `ssh` that asks `prompt`; the answer arrives on the channel.
        fn ask(
            &self,
            source: AskSource,
            prompt: &str,
            mode: Option<&str>,
        ) -> Receiver<Option<String>> {
            let session = self.server.session(source);
            let mut command = tokio::process::Command::new("true");
            session.apply(&mut command);
            let env = |name: &str| {
                command
                    .as_std()
                    .get_envs()
                    .find(|(key, _)| *key == name)
                    .and_then(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
                    .unwrap()
            };
            let endpoint = env(sc_ssh::askpass::ENV_ENDPOINT);
            let token = env(sc_ssh::askpass::ENV_TOKEN);
            let (tx, rx) = std::sync::mpsc::channel();
            let (prompt, mode) = (prompt.to_owned(), mode.map(str::to_owned));
            std::thread::spawn(move || {
                let answer = client_request(&endpoint, &token, &prompt, mode.as_deref())
                    .ok()
                    .flatten()
                    .map(|text| text.to_string());
                let _keep = session;
                let _ = tx.send(answer);
            });
            rx
        }

        fn wait(&mut self, done: impl Fn(&Harness<'static, State>) -> bool) {
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while !done(&self.harness) {
                self.harness.step();
                assert!(std::time::Instant::now() < end, "timeout");
                std::thread::sleep(Duration::from_millis(20));
            }
            self.harness.run_steps(6);
        }

        fn shot(&mut self, name: &str) {
            if let Some(dir) = std::env::var_os("SC_SHOTS") {
                let image = self.harness.render().unwrap();
                image
                    .save(std::path::Path::new(&dir).join(format!("{name}.png")))
                    .unwrap();
            }
        }
    }

    fn shows(rig: &Rig, label: &str) -> bool {
        rig.harness.query_by_label(label).is_some()
    }

    fn answer(rx: &Receiver<Option<String>>) -> Option<String> {
        rx.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    #[test]
    fn a_password_is_typed_and_sent_with_enter() {
        let mut rig = rig();
        let rx = rig.ask(
            AskSource::Purpose("deploy-key".into()),
            "user@db's password:\u{202e} ",
            None,
        );
        rig.wait(|h| h.query_by_label("Eingabe erforderlich").is_some());
        assert!(
            rig.harness.state().arrived,
            "the window is asked to show up"
        );
        assert!(shows(
            &rig,
            "Gefragt von: Schlüssel auf einen Host übertragen"
        ));
        assert!(
            shows(&rig, "user@db's password:"),
            "bidi characters are gone"
        );
        let field = rig
            .harness
            .get_by_role(egui::accesskit::Role::PasswordInput);
        field.type_text("hunter2");
        rig.harness.run_steps(3);
        rig.shot("askpass-secret");
        rig.harness.key_press(Key::Enter);
        rig.harness.run_steps(4);
        assert_eq!(answer(&rx).as_deref(), Some("hunter2"));
        assert!(rig.harness.state().dialogs.input.is_empty());
        assert!(!shows(&rig, "Eingabe erforderlich"));
    }

    #[cfg(unix)]
    #[test]
    fn a_prompt_over_a_focused_terminal_gets_the_keyboard() {
        let mut rig = rig();
        let state = rig.harness.state_mut();
        let command = sc_term::CommandSpec {
            program: "sleep".into(),
            args: vec!["60".into()],
            ..sc_term::CommandSpec::default()
        };
        assert!(state.terminals.run(&mut state.core, "db", command));
        rig.harness.run_steps(4);
        assert!(rig.harness.state().terminals.has_focus());
        let rx = rig.ask(AskSource::Tunnel("t".into()), "Passphrase: ", None);
        rig.wait(|h| h.query_by_label("Eingabe erforderlich").is_some());
        assert!(!rig.harness.state().terminals.has_focus());
        // Typed without a click into the field.
        rig.harness.event(egui::Event::Text("geheim".into()));
        rig.harness.run_steps(2);
        rig.harness.key_press(Key::Enter);
        rig.harness.run_steps(4);
        assert_eq!(answer(&rx).as_deref(), Some("geheim"));
        assert!(rig.harness.state().terminals.has_focus(), "and back");
    }

    #[test]
    fn escape_cancels_a_password_prompt() {
        let mut rig = rig();
        let rx = rig.ask(AskSource::Tunnel("t".into()), "Passphrase: ", None);
        rig.wait(|h| h.query_by_label("Eingabe erforderlich").is_some());
        assert!(shows(&rig, "Gefragt von: Ein Tunnel"));
        rig.harness.key_press(Key::Escape);
        rig.harness.run_steps(4);
        assert_eq!(answer(&rx), None);
        assert!(!shows(&rig, "Eingabe erforderlich"));
    }

    const HOST_KEY: &str = "The authenticity of host 'db (10.0.0.2)' can't be established.\n\
        ED25519 key fingerprint is SHA256:abcDEF123+/xyz.\nAre you sure you want to continue \
        connecting (yes/no/[fingerprint])? ";

    #[test]
    fn a_host_key_is_rejected_by_enter_and_escape() {
        let mut rig = rig();
        let rx = rig.ask(AskSource::Purpose("ssh-add".into()), HOST_KEY, None);
        rig.wait(|h| h.query_by_label("Unbekannter Host-Schlüssel").is_some());
        assert!(shows(&rig, "SHA256:abcDEF123+/xyz"));
        rig.shot("askpass-hostkey");
        rig.harness.key_press(Key::Enter);
        rig.harness.run_steps(4);
        assert_eq!(
            answer(&rx).as_deref(),
            Some("no"),
            "Enter takes the safe answer"
        );

        let rx = rig.ask(AskSource::Purpose("ssh-add".into()), HOST_KEY, None);
        rig.wait(|h| h.query_by_label("Unbekannter Host-Schlüssel").is_some());
        rig.harness.key_press(Key::Escape);
        rig.harness.run_steps(4);
        assert_eq!(answer(&rx), None, "Escape cancels");
    }

    #[test]
    fn a_host_key_is_accepted_only_by_its_button() {
        let mut rig = rig();
        let rx = rig.ask(AskSource::Purpose("ssh-add".into()), HOST_KEY, None);
        rig.wait(|h| h.query_by_label("Unbekannter Host-Schlüssel").is_some());
        rig.harness.get_by_label("Vertrauen und verbinden").click();
        rig.harness.run_steps(4);
        assert_eq!(answer(&rx).as_deref(), Some("yes"));
    }

    #[test]
    fn questions_come_one_after_the_other() {
        let mut rig = rig();
        let first = rig.ask(AskSource::Purpose("ssh-add".into()), "First: ", None);
        rig.wait(|h| h.query_by_label("Eingabe erforderlich").is_some());
        let second = rig.ask(AskSource::Purpose("ssh-add".into()), "Second: ", None);
        rig.wait(|h| h.query_by_label("Weitere Fragen warten: 1").is_some());
        assert!(shows(&rig, "First:"));
        rig.harness.get_by_label("Abbrechen").click();
        rig.harness.run_steps(6);
        assert_eq!(answer(&first), None);
        assert!(shows(&rig, "Second:"));
        rig.harness.get_by_label("Abbrechen").click();
        rig.harness.run_steps(4);
        assert_eq!(answer(&second), None);
    }

    #[test]
    fn a_confirmation_defaults_to_no() {
        let mut rig = rig();
        let rx = rig.ask(
            AskSource::Purpose("ssh-add".into()),
            "Allow use of key id_ed25519?",
            Some("confirm"),
        );
        rig.wait(|h| h.query_by_label("Rückfrage von ssh").is_some());
        rig.shot("askpass-confirm");
        rig.harness.key_press(Key::Enter);
        rig.harness.run_steps(4);
        assert_eq!(answer(&rx), None, "`no` is a failing exit status");

        let rx = rig.ask(
            AskSource::Purpose("ssh-add".into()),
            "Allow use of key id_ed25519?",
            Some("confirm"),
        );
        rig.wait(|h| h.query_by_label("Rückfrage von ssh").is_some());
        rig.harness.get_by_label("Ja").click();
        rig.harness.run_steps(4);
        assert_eq!(answer(&rx).as_deref(), Some("yes"));
    }

    #[cfg(unix)]
    #[test]
    fn a_notice_disappears_when_ssh_stops_waiting() {
        use std::io::Write;
        let mut rig = rig();
        let session = rig.server.session(AskSource::Purpose("ssh-add".into()));
        let mut command = tokio::process::Command::new("true");
        session.apply(&mut command);
        let env = |name: &str| {
            command
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
                .unwrap()
        };
        let request = format!(
            r#"{{"token":"{}","prompt":"Confirm user presence for key ED25519-SK","mode":"none"}}"#,
            env(sc_ssh::askpass::ENV_TOKEN)
        );
        let mut stream =
            std::os::unix::net::UnixStream::connect(env(sc_ssh::askpass::ENV_ENDPOINT)).unwrap();
        stream
            .write_all(&(request.len() as u32).to_be_bytes())
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        rig.wait(|h| h.query_by_label("Hinweis von ssh").is_some());
        assert!(shows(&rig, "Confirm user presence for key ED25519-SK"));
        rig.shot("askpass-notice");
        drop(stream);
        rig.wait(|h| h.query_by_label("Hinweis von ssh").is_none());
        drop(session);
    }
}
