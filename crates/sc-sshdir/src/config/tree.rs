//! The main config file with its `Include`s, and host resolution over it.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use super::doc::{BlockKind, Document};
use super::keywords::{Policy, canonical_keyword, policy};
use super::lex::{glob_component, host_matches, match_pattern};
use super::lint::{RiskyLine, UnknownKeyword};

/// Include nesting OpenSSH accepts (`READCONF_MAX_DEPTH`).
pub const MAX_INCLUDE_DEPTH: usize = 16;

/// Where config files come from; lets callers read through their own layer
/// (and lets tests use memory).
pub trait Source {
    /// The file content, `None` if it does not exist or is not a file.
    fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>>;
    /// The entry names of a directory, empty if it does not exist.
    fn list_dir(&self, dir: &Path) -> io::Result<Vec<String>>;
}

/// [`Source`] on the real file system.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsSource;

fn missing(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory
    )
}

impl Source for FsSource {
    fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if missing(e.kind()) || path.is_dir() => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn list_dir(&self, dir: &Path) -> io::Result<Vec<String>> {
        match std::fs::read_dir(dir) {
            Ok(entries) => Ok(entries
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect()),
            Err(e) if missing(e.kind()) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }
}

/// Index into [`ConfigTree::files`].
pub type FileId = usize;

/// One loaded file.
#[derive(Debug, Clone)]
pub struct TreeFile {
    /// Resolved path (as read through the [`Source`]).
    pub path: PathBuf,
    /// Content; edit it and write it back through `files.rs`.
    pub doc: Document,
}

/// A position in a loaded file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// The file.
    pub file: PathBuf,
    /// Line number, counting from 1.
    pub line: usize,
}

/// A concrete host alias and where it is defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEntry {
    /// The alias (no wildcard, not negated).
    pub alias: String,
    /// File of the `Host` block.
    pub file: FileId,
    /// Block index in that file's [`Document::blocks`].
    pub block: usize,
}

/// One value of a keyword with its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveValue {
    /// Arguments of the winning line.
    pub args: Vec<String>,
    /// Where it comes from.
    pub at: Location,
    /// Depends on a `Match` block other than `Match all`; whether it applies
    /// is only known to ssh at connect time.
    pub uncertain: bool,
}

/// All values of one keyword for a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveKeyword {
    /// Lowercase keyword with obsolete aliases resolved.
    pub keyword: String,
    /// First-wins keywords: candidates up to and including the first certain
    /// one, so `values[0]` wins unless it is uncertain. Accumulating
    /// keywords: all values in order.
    pub values: Vec<EffectiveValue>,
}

/// Result of [`ConfigTree::effective`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Effective {
    /// Keywords in order of first appearance.
    pub keywords: Vec<EffectiveKeyword>,
}

impl Effective {
    /// Looks a keyword up (any case, aliases resolved).
    pub fn get(&self, keyword: &str) -> Option<&EffectiveKeyword> {
        let lower = keyword.to_ascii_lowercase();
        let wanted = canonical_keyword(&lower);
        self.keywords.iter().find(|k| k.keyword == wanted)
    }
}

/// A directive that has no effect because an earlier line wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overridden {
    /// Line index (0-based) of the losing directive.
    pub index: usize,
    /// Keyword with aliases resolved, lowercase.
    pub keyword: String,
    /// The line that wins.
    pub by: Location,
    /// The winner (or its own applicability) depends on a `Match` block.
    pub uncertain: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cond {
    Active,
    Maybe,
    Inactive,
}

/// State after a `Host`/`Match` line (`result`) inside a file whose content
/// is itself only conditionally read (`base`).
fn combine(base: Cond, result: Cond) -> Cond {
    match (base, result) {
        (Cond::Active, r) => r,
        (_, Cond::Inactive) => Cond::Inactive,
        _ => Cond::Maybe,
    }
}

fn match_cond(args: &[String]) -> Cond {
    match args {
        [a] if a.eq_ignore_ascii_case("all") => Cond::Active,
        [a] if a.eq_ignore_ascii_case("!all") => Cond::Inactive,
        _ => Cond::Maybe,
    }
}

struct Applied<'a> {
    file: FileId,
    index: usize,
    block: usize,
    keyword: &'a str,
    args: &'a [String],
    uncertain: bool,
}

/// Expands `%d` and `%%`; other tokens and `${ENV}` cannot be resolved here.
fn expand_tokens(arg: &str, home: &Path) -> Option<String> {
    let mut out = String::new();
    let mut chars = arg.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '%' => match chars.next()? {
                '%' => out.push('%'),
                'd' => out.push_str(home.to_str()?),
                _ => return None,
            },
            '$' if chars.peek() == Some(&'{') => return None,
            _ => out.push(c),
        }
    }
    Some(out)
}

/// Resolves an `Include` argument to an absolute pattern: relative paths
/// live in `ssh_dir`, `~/` in `home`. `None` if it needs a token or
/// variable this crate cannot expand.
pub(super) fn include_path(arg: &str, ssh_dir: &Path, home: &Path) -> Option<PathBuf> {
    let expanded = expand_tokens(arg, home)?;
    if expanded == "~" {
        return Some(home.to_path_buf());
    }
    if let Some(rest) = expanded.strip_prefix("~/") {
        return Some(home.join(rest.trim_start_matches('/')));
    }
    if expanded.starts_with('~') {
        return None;
    }
    let path = PathBuf::from(&expanded);
    Some(if path.is_absolute() || expanded.starts_with('/') {
        path
    } else {
        ssh_dir.join(path)
    })
}

/// `glob(3)` over a [`Source`]: wildcards per path component, each level
/// sorted lexically.
fn expand_glob(source: &dyn Source, pattern: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = vec![PathBuf::new()];
    for comp in pattern.components() {
        let wildcard = match comp {
            Component::Normal(n) => n.to_str().filter(|n| n.contains(['*', '?', '['])),
            _ => None,
        };
        match wildcard {
            Some(pat) => {
                let mut next = Vec::new();
                for base in &paths {
                    let dir = if base.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        base
                    };
                    let mut names: Vec<String> = source
                        .list_dir(dir)?
                        .into_iter()
                        .filter(|n| glob_component(n, pat))
                        .collect();
                    names.sort();
                    next.extend(names.into_iter().map(|n| base.join(n)));
                }
                paths = next;
            }
            None => paths.iter_mut().for_each(|p| p.push(comp.as_os_str())),
        }
    }
    Ok(paths)
}

/// The main config file and everything it includes.
#[derive(Debug, Clone, Default)]
pub struct ConfigTree {
    files: Vec<TreeFile>,
    /// `(file, line index of an Include)` to the files it pulled in.
    includes: HashMap<(FileId, usize), Vec<FileId>>,
}

impl ConfigTree {
    /// Loads `<ssh_dir>/config` and its includes through `source`. A missing
    /// main file counts as empty, missing included files are ignored. `home`
    /// resolves `~`.
    pub fn load(source: &dyn Source, ssh_dir: &Path, home: &Path) -> io::Result<Self> {
        let mut tree = Self {
            files: Vec::new(),
            includes: HashMap::new(),
        };
        let main = ssh_dir.join("config");
        let bytes = source.read(&main)?.unwrap_or_default();
        tree.add_file(source, main, &bytes, 0, ssh_dir, home)?;
        Ok(tree)
    }

    /// [`ConfigTree::load`] from the real file system.
    pub fn load_dir(ssh_dir: &Path, home: &Path) -> io::Result<Self> {
        Self::load(&FsSource, ssh_dir, home)
    }

    fn add_file(
        &mut self,
        source: &dyn Source,
        path: PathBuf,
        bytes: &[u8],
        depth: usize,
        ssh_dir: &Path,
        home: &Path,
    ) -> io::Result<FileId> {
        let id = self.files.len();
        let doc = Document::parse(bytes);
        let includes: Vec<(usize, Vec<String>)> = doc
            .dirs()
            .filter(|(_, d)| d.keyword == "include")
            .map(|(i, d)| (i, d.args.clone()))
            .collect();
        self.files.push(TreeFile { path, doc });
        if depth >= MAX_INCLUDE_DEPTH {
            return Ok(id);
        }
        for (index, args) in includes {
            let mut found = Vec::new();
            for arg in args {
                let Some(pattern) = include_path(&arg, ssh_dir, home) else {
                    continue;
                };
                for path in expand_glob(source, &pattern)? {
                    if let Some(known) = self.files.iter().position(|f| f.path == path) {
                        found.push(known);
                    } else if let Some(bytes) = source.read(&path)? {
                        found.push(self.add_file(
                            source,
                            path,
                            &bytes,
                            depth + 1,
                            ssh_dir,
                            home,
                        )?);
                    }
                }
            }
            self.includes.insert((id, index), found);
        }
        Ok(id)
    }

    /// All loaded files; the main file is first, includes follow in the
    /// order they are first reached.
    pub fn files(&self) -> &[TreeFile] {
        &self.files
    }

    /// Mutable access for editing; reload the tree after changes to
    /// `Include` lines.
    pub fn files_mut(&mut self) -> &mut [TreeFile] {
        &mut self.files
    }

    fn location(&self, file: FileId, index: usize) -> Location {
        Location {
            file: self.files[file].path.clone(),
            line: index + 1,
        }
    }

    /// Every concrete alias of every `Host` block.
    pub fn hosts(&self) -> Vec<HostEntry> {
        let mut out = Vec::new();
        for (file, f) in self.files.iter().enumerate() {
            for (block, info) in f.doc.blocks().into_iter().enumerate() {
                if info.kind != BlockKind::Host {
                    continue;
                }
                for alias in info
                    .args
                    .iter()
                    .filter(|a| !a.is_empty() && !a.starts_with('!') && !a.contains(['*', '?']))
                {
                    out.push(HostEntry {
                        alias: alias.clone(),
                        file,
                        block,
                    });
                }
            }
        }
        out
    }

    fn walk<'a>(
        &'a self,
        file: FileId,
        base: Cond,
        stack: &mut Vec<FileId>,
        alias: &str,
        out: &mut Vec<Applied<'a>>,
    ) {
        let mut cur = base;
        let mut block = 0;
        for (index, dir) in self.files[file].doc.dirs() {
            match dir.keyword.as_str() {
                "host" => {
                    block += 1;
                    let hit = host_matches(alias, &dir.args);
                    cur = combine(base, if hit { Cond::Active } else { Cond::Inactive });
                }
                "match" => {
                    block += 1;
                    cur = combine(base, match_cond(&dir.args));
                }
                "include" => {
                    if cur == Cond::Inactive || stack.len() > MAX_INCLUDE_DEPTH {
                        continue;
                    }
                    for &target in self.includes.get(&(file, index)).into_iter().flatten() {
                        if !stack.contains(&target) {
                            stack.push(target);
                            self.walk(target, cur, stack, alias, out);
                            stack.pop();
                        }
                    }
                }
                _ if cur != Cond::Inactive => out.push(Applied {
                    file,
                    index,
                    block,
                    keyword: canonical_keyword(&dir.keyword),
                    args: &dir.args,
                    uncertain: cur == Cond::Maybe,
                }),
                _ => {}
            }
        }
    }

    fn applied(&self, alias: &str) -> Vec<Applied<'_>> {
        let mut out = Vec::new();
        if !self.files.is_empty() {
            self.walk(0, Cond::Active, &mut vec![0], alias, &mut out);
        }
        out
    }

    /// The settings ssh would use for `alias`, evaluated the way
    /// `readconf.c` does (see [`EffectiveKeyword::values`]).
    pub fn effective(&self, alias: &str) -> Effective {
        let mut keywords: Vec<EffectiveKeyword> = Vec::new();
        let mut done: HashSet<&str> = HashSet::new();
        for a in self.applied(alias) {
            let pos = keywords
                .iter()
                .position(|k| k.keyword == a.keyword)
                .unwrap_or_else(|| {
                    keywords.push(EffectiveKeyword {
                        keyword: a.keyword.to_owned(),
                        values: Vec::new(),
                    });
                    keywords.len() - 1
                });
            let at = self.location(a.file, a.index);
            let value = |args: Vec<String>| EffectiveValue {
                args,
                at: at.clone(),
                uncertain: a.uncertain,
            };
            let values = &mut keywords[pos].values;
            match policy(a.keyword) {
                Policy::First | Policy::SetEnv if done.contains(a.keyword) => {}
                Policy::First => {
                    values.push(value(a.args.to_vec()));
                    if !a.uncertain {
                        done.insert(a.keyword);
                    }
                }
                Policy::SetEnv => {
                    let mut names: Vec<&str> = Vec::new();
                    let mut kept = Vec::new();
                    for arg in a.args {
                        let name = arg.split('=').next().unwrap_or_default();
                        if !names.contains(&name) {
                            names.push(name);
                            kept.push(arg.clone());
                        }
                    }
                    values.push(value(kept));
                    if !a.uncertain {
                        done.insert(a.keyword);
                    }
                }
                Policy::Append => {
                    if !values.iter().any(|v| !v.uncertain && v.args == a.args) {
                        values.push(value(a.args.to_vec()));
                    }
                }
                Policy::SendEnv => {
                    for arg in a.args {
                        match arg.strip_prefix('-') {
                            Some(pattern) if !a.uncertain => {
                                values.retain(|v| !match_pattern(&v.args[0], pattern));
                            }
                            _ => values.push(value(vec![arg.clone()])),
                        }
                    }
                }
            }
        }
        Effective { keywords }
    }

    /// The directives of block `block` in file `file` that have no effect
    /// for `alias` because an earlier line wins (first-wins keywords only).
    pub fn overridden(&self, file: FileId, block: usize, alias: &str) -> Vec<Overridden> {
        let mut certain: HashMap<&str, Location> = HashMap::new();
        let mut maybe: HashMap<&str, Location> = HashMap::new();
        let mut out = Vec::new();
        for a in self.applied(alias) {
            if !matches!(policy(a.keyword), Policy::First | Policy::SetEnv) {
                continue;
            }
            let loser = if let Some(by) = certain.get(a.keyword) {
                Some((by.clone(), false))
            } else {
                maybe.get(a.keyword).map(|by| (by.clone(), true))
            };
            if let Some((by, uncertain)) = loser
                && a.file == file
                && a.block == block
            {
                out.push(Overridden {
                    index: a.index,
                    keyword: a.keyword.to_owned(),
                    by,
                    uncertain,
                });
            }
            let here = self.location(a.file, a.index);
            if a.uncertain {
                maybe.entry(a.keyword).or_insert(here);
            } else {
                certain.entry(a.keyword).or_insert(here);
            }
        }
        out
    }

    /// Unknown keywords over all files, with `IgnoreUnknown` carried along
    /// in load order.
    pub fn unknown_keywords(&self) -> Vec<(FileId, UnknownKeyword)> {
        let mut ignored = None;
        let mut out = Vec::new();
        for (id, f) in self.files.iter().enumerate() {
            out.extend(
                f.doc
                    .unknown_keywords_with(&mut ignored)
                    .into_iter()
                    .map(|u| (id, u)),
            );
        }
        out
    }

    /// Risky lines over all files, see [`Document::risky_lines`].
    pub fn risky_lines(&self, ssh_dir: &Path, home: &Path) -> Vec<(FileId, RiskyLine)> {
        let mut out = Vec::new();
        for (id, f) in self.files.iter().enumerate() {
            out.extend(
                f.doc
                    .risky_lines(ssh_dir, home)
                    .into_iter()
                    .map(|r| (id, r)),
            );
        }
        out
    }
}

#[cfg(test)]
pub(super) mod memory {
    //! In-memory [`Source`] for tests.

    use super::*;
    use std::collections::BTreeSet;

    #[derive(Default)]
    pub struct MemSource(pub HashMap<PathBuf, Vec<u8>>);

    impl MemSource {
        pub fn with(files: &[(&str, &str)]) -> Self {
            Self(
                files
                    .iter()
                    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
                    .collect(),
            )
        }
    }

    impl Source for MemSource {
        fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
            Ok(self.0.get(path).cloned())
        }

        fn list_dir(&self, dir: &Path) -> io::Result<Vec<String>> {
            let names: BTreeSet<String> = self
                .0
                .keys()
                .filter_map(|p| p.strip_prefix(dir).ok())
                .filter_map(|rest| rest.components().next())
                .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
                .collect();
            Ok(names.into_iter().collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::memory::MemSource;
    use super::*;

    const SSH: &str = "/h/.ssh";
    const HOME: &str = "/h";

    fn tree(files: &[(&str, &str)]) -> ConfigTree {
        ConfigTree::load(&MemSource::with(files), Path::new(SSH), Path::new(HOME)).unwrap()
    }

    fn slashed(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    fn vals(t: &ConfigTree, alias: &str, kw: &str) -> Vec<(Vec<String>, String, bool)> {
        t.effective(alias)
            .get(kw)
            .map(|k| {
                k.values
                    .iter()
                    .map(|v| {
                        (
                            v.args.clone(),
                            format!("{}:{}", slashed(&v.at.file), v.at.line),
                            v.uncertain,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn a(s: &str) -> Vec<String> {
        s.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn includes_are_loaded_in_glob_order_and_missing_ones_ignored() {
        let t = tree(&[
            (
                "/h/.ssh/config",
                "Include config.d/*.conf missing.conf ~/extra /abs/x\nHost a\n",
            ),
            ("/h/.ssh/config.d/b.conf", "Host b\n"),
            ("/h/.ssh/config.d/a.conf", "Host a2\n"),
            ("/h/.ssh/config.d/.hidden.conf", "Host hidden\n"),
            ("/h/.ssh/config.d/skip.txt", "Host skip\n"),
            ("/h/extra", "Host e\n"),
            ("/abs/x", "Host x\n"),
        ]);
        let paths: Vec<_> = t.files().iter().map(|f| slashed(&f.path)).collect();
        assert_eq!(
            paths,
            [
                "/h/.ssh/config",
                "/h/.ssh/config.d/a.conf",
                "/h/.ssh/config.d/b.conf",
                "/h/extra",
                "/abs/x"
            ]
        );
        let aliases: Vec<_> = t
            .hosts()
            .into_iter()
            .map(|h| (h.alias, h.file, h.block))
            .collect();
        assert_eq!(
            aliases,
            [
                ("a".into(), 0, 1),
                ("a2".into(), 1, 1),
                ("b".into(), 2, 1),
                ("e".into(), 3, 1),
                ("x".into(), 4, 1)
            ]
        );
    }

    #[test]
    fn missing_main_file_is_empty() {
        let t = tree(&[]);
        assert_eq!(t.files().len(), 1);
        assert!(t.hosts().is_empty());
    }

    #[test]
    fn cycles_and_depth_are_safe() {
        let t = tree(&[
            ("/h/.ssh/config", "Include config\nInclude other\nUser x\n"),
            ("/h/.ssh/other", "Include config\n"),
        ]);
        assert_eq!(t.files().len(), 2);
        assert_eq!(vals(&t, "a", "user").len(), 1);

        let mut files = vec![("/h/.ssh/config".to_owned(), "Include f1\n".to_owned())];
        for i in 1..=20 {
            files.push((
                format!("/h/.ssh/f{i}"),
                format!("Include f{}\nPort {i}\n", i + 1),
            ));
        }
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, c)| (p.as_str(), c.as_str()))
            .collect();
        let t = tree(&refs);
        assert_eq!(t.files().len(), MAX_INCLUDE_DEPTH + 1);
    }

    #[test]
    fn hosts_skip_wildcards_and_negations() {
        let t = tree(&[(
            "/h/.ssh/config",
            "Host a b* !c d?\nHost *\nMatch host x\nHost e f\n",
        )]);
        let names: Vec<_> = t.hosts().into_iter().map(|h| h.alias).collect();
        assert_eq!(names, ["a", "e", "f"]);
    }

    #[test]
    fn first_value_wins() {
        let t = tree(&[(
            "/h/.ssh/config",
            "Host a\n  User one\n  Port 1\nHost a b\n  User two\n  Port 2\n  HostName h\nHost *\n  User three\n",
        )]);
        let user = vals(&t, "a", "User");
        assert_eq!(user, [(a("one"), "/h/.ssh/config:2".to_owned(), false)]);
        assert_eq!(vals(&t, "b", "user")[0].0, a("two"));
        assert_eq!(vals(&t, "c", "user")[0].0, a("three"));
        assert_eq!(vals(&t, "a", "hostname")[0].1, "/h/.ssh/config:7");
        assert!(vals(&t, "c", "hostname").is_empty());
    }

    #[test]
    fn global_lines_apply_to_everything() {
        let t = tree(&[(
            "/h/.ssh/config",
            "ServerAliveInterval 5\nHost a\n  ServerAliveInterval 9\n",
        )]);
        assert_eq!(vals(&t, "a", "serveraliveinterval")[0].0, a("5"));
    }

    #[test]
    fn accumulating_keywords() {
        let t = tree(&[(
            "/h/.ssh/config",
            "Host a\n  IdentityFile k1\n  LocalForward 80 h:80\n  IdentityFile k1\n  KeepAlive yes\nHost *\n  IdentityFile k2\n  LocalForward 80 h:80\n  LocalForward 81 h:81\n  IdentityFile2 k3\n  DynamicForward 1080\n",
        )]);
        let ids: Vec<_> = vals(&t, "a", "identityfile")
            .into_iter()
            .map(|v| v.0)
            .collect();
        assert_eq!(ids, [a("k1"), a("k2"), a("k3")]);
        let lf: Vec<_> = vals(&t, "a", "LocalForward")
            .into_iter()
            .map(|v| v.0)
            .collect();
        assert_eq!(lf, [a("80 h:80"), a("81 h:81")]);
        assert_eq!(vals(&t, "a", "dynamicforward").len(), 1);
        assert_eq!(vals(&t, "a", "tcpkeepalive")[0].0, a("yes"));
    }

    #[test]
    fn setenv_first_line_wins_as_a_whole() {
        let t = tree(&[(
            "/h/.ssh/config",
            "Host a\n  SetEnv A=1 B=2 A=3\nHost *\n  SetEnv C=3\n",
        )]);
        assert_eq!(
            vals(&t, "a", "setenv")
                .into_iter()
                .map(|v| v.0)
                .collect::<Vec<_>>(),
            [a("A=1 B=2")]
        );
    }

    #[test]
    fn sendenv_appends_and_removes() {
        let t = tree(&[(
            "/h/.ssh/config",
            "Host a\n  SendEnv FOO BAR LC_A\nHost *\n  SendEnv -FOO LC_*\n  SendEnv BAZ -LC_*\n",
        )]);
        let names: Vec<_> = vals(&t, "a", "sendenv")
            .into_iter()
            .map(|v| v.0[0].clone())
            .collect();
        assert_eq!(names, ["BAR", "BAZ"]);
    }

    #[test]
    fn match_blocks_make_values_uncertain() {
        let t = tree(&[(
            "/h/.ssh/config",
            "Match host a\n  User m\nMatch all\n  Port 22\n  User n\nHost a\n  User h\n  Port 9\n",
        )]);
        let user = vals(&t, "a", "user");
        assert_eq!(user.len(), 2);
        assert_eq!((user[0].0.clone(), user[0].2), (a("m"), true));
        assert_eq!((user[1].0.clone(), user[1].2), (a("n"), false));
        let port = vals(&t, "a", "port");
        assert_eq!(port.len(), 1);
        assert!(!port[0].2);
    }

    #[test]
    fn match_negated_all_is_inactive() {
        let t = tree(&[("/h/.ssh/config", "Match !all\n  User x\n")]);
        assert!(vals(&t, "a", "user").is_empty());
    }

    #[test]
    fn conditional_include_follows_the_block() {
        let t = tree(&[
            (
                "/h/.ssh/config",
                "Host a\n  Include in.conf\nHost b\n  Port 7\nInclude all.conf\n",
            ),
            (
                "/h/.ssh/in.conf",
                "User from-include\nHost nested\n  Port 5\n",
            ),
            ("/h/.ssh/all.conf", "HostName every\n"),
        ]);
        assert_eq!(vals(&t, "a", "user")[0].0, a("from-include"));
        assert!(vals(&t, "b", "user").is_empty());
        assert_eq!(vals(&t, "nested", "port").len(), 0);
        assert_eq!(vals(&t, "a", "port").len(), 0);
        assert_eq!(vals(&t, "b", "hostname")[0].0, a("every"));
    }

    #[test]
    fn host_in_included_file_does_not_leak_into_the_parent() {
        let t = tree(&[
            ("/h/.ssh/config", "Include inc\nUser parent\n"),
            ("/h/.ssh/inc", "Host z\n  User child\n"),
        ]);
        assert_eq!(vals(&t, "a", "user")[0].0, a("parent"));
        assert_eq!(vals(&t, "z", "user")[0].0, a("child"));
    }

    #[test]
    fn include_in_uncertain_match_is_uncertain() {
        let t = tree(&[
            ("/h/.ssh/config", "Match host x\n  Include inc\n"),
            (
                "/h/.ssh/inc",
                "User u\nHost a\n  Port 1\nHost b\n  Port 2\n",
            ),
        ]);
        assert!(vals(&t, "q", "user")[0].2);
        assert_eq!(vals(&t, "a", "port")[0].0, a("1"));
        assert!(vals(&t, "a", "port")[0].2);
        assert!(vals(&t, "c", "port").is_empty());
    }

    #[test]
    fn overridden_directives_name_the_winner() {
        let t = tree(&[
            (
                "/h/.ssh/config",
                "Host a\n  User one\n  Port 1\nInclude inc\nHost *\n  User three\n  Port 3\n  IdentityFile k\n",
            ),
            ("/h/.ssh/inc", "Host a\n  Port 2\n"),
        ]);
        let star = t.overridden(0, 2, "a");
        let got: Vec<_> = star
            .iter()
            .map(|o| {
                (
                    o.index,
                    o.keyword.as_str(),
                    o.by.line,
                    slashed(&o.by.file),
                    o.uncertain,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (5, "user", 2, "/h/.ssh/config".to_owned(), false),
                (6, "port", 3, "/h/.ssh/config".to_owned(), false)
            ]
        );
        let inc = t.overridden(1, 1, "a");
        assert_eq!(inc.len(), 1);
        assert_eq!((inc[0].by.line, inc[0].uncertain), (3, false));
        assert!(t.overridden(0, 1, "a").is_empty());
        assert!(t.overridden(0, 2, "zzz").is_empty());
    }

    #[test]
    fn overridden_by_uncertain_match_is_uncertain() {
        let t = tree(&[(
            "/h/.ssh/config",
            "Match host x\n  User m\nHost a\n  User h\n",
        )]);
        let o = t.overridden(0, 2, "a");
        assert_eq!(o.len(), 1);
        assert!(o[0].uncertain);
    }

    #[test]
    fn tree_lints_carry_ignore_unknown() {
        let t = tree(&[
            ("/h/.ssh/config", "IgnoreUnknown Foo\nInclude inc\n"),
            ("/h/.ssh/inc", "Foo 1\nBar 1\nProxyCommand x\n"),
        ]);
        let u = t.unknown_keywords();
        assert_eq!(u.len(), 1);
        assert_eq!((u[0].0, u[0].1.keyword.as_str()), (1, "Bar"));
        let r = t.risky_lines(Path::new(SSH), Path::new(HOME));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, 1);
    }

    #[test]
    fn fs_source_reads_real_directories() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(ssh.join("config"), "Include config.d/*\nHost a\n").unwrap();
        std::fs::write(ssh.join("config.d/b"), "Host b\n").unwrap();
        std::fs::create_dir(ssh.join("config.d/dir")).unwrap();
        let t = ConfigTree::load_dir(&ssh, dir.path()).unwrap();
        assert_eq!(t.files().len(), 2);
        let aliases: Vec<_> = t.hosts().into_iter().map(|h| h.alias).collect();
        assert_eq!(aliases, ["a", "b"]);
    }
}
