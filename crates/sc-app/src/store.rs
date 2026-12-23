//! What the GUI knows about `~/.ssh`, and the only way it changes it.
//!
//! Edits of config files are two steps: [`Store::prepare`] builds a
//! [`Change`] (with a diff for the preview), [`Store::commit`] writes it if
//! the file is still the one the change was made for. Every write takes the
//! lock shared with the sync and backs up the old content.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sc_sshdir::config::{ConfigTree, Document, EditError, FileId};
use sc_sshdir::files::{
    Access, Backups, Expect, FileError, SshDir, WriteLock, diff_text, hash_bytes, lock,
};
use sc_sshdir::keys::{self, KeyInfo};
use sc_sshdir::meta::{META_FILE, Meta, MetaError};

use crate::messages::Message;
use crate::paths::AppPaths;

/// How long backups are kept.
const BACKUP_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Errors of [`Store`], with German texts.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Reading or writing failed, or the file was changed meanwhile.
    #[error("{}", .0.message())]
    File(#[from] FileError),
    /// The edit is not possible.
    #[error("{}", .0.message())]
    Edit(#[from] EditError),
    /// `ssh-connect.yaml` cannot be read or written.
    #[error("{}", .0.message())]
    Meta(#[from] MetaError),
    /// The config file lies outside of `~/.ssh` and is only displayed.
    #[error("{} liegt außerhalb von ~/.ssh und wird nicht verändert.", .0.display())]
    Outside(PathBuf),
}

/// A prepared edit of one config file.
#[derive(Debug, Clone)]
pub struct Change {
    rel: String,
    old: Option<Vec<u8>>,
    new: Vec<u8>,
}

impl Change {
    /// The file, relative to `~/.ssh`.
    pub fn file(&self) -> &str {
        &self.rel
    }

    /// Whether anything changes at all.
    pub fn is_noop(&self) -> bool {
        self.old.as_deref().unwrap_or_default() == self.new
    }

    /// Unified diff for the preview.
    pub fn diff(&self) -> String {
        diff_text(
            &String::from_utf8_lossy(self.old.as_deref().unwrap_or_default()),
            &String::from_utf8_lossy(&self.new),
        )
    }
}

/// State of `~/.ssh` as last read.
#[derive(Debug)]
pub struct Store {
    dir: SshDir,
    backups: Backups,
    lock_file: PathBuf,
    home: PathBuf,
    /// The config files.
    pub tree: ConfigTree,
    /// The app metadata; the defaults if [`Store::problems`] names the file.
    pub meta: Meta,
    /// The keys.
    pub keys: Vec<KeyInfo>,
    /// Files that could not be read (German texts).
    pub problems: Vec<String>,
    stamp: Vec<(PathBuf, u64, Option<SystemTime>)>,
}

impl Store {
    /// Reads `~/.ssh`. Missing files count as empty, nothing is created.
    pub fn open(paths: &AppPaths) -> Self {
        let dir = SshDir::new(paths.ssh_dir.clone());
        let mut store = Self {
            dir,
            backups: Backups::new(paths.backups_dir()),
            lock_file: paths.lock_file(),
            home: paths.home.clone(),
            tree: ConfigTree::default(),
            meta: Meta::default(),
            keys: Vec::new(),
            problems: Vec::new(),
            stamp: Vec::new(),
        };
        if let Err(err) = store.backups.prune(BACKUP_AGE) {
            tracing::warn!("pruning backups: {err}");
        }
        store.reload();
        store
    }

    /// Reads everything again.
    pub fn reload(&mut self) {
        self.problems.clear();
        match ConfigTree::load_dir(self.dir.root(), &self.home) {
            Ok(tree) => self.tree = tree,
            Err(err) => self
                .problems
                .push(format!("Die SSH-Konfiguration ist nicht lesbar: {err}")),
        }
        match self.read_meta() {
            Ok((meta, _)) => self.meta = meta,
            Err(err) => {
                self.meta = Meta::default();
                self.problems.push(err.to_string());
            }
        }
        match keys::scan(&self.dir) {
            Ok(found) => self.keys = found,
            Err(err) => self.problems.push(err.message()),
        }
        self.stamp = self.current_stamp();
    }

    /// Reloads if a file was changed by someone else; returns whether it did.
    pub fn reload_if_changed(&mut self) -> bool {
        let changed = self.current_stamp() != self.stamp;
        if changed {
            self.reload();
        }
        changed
    }

    fn current_stamp(&self) -> Vec<(PathBuf, u64, Option<SystemTime>)> {
        let listed = self.dir.list().unwrap_or_default();
        let inside = listed
            .into_iter()
            .map(|entry| self.dir.root().join(entry.path));
        let mut paths: Vec<PathBuf> = inside
            .chain(self.tree.files().iter().map(|file| file.path.clone()))
            .collect();
        paths.sort();
        paths.dedup();
        paths
            .into_iter()
            .filter_map(|path| {
                let meta = std::fs::metadata(&path).ok()?;
                Some((path, meta.len(), meta.modified().ok()))
            })
            .collect()
    }

    /// The directory (`~/.ssh`), for the key functions of `sc-sshdir`. Hold
    /// [`Store::lock`] while changing files through it.
    pub fn dir(&self) -> &SshDir {
        &self.dir
    }

    /// The backups.
    pub fn backups(&self) -> &Backups {
        &self.backups
    }

    /// The home directory (`~` in the config).
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Takes the lock shared with the sync. Do not call [`Store::commit`] or
    /// [`Store::update_meta`] while holding it.
    pub fn lock(&self) -> Result<WriteLock, StoreError> {
        Ok(lock(&self.lock_file)?)
    }

    /// `path` relative to `~/.ssh` if it lies inside.
    pub fn relative(&self, path: &Path) -> Option<String> {
        let rel = path.strip_prefix(self.dir.root()).ok()?;
        let parts: Option<Vec<&str>> = rel.iter().map(|part| part.to_str()).collect();
        parts.map(|parts| parts.join("/"))
    }

    /// Edits a copy of a loaded config file.
    pub fn prepare(
        &self,
        file: FileId,
        edit: impl FnOnce(&mut Document) -> Result<(), EditError>,
    ) -> Result<Change, StoreError> {
        let Some(file) = self.tree.files().get(file) else {
            return Err(EditError::NoSuchBlock(0).into());
        };
        let rel = self
            .relative(&file.path)
            .ok_or_else(|| StoreError::Outside(file.path.clone()))?;
        let old = self.dir.read(&rel)?.map(|state| state.bytes);
        let shown = file.doc.to_bytes();
        if old.as_deref().unwrap_or_default() != shown {
            return Err(FileError::Changed(rel).into());
        }
        let mut doc = file.doc.clone();
        edit(&mut doc)?;
        Ok(Change {
            rel,
            old,
            new: doc.to_bytes(),
        })
    }

    /// Edits a config file that need not be part of the tree yet
    /// (`config.local`); `rel` is relative to `~/.ssh`.
    pub fn prepare_path(
        &self,
        rel: &str,
        edit: impl FnOnce(&mut Document) -> Result<(), EditError>,
    ) -> Result<Change, StoreError> {
        let old = self.dir.read(rel)?.map(|state| state.bytes);
        let mut doc = Document::parse(old.as_deref().unwrap_or_default());
        edit(&mut doc)?;
        Ok(Change {
            rel: rel.to_owned(),
            old,
            new: doc.to_bytes(),
        })
    }

    /// Writes a prepared edit and reloads. Fails without writing if the file
    /// is no longer the one the change was prepared for.
    pub fn commit(&mut self, change: &Change, reason: &str) -> Result<(), StoreError> {
        let result = self.write(&change.rel, change.old.as_deref(), &change.new, reason);
        self.reload();
        result
    }

    fn write(
        &self,
        rel: &str,
        old: Option<&[u8]>,
        new: &[u8],
        reason: &str,
    ) -> Result<(), StoreError> {
        if old == Some(new) {
            return Ok(());
        }
        let _lock = self.lock()?;
        let expect = match old {
            Some(old) => {
                self.backups.save(rel, old, reason)?;
                Expect::Hash(hash_bytes(old))
            }
            None => Expect::Absent,
        };
        self.dir.write(rel, new, Access::Private, expect)?;
        Ok(())
    }

    fn read_meta(&self) -> Result<(Meta, Option<Vec<u8>>), StoreError> {
        let bytes = self.dir.read(META_FILE)?.map(|state| state.bytes);
        let text = String::from_utf8_lossy(bytes.as_deref().unwrap_or_default());
        let meta = Meta::parse(&text)?;
        Ok((meta, bytes))
    }

    /// Changes `ssh-connect.yaml` on top of its current content. An
    /// unreadable file is never overwritten.
    pub fn update_meta(&mut self, edit: impl FnOnce(&mut Meta)) -> Result<(), StoreError> {
        let (mut meta, old) = self.read_meta()?;
        let before = meta.clone();
        edit(&mut meta);
        if meta != before {
            let new = meta.to_yaml()?;
            self.write(META_FILE, old.as_deref(), new.as_bytes(), "Einstellungen")?;
        }
        self.meta = meta;
        self.stamp = self.current_stamp();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox(config: Option<&str>) -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::sandbox(dir.path().to_path_buf());
        if let Some(config) = config {
            std::fs::create_dir(&paths.ssh_dir).unwrap();
            std::fs::write(paths.ssh_dir.join("config"), config).unwrap();
        }
        let store = Store::open(&paths);
        (dir, store)
    }

    fn add_web(store: &Store) -> Change {
        store
            .prepare(0, |doc| {
                doc.add_host(
                    &["web".into()],
                    &[("HostName".into(), vec!["1.2.3.4".into()])],
                )
                .map(|_| ())
            })
            .unwrap()
    }

    #[test]
    fn opening_creates_nothing_and_the_first_commit_creates_the_file() {
        let (dir, mut store) = sandbox(None);
        assert!(!dir.path().join(".ssh").exists());
        assert!(store.problems.is_empty(), "{:?}", store.problems);
        let change = add_web(&store);
        assert!(change.diff().contains("+Host web"));
        store.commit(&change, "test").unwrap();
        assert_eq!(store.tree.hosts()[0].alias, "web");
    }

    #[test]
    fn a_foreign_change_is_not_overwritten() {
        let (dir, mut store) = sandbox(Some("Host a\n"));
        let change = add_web(&store);
        let file = dir.path().join(".ssh/config");
        std::fs::write(&file, "Host other\n").unwrap();
        assert!(matches!(
            store.commit(&change, "test"),
            Err(StoreError::File(FileError::Changed(_)))
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "Host other\n");
        assert_eq!(store.tree.hosts()[0].alias, "other");
    }

    #[test]
    fn commit_backs_up_the_old_content() {
        let (_dir, mut store) = sandbox(Some("Host a\n"));
        let change = add_web(&store);
        store.commit(&change, "test").unwrap();
        let backups = store.backups().list("config").unwrap();
        assert_eq!(store.backups().restore(&backups[0]).unwrap(), b"Host a\n");
    }

    #[test]
    fn unreadable_metadata_is_reported_and_kept() {
        let (dir, mut store) = sandbox(Some(""));
        let file = dir.path().join(".ssh").join(META_FILE);
        std::fs::write(&file, "version: 99\n").unwrap();
        assert!(store.reload_if_changed());
        assert_eq!(store.problems.len(), 1);
        assert!(
            store
                .update_meta(|meta| meta.launch = Default::default())
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "version: 99\n");
    }

    #[test]
    fn update_meta_merges_with_the_file_on_disk() {
        let (_dir, mut store) = sandbox(Some(""));
        store
            .update_meta(|meta| {
                meta.hosts.entry("a".into()).or_default().favorite = true;
            })
            .unwrap();
        store
            .update_meta(|meta| {
                meta.hosts.entry("b".into()).or_default().favorite = true;
            })
            .unwrap();
        assert_eq!(store.meta.hosts.len(), 2);
        assert!(!store.reload_if_changed());
    }
}
