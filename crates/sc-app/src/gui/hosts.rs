//! Host list and editor: the page "Verbindungen".
//!
//! - `model`: form state, writing rows back to a block, validation.
//! - `catalog`: list rows, groups, general rules, hints.
//! - `list`, `detail`, `dialogs`: the three parts of the page.
//! - `ssh_g`: `ssh -G` in the background.
//!
//! Selecting, saving and deleting never use block indices from an earlier
//! frame: the block is found again by alias (hosts) or by header (rules)
//! every time something is written.

mod catalog;
mod detail;
mod dialogs;
mod list;
mod model;
mod ssh_g;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;

use egui::Ui;
use sc_sshdir::config::{BlockKind, Document, EditError};
use sc_sshdir::meta::{LaunchMode, Meta};

use crate::core::{Action, Core};
use crate::messages::Message;
use crate::store::{Change, Store, StoreError};
use crate::task::{self, Task};

use catalog::{HostRow, RuleEntry, RuleRef};
use model::{AliasChanges, HostForm, MetaForm, MetaOp};

/// The file for hosts that exist on this machine only.
const LOCAL_FILE: &str = "config.local";

/// What the editor is about.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// A host, by alias.
    Host(String),
    /// A block that is no plain host, edited as text.
    Rule(RuleRef),
    /// A host that does not exist yet.
    New,
}

/// What to open in the editor.
#[derive(Debug)]
enum Open {
    Host(String),
    Rule(RuleRef),
    New(Option<Box<HostForm>>),
}

/// The tabs of a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Form,
    Raw,
}

/// The text of the raw tab and what it was when it was generated.
#[derive(Debug, Clone, Default)]
struct RawEdit {
    text: String,
    base: String,
}

impl RawEdit {
    fn of(text: String) -> Self {
        Self {
            base: text.clone(),
            text,
        }
    }

    fn edited(&self) -> bool {
        self.text != self.base
    }
}

/// The open editor.
#[derive(Debug)]
struct Editor {
    target: Target,
    /// For hosts and new hosts.
    form: Option<HostForm>,
    tab: Tab,
    raw: RawEdit,
    /// Signature of the block as read (see [`signature`]).
    base: String,
    /// The file changed on disk while there were unsaved inputs.
    external: bool,
    /// New hosts only: write to `config.local`.
    local: bool,
    /// The aliases of the block as read; they are not "taken" by others.
    own: Vec<String>,
    /// Only displayed: the file lies outside of `~/.ssh`.
    read_only: bool,
}

impl Editor {
    fn dirty(&self) -> bool {
        let form = self.form.as_ref().is_some_and(HostForm::is_dirty);
        match self.target {
            Target::Rule(_) => self.raw.edited(),
            Target::Host(_) => form || self.raw.edited(),
            Target::New => form,
        }
    }
}

/// An edit that waits for the confirmation in the preview dialog.
#[derive(Debug)]
struct Pending {
    title: String,
    confirm: String,
    done: String,
    danger: bool,
    notes: Vec<String>,
    changes: Vec<Change>,
    meta: Vec<MetaOp>,
    next: Option<Open>,
    reason: String,
}

/// What happens after the user confirmed to drop unsaved inputs.
#[derive(Debug)]
enum Then {
    Open(Open),
    Tab(Tab),
}

/// The dialog on top of the page.
#[derive(Debug, Default)]
enum Dialog {
    #[default]
    None,
    Review(Pending),
    Discard(Then),
    MatchExec(String),
    Output {
        alias: String,
        text: String,
    },
}

/// Something the user asked for during a frame.
#[derive(Debug)]
enum Cmd {
    Open(Open),
    Connect(Option<LaunchMode>),
    ConnectTo(String),
    NewTunnel,
    Delete,
    Duplicate,
    Save,
    Reset,
    SshG,
    Tab(Tab),
    Reload,
    KeepInputs,
    CloseNew,
}

/// What the list and the editor are built from; rebuilt when `~/.ssh` changes.
#[derive(Debug)]
struct Cache {
    fingerprint: u64,
    meta: Meta,
    rows: Vec<HostRow>,
    rules: Vec<RuleEntry>,
    notes: Vec<String>,
}

/// The page "Verbindungen".
#[derive(Default)]
pub struct HostsView {
    query: String,
    editor: Option<Editor>,
    cache: Option<Cache>,
    dialog: Dialog,
    /// The alias asked about and the result of `ssh -G`.
    ssh_g: Option<Task<(String, Result<String, String>)>>,
}

/// Hash of everything the list depends on in the config files.
fn fingerprint(store: &Store) -> u64 {
    let mut hasher = DefaultHasher::new();
    for file in store.tree.files() {
        file.path.hash(&mut hasher);
        file.doc.to_bytes().hash(&mut hasher);
    }
    hasher.finish()
}

/// File name for messages, relative to `~/.ssh` if possible.
fn relative(store: &Store) -> impl Fn(&Path) -> Option<String> + '_ {
    move |path| {
        store.relative(path).or_else(|| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
    }
}

/// The index of the `Host` block that names `alias`.
fn find_block(doc: &Document, alias: &str) -> Option<usize> {
    doc.blocks().iter().position(|info| {
        info.kind == BlockKind::Host && info.args.iter().any(|pattern| pattern == alias)
    })
}

/// The index of a block by header and position.
fn find_rule_block(doc: &Document, key: &str, ordinal: usize) -> Option<usize> {
    doc.blocks()
        .iter()
        .enumerate()
        .filter(|(_, info)| info.key == key)
        .nth(ordinal)
        .map(|(index, _)| index)
}

/// What a change of the block or its metadata would be noticed by.
fn signature(store: &Store, target: &Target) -> Option<String> {
    match target {
        Target::Host(alias) => {
            let entry = store
                .tree
                .hosts()
                .into_iter()
                .find(|entry| &entry.alias == alias)?;
            let text = store.tree.files()[entry.file].doc.block_text(entry.block)?;
            Some(format!("{text}\n{:?}", store.meta.hosts.get(alias)))
        }
        Target::Rule(rule) => {
            let (file, block) = catalog::find_rule(&store.tree, rule)?;
            store.tree.files()[file].doc.block_text(block)
        }
        Target::New => Some(String::new()),
    }
}

/// Checks the raw text of a block: exactly one block (or none for the
/// global section) and nothing but comments before it.
fn check_raw(text: &str, global: bool) -> Result<(), String> {
    let doc = Document::parse(text.as_bytes());
    let blocks = doc.blocks();
    if global {
        return if blocks.len() == 1 {
            Ok(())
        } else {
            Err("Hier dürfen keine Host- oder Match-Zeilen stehen.".into())
        };
    }
    if blocks.len() != 2 || !doc.directives(0).is_empty() {
        return Err("Der Text muss genau einen Host- oder Match-Block enthalten.".into());
    }
    Ok(())
}

impl HostsView {
    /// Draws the page.
    pub fn ui(&mut self, core: &mut Core, ui: &mut Ui) {
        self.refresh(core);
        self.poll(core);
        let mut cmds = Vec::new();
        let empty = self.cache.as_ref().is_some_and(|cache| {
            cache.rows.is_empty() && cache.rules.is_empty() && self.query.is_empty()
        });
        if empty && self.editor.is_none() {
            let palette = super::theme::palette();
            if super::theme::empty_state(
                ui,
                "Noch keine Verbindungen",
                palette.text,
                "Lege deine erste SSH-Verbindung an.",
                Some("Erste Verbindung anlegen"),
            ) {
                cmds.push(Cmd::Open(Open::New(None)));
            }
        } else {
            egui::Panel::left("hosts_list")
                .resizable(true)
                .default_size(300.0)
                .size_range(230.0..=460.0)
                .show(ui, |ui| self.list_ui(core, ui, &mut cmds));
            egui::Frame::NONE
                .inner_margin(egui::Margin {
                    left: 12,
                    ..egui::Margin::ZERO
                })
                .show(ui, |ui| self.detail_ui(core, ui, &mut cmds));
        }
        self.dialogs_ui(core, ui.ctx(), &mut cmds);
        for cmd in cmds {
            self.run(core, cmd);
        }
    }

    /// Rebuilds the cache after a change of `~/.ssh` and brings the editor
    /// up to date.
    fn refresh(&mut self, core: &mut Core) {
        {
            let store = &core.store;
            let print = fingerprint(store);
            if let Some(cache) = &self.cache
                && cache.fingerprint == print
                && cache.meta == store.meta
            {
                return;
            }
            let rel = relative(store);
            self.cache = Some(Cache {
                fingerprint: print,
                meta: store.meta.clone(),
                rows: catalog::host_rows(&store.tree, &store.meta),
                rules: catalog::rules(&store.tree, &rel),
                notes: catalog::notes(&store.tree, store.dir().root(), store.home(), &rel),
            });
        }
        self.reconcile(core);
    }

    /// The block of the open editor may have changed on disk.
    fn reconcile(&mut self, core: &mut Core) {
        let Some(mut editor) = self.editor.take() else {
            return;
        };
        let now = signature(&core.store, &editor.target);
        if now.as_deref() == Some(editor.base.as_str()) {
            self.editor = Some(editor);
            return;
        }
        if editor.dirty() {
            editor.external = true;
            self.editor = Some(editor);
        } else if now.is_none() {
            core.warn("Der Eintrag wurde von einem anderen Programm entfernt.");
        } else {
            let tab = editor.tab;
            self.editor = self.load(core, reopen(&editor.target));
            if let Some(editor) = &mut self.editor
                && tab == Tab::Raw
            {
                editor.tab = Tab::Raw;
            }
        }
    }

    /// Collects the result of `ssh -G`; it waits while another dialog is open.
    fn poll(&mut self, core: &mut Core) {
        if !matches!(self.dialog, Dialog::None) {
            return;
        }
        match task::take(&mut self.ssh_g) {
            Some(Ok((alias, Ok(text)))) => self.dialog = Dialog::Output { alias, text },
            Some(Ok((_, Err(err)))) => core.error(err),
            Some(Err(err)) => core.error(err.to_string()),
            None => {}
        }
    }

    /// Builds an editor for `open`; `None` if the thing no longer exists.
    fn load(&self, core: &Core, open: Open) -> Option<Editor> {
        let store = &core.store;
        match open {
            Open::Host(alias) => {
                let entry = store
                    .tree
                    .hosts()
                    .into_iter()
                    .find(|entry| entry.alias == alias)?;
                let file = &store.tree.files()[entry.file];
                let rel = relative(store);
                let hints = catalog::override_hints(
                    &store.tree.overridden(entry.file, entry.block, &alias),
                    &rel,
                );
                let meta = store.meta.hosts.get(&alias).cloned().unwrap_or_default();
                let form = HostForm::from_block(&file.doc, entry.block, &meta, &hints)?;
                let target = Target::Host(alias);
                Some(Editor {
                    own: form.patterns().unwrap_or_default(),
                    raw: RawEdit::of(file.doc.block_text(entry.block)?),
                    base: signature(store, &target)?,
                    read_only: store.relative(&file.path).is_none(),
                    form: Some(form),
                    tab: Tab::Form,
                    external: false,
                    local: false,
                    target,
                })
            }
            Open::Rule(rule) => {
                let (file, block) = catalog::find_rule(&store.tree, &rule)?;
                let doc = &store.tree.files()[file];
                let target = Target::Rule(rule);
                Some(Editor {
                    raw: RawEdit::of(doc.doc.block_text(block)?),
                    base: signature(store, &target)?,
                    read_only: store.relative(&doc.path).is_none(),
                    form: None,
                    tab: Tab::Raw,
                    external: false,
                    local: false,
                    own: Vec::new(),
                    target,
                })
            }
            Open::New(template) => Some(Editor {
                target: Target::New,
                form: Some(template.map_or_else(HostForm::blank, |form| *form)),
                tab: Tab::Form,
                raw: RawEdit::default(),
                base: String::new(),
                external: false,
                local: false,
                own: Vec::new(),
                read_only: false,
            }),
        }
    }

    /// Opens something, asking first if unsaved inputs would be lost.
    fn request_open(&mut self, core: &mut Core, open: Open) {
        let same = match (&open, self.editor.as_ref().map(|editor| &editor.target)) {
            (Open::Host(alias), Some(Target::Host(current))) => alias == current,
            (Open::Rule(rule), Some(Target::Rule(current))) => rule == current,
            _ => false,
        };
        if same {
            return;
        }
        if self.editor.as_ref().is_some_and(Editor::dirty) {
            self.dialog = Dialog::Discard(Then::Open(open));
        } else {
            self.open(core, open);
        }
    }

    fn open(&mut self, core: &mut Core, open: Open) {
        self.editor = self.load(core, open);
        if self.editor.is_none() {
            core.warn("Der Eintrag ist nicht mehr vorhanden.");
        }
    }

    fn selected_alias(&self) -> Option<&str> {
        match &self.editor {
            Some(Editor {
                target: Target::Host(alias),
                ..
            }) => Some(alias),
            _ => None,
        }
    }

    fn run(&mut self, core: &mut Core, cmd: Cmd) {
        match cmd {
            Cmd::Open(open) => self.request_open(core, open),
            Cmd::Connect(mode) => {
                if let Some(alias) = self.selected_alias() {
                    core.act(Action::Connect {
                        alias: alias.to_owned(),
                        mode,
                    });
                }
            }
            Cmd::ConnectTo(alias) => core.act(Action::Connect { alias, mode: None }),
            Cmd::NewTunnel => {
                if let Some(alias) = self.selected_alias() {
                    core.act(Action::NewTunnel {
                        host: alias.to_owned(),
                        forwards: Vec::new(),
                    });
                }
            }
            Cmd::Delete => self.begin_delete(core),
            Cmd::Duplicate => self.duplicate(core),
            Cmd::Save => self.begin_save(core),
            Cmd::Reset => {
                if let Some(editor) = self.editor.take() {
                    let tab = editor.tab;
                    self.editor = self.load(core, reopen(&editor.target));
                    if let Some(new) = &mut self.editor
                        && new.form.is_some()
                    {
                        new.tab = tab;
                    }
                }
            }
            Cmd::SshG => self.start_ssh_g(core),
            Cmd::Tab(tab) => self.switch_tab(core, tab),
            Cmd::Reload => {
                if let Some(editor) = self.editor.take() {
                    self.editor = self.load(core, reopen(&editor.target));
                    if self.editor.is_none() {
                        core.warn("Der Eintrag wurde von einem anderen Programm entfernt.");
                    }
                }
            }
            Cmd::KeepInputs => {
                if let Some(editor) = &mut self.editor {
                    editor.external = false;
                    editor.base = signature(&core.store, &editor.target).unwrap_or_default();
                }
            }
            Cmd::CloseNew => self.editor = None,
        }
    }

    fn switch_tab(&mut self, core: &mut Core, tab: Tab) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.tab == tab || editor.form.is_none() {
            return;
        }
        match tab {
            Tab::Raw => {
                let text = raw_text_of_form(core, editor).unwrap_or_default();
                editor.raw = RawEdit::of(text);
                editor.tab = Tab::Raw;
            }
            Tab::Form => {
                if editor.raw.edited() {
                    self.dialog = Dialog::Discard(Then::Tab(Tab::Form));
                } else {
                    editor.tab = Tab::Form;
                }
            }
        }
    }

    /// A free name for a copy of `alias`.
    fn copy_name(&self, alias: &str) -> String {
        let taken = |name: &str| {
            self.cache
                .as_ref()
                .is_some_and(|cache| cache.rows.iter().any(|row| row.alias == name))
        };
        let first = format!("{alias}-kopie");
        let mut name = first.clone();
        let mut count = 2;
        while taken(&name) {
            name = format!("{first}-{count}");
            count += 1;
        }
        name
    }

    fn duplicate(&mut self, core: &mut Core) {
        let Some(Editor {
            target: Target::Host(alias),
            form: Some(form),
            ..
        }) = &self.editor
        else {
            return;
        };
        let copy = form.duplicate(self.copy_name(alias));
        let local = self.editor.as_ref().is_some_and(|editor| editor.local);
        self.request_open(core, Open::New(Some(Box::new(copy))));
        if let Some(editor) = &mut self.editor
            && editor.target == Target::New
        {
            editor.local = local;
        }
    }

    fn start_ssh_g(&mut self, core: &mut Core) {
        let Some(alias) = self.selected_alias().map(str::to_owned) else {
            return;
        };
        if self.ssh_g.is_some() {
            return;
        }
        if catalog::has_match_exec(&core.store.tree) {
            self.dialog = Dialog::MatchExec(alias);
            return;
        }
        self.spawn_ssh_g(core, alias);
    }

    /// Starts `ssh -G` in the background.
    fn spawn_ssh_g(&mut self, core: &mut Core, alias: String) {
        match &core.ssh {
            Ok(ssh) => {
                let (program, config) = (ssh.ssh.clone(), ssh.config_file.clone());
                self.ssh_g = Some(core.spawn(async move {
                    let result = ssh_g::run(program, config, alias.clone()).await;
                    (alias, result)
                }));
            }
            Err(err) => {
                let err = err.clone();
                core.error(err);
            }
        }
    }

    /// Tunnel profiles that use `alias`.
    fn tunnels_of(core: &Core, alias: &str) -> Vec<String> {
        core.store
            .meta
            .tunnels
            .values()
            .filter(|tunnel| tunnel.host == alias)
            .map(|tunnel| tunnel.name.clone())
            .collect()
    }

    /// Whether another block than the given one also defines `alias`.
    fn defined_elsewhere(core: &Core, alias: &str, file: usize, block: usize) -> bool {
        core.store
            .tree
            .hosts()
            .iter()
            .any(|entry| entry.alias == alias && (entry.file, entry.block) != (file, block))
    }

    /// Metadata operations for a change of the patterns of a block.
    fn meta_ops(
        core: &Core,
        place: (usize, usize),
        alias: &str,
        changes: &AliasChanges,
        meta: Option<(&MetaForm, &MetaForm)>,
        notes: &mut Vec<String>,
    ) -> Vec<MetaOp> {
        let mut ops = Vec::new();
        let mut current = alias.to_owned();
        for (old, new) in &changes.renamed {
            let tunnels = Self::tunnels_of(core, old);
            if !tunnels.is_empty() {
                notes.push(format!(
                    "Tunnel-Profile ({}) werden auf „{new}“ umgestellt.",
                    tunnels.join(", ")
                ));
            }
            if !Self::defined_elsewhere(core, old, place.0, place.1) {
                ops.push(MetaOp::Rename {
                    old: old.clone(),
                    new: new.clone(),
                });
            }
            if old == alias {
                current.clone_from(new);
            }
        }
        for old in &changes.removed {
            let tunnels = Self::tunnels_of(core, old);
            if !tunnels.is_empty() {
                notes.push(format!(
                    "Tunnel-Profile ({}) nutzen „{old}“ und funktionieren dann nicht mehr.",
                    tunnels.join(", ")
                ));
            }
            if !Self::defined_elsewhere(core, old, place.0, place.1) {
                ops.push(MetaOp::Forget(old.clone()));
            }
        }
        let gone = changes.removed.iter().any(|removed| removed == alias);
        if let Some((form, orig)) = meta
            && form != orig
            && !gone
        {
            ops.push(MetaOp::Edit {
                alias: current,
                form: form.clone(),
                orig: orig.clone(),
            });
        }
        ops
    }

    fn begin_save(&mut self, core: &mut Core) {
        let Some(editor) = &self.editor else {
            return;
        };
        let result = match &editor.target {
            Target::Host(alias) => save_host(core, editor, alias),
            Target::Rule(rule) => save_rule(core, editor, rule),
            Target::New => save_new(core, editor),
        };
        match result {
            Ok(pending) => self.dialog = Dialog::Review(pending),
            Err(err) => core.error(err),
        }
    }

    fn begin_delete(&mut self, core: &mut Core) {
        let Some(editor) = &self.editor else {
            return;
        };
        let result = match &editor.target {
            Target::Host(alias) => delete_host(core, alias),
            Target::Rule(rule) => delete_rule(core, rule),
            Target::New => return,
        };
        match result {
            Ok(pending) => self.dialog = Dialog::Review(pending),
            Err(err) => core.error(err),
        }
    }

    /// Writes a confirmed change.
    fn commit(&mut self, core: &mut Core, pending: Pending) {
        let mut wrote = false;
        let mut failed = None;
        for change in pending.changes.iter().filter(|change| !change.is_noop()) {
            match core.store.commit(change, &pending.reason) {
                Ok(()) => wrote = true,
                Err(err) => {
                    failed = Some(err);
                    break;
                }
            }
        }
        if failed.is_none() && !pending.meta.is_empty() {
            match core
                .store
                .update_meta(|meta| model::apply_meta_ops(meta, &pending.meta))
            {
                Ok(()) => wrote = true,
                Err(err) => failed = Some(err),
            }
        }
        self.cache = None;
        if let Some(err) = failed {
            core.error(err.to_string());
            return;
        }
        if wrote {
            core.success(pending.done);
            core.act(Action::SyncNow);
        }
        self.editor = pending.next.and_then(|open| self.load(core, open));
    }
}

/// How to open again what an editor showed.
fn reopen(target: &Target) -> Open {
    match target {
        Target::Host(alias) => Open::Host(alias.clone()),
        Target::Rule(rule) => Open::Rule(rule.clone()),
        Target::New => Open::New(None),
    }
}

/// The block text as it would be after saving the form.
fn raw_text_of_form(core: &Core, editor: &Editor) -> Option<String> {
    let (Target::Host(alias), Some(form)) = (&editor.target, &editor.form) else {
        return None;
    };
    let entry = core
        .store
        .tree
        .hosts()
        .into_iter()
        .find(|entry| &entry.alias == alias)?;
    let mut doc = core.store.tree.files()[entry.file].doc.clone();
    let block = find_block(&doc, alias)?;
    if form.validate(&[]).iter().any(|issue| issue.blocking) || form.apply(&mut doc, block).is_err()
    {
        return doc.block_text(block);
    }
    doc.block_text(block)
}

fn edit_error(err: StoreError) -> String {
    err.to_string()
}

fn blocking(editor: &Editor, core: &Core) -> bool {
    editor.form.as_ref().is_some_and(|form| {
        form.validate(&taken(core, editor))
            .iter()
            .any(|issue| issue.blocking)
    })
}

/// Aliases of other blocks.
fn taken(core: &Core, editor: &Editor) -> Vec<String> {
    core.store
        .tree
        .hosts()
        .into_iter()
        .map(|entry| entry.alias)
        .filter(|alias| !editor.own.contains(alias))
        .collect()
}

fn save_host(core: &Core, editor: &Editor, alias: &str) -> Result<Pending, String> {
    let Some(form) = &editor.form else {
        return Err("Das Formular fehlt.".into());
    };
    let store = &core.store;
    let entry = store
        .tree
        .hosts()
        .into_iter()
        .find(|entry| entry.alias == alias)
        .ok_or_else(|| EditError::NoSuchBlock(0).message())?;
    let old = store.tree.files()[entry.file]
        .doc
        .blocks()
        .into_iter()
        .nth(entry.block)
        .map(|info| info.args)
        .unwrap_or_default();
    let (new, change, meta_form) = if editor.tab == Tab::Raw {
        check_raw(&editor.raw.text, false)?;
        let parsed = Document::parse(editor.raw.text.as_bytes());
        let new = parsed
            .blocks()
            .into_iter()
            .nth(1)
            .filter(|info| info.kind == BlockKind::Host)
            .map(|info| info.args)
            .unwrap_or_default();
        let text = editor.raw.text.clone();
        let change = store
            .prepare(entry.file, |doc| {
                let block = find_block(doc, alias).ok_or(EditError::NoSuchBlock(0))?;
                doc.replace_block(block, &text)
            })
            .map_err(edit_error)?;
        (new, change, form.meta.clone())
    } else {
        if blocking(editor, core) {
            return Err("Bitte zuerst die markierten Eingaben korrigieren.".into());
        }
        let new = form.patterns().map_err(|err| err.text().to_owned())?;
        let change = store
            .prepare(entry.file, |doc| {
                let block = find_block(doc, alias).ok_or(EditError::NoSuchBlock(0))?;
                form.apply(doc, block)
            })
            .map_err(edit_error)?;
        (new, change, form.meta.clone())
    };
    let mut notes = Vec::new();
    let changes = model::alias_changes(&old, &new);
    let meta = HostsView::meta_ops(
        core,
        (entry.file, entry.block),
        alias,
        &changes,
        Some((&meta_form, form.meta_orig())),
        &mut notes,
    );
    let current = changes
        .renamed
        .iter()
        .find(|(from, _)| from == alias)
        .map_or(alias, |(_, to)| to.as_str());
    let next = new
        .iter()
        .find(|pattern| *pattern == current)
        .or_else(|| new.iter().find(|pattern| model::is_concrete(pattern)))
        .map(|alias| Open::Host(alias.clone()));
    Ok(Pending {
        title: format!("„{alias}“ speichern?"),
        confirm: "Speichern".into(),
        done: "Gespeichert.".into(),
        danger: false,
        notes,
        changes: vec![change],
        meta,
        next,
        reason: format!("Host {alias} geändert"),
    })
}

fn save_rule(core: &Core, editor: &Editor, rule: &RuleRef) -> Result<Pending, String> {
    let store = &core.store;
    let (file, block) =
        catalog::find_rule(&store.tree, rule).ok_or_else(|| EditError::NoSuchBlock(0).message())?;
    let global = store.tree.files()[file].doc.blocks()[block].kind == BlockKind::Global;
    check_raw(&editor.raw.text, global)?;
    let text = editor.raw.text.clone();
    let (key, ordinal) = (rule.key.clone(), rule.ordinal);
    let change = store
        .prepare(file, |doc| {
            let block = find_rule_block(doc, &key, ordinal).ok_or(EditError::NoSuchBlock(0))?;
            doc.replace_block(block, &text)
        })
        .map_err(edit_error)?;
    let parsed = Document::parse(text.as_bytes()).blocks();
    let new_key = parsed
        .last()
        .map(|info| info.key.clone())
        .unwrap_or_default();
    let next = RuleRef {
        path: rule.path.clone(),
        ordinal: if new_key == rule.key { rule.ordinal } else { 0 },
        key: new_key,
    };
    Ok(Pending {
        title: "Regel speichern?".into(),
        confirm: "Speichern".into(),
        done: "Gespeichert.".into(),
        danger: false,
        notes: Vec::new(),
        changes: vec![change],
        meta: Vec::new(),
        next: Some(Open::Rule(next)),
        reason: "Allgemeine Regel geändert".into(),
    })
}

fn save_new(core: &Core, editor: &Editor) -> Result<Pending, String> {
    let Some(form) = &editor.form else {
        return Err("Das Formular fehlt.".into());
    };
    if blocking(editor, core) {
        return Err("Bitte zuerst die markierten Eingaben korrigieren.".into());
    }
    let store = &core.store;
    let aliases = form.aliases();
    let first = aliases
        .first()
        .cloned()
        .ok_or_else(|| "Es fehlt ein Name mit einem konkreten Rechner.".to_owned())?;
    let mut changes = Vec::new();
    let mut notes = Vec::new();
    if editor.local {
        changes.push(
            store
                .prepare_path(LOCAL_FILE, |doc| form.add_to(doc).map(|_| ()))
                .map_err(edit_error)?,
        );
        if !includes_local(store) {
            changes.push(
                store
                    .prepare(0, |doc| {
                        doc.add(0, "Include", &[LOCAL_FILE.to_owned()]).map(|_| ())
                    })
                    .map_err(edit_error)?,
            );
            notes.push(format!(
                "In der Hauptdatei wird „Include {LOCAL_FILE}“ ergänzt. \
                 {LOCAL_FILE} selbst wird nicht synchronisiert."
            ));
        }
    } else {
        changes.push(
            store
                .prepare(0, |doc| form.add_to(doc).map(|_| ()))
                .map_err(edit_error)?,
        );
    }
    let meta = if form.meta_changed() {
        vec![MetaOp::Edit {
            alias: first.clone(),
            form: form.meta.clone(),
            orig: MetaForm::default(),
        }]
    } else {
        Vec::new()
    };
    Ok(Pending {
        title: "Neue Verbindung speichern?".into(),
        confirm: "Speichern".into(),
        done: "Verbindung angelegt.".into(),
        danger: false,
        notes,
        changes,
        meta,
        next: Some(Open::Host(first.clone())),
        reason: format!("Host {first} angelegt"),
    })
}

/// Whether the main config already includes `config.local`.
fn includes_local(store: &Store) -> bool {
    let loaded = store
        .tree
        .files()
        .iter()
        .any(|file| store.relative(&file.path).as_deref() == Some(LOCAL_FILE));
    let written = store.tree.files().first().is_some_and(|main| {
        main.doc.directives(0).iter().any(|directive| {
            directive.keyword.eq_ignore_ascii_case("include")
                && directive
                    .args
                    .iter()
                    .any(|arg| arg == LOCAL_FILE || arg.ends_with(&format!("/{LOCAL_FILE}")))
        })
    });
    loaded || written
}

fn delete_host(core: &Core, alias: &str) -> Result<Pending, String> {
    let store = &core.store;
    let entry = store
        .tree
        .hosts()
        .into_iter()
        .find(|entry| entry.alias == alias)
        .ok_or_else(|| EditError::NoSuchBlock(0).message())?;
    let patterns = store.tree.files()[entry.file]
        .doc
        .blocks()
        .into_iter()
        .nth(entry.block)
        .map(|info| info.args)
        .unwrap_or_default();
    let change = store
        .prepare(entry.file, |doc| {
            let block = find_block(doc, alias).ok_or(EditError::NoSuchBlock(0))?;
            if doc.blocks()[block].args.len() > 1 {
                doc.remove_alias(block, alias).map(|_| ())
            } else {
                doc.delete_block(block)
            }
        })
        .map_err(edit_error)?;
    let mut notes = Vec::new();
    if patterns.len() > 1 {
        notes.push(format!(
            "Der Eintrag hat weitere Namen. Nur „{alias}“ wird entfernt."
        ));
    }
    let removed = AliasChanges {
        renamed: Vec::new(),
        removed: vec![alias.to_owned()],
    };
    let meta = HostsView::meta_ops(
        core,
        (entry.file, entry.block),
        alias,
        &removed,
        None,
        &mut notes,
    );
    Ok(Pending {
        title: format!("„{alias}“ löschen?"),
        confirm: "Löschen".into(),
        done: "Gelöscht.".into(),
        danger: true,
        notes,
        changes: vec![change],
        meta,
        next: None,
        reason: format!("Host {alias} gelöscht"),
    })
}

fn delete_rule(core: &Core, rule: &RuleRef) -> Result<Pending, String> {
    let store = &core.store;
    let (file, _) =
        catalog::find_rule(&store.tree, rule).ok_or_else(|| EditError::NoSuchBlock(0).message())?;
    let (key, ordinal) = (rule.key.clone(), rule.ordinal);
    let change = store
        .prepare(file, |doc| {
            let block = find_rule_block(doc, &key, ordinal).ok_or(EditError::NoSuchBlock(0))?;
            doc.delete_block(block)
        })
        .map_err(edit_error)?;
    Ok(Pending {
        title: "Regel löschen?".into(),
        confirm: "Löschen".into(),
        done: "Gelöscht.".into(),
        danger: true,
        notes: Vec::new(),
        changes: vec![change],
        meta: Vec::new(),
        next: None,
        reason: "Allgemeine Regel gelöscht".into(),
    })
}
