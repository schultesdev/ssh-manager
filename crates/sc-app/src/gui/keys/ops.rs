//! The file operations behind the key page. They block (key derivation,
//! file locks), so the page runs them on a blocking thread. Each one takes
//! the lock shared with the editor and the sync for its whole duration.

use std::path::{Path, PathBuf};

use sc_ssh::deploy::validate_public_key_line;
use sc_sshdir::files::{Access, Backups, Expect, FileError, SshDir, WriteLock, lock};
use sc_sshdir::keys::{self, KeyError, KeyInfo, KeyKind, Passphrase};
use zeroize::Zeroizing;

use crate::core::Core;
use crate::messages::Message;

/// Largest file accepted as a key, like in `sc-sshdir`.
const MAX_KEY_FILE: u64 = 64 * 1024;

/// Largest `.pub` file accepted next to an imported key.
const MAX_PUB_FILE: u64 = 16 * 1024;

/// What the operations need, detached from the GUI state so that it can move
/// into a background task.
#[derive(Debug, Clone)]
pub struct Env {
    dir: SshDir,
    backups: Backups,
    lock_file: PathBuf,
}

/// Result of an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The name the key got inside `~/.ssh`.
    pub name: String,
    /// A matching `.pub` file was copied as well.
    pub with_pub: bool,
    /// A `.pub` file next to the key did not belong to it and was left out.
    pub pub_mismatch: bool,
}

impl Env {
    /// Copies what the operations need from the shared state.
    pub fn of(core: &Core) -> Self {
        Self {
            dir: core.store.dir().clone(),
            backups: core.store.backups().clone(),
            lock_file: core.paths.lock_file(),
        }
    }

    fn lock(&self) -> Result<WriteLock, String> {
        lock(&self.lock_file).map_err(|err| err.message())
    }

    /// Generates a key pair; `passphrase: None` is the explicit choice for an
    /// unprotected key.
    pub fn generate(
        &self,
        name: &str,
        kind: KeyKind,
        comment: &str,
        passphrase: Option<&Passphrase>,
    ) -> Result<KeyInfo, String> {
        let _lock = self.lock()?;
        keys::generate(&self.dir, name, kind, comment, passphrase).map_err(|err| err.message())
    }

    /// Sets, changes or removes the passphrase of an OpenSSH-format key.
    pub fn change_passphrase(
        &self,
        name: &str,
        old: Option<&Passphrase>,
        new: Option<&Passphrase>,
    ) -> Result<KeyInfo, String> {
        let _lock = self.lock()?;
        keys::change_passphrase(&self.dir, &self.backups, name, old, new)
            .map_err(|err| err.message())
    }

    /// Deletes a key pair (a backup is made first); with `purge` the backups
    /// of both files are deleted right away.
    pub fn delete(&self, name: &str, purge: bool) -> Result<(), String> {
        let _lock = self.lock()?;
        keys::delete(&self.dir, &self.backups, name).map_err(|err| err.message())?;
        if purge {
            for rel in [name.to_owned(), format!("{name}.pub")] {
                self.backups.purge(&rel).map_err(|err| err.message())?;
            }
        }
        Ok(())
    }

    /// Writes the missing `<name>.pub`, derived from the private key. Works
    /// without the passphrase for keys in the OpenSSH format.
    pub fn create_pub(&self, name: &str) -> Result<(), String> {
        let _lock = self.lock()?;
        let line = keys::public_key_line(&self.dir, name).map_err(|err| err.message())?;
        let rel = format!("{name}.pub");
        self.dir
            .write(
                &rel,
                format!("{line}\n").as_bytes(),
                Access::Public,
                Expect::Absent,
            )
            .map_err(|err| match err {
                FileError::Changed(_) => KeyError::Exists(rel.clone()).message(),
                other => other.message(),
            })?;
        Ok(())
    }

    /// Copies a private key (and its `.pub`, if there is a matching one) from
    /// anywhere into `~/.ssh` under a name that is still free.
    pub fn import(&self, source: &Path) -> Result<Imported, String> {
        let shown = source.display().to_string();
        let meta = std::fs::metadata(source).map_err(|err| format!("{shown}: {err}"))?;
        if !meta.is_file() {
            return Err(format!("{shown} ist keine Datei."));
        }
        let not_a_key = || KeyError::NotAKey(shown.clone()).message();
        if meta.len() > MAX_KEY_FILE {
            return Err(not_a_key());
        }
        if self.is_inside(source) {
            return Err(format!("{shown} liegt schon in ~/.ssh."));
        }
        let bytes = Zeroizing::new(std::fs::read(source).map_err(|err| format!("{shown}: {err}"))?);
        let info = probe(&bytes).ok_or_else(not_a_key)?;
        let file_name = source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let public = read_public(source, file_name);
        let (public, pub_mismatch) = match (public, &info.public_openssh) {
            (Some(line), Some(expected)) if !same_key(&line, expected) => (None, true),
            (line, _) => (line, false),
        };

        let _lock = self.lock()?;
        let name = free_name(&self.dir, &import_name(file_name))?;
        let hash = self
            .dir
            .write(&name, &bytes, Access::Private, Expect::Absent)
            .map_err(|err| err.message())?;
        if let Some(line) = &public {
            let written = self.dir.write(
                &format!("{name}.pub"),
                format!("{line}\n").as_bytes(),
                Access::Public,
                Expect::Absent,
            );
            if let Err(err) = written {
                let _ = self.dir.remove(&name, Expect::Hash(hash));
                return Err(err.message());
            }
        }
        Ok(Imported {
            name,
            with_pub: public.is_some(),
            pub_mismatch,
        })
    }

    /// Whether `path` is a file of `~/.ssh` (also through a link).
    fn is_inside(&self, path: &Path) -> bool {
        match (path.canonicalize(), self.dir.root().canonicalize()) {
            (Ok(path), Ok(root)) => path.starts_with(root),
            _ => false,
        }
    }
}

/// Recognises a private key by content, using the scanner of `sc-sshdir` on a
/// private temporary copy.
fn probe(bytes: &[u8]) -> Option<KeyInfo> {
    let temp = tempfile::tempdir().ok()?;
    let dir = SshDir::new(temp.path().to_path_buf());
    dir.write("key", bytes, Access::Private, Expect::Absent)
        .ok()?;
    keys::scan(&dir).ok()?.into_iter().next()
}

/// The public key line of `<source>.pub`, if there is a valid one.
fn read_public(source: &Path, file_name: &str) -> Option<String> {
    let path = source.with_file_name(format!("{file_name}.pub"));
    if std::fs::metadata(&path).ok()?.len() > MAX_PUB_FILE {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    validate_public_key_line(line).ok()?;
    Some(line.to_owned())
}

/// Whether two public key lines hold the same key (comments may differ).
fn same_key(a: &str, b: &str) -> bool {
    let key = |line: &str| {
        let mut fields = line.split_whitespace();
        (
            fields.next().map(str::to_owned),
            fields.next().map(str::to_owned),
        )
    };
    key(a) == key(b)
}

/// A usable file name derived from the name of an imported file.
pub fn import_name(file_name: &str) -> String {
    let base = file_name.strip_suffix(".pub").unwrap_or(file_name);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches(['.', '-']);
    let cleaned = cleaned.trim_end_matches(['.', ' ']);
    if cleaned.is_empty() || super::create::is_reserved(cleaned) {
        "id_imported".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// `wanted`, or `wanted_2`, `wanted_3`, ... if the key or its `.pub` exists.
pub fn free_name(dir: &SshDir, wanted: &str) -> Result<String, String> {
    for number in 1..1000 {
        let candidate = if number == 1 {
            wanted.to_owned()
        } else {
            format!("{wanted}_{number}")
        };
        let taken = |rel: &str| dir.read(rel).map(|state| state.is_some());
        let busy =
            taken(&candidate).and_then(|busy| Ok(busy || taken(&format!("{candidate}.pub"))?));
        if !busy.map_err(|err| err.message())? {
            return Ok(candidate);
        }
    }
    Err(format!("Für {wanted} ist kein freier Name zu finden."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::AppPaths;

    struct Sandbox {
        _root: tempfile::TempDir,
        outside: tempfile::TempDir,
        env: Env,
    }

    fn sandbox() -> Sandbox {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::sandbox(root.path().to_path_buf());
        let env = Env {
            dir: SshDir::new(paths.ssh_dir.clone()),
            backups: Backups::new(paths.backups_dir()),
            lock_file: paths.lock_file(),
        };
        Sandbox {
            _root: root,
            outside: tempfile::tempdir().unwrap(),
            env,
        }
    }

    fn secret(text: &str) -> Passphrase {
        Zeroizing::new(text.to_owned())
    }

    /// A key pair in the outside directory.
    fn foreign_key(sandbox: &Sandbox, name: &str) -> PathBuf {
        let dir = SshDir::new(sandbox.outside.path().to_path_buf());
        keys::generate(&dir, name, KeyKind::Ed25519, "fremd@host", None).unwrap();
        sandbox.outside.path().join(name)
    }

    #[test]
    fn generate_writes_both_files_and_never_overwrites() {
        let sb = sandbox();
        let info = sb
            .env
            .generate(
                "id_test",
                KeyKind::Ed25519,
                "me@pc",
                Some(&secret("geheim")),
            )
            .unwrap();
        assert_eq!(info.comment, "me@pc");
        assert!(sb.env.dir.read("id_test.pub").unwrap().is_some());
        let again = sb.env.generate("id_test", KeyKind::Ed25519, "x", None);
        assert!(again.unwrap_err().contains("gibt es schon"));
    }

    #[test]
    fn passphrase_can_be_set_changed_and_removed() {
        let sb = sandbox();
        sb.env.generate("k", KeyKind::Ed25519, "c", None).unwrap();
        let (a, b) = (secret("erste"), secret("zweite"));
        let info = sb.env.change_passphrase("k", None, Some(&a)).unwrap();
        assert_eq!(info.encrypted, keys::Encrypted::Yes);
        let wrong = sb.env.change_passphrase("k", Some(&b), Some(&b));
        assert_eq!(wrong.unwrap_err(), "Die Passphrase ist falsch.");
        sb.env.change_passphrase("k", Some(&a), Some(&b)).unwrap();
        let info = sb.env.change_passphrase("k", Some(&b), None).unwrap();
        assert_eq!(info.encrypted, keys::Encrypted::No);
        assert!(!sb.env.backups.list("k").unwrap().is_empty());
    }

    #[test]
    fn delete_keeps_a_backup_unless_asked_to_purge() {
        let sb = sandbox();
        for name in ["keep", "purge"] {
            sb.env.generate(name, KeyKind::Ed25519, "c", None).unwrap();
        }
        sb.env.delete("keep", false).unwrap();
        sb.env.delete("purge", true).unwrap();
        assert!(sb.env.dir.read("keep").unwrap().is_none());
        assert!(sb.env.dir.read("keep.pub").unwrap().is_none());
        assert_eq!(sb.env.backups.list("keep").unwrap().len(), 1);
        assert_eq!(sb.env.backups.list("keep.pub").unwrap().len(), 1);
        assert!(sb.env.backups.list("purge").unwrap().is_empty());
        assert!(sb.env.backups.list("purge.pub").unwrap().is_empty());
    }

    #[test]
    fn a_missing_pub_file_is_derived_from_the_private_key() {
        let sb = sandbox();
        let info = sb
            .env
            .generate("k", KeyKind::Ed25519, "c", Some(&secret("geheim")))
            .unwrap();
        sb.env.dir.remove("k.pub", Expect::Any).unwrap();
        sb.env.create_pub("k").unwrap();
        let state = sb.env.dir.read("k.pub").unwrap().unwrap();
        let text = String::from_utf8(state.bytes).unwrap();
        assert!(same_key(
            text.trim(),
            info.public_openssh.as_deref().unwrap()
        ));
        assert!(
            sb.env
                .create_pub("k")
                .unwrap_err()
                .contains("gibt es schon")
        );
    }

    #[test]
    fn import_copies_key_and_pub_under_a_free_name() {
        let sb = sandbox();
        let source = foreign_key(&sb, "id_ed25519");
        let first = sb.env.import(&source).unwrap();
        assert_eq!(
            first,
            Imported {
                name: "id_ed25519".into(),
                with_pub: true,
                pub_mismatch: false
            }
        );
        let second = sb.env.import(&source).unwrap();
        assert_eq!(second.name, "id_ed25519_2");
        let original = std::fs::read(&source).unwrap();
        assert_eq!(
            sb.env.dir.read("id_ed25519").unwrap().unwrap().bytes,
            original
        );
        assert!(sb.env.dir.read("id_ed25519_2.pub").unwrap().is_some());
    }

    #[test]
    fn import_without_pub_and_with_a_foreign_pub() {
        let sb = sandbox();
        let source = foreign_key(&sb, "plain");
        std::fs::remove_file(sb.outside.path().join("plain.pub")).unwrap();
        let imported = sb.env.import(&source).unwrap();
        assert!(!imported.with_pub && !imported.pub_mismatch);
        assert!(sb.env.dir.read("plain.pub").unwrap().is_none());

        let other = foreign_key(&sb, "other");
        let stranger = foreign_key(&sb, "stranger");
        std::fs::copy(
            stranger.with_file_name("stranger.pub"),
            other.with_file_name("other.pub"),
        )
        .unwrap();
        let imported = sb.env.import(&other).unwrap();
        assert!(!imported.with_pub && imported.pub_mismatch);
        assert!(sb.env.dir.read("other.pub").unwrap().is_none());
    }

    #[test]
    fn import_refuses_what_is_not_a_private_key() {
        let sb = sandbox();
        let text = sb.outside.path().join("notes.txt");
        std::fs::write(&text, "nur Text").unwrap();
        assert!(
            sb.env
                .import(&text)
                .unwrap_err()
                .contains("kein privater Schlüssel")
        );
        let public = foreign_key(&sb, "k").with_file_name("k.pub");
        assert!(sb.env.import(&public).is_err());
        assert!(
            sb.env
                .import(sb.outside.path())
                .unwrap_err()
                .contains("keine Datei")
        );
        assert!(sb.env.import(&sb.outside.path().join("missing")).is_err());
        assert!(sb.env.dir.list().unwrap().is_empty());
    }

    #[test]
    fn import_refuses_keys_that_are_already_in_the_ssh_directory() {
        let sb = sandbox();
        sb.env.generate("k", KeyKind::Ed25519, "c", None).unwrap();
        let inside = sb.env.dir.root().join("k");
        assert!(
            sb.env
                .import(&inside)
                .unwrap_err()
                .contains("schon in ~/.ssh")
        );
    }

    #[test]
    fn names_of_imported_files_are_cleaned() {
        assert_eq!(import_name("id_rsa"), "id_rsa");
        assert_eq!(import_name("work.pub"), "work");
        assert_eq!(import_name(".hidden"), "hidden");
        assert_eq!(import_name("a:b\\c"), "a_b_c");
        assert_eq!(import_name("..."), "id_imported");
        assert_eq!(import_name(""), "id_imported");
        assert_eq!(import_name("config"), "id_imported");
        assert_eq!(import_name("known_hosts.pub"), "id_imported");
    }
}
