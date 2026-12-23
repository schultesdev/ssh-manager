//! Key management: list, agent state, creating, importing and the actions
//! per key. Everything slow runs in the background through [`Core::spawn`].

mod create;
mod dialogs;
mod list;
mod ops;
mod secret;
mod usage;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use egui::{Context, Id, Ui};
use sc_ssh::agent::{Agent, AgentState};
use sc_ssh::deploy::{Deployed, deploy_public_key};
use sc_ssh::{SshContext, SshError, find_tool};
use sc_sshdir::keys::{Encrypted, KeyInfo, keygen_argv};
use sc_term::CommandSpec;

use self::create::{CreateForm, Method};
use self::dialogs::{DeleteForm, DeployForm, Event, PassphraseForm, PublicView, UseForm};
use self::list::{Act, Row};
use self::ops::{Env, Imported};
use self::usage::Usage;
use super::theme;
use crate::core::{Action, Core};
use crate::messages::Message;
use crate::store::Store;
use crate::task::{self, Task};

/// What a finished background job achieved.
#[derive(Debug)]
enum Done {
    Generated(String),
    Passphrase {
        name: String,
        change: PassphraseChange,
    },
    Deleted(String),
    Imported(Imported),
    PubCreated(String),
    Deployed {
        name: String,
        alias: String,
        how: Deployed,
    },
    AgentLoaded(String),
    AgentRemoved(String),
}

/// What happened to a passphrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PassphraseChange {
    Set,
    Changed,
    Removed,
}

impl Done {
    /// The message for the user (German).
    fn text(&self) -> String {
        match self {
            Self::Generated(name) => format!("Der Schlüssel „{name}“ wurde erzeugt."),
            Self::Passphrase { name, change } => {
                let what = match change {
                    PassphraseChange::Set => "gesetzt",
                    PassphraseChange::Changed => "geändert",
                    PassphraseChange::Removed => "entfernt",
                };
                format!("Die Passphrase von „{name}“ wurde {what}.")
            }
            Self::Deleted(name) => format!("Der Schlüssel „{name}“ wurde gelöscht."),
            Self::Imported(imported) => {
                let mut text = format!("Der Schlüssel wurde als „{}“ importiert.", imported.name);
                if imported.pub_mismatch {
                    text.push_str(
                        " Die .pub-Datei daneben gehörte nicht dazu und wurde nicht übernommen.",
                    );
                }
                text
            }
            Self::PubCreated(name) => format!("Die Datei {name}.pub wurde erstellt."),
            Self::Deployed {
                name,
                alias,
                how: Deployed::Added,
            } => format!("Der Schlüssel „{name}“ ist jetzt auf „{alias}“ eingetragen."),
            Self::Deployed {
                name,
                alias,
                how: Deployed::AlreadyPresent,
            } => format!("Der Schlüssel „{name}“ war auf „{alias}“ schon eingetragen."),
            Self::AgentLoaded(name) => format!("„{name}“ ist jetzt im Agent geladen."),
            Self::AgentRemoved(name) => format!("„{name}“ wurde aus dem Agent entfernt."),
        }
    }

    /// Whether files in `~/.ssh` changed.
    fn changes_files(&self) -> bool {
        !matches!(
            self,
            Self::Deployed { .. } | Self::AgentLoaded(_) | Self::AgentRemoved(_)
        )
    }
}

type Outcome = Result<Done, String>;
type AgentResult = Result<AgentState, String>;

/// The open dialog, if any.
#[derive(Default)]
enum Dialog {
    #[default]
    None,
    Create(CreateForm),
    Passphrase(PassphraseForm),
    Delete(DeleteForm),
    Public(PublicView),
    Deploy(DeployForm),
    Use(UseForm),
}

/// What a dialog asks the page to do.
enum Next {
    Idle,
    Cancel,
    Create(create::Request),
    Passphrase(dialogs::PassphraseRequest),
    Delete(String, bool),
    CopyPublic(String),
    Deploy(dialogs::DeployRequest),
    Use(crate::store::Change),
}

/// The page "Schlüssel".
#[derive(Default)]
pub struct KeysView {
    usage: Usage,
    signature: Option<u64>,
    agent: Option<AgentResult>,
    agent_task: Option<Task<AgentResult>>,
    seen_pass: Option<u64>,
    dialog: Dialog,
    error: Option<String>,
    job: Option<Task<Outcome>>,
    picker: Option<Task<Option<PathBuf>>>,
}

impl KeysView {
    /// Draws the page.
    pub fn ui(&mut self, core: &mut Core, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll(core, &ctx);
        self.opened(core, &ctx);
        self.refresh_usage(&core.store);
        let busy = self.job.is_some();
        let mut acts = Vec::new();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::content_column(ui, |ui| {
                    acts.extend(list::header(ui, busy || self.picker.is_some()));
                    ui.add_space(8.0);
                    acts.extend(list::agent_card(ui, self.agent.as_ref()));
                    ui.add_space(8.0);
                    if core.store.keys.is_empty() {
                        let hint =
                            "Erzeuge einen neuen Schlüssel oder importiere einen vorhandenen.";
                        let text = theme::palette().text;
                        if theme::empty_state(
                            ui,
                            "Noch keine Schlüssel",
                            text,
                            hint,
                            Some("Schlüssel erzeugen"),
                        ) {
                            acts.push(Act::New);
                        }
                    }
                    for key in &core.store.keys {
                        let uses = self.usage.get(&key.name).map_or(&[][..], Vec::as_slice);
                        let row = Row {
                            key,
                            uses,
                            loaded: self.loaded(key),
                            busy,
                        };
                        acts.extend(list::key_card(ui, &row));
                        ui.add_space(8.0);
                    }
                });
            });
        self.dialog_ui(core, &ctx);
        for act in acts {
            self.handle(core, &ctx, act);
        }
    }

    // ---------------------------------------------------------- bookkeeping

    /// Collects finished background work.
    fn poll(&mut self, core: &mut Core, ctx: &Context) {
        if let Some(result) = task::take(&mut self.job) {
            match result {
                Ok(Ok(done)) => self.finish(core, ctx, &done),
                Ok(Err(message)) => self.fail(core, message),
                Err(lost) => self.fail(core, lost.to_string()),
            }
        }
        if let Some(result) = task::take(&mut self.agent_task) {
            self.agent = Some(result.unwrap_or_else(|lost| Err(lost.to_string())));
        }
        if let Some(Ok(Some(path))) = task::take(&mut self.picker) {
            self.run(core, move |env| env.import(&path).map(Done::Imported));
        }
    }

    /// Asks the agent again when the page is shown after another one, and
    /// wipes dialogs with passphrases that were left open.
    fn opened(&mut self, core: &Core, ctx: &Context) {
        let pass = ctx.cumulative_pass_nr();
        let fresh = self.seen_pass.is_none_or(|last| last + 1 < pass);
        self.seen_pass = Some(pass);
        if fresh {
            if matches!(self.dialog, Dialog::Create(_) | Dialog::Passphrase(_)) {
                self.close_dialog(ctx);
            }
            self.refresh_agent(core);
        }
    }

    /// Recomputes which hosts use which key if configuration or keys changed.
    fn refresh_usage(&mut self, store: &Store) {
        let signature = signature(store);
        if self.signature != Some(signature) {
            self.signature = Some(signature);
            self.usage = usage::compute(&store.tree, store.dir().root(), store.home(), &store.keys);
            if let Dialog::Use(form) = &mut self.dialog {
                form.invalidate();
            }
        }
    }

    fn loaded(&self, key: &KeyInfo) -> Option<bool> {
        let Some(Ok(state)) = &self.agent else {
            return None;
        };
        let fingerprint = key.fingerprint_sha256.as_deref()?;
        Some(match state {
            AgentState::Keys(held) => held.iter().any(|k| k.fingerprint == fingerprint),
            _ => false,
        })
    }

    fn refresh_agent(&mut self, core: &Core) {
        if self.agent_task.is_some() {
            return;
        }
        match core
            .ssh
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|ctx| agent_for(ctx).map_err(|e| e.message()))
        {
            Ok(agent) => {
                self.agent_task = Some(
                    core.spawn(async move { agent.list().await.map_err(|err| err.message()) }),
                );
            }
            Err(message) => self.agent = Some(Err(message)),
        }
    }

    /// Starts a file operation on a blocking thread.
    fn run(&mut self, core: &Core, work: impl FnOnce(Env) -> Outcome + Send + 'static) {
        let env = Env::of(core);
        self.job = Some(core.spawn(async move {
            tokio::task::spawn_blocking(move || work(env))
                .await
                .unwrap_or_else(|_| Err(task::TaskLost.to_string()))
        }));
    }

    fn finish(&mut self, core: &mut Core, ctx: &Context, done: &Done) {
        if done.changes_files() {
            core.store.reload();
            core.act(Action::SyncNow);
        }
        core.success(done.text());
        if let Done::Imported(imported) = done
            && imported.pub_mismatch
        {
            core.warn("Die .pub-Datei neben dem Schlüssel gehört zu einem anderen Schlüssel.");
        }
        self.close_dialog(ctx);
        self.refresh_agent(core);
    }

    /// Inline in dialogs with a form, otherwise as a message.
    fn fail(&mut self, core: &mut Core, message: String) {
        if matches!(self.dialog, Dialog::Create(_) | Dialog::Passphrase(_)) {
            self.error = Some(message);
        } else {
            core.error(message);
        }
        self.refresh_agent(core);
    }

    fn close_dialog(&mut self, ctx: &Context) {
        match &mut self.dialog {
            Dialog::Create(form) => form.close(ctx),
            Dialog::Passphrase(form) => form.close(ctx),
            _ => {}
        }
        self.dialog = Dialog::None;
        self.error = None;
    }

    fn open(&mut self, ctx: &Context, dialog: Dialog) {
        self.close_dialog(ctx);
        self.dialog = dialog;
    }

    // -------------------------------------------------------------- dialogs

    fn dialog_ui(&mut self, core: &mut Core, ctx: &Context) {
        if matches!(self.dialog, Dialog::None) {
            return;
        }
        let busy = self.job.is_some();
        let backups = core.paths.backups_dir().display().to_string();
        let aliases = dialogs::aliases(&core.store);
        let mut next = Next::Idle;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(18));
        let modal = egui::Modal::new(Id::unique("keys-dialog"))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(460.0);
                let error = self.error.as_deref();
                next = match &mut self.dialog {
                    Dialog::None => Next::Idle,
                    Dialog::Create(form) => match form.ui(ui, core.store.dir(), busy, error) {
                        Event::Idle => Next::Idle,
                        Event::Cancel => Next::Cancel,
                        Event::Submit(request) => Next::Create(request),
                    },
                    Dialog::Passphrase(form) => match form.ui(ui, busy, error) {
                        Event::Idle => Next::Idle,
                        Event::Cancel => Next::Cancel,
                        Event::Submit(request) => Next::Passphrase(request),
                    },
                    Dialog::Delete(form) => match form.ui(ui, &backups, busy) {
                        Event::Idle => Next::Idle,
                        Event::Cancel => Next::Cancel,
                        Event::Submit((name, purge)) => Next::Delete(name, purge),
                    },
                    Dialog::Public(view) => match view.ui(ui) {
                        Event::Idle => Next::Idle,
                        Event::Cancel => Next::Cancel,
                        Event::Submit(()) => Next::CopyPublic(view.text().to_owned()),
                    },
                    Dialog::Deploy(form) => match form.ui(ui, &aliases, busy) {
                        Event::Idle => Next::Idle,
                        Event::Cancel => Next::Cancel,
                        Event::Submit(request) => Next::Deploy(request),
                    },
                    Dialog::Use(form) => match form.ui(ui, &core.store, error) {
                        Event::Idle => Next::Idle,
                        Event::Cancel => Next::Cancel,
                        Event::Submit(change) => Next::Use(change),
                    },
                };
            });
        if modal.should_close() && matches!(next, Next::Idle) {
            next = Next::Cancel;
        }
        self.apply(core, ctx, next);
    }

    fn apply(&mut self, core: &mut Core, ctx: &Context, next: Next) {
        self.error = match next {
            Next::Idle => return,
            _ => None,
        };
        match next {
            Next::Idle => {}
            Next::Cancel => self.close_dialog(ctx),
            Next::Create(request) => self.create(core, ctx, request),
            Next::Passphrase(request) => {
                let change = match (&request.old, &request.new) {
                    (_, None) => PassphraseChange::Removed,
                    (None, Some(_)) => PassphraseChange::Set,
                    (Some(_), Some(_)) => PassphraseChange::Changed,
                };
                self.run(core, move |env| {
                    env.change_passphrase(&request.name, request.old.as_ref(), request.new.as_ref())
                        .map(|_| Done::Passphrase {
                            name: request.name,
                            change,
                        })
                });
            }
            Next::Delete(name, purge) => {
                self.run(core, move |env| {
                    env.delete(&name, purge).map(|()| Done::Deleted(name))
                });
            }
            Next::CopyPublic(text) => {
                ctx.copy_text(text);
                core.success("Öffentlicher Schlüssel kopiert.");
            }
            Next::Deploy(request) => self.deploy(core, request),
            Next::Use(change) => match core.store.commit(&change, "Schlüssel zuweisen") {
                Ok(()) => {
                    core.success(format!(
                        "Der Schlüssel wird jetzt in {} verwendet.",
                        change.file()
                    ));
                    core.act(Action::SyncNow);
                    self.close_dialog(ctx);
                }
                Err(err) => self.error = Some(err.to_string()),
            },
        }
    }

    fn create(&mut self, core: &mut Core, ctx: &Context, request: create::Request) {
        match request.method {
            Method::InProcess(kind) => {
                self.run(core, move |env| {
                    env.generate(
                        &request.name,
                        kind,
                        &request.comment,
                        request.passphrase.as_ref(),
                    )
                    .map(|_| Done::Generated(request.name))
                });
            }
            Method::Terminal(kind) => {
                let result = core
                    .store
                    .dir()
                    .path(&request.name)
                    .map_err(|err| err.message())
                    .and_then(|path| {
                        keygen_argv(kind, &path, &request.comment).map_err(|err| err.message())
                    })
                    .and_then(terminal_command);
                match result {
                    Ok(command) => {
                        core.act(Action::RunInTab {
                            title: format!("ssh-keygen {}", request.name),
                            command,
                        });
                        self.close_dialog(ctx);
                    }
                    Err(message) => self.error = Some(message),
                }
            }
        }
    }

    fn deploy(&mut self, core: &mut Core, request: dialogs::DeployRequest) {
        let ssh = match &core.ssh {
            Ok(ssh) => ssh.clone(),
            Err(message) => {
                core.error(message.clone());
                return;
            }
        };
        let Some(line) = find_key(core, &request.name).and_then(|key| key.public_openssh.clone())
        else {
            core.error("Der öffentliche Schlüssel ist nicht verfügbar.");
            return;
        };
        self.job = Some(core.spawn(async move {
            deploy_public_key(&ssh, &request.alias, &line)
                .await
                .map(|how| Done::Deployed {
                    name: request.name,
                    alias: request.alias,
                    how,
                })
                .map_err(|err| err.message())
        }));
    }

    // -------------------------------------------------------------- actions

    fn handle(&mut self, core: &mut Core, ctx: &Context, act: Act) {
        match act {
            Act::New => {
                let form = CreateForm::new(core.store.dir());
                self.open(ctx, Dialog::Create(form));
            }
            Act::Import => self.pick_file(core),
            Act::RefreshAgent => self.refresh_agent(core),
            Act::Copy { text, what } => {
                ctx.copy_text(text);
                core.success(format!("{what} kopiert."));
            }
            Act::ShowPublic(name) => {
                if let Some(text) = find_key(core, &name).and_then(|key| key.public_openssh.clone())
                {
                    self.open(ctx, Dialog::Public(PublicView::new(&name, text)));
                }
            }
            Act::Deploy(name) => self.open(ctx, Dialog::Deploy(DeployForm::new(&name))),
            Act::Agent { name, load } => self.agent_action(core, &name, load),
            Act::UseFor(name) => {
                let value = identity_value(&core.paths.ssh_dir, &core.paths.home, &name);
                self.open(ctx, Dialog::Use(UseForm::new(&name, value)));
            }
            Act::Passphrase { name, remove } => self.passphrase(core, ctx, &name, remove),
            Act::Delete(name) => {
                let hosts = self.usage.get(&name).cloned().unwrap_or_default();
                self.open(ctx, Dialog::Delete(DeleteForm::new(&name, hosts)));
            }
            Act::MakePub(name) => {
                self.run(core, move |env| {
                    env.create_pub(&name).map(|()| Done::PubCreated(name))
                });
            }
        }
    }

    fn pick_file(&mut self, core: &Core) {
        if self.picker.is_some() {
            return;
        }
        let start = core.paths.home.clone();
        self.picker = Some(core.spawn(async move {
            rfd::AsyncFileDialog::new()
                .set_title("Privaten Schlüssel auswählen")
                .set_directory(start)
                .pick_file()
                .await
                .map(|file| file.path().to_path_buf())
        }));
    }

    fn passphrase(&mut self, core: &mut Core, ctx: &Context, name: &str, remove: bool) {
        let Some(key) = find_key(core, name) else {
            return;
        };
        if key.encrypted == Encrypted::Unknown {
            // Old formats cannot be changed in process.
            let result = core
                .store
                .dir()
                .path(name)
                .map_err(|err| err.message())
                .and_then(|path| {
                    let argv = vec![
                        "ssh-keygen".to_owned(),
                        "-p".to_owned(),
                        "-f".to_owned(),
                        path_text(&path)?,
                    ];
                    terminal_command(argv)
                });
            match result {
                Ok(command) => core.act(Action::RunInTab {
                    title: format!("ssh-keygen -p {name}"),
                    command,
                }),
                Err(message) => core.error(message),
            }
            return;
        }
        let encrypted = key.encrypted == Encrypted::Yes;
        self.open(
            ctx,
            Dialog::Passphrase(PassphraseForm::new(name, encrypted, remove)),
        );
    }

    fn agent_action(&mut self, core: &mut Core, name: &str, load: bool) {
        let prepared = core
            .ssh
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|ctx| agent_for(ctx).map_err(|err| err.message()))
            .and_then(|agent| {
                let path = core.store.dir().path(name).map_err(|err| err.message())?;
                Ok((agent, path))
            });
        let (agent, path) = match prepared {
            Ok(prepared) => prepared,
            Err(message) => {
                core.error(message);
                return;
            }
        };
        let name = name.to_owned();
        self.job = Some(core.spawn(async move {
            if load {
                agent.add(&path).await.map(|()| Done::AgentLoaded(name))
            } else {
                agent.remove(&path).await.map(|()| Done::AgentRemoved(name))
            }
            .map_err(|err| err.message())
        }));
    }
}

fn find_key<'a>(core: &'a Core, name: &str) -> Option<&'a KeyInfo> {
    core.store.keys.iter().find(|key| key.name == name)
}

/// Changes whenever the configuration or the list of keys does, so that the
/// usage is recomputed then and not in every frame.
fn signature(store: &Store) -> u64 {
    let mut hasher = DefaultHasher::new();
    for file in store.tree.files() {
        file.path.hash(&mut hasher);
        file.doc.to_bytes().hash(&mut hasher);
    }
    for key in &store.keys {
        key.name.hash(&mut hasher);
    }
    hasher.finish()
}

/// `ssh-add`, preferably the one next to `ssh`.
fn agent_for(ctx: &SshContext) -> Result<Agent, SshError> {
    let sibling = ctx
        .ssh
        .with_file_name(format!("ssh-add{}", std::env::consts::EXE_SUFFIX));
    let program = if sibling.is_file() {
        sibling
    } else {
        find_tool("ssh-add")?
    };
    Ok(Agent::new(program, ctx.askpass.clone()))
}

fn path_text(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("Der Pfad {} ist nicht darstellbar.", path.display()))
}

/// A terminal command from an argument vector whose first entry is a program
/// of the OpenSSH client.
fn terminal_command(argv: Vec<String>) -> Result<CommandSpec, String> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| "Es gibt nichts auszuführen.".to_owned())?;
    let program = find_tool(program).map_err(|err| err.message())?;
    Ok(CommandSpec {
        program,
        args: args.to_vec(),
        ..CommandSpec::default()
    })
}

/// How `IdentityFile` names a key: with `~` where that is the real `~/.ssh`.
fn identity_value(ssh_dir: &Path, home: &Path, name: &str) -> String {
    if ssh_dir == home.join(".ssh") {
        format!("~/.ssh/{name}")
    } else {
        ssh_dir.join(name).to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_files_use_the_tilde_in_the_default_directory() {
        let home = Path::new("/home/a");
        assert_eq!(
            identity_value(&home.join(".ssh"), home, "id_x"),
            "~/.ssh/id_x"
        );
        assert_eq!(
            identity_value(Path::new("/tmp/ssh"), home, "id_x"),
            Path::new("/tmp/ssh").join("id_x").to_string_lossy()
        );
    }

    #[test]
    fn messages_name_what_happened() {
        let removed = Done::Passphrase {
            name: "k".into(),
            change: PassphraseChange::Removed,
        };
        assert_eq!(removed.text(), "Die Passphrase von „k“ wurde entfernt.");
        assert!(removed.changes_files());
        assert!(!Done::AgentLoaded("k".into()).changes_files());
    }
}
