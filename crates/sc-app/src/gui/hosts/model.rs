//! The form of one host block and everything about it that needs no GUI:
//! reading a block into rows, writing changed rows back, validation.
//!
//! Rows remember the directive they were read from (`Origin`). Writing
//! finds that directive again by content, never by line number, and only
//! touches rows whose text was changed.

use std::collections::HashMap;

use sc_sshdir::config::{BlockKind, Document, EditError};
use sc_sshdir::meta::{HostMeta, LaunchMode};

/// Keywords that have their own input field, in display order.
pub const FIXED: [&str; 6] = [
    "HostName",
    "User",
    "Port",
    "IdentitiesOnly",
    "ProxyJump",
    "ForwardAgent",
];

/// Index of `HostName` in [`FIXED`].
pub const HOST_NAME: usize = 0;
/// Index of `User` in [`FIXED`].
pub const USER: usize = 1;
/// Index of `Port` in [`FIXED`].
pub const PORT: usize = 2;
/// Index of `IdentitiesOnly` in [`FIXED`].
pub const IDENTITIES_ONLY: usize = 3;
/// Index of `ProxyJump` in [`FIXED`].
pub const PROXY_JUMP: usize = 4;
/// Index of `ForwardAgent` in [`FIXED`].
pub const FORWARD_AGENT: usize = 5;

/// Keyword of the key rows.
pub const IDENTITY_FILE: &str = "IdentityFile";

/// Why a text is not a valid argument list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgError {
    /// The text contains a line break.
    LineBreak,
    /// A quote is not closed or the text starts with `=`.
    Syntax,
}

impl ArgError {
    /// The German text.
    pub fn text(self) -> &'static str {
        match self {
            Self::LineBreak => "Zeilenumbrüche sind nicht erlaubt.",
            Self::Syntax => "Die Anführungszeichen passen nicht zusammen.",
        }
    }
}

/// Splits a text into arguments exactly like `ssh` does (quotes, backslashes);
/// an unquoted `#` starts a comment.
pub fn parse_args(text: &str) -> Result<Vec<String>, ArgError> {
    if text.contains(['\n', '\r']) {
        return Err(ArgError::LineBreak);
    }
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    if text.starts_with('=') {
        return Err(ArgError::Syntax);
    }
    let doc = Document::parse(format!("X {text}\n").as_bytes());
    match doc.directives(0).into_iter().next() {
        Some(directive) if directive.keyword == "X" => Ok(directive.args),
        _ => Err(ArgError::Syntax),
    }
}

/// The text that [`parse_args`] reads back as `args`.
pub fn join_args(args: &[String]) -> String {
    let mut doc = Document::parse(b"");
    if doc.add(0, "X", args).is_err() {
        return args.join(" ");
    }
    let bytes = doc.to_bytes();
    let line = String::from_utf8_lossy(&bytes);
    line.trim_end()
        .strip_prefix("X ")
        .unwrap_or_default()
        .to_owned()
}

/// Whether `keyword` can be written as a directive of a block.
pub fn valid_keyword(keyword: &str) -> bool {
    !keyword.is_empty()
        && !keyword.contains([' ', '\t', '\r', '\n', '"', '=', '#'])
        && !keyword.eq_ignore_ascii_case("host")
        && !keyword.eq_ignore_ascii_case("match")
}

/// A pattern of a `Host` line that names one machine.
pub fn is_concrete(pattern: &str) -> bool {
    !pattern.is_empty() && !pattern.starts_with('!') && !pattern.contains(['*', '?'])
}

/// The directive a row was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// Keyword as written.
    pub keyword: String,
    /// The arguments.
    pub args: Vec<String>,
    /// [`join_args`] of the arguments, to see whether the user changed them.
    pub text: String,
}

/// What a row is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// One of [`FIXED`]; an empty text means "not set".
    Fixed,
    /// An `IdentityFile` line.
    Identity,
    /// Any other directive.
    Extra,
}

/// What saving does with a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowChange {
    /// Nothing.
    Keep,
    /// A new directive.
    Add,
    /// New arguments for the directive.
    Set,
    /// The keyword changed: remove the old line, add a new one.
    Replace,
    /// The directive is removed.
    Remove,
}

/// One directive of the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Stable id for the widgets.
    pub id: u64,
    /// What the row is for.
    pub kind: RowKind,
    /// Keyword.
    pub keyword: String,
    /// Arguments as text.
    pub text: String,
    /// The directive it was read from; `None` for a new row.
    pub origin: Option<Origin>,
    /// "wird überschrieben durch config, Zeile 3".
    pub hint: Option<String>,
}

impl Row {
    /// What saving does with this row.
    pub fn change(&self) -> RowChange {
        let empty = self.text.trim().is_empty();
        match &self.origin {
            None => {
                if empty && (self.kind != RowKind::Extra || self.keyword.trim().is_empty()) {
                    RowChange::Keep
                } else {
                    RowChange::Add
                }
            }
            Some(origin) => {
                if self.keyword.eq_ignore_ascii_case(&origin.keyword) && self.text == origin.text {
                    RowChange::Keep
                } else if empty && self.kind != RowKind::Extra {
                    RowChange::Remove
                } else if !self.keyword.eq_ignore_ascii_case(&origin.keyword) {
                    RowChange::Replace
                } else {
                    RowChange::Set
                }
            }
        }
    }

    fn args(&self) -> Result<Vec<String>, EditError> {
        parse_args(&self.text).map_err(|err| match err {
            ArgError::LineBreak => EditError::LineBreak,
            ArgError::Syntax => EditError::NoArgs,
        })
    }
}

/// The metadata of a host in `ssh-connect.yaml`, as text fields.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetaForm {
    /// Group.
    pub group: String,
    /// Tags separated by commas.
    pub tags: String,
    /// Notes.
    pub notes: String,
    /// Favourite.
    pub favorite: bool,
    /// Launch mode of this host; `None` follows the global setting.
    pub launch: Option<LaunchMode>,
}

impl MetaForm {
    /// The form for the stored metadata.
    pub fn from_meta(meta: &HostMeta) -> Self {
        Self {
            group: meta.group.clone().unwrap_or_default(),
            tags: meta.tags.join(", "),
            notes: meta.notes.clone(),
            favorite: meta.favorite,
            launch: meta.launch,
        }
    }

    /// Applies the fields that differ from `orig` on top of `host`, so that
    /// changes of other fields made elsewhere survive.
    pub fn apply(&self, orig: &Self, host: &mut HostMeta) {
        if self.group != orig.group {
            let group = self.group.trim();
            host.group = (!group.is_empty()).then(|| group.to_owned());
        }
        if self.tags != orig.tags {
            host.tags = parse_tags(&self.tags);
        }
        if self.notes != orig.notes {
            host.notes.clone_from(&self.notes);
        }
        if self.favorite != orig.favorite {
            host.favorite = self.favorite;
        }
        if self.launch != orig.launch {
            host.launch = self.launch;
        }
    }
}

/// Tags from a comma separated text, without empty and repeated ones.
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for tag in text.split(',').map(str::trim).filter(|tag| !tag.is_empty()) {
        if !tags.iter().any(|known| known == tag) {
            tags.push(tag.to_owned());
        }
    }
    tags
}

/// Which input a problem belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// The names of the `Host` line.
    Names,
    /// The row with this id.
    Row(u64),
}

/// A problem found by [`HostForm::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// The input.
    pub field: Field,
    /// German text.
    pub text: String,
    /// Errors prevent saving, warnings do not.
    pub blocking: bool,
}

/// The editable state of a `Host` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostForm {
    /// The names (patterns) of the `Host` line as text.
    pub names: String,
    names_orig: String,
    /// The rows of [`FIXED`], in that order.
    pub fixed: Vec<Row>,
    /// `IdentityFile` rows.
    pub identities: Vec<Row>,
    /// All other directives.
    pub extra: Vec<Row>,
    removed: Vec<Origin>,
    /// Metadata as edited.
    pub meta: MetaForm,
    meta_orig: MetaForm,
    next_id: u64,
}

impl HostForm {
    /// An empty form for a new host.
    pub fn blank() -> Self {
        let mut form = Self {
            names: String::new(),
            names_orig: String::new(),
            fixed: Vec::new(),
            identities: Vec::new(),
            extra: Vec::new(),
            removed: Vec::new(),
            meta: MetaForm::default(),
            meta_orig: MetaForm::default(),
            next_id: 0,
        };
        for keyword in FIXED {
            let row = form.row(RowKind::Fixed, keyword, String::new(), None);
            form.fixed.push(row);
        }
        form
    }

    fn row(&mut self, kind: RowKind, keyword: &str, text: String, origin: Option<Origin>) -> Row {
        self.next_id += 1;
        Row {
            id: self.next_id,
            kind,
            keyword: keyword.to_owned(),
            text,
            origin,
            hint: None,
        }
    }

    /// Reads block `block` of `doc`. `hints` maps line indices to the text
    /// shown when an earlier line wins. `None` if the block is no `Host` block.
    pub fn from_block(
        doc: &Document,
        block: usize,
        meta: &HostMeta,
        hints: &HashMap<usize, String>,
    ) -> Option<Self> {
        let info = doc.blocks().into_iter().nth(block)?;
        if info.kind != BlockKind::Host {
            return None;
        }
        let mut form = Self::blank();
        form.names = join_args(&info.args);
        form.names_orig.clone_from(&form.names);
        form.meta = MetaForm::from_meta(meta);
        form.meta_orig = form.meta.clone();
        let mut filled = [false; FIXED.len()];
        for directive in doc.directives(block) {
            let origin = Origin {
                keyword: directive.keyword.clone(),
                text: join_args(&directive.args),
                args: directive.args,
            };
            let text = origin.text.clone();
            let lower = directive.keyword.to_ascii_lowercase();
            let slot = FIXED
                .iter()
                .position(|fixed| fixed.eq_ignore_ascii_case(&lower));
            let mut row;
            match slot {
                Some(slot) if !filled[slot] => {
                    filled[slot] = true;
                    row = form.row(RowKind::Fixed, FIXED[slot], text, Some(origin));
                    row.hint = hints.get(&directive.index).cloned();
                    form.fixed[slot] = row;
                }
                _ if lower == "identityfile" => {
                    row = form.row(RowKind::Identity, IDENTITY_FILE, text, Some(origin));
                    row.hint = hints.get(&directive.index).cloned();
                    form.identities.push(row);
                }
                _ => {
                    row = form.row(RowKind::Extra, &directive.keyword, text, Some(origin));
                    row.hint = hints.get(&directive.index).cloned();
                    form.extra.push(row);
                }
            }
        }
        Some(form)
    }

    /// A copy for a new host: every row becomes new, metadata is copied.
    pub fn duplicate(&self, names: String) -> Self {
        let mut copy = self.clone();
        copy.names = names;
        copy.names_orig.clear();
        copy.removed.clear();
        copy.meta_orig = MetaForm::default();
        for row in copy
            .fixed
            .iter_mut()
            .chain(&mut copy.identities)
            .chain(&mut copy.extra)
        {
            row.origin = None;
            row.hint = None;
        }
        copy
    }

    /// Adds an empty `IdentityFile` row, or one with `path`.
    pub fn add_identity(&mut self, path: &str) {
        let row = self.row(RowKind::Identity, IDENTITY_FILE, path.to_owned(), None);
        self.identities.push(row);
    }

    /// Adds an empty row for any other option.
    pub fn add_extra(&mut self) {
        let row = self.row(RowKind::Extra, "", String::new(), None);
        self.extra.push(row);
    }

    /// Removes an `IdentityFile` row.
    pub fn remove_identity(&mut self, index: usize) {
        if index < self.identities.len() {
            let row = self.identities.remove(index);
            self.removed.extend(row.origin);
        }
    }

    /// Removes a row of the other options.
    pub fn remove_extra(&mut self, index: usize) {
        if index < self.extra.len() {
            let row = self.extra.remove(index);
            self.removed.extend(row.origin);
        }
    }

    /// All rows in the order they are written for a new host.
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.fixed.iter().chain(&self.identities).chain(&self.extra)
    }

    /// Whether the names differ from those read.
    pub fn names_changed(&self) -> bool {
        self.names != self.names_orig
    }

    /// Whether only the metadata differs from what was read.
    pub fn meta_changed(&self) -> bool {
        self.meta != self.meta_orig
    }

    /// The metadata as read.
    pub fn meta_orig(&self) -> &MetaForm {
        &self.meta_orig
    }

    /// Whether anything differs from what was read.
    pub fn is_dirty(&self) -> bool {
        self.names_changed()
            || self.meta_changed()
            || !self.removed.is_empty()
            || self.rows().any(|row| row.change() != RowChange::Keep)
    }

    /// The names as patterns.
    pub fn patterns(&self) -> Result<Vec<String>, ArgError> {
        parse_args(&self.names)
    }

    /// The concrete aliases among the names.
    pub fn aliases(&self) -> Vec<String> {
        self.patterns()
            .unwrap_or_default()
            .into_iter()
            .filter(|pattern| is_concrete(pattern))
            .collect()
    }

    /// Writes the changes into block `block` of `doc`: only changed rows, found
    /// again by content. Fails with `NoSuchDirective` if a line was changed
    /// by someone else in the meantime.
    pub fn apply(&self, doc: &mut Document, block: usize) -> Result<(), EditError> {
        let directives = doc.directives(block);
        let mut claimed = vec![false; directives.len()];
        let mut find = |origin: &Origin| -> Result<usize, EditError> {
            let hit = directives.iter().enumerate().find(|(slot, directive)| {
                !claimed[*slot]
                    && directive.keyword.eq_ignore_ascii_case(&origin.keyword)
                    && directive.args == origin.args
            });
            let (slot, directive) = hit.ok_or(EditError::NoSuchDirective(0))?;
            claimed[slot] = true;
            Ok(directive.index)
        };
        let mut sets: Vec<(usize, Vec<String>)> = Vec::new();
        let mut removes: Vec<usize> = Vec::new();
        let mut adds: Vec<(String, Vec<String>)> = Vec::new();
        // Lines that stay as they are claim their place first, so that an
        // identical twin that is edited or removed hits the right line.
        for row in self.rows().filter(|row| row.change() == RowChange::Keep) {
            if let Some(origin) = &row.origin {
                let _ = find(origin);
            }
        }
        for origin in &self.removed {
            removes.push(find(origin)?);
        }
        for row in self.rows() {
            let origin = row.origin.as_ref();
            match (row.change(), origin) {
                (RowChange::Add, _) => adds.push((row.keyword.clone(), row.args()?)),
                (RowChange::Set, Some(origin)) => sets.push((find(origin)?, row.args()?)),
                (RowChange::Replace, Some(origin)) => {
                    removes.push(find(origin)?);
                    adds.push((row.keyword.clone(), row.args()?));
                }
                (RowChange::Remove, Some(origin)) => removes.push(find(origin)?),
                _ => {}
            }
        }
        for (index, args) in &sets {
            doc.set_args(*index, args)?;
        }
        removes.sort_unstable_by(|a, b| b.cmp(a));
        removes.dedup();
        for index in removes {
            doc.remove_line(index)?;
        }
        if self.names_changed() {
            let patterns = self.patterns().map_err(|_| EditError::NoArgs)?;
            doc.set_host_patterns(block, &patterns)?;
        }
        for (keyword, args) in adds {
            doc.add(block, &keyword, &args)?;
        }
        Ok(())
    }

    /// Adds the form as a new `Host` block to `doc`; returns its index.
    pub fn add_to(&self, doc: &mut Document) -> Result<usize, EditError> {
        let patterns = self.patterns().map_err(|_| EditError::NoArgs)?;
        let mut directives = Vec::new();
        for row in self.rows().filter(|row| row.change() == RowChange::Add) {
            directives.push((row.keyword.clone(), row.args()?));
        }
        doc.add_host(&patterns, &directives)
    }

    /// Problems of the input. `taken` are the aliases of other blocks.
    pub fn validate(&self, taken: &[String]) -> Vec<Issue> {
        let mut issues = Vec::new();
        let mut add = |field: Field, text: String, blocking: bool| {
            issues.push(Issue {
                field,
                text,
                blocking,
            });
        };
        match self.patterns() {
            Err(err) => add(Field::Names, err.text().to_owned(), true),
            Ok(patterns) if patterns.is_empty() => {
                add(Field::Names, "Es fehlt mindestens ein Name.".into(), true);
            }
            Ok(patterns) => {
                for alias in patterns.iter().filter(|pattern| is_concrete(pattern)) {
                    if taken.contains(alias) {
                        add(
                            Field::Names,
                            format!("„{alias}“ gibt es schon, ssh nimmt den ersten Eintrag."),
                            false,
                        );
                    }
                    if sc_ssh::validate_alias(alias).is_err() {
                        add(
                            Field::Names,
                            format!(
                                "„{alias}“ enthält Zeichen, mit denen „Lokale Shell“ und \
                                 „Externes Terminal“ nicht funktionieren."
                            ),
                            false,
                        );
                    }
                }
            }
        }
        for row in self.rows() {
            let field = Field::Row(row.id);
            let change = row.change();
            if change == RowChange::Keep || change == RowChange::Remove {
                continue;
            }
            if row.kind == RowKind::Extra && !valid_keyword(&row.keyword) {
                add(field, "Der Name der Option ist ungültig.".into(), true);
                continue;
            }
            match parse_args(&row.text) {
                Err(err) => add(field, err.text().to_owned(), true),
                Ok(args) if args.is_empty() => add(field, "Es fehlt ein Wert.".into(), true),
                Ok(args) => {
                    if row.kind == RowKind::Fixed && row.keyword == FIXED[PORT] {
                        let port = args.first().map_or("", String::as_str);
                        let digits = port.chars().all(|c| c.is_ascii_digit());
                        let valid = args.len() == 1
                            && digits
                            && port.parse::<u16>().is_ok_and(|number| number >= 1);
                        if !valid {
                            add(
                                field,
                                "Der Port muss zwischen 1 und 65535 liegen.".into(),
                                true,
                            );
                        }
                    }
                }
            }
        }
        issues
    }
}

/// What happens to the metadata of an alias when a block is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaOp {
    /// The alias was renamed: metadata and tunnel profiles move along.
    Rename {
        /// Old alias.
        old: String,
        /// New alias.
        new: String,
    },
    /// The alias is gone: its metadata is removed.
    Forget(String),
    /// Changed metadata fields.
    Edit {
        /// The alias.
        alias: String,
        /// The fields as edited.
        form: MetaForm,
        /// The fields as read.
        orig: MetaForm,
    },
}

/// Applies the operations to the metadata, in order.
pub fn apply_meta_ops(meta: &mut sc_sshdir::meta::Meta, ops: &[MetaOp]) {
    for op in ops {
        match op {
            MetaOp::Rename { old, new } => {
                if let Some(host) = meta.hosts.remove(old) {
                    meta.hosts.insert(new.clone(), host);
                }
                for tunnel in meta.tunnels.values_mut().filter(|t| &t.host == old) {
                    tunnel.host.clone_from(new);
                }
            }
            MetaOp::Forget(alias) => {
                meta.hosts.remove(alias);
            }
            MetaOp::Edit { alias, form, orig } => {
                let mut host = meta.hosts.get(alias).cloned().unwrap_or_default();
                form.apply(orig, &mut host);
                if host == HostMeta::default() {
                    meta.hosts.remove(alias);
                } else {
                    meta.hosts.insert(alias.clone(), host);
                }
            }
        }
    }
}

/// Which aliases of a `Host` line were renamed or dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AliasChanges {
    /// `(old, new)`.
    pub renamed: Vec<(String, String)>,
    /// Aliases that are no longer there and have no successor.
    pub removed: Vec<String>,
}

/// Compares the patterns of a `Host` line before and after an edit.
pub fn alias_changes(old: &[String], new: &[String]) -> AliasChanges {
    let concrete = |patterns: &[String]| -> Vec<String> {
        patterns
            .iter()
            .filter(|pattern| is_concrete(pattern))
            .cloned()
            .collect()
    };
    let (old, new) = (concrete(old), concrete(new));
    let gone: Vec<String> = old.iter().filter(|a| !new.contains(a)).cloned().collect();
    let added: Vec<String> = new.iter().filter(|a| !old.contains(a)).cloned().collect();
    if gone.len() == added.len() {
        AliasChanges {
            renamed: gone.into_iter().zip(added).collect(),
            removed: Vec::new(),
        }
    } else {
        AliasChanges {
            renamed: Vec::new(),
            removed: gone,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Document {
        Document::parse(text.as_bytes())
    }

    fn text(doc: &Document) -> String {
        String::from_utf8(doc.to_bytes()).unwrap()
    }

    fn form(text: &str) -> HostForm {
        HostForm::from_block(&doc(text), 1, &HostMeta::default(), &HashMap::new()).unwrap()
    }

    const SAMPLE: &str = "# web\nHost web w2\n  HostName \"a b\"  # c\n\tUser=bob\n  \
        IdentityFile ~/.ssh/a\n  IdentityFile ~/.ssh/b\n  LocalForward 8080 localhost:80\n  \
        LocalForward 9090 localhost:90\n  Frob x y\n  User second\n\nHost *\n  Port 22\n";

    #[test]
    fn arguments_round_trip_through_text() {
        for args in [
            vec!["a".to_owned()],
            vec!["a b".to_owned(), "c".to_owned()],
            vec!["say \"hi\"".to_owned()],
            vec!["#x".to_owned(), "=y".to_owned()],
            vec!["back\\slash".to_owned(), "it's".to_owned()],
        ] {
            assert_eq!(parse_args(&join_args(&args)).unwrap(), args);
        }
        assert_eq!(parse_args("\"open"), Err(ArgError::Syntax));
        assert_eq!(parse_args("a\nb"), Err(ArgError::LineBreak));
        assert_eq!(parse_args("  "), Ok(Vec::new()));
    }

    #[test]
    fn reading_sorts_directives_into_rows() {
        let form = form(SAMPLE);
        assert_eq!(form.names, "web w2");
        assert_eq!(form.fixed[HOST_NAME].text, "\"a b\"");
        assert_eq!(form.fixed[USER].text, "bob");
        assert_eq!(form.identities.len(), 2);
        let extra: Vec<(&str, &str)> = form
            .extra
            .iter()
            .map(|row| (row.keyword.as_str(), row.text.as_str()))
            .collect();
        assert_eq!(
            extra,
            [
                ("LocalForward", "8080 localhost:80"),
                ("LocalForward", "9090 localhost:90"),
                ("Frob", "x y"),
                ("User", "second"),
            ]
        );
        assert!(!form.is_dirty());
    }

    #[test]
    fn an_untouched_form_changes_nothing_and_a_touched_row_only_its_line() {
        let mut document = doc(SAMPLE);
        let mut form = form(SAMPLE);
        form.apply(&mut document, 1).unwrap();
        assert_eq!(text(&document), SAMPLE);
        form.fixed[PORT].text = "2222".into();
        form.fixed[USER].text = "alice".into();
        form.extra[1].text = "9091 localhost:91".into();
        form.remove_identity(0);
        form.add_identity("~/.ssh/c");
        form.apply(&mut document, 1).unwrap();
        let expected = SAMPLE
            .replace("User=bob", "User=alice")
            .replace("  IdentityFile ~/.ssh/a\n", "")
            .replace("9090 localhost:90", "9091 localhost:91")
            .replace(
                "  User second\n",
                "  User second\n  Port 2222\n  IdentityFile ~/.ssh/c\n",
            );
        assert_eq!(text(&document), expected);
    }

    #[test]
    fn clearing_a_fixed_field_removes_only_that_line() {
        let mut document = doc(SAMPLE);
        let mut form = form(SAMPLE);
        form.fixed[USER].text.clear();
        form.apply(&mut document, 1).unwrap();
        assert!(text(&document).contains("User second"));
        assert!(!text(&document).contains("bob"));
    }

    #[test]
    fn a_line_changed_elsewhere_is_not_overwritten() {
        let form = {
            let mut form = form(SAMPLE);
            form.fixed[USER].text = "alice".into();
            form
        };
        let mut other = doc(&SAMPLE.replace("User=bob", "User=carol"));
        assert_eq!(
            form.apply(&mut other, 1),
            Err(EditError::NoSuchDirective(0))
        );
    }

    #[test]
    fn renaming_rewrites_the_host_line() {
        let mut document = doc(SAMPLE);
        let mut form = form(SAMPLE);
        form.names = "web \"w 3\"".into();
        form.apply(&mut document, 1).unwrap();
        assert!(text(&document).contains("Host web \"w 3\"\n"));
        assert_eq!(
            alias_changes(&["web".into(), "w2".into()], &["web".into(), "w3".into()]).renamed,
            [("w2".to_owned(), "w3".to_owned())]
        );
        assert_eq!(
            alias_changes(&["web".into(), "w2".into()], &["web".into()]).removed,
            ["w2".to_owned()]
        );
    }

    #[test]
    fn a_new_host_is_written_before_the_catch_all() {
        let mut document = doc("Host a\n  User x\n\nHost *\n  Port 22\n");
        let mut form = HostForm::blank();
        form.names = "b".into();
        form.fixed[HOST_NAME].text = "1.2.3.4".into();
        form.add_identity("~/.ssh/k");
        form.add_identity("");
        form.add_to(&mut document).unwrap();
        assert_eq!(
            text(&document),
            "Host a\n  User x\n\nHost b\n  HostName 1.2.3.4\n  IdentityFile ~/.ssh/k\n\nHost *\n  Port 22\n"
        );
    }

    #[test]
    fn duplicates_turn_every_row_into_a_new_one() {
        let copy = form(SAMPLE).duplicate("web-2".into());
        let mut document = doc("");
        copy.add_to(&mut document).unwrap();
        let written = text(&document);
        assert!(written.contains("Host web-2\n"));
        assert!(written.contains("LocalForward 9090 localhost:90"));
        assert!(written.contains("Frob x y"));
    }

    #[test]
    fn validation_covers_names_port_and_rows() {
        let mut form = HostForm::blank();
        assert!(form.validate(&[])[0].blocking);
        form.names = "web \"un closed".into();
        assert!(form.validate(&[]).iter().any(|issue| issue.blocking));
        form.names = "a!b x".into();
        let issues = form.validate(&["x".into()]);
        assert!(issues.iter().all(|issue| !issue.blocking));
        assert_eq!(issues.len(), 2, "{issues:?}");
        form.names = "web".into();
        form.fixed[PORT].text = "70000".into();
        assert_eq!(form.validate(&[]).len(), 1);
        form.fixed[PORT].text = "0".into();
        assert_eq!(form.validate(&[]).len(), 1);
        form.fixed[PORT].text = "443".into();
        assert!(form.validate(&[]).is_empty());
        form.add_extra();
        assert!(form.validate(&[]).is_empty(), "an untouched row is ignored");
        form.extra[0].keyword = "Host".into();
        form.extra[0].text = "x".into();
        assert!(form.validate(&[])[0].blocking);
        form.extra[0].keyword = "Compression".into();
        form.extra[0].text.clear();
        assert!(form.validate(&[])[0].blocking);
        form.extra[0].text = "yes".into();
        assert!(form.validate(&[]).is_empty());
    }

    #[test]
    fn metadata_changes_keep_other_fields() {
        let mut meta = sc_sshdir::meta::Meta::default();
        meta.hosts.insert(
            "web".into(),
            HostMeta {
                notes: "elsewhere".into(),
                ..HostMeta::default()
            },
        );
        let orig = MetaForm::default();
        let form = MetaForm {
            group: " Kunden ".into(),
            tags: "prod, db, prod".into(),
            favorite: true,
            ..MetaForm::default()
        };
        let ops = [MetaOp::Edit {
            alias: "web".into(),
            form,
            orig,
        }];
        apply_meta_ops(&mut meta, &ops);
        let host = &meta.hosts["web"];
        assert_eq!(host.group.as_deref(), Some("Kunden"));
        assert_eq!(host.tags, ["prod", "db"]);
        assert_eq!(host.notes, "elsewhere");
        assert!(host.favorite);
    }

    #[test]
    fn renaming_moves_metadata_and_tunnels() {
        let mut meta = sc_sshdir::meta::Meta::default();
        meta.hosts.insert("a".into(), HostMeta::default());
        meta.tunnels.insert(
            "t".into(),
            sc_sshdir::meta::TunnelProfile {
                name: "db".into(),
                host: "a".into(),
                autostart: false,
                forwards: Vec::new(),
                extra: Default::default(),
            },
        );
        apply_meta_ops(
            &mut meta,
            &[MetaOp::Rename {
                old: "a".into(),
                new: "b".into(),
            }],
        );
        assert!(meta.hosts.contains_key("b") && !meta.hosts.contains_key("a"));
        assert_eq!(meta.tunnels["t"].host, "b");
        apply_meta_ops(&mut meta, &[MetaOp::Forget("b".into())]);
        assert!(meta.hosts.is_empty());
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn lowercase_keywords_do_not_make_the_form_dirty() {
        let text = "Host a\n  hostname x\n  identityfile ~/.ssh/k\n  port 22\n";
        let doc = Document::parse(text.as_bytes());
        let form = HostForm::from_block(&doc, 1, &HostMeta::default(), &HashMap::new()).unwrap();
        assert!(!form.is_dirty());
        let mut written = doc.clone();
        form.apply(&mut written, 1).unwrap();
        assert_eq!(written.to_bytes(), text.as_bytes());
    }

    #[test]
    fn identical_lines_keep_their_order_when_the_second_is_edited() {
        let text = "Host a\n  IdentityFile k\n  IdentityFile k\n  IdentityFile z\n";
        let mut doc = Document::parse(text.as_bytes());
        let mut form =
            HostForm::from_block(&doc, 1, &HostMeta::default(), &HashMap::new()).unwrap();
        form.identities[1].text = "m".into();
        form.apply(&mut doc, 1).unwrap();
        assert_eq!(
            String::from_utf8(doc.to_bytes()).unwrap(),
            "Host a\n  IdentityFile k\n  IdentityFile m\n  IdentityFile z\n"
        );
    }
}
