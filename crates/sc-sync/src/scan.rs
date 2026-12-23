//! Reading the ssh directory as the sync sees it.

use std::collections::{BTreeMap, BTreeSet};

use sc_sshdir::files::{CONFIG_FILE, EntryKind, FileError, Hash, SshDir};

use crate::paths::{MAX_FILE_BYTES, PathClass, classify};
use crate::plan::Warning;

/// A readable synced file. `Debug` hides the content (it may be a key).
#[derive(Clone, PartialEq, Eq)]
pub struct ScanFile {
    /// The bytes.
    pub content: Vec<u8>,
    /// Their SHA-256.
    pub hash: Hash,
}

impl std::fmt::Debug for ScanFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ScanFile({} bytes)", self.content.len())
    }
}

/// The synced files of the ssh directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// Readable files by relative path.
    pub files: BTreeMap<String, ScanFile>,
    /// Paths that exist but cannot be synced right now (unreadable, too
    /// large, symlink, socket, case collision). Anything below counts as
    /// present. They are never a deletion.
    pub kept: BTreeSet<String>,
    /// Things worth telling the user.
    pub warnings: Vec<Warning>,
}

impl Scan {
    /// Whether `path` or a directory above it is in [`Scan::kept`].
    pub fn is_kept(&self, path: &str) -> bool {
        let mut end = path.len();
        loop {
            if self.kept.contains(&path[..end]) {
                return true;
            }
            match path[..end].rfind('/') {
                Some(slash) => end = slash,
                None => return false,
            }
        }
    }

    /// No synced file and nothing unreadable: the directory looks empty.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.kept.is_empty()
    }

    /// Reads the directory. A missing directory is an empty scan; an
    /// unreadable one is an error, never an empty result.
    pub fn read(
        dir: &SshDir,
        authorized_keys: bool,
        local_only: &BTreeSet<String>,
    ) -> Result<Self, FileError> {
        let mut scan = Self::default();
        for entry in dir.list()? {
            let path = &entry.path;
            if local_only.contains(path) {
                continue;
            }
            if entry.kind == EntryKind::Dir {
                if entry.unreadable {
                    scan.kept.insert(path.clone());
                }
                continue;
            }
            match classify(path, authorized_keys) {
                PathClass::Excluded => continue,
                PathClass::Invalid(reason) => {
                    scan.skip(path, reason, false);
                    continue;
                }
                PathClass::Synced => {}
            }
            let readable_link = entry.kind == EntryKind::Symlink && path == CONFIG_FILE;
            if entry.kind == EntryKind::Symlink && !readable_link {
                scan.skip(path, "symlink", true);
            } else if entry.kind == EntryKind::Other {
                scan.kept.insert(path.clone());
            } else if entry.unreadable {
                scan.skip(path, "unreadable", true);
            } else if entry.size > MAX_FILE_BYTES {
                scan.skip(path, "larger than 1 MiB", true);
            } else {
                match dir.read(path) {
                    Ok(Some(state)) if state.bytes.len() as u64 <= MAX_FILE_BYTES => {
                        scan.files.insert(
                            path.clone(),
                            ScanFile {
                                content: state.bytes,
                                hash: state.hash,
                            },
                        );
                    }
                    Ok(Some(_)) => scan.skip(path, "larger than 1 MiB", true),
                    // A link to nothing (unmounted dotfiles) is not a deletion.
                    Ok(None) if readable_link => scan.skip(path, "dangling symlink", true),
                    Ok(None) => {}
                    Err(_) => scan.skip(path, "unreadable", true),
                }
            }
        }
        scan.drop_case_collisions();
        Ok(scan)
    }

    fn skip(&mut self, path: &str, reason: &str, keep: bool) {
        if keep {
            self.kept.insert(path.to_owned());
        }
        self.warnings.push(Warning::PathSkipped {
            path: path.to_owned(),
            reason: reason.to_owned(),
        });
    }

    fn drop_case_collisions(&mut self) {
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for path in self.files.keys() {
            groups
                .entry(path.to_ascii_lowercase())
                .or_default()
                .push(path.clone());
        }
        for paths in groups.into_values().filter(|g| g.len() > 1) {
            for path in &paths {
                self.files.remove(path);
                self.kept.insert(path.clone());
            }
            self.warnings.push(Warning::CaseCollision { paths });
        }
    }

    /// A scan of in-memory files, for tests.
    #[cfg(test)]
    pub fn of(files: &[(&str, &[u8])]) -> Self {
        let mut scan = Self::default();
        for (path, content) in files {
            scan.files.insert(
                (*path).to_owned(),
                ScanFile {
                    content: content.to_vec(),
                    hash: sc_sshdir::files::hash_bytes(content),
                },
            );
        }
        scan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_covers_everything_below() {
        let mut scan = Scan::default();
        scan.kept.insert("a/b".into());
        assert!(scan.is_kept("a/b"));
        assert!(scan.is_kept("a/b/c/d"));
        assert!(!scan.is_kept("a"));
        assert!(!scan.is_kept("a/bc"));
    }

    #[test]
    fn reads_only_synced_readable_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ssh");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("config"), "Host a\n").unwrap();
        std::fs::write(root.join("known_hosts"), "x").unwrap();
        std::fs::write(root.join("sub/key"), "k").unwrap();
        std::fs::write(root.join("big"), vec![b'x'; 1024 * 1024 + 1]).unwrap();
        std::fs::write(root.join("bad name"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("config", root.join("link")).unwrap();
        let scan = Scan::read(&SshDir::new(root), false, &BTreeSet::new()).unwrap();
        let files: Vec<&str> = scan.files.keys().map(String::as_str).collect();
        assert_eq!(files, ["config", "sub/key"]);
        assert!(scan.is_kept("big"));
        assert!(!scan.is_kept("bad name"));
        #[cfg(unix)]
        assert!(scan.is_kept("link"));
        assert!(!scan.is_empty());
    }

    #[test]
    fn missing_dir_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let scan = Scan::read(
            &SshDir::new(tmp.path().join("none")),
            false,
            &BTreeSet::new(),
        );
        assert!(scan.unwrap().is_empty());
    }
}
