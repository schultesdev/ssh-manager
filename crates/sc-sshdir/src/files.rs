//! The only write path into `~/.ssh`.
//!
//! Writes are atomic (temp file in the target directory, created with its
//! final permissions, fsynced, renamed), refuse to overwrite changes made by
//! someone else, and never leave a file with looser permissions behind.
//! Callers serialise their read-modify-write cycles with [`lock`].

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

#[cfg_attr(not(windows), allow(dead_code))]
mod acl;
mod backup;

pub use backup::{BackupEntry, Backups};

/// SHA-256 of a file's content.
pub type Hash = [u8; 32];

/// The ssh config file; the only file whose symlink is resolved and written
/// through (dotfile managers link it into place).
pub const CONFIG_FILE: &str = "config";

/// Suffix of temporary files; they are never synced.
pub const TEMP_SUFFIX: &str = ".sc-tmp";

/// Errors of the file routines.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// An I/O operation failed (this includes a failed ACL change).
    #[error("{path}: {source}")]
    Io {
        /// The path involved.
        path: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The file was changed by someone else since it was read.
    #[error("{0} was changed by someone else")]
    Changed(String),
    /// The relative path is not a plain `/`-separated path inside the ssh directory.
    #[error("invalid path: {0}")]
    InvalidPath(String),
    /// The path is, or passes through, a symlink that is not followed.
    #[error("{0} is a symlink and is not followed")]
    Symlink(String),
}

pub(crate) fn io_err(path: &Path, source: std::io::Error) -> FileError {
    FileError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// Permissions of a written file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Owner only (`0600`; on Windows an ACL for the current user, `SYSTEM`
    /// and `Administrators`).
    Private,
    /// World-readable (`0644`; on Windows the same ACL as private).
    Public,
}

/// What a write or remove assumes about the current file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// No assumption.
    Any,
    /// The file does not exist.
    Absent,
    /// The file has exactly this content hash.
    Hash(Hash),
}

/// Content of a file as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileState {
    /// The bytes.
    pub bytes: Vec<u8>,
    /// SHA-256 of `bytes`; pass it as [`Expect::Hash`] when writing back.
    pub hash: Hash,
    /// The path is a symlink that was resolved (only [`CONFIG_FILE`]).
    pub is_symlink: bool,
}

/// Kind of a directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// Regular file.
    File,
    /// Directory.
    Dir,
    /// Symlink (not followed).
    Symlink,
    /// Socket, device or anything else.
    Other,
}

/// One entry of [`SshDir::list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Path relative to the ssh directory, `/`-separated.
    pub path: String,
    /// What it is.
    pub kind: EntryKind,
    /// Size in bytes (files only, else 0).
    pub size: u64,
    /// Metadata, directory contents or the name could not be read.
    pub unreadable: bool,
}

/// SHA-256 of `bytes`.
pub fn hash_bytes(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

/// Lower-case hex form of a hash.
pub fn hash_hex(hash: &Hash) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks a relative path: non-empty `/`-separated plain components.
pub(crate) fn validate_rel(rel: &str) -> Result<Vec<&str>, FileError> {
    let bad = |c: &str| {
        c.is_empty()
            || c == "."
            || c == ".."
            || c.contains(['\\', ':', '\0'])
            || c.ends_with([' ', '.'])
    };
    let parts: Vec<&str> = rel.split('/').collect();
    if rel.is_empty() || parts.iter().any(|c| bad(c)) {
        return Err(FileError::InvalidPath(rel.to_owned()));
    }
    Ok(parts)
}

/// The ssh directory. A missing directory counts as empty.
#[derive(Debug, Clone)]
pub struct SshDir {
    root: PathBuf,
}

struct Target {
    /// Where the entry lives inside the ssh directory.
    link: PathBuf,
    /// Where content is read from and written to (differs for a symlinked config).
    path: PathBuf,
    is_symlink: bool,
}

impl SshDir {
    /// Uses `root` as the ssh directory; it is created (0700) on the first write.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The directory path.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Absolute path of `rel`, for passing to external programs.
    pub fn path(&self, rel: &str) -> Result<PathBuf, FileError> {
        let parts = validate_rel(rel)?;
        Ok(parts.iter().fold(self.root.clone(), |p, c| p.join(c)))
    }

    fn target(&self, rel: &str) -> Result<Target, FileError> {
        let parts = validate_rel(rel)?;
        let mut path = self.root.clone();
        for (i, part) in parts.iter().enumerate() {
            path.push(part);
            let last = i + 1 == parts.len();
            let is_link = fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
            if is_link && !(last && rel == CONFIG_FILE) {
                return Err(FileError::Symlink(rel.to_owned()));
            }
        }
        if rel == CONFIG_FILE {
            let resolved = resolve_link(&path).map_err(|err| io_err(&path, err))?;
            return Ok(Target {
                is_symlink: resolved != path,
                link: path,
                path: resolved,
            });
        }
        Ok(Target {
            link: path.clone(),
            path,
            is_symlink: false,
        })
    }

    /// Whether `rel` is a symlink that this module would resolve.
    pub fn is_symlink(&self, rel: &str) -> Result<bool, FileError> {
        Ok(self.target(rel)?.is_symlink)
    }

    /// Reads a file; `None` if it does not exist.
    pub fn read(&self, rel: &str) -> Result<Option<FileState>, FileError> {
        let target = self.target(rel)?;
        Ok(read_state(&target.path)?.map(|(bytes, hash)| FileState {
            bytes,
            hash,
            is_symlink: target.is_symlink,
        }))
    }

    /// Atomically writes `bytes`; returns their hash.
    ///
    /// Fails with [`FileError::Changed`] if the file no longer matches
    /// `expect`; the old file is then untouched.
    pub fn write(
        &self,
        rel: &str,
        bytes: &[u8],
        access: Access,
        expect: Expect,
    ) -> Result<Hash, FileError> {
        let target = self.target(rel)?;
        if !target.is_symlink {
            let dir = target.path.parent().unwrap_or(&self.root);
            ensure_dir(dir).map_err(|err| io_err(dir, err))?;
        }
        atomic_write_at(&target.path, bytes, access, expect)
    }

    /// Deletes a file (the link itself for a symlinked config); returns
    /// whether it existed.
    pub fn remove(&self, rel: &str, expect: Expect) -> Result<bool, FileError> {
        let target = self.target(rel)?;
        let current = read_state(&target.path)?.map(|(_, hash)| hash);
        check_expect(rel, current, expect)?;
        if current.is_none() && !target.is_symlink {
            return Ok(false);
        }
        match fs::remove_file(&target.link) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(io_err(&target.link, err)),
        }
    }

    /// Recursively lists the directory without following symlinks.
    pub fn list(&self) -> Result<Vec<Entry>, FileError> {
        let mut out = Vec::new();
        match fs::symlink_metadata(&self.root) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(err) => return Err(io_err(&self.root, err)),
        }
        if !walk(&self.root, "", &mut out) {
            return Err(io_err(
                &self.root,
                std::io::Error::other("cannot read directory"),
            ));
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// Removes temp files older than `age`, left behind by a crash.
    pub fn remove_stale_temp(&self, age: Duration) -> Result<usize, FileError> {
        let mut removed = 0;
        for entry in self.list()? {
            if entry.kind != EntryKind::File || !entry.path.ends_with(TEMP_SUFFIX) {
                continue;
            }
            let path = self.path(&entry.path)?;
            let old = fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|elapsed| elapsed >= age);
            if old && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Appends the entries below `dir`; returns false if `dir` cannot be read.
fn walk(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries {
        // A file that is silently missing here would look deleted to the sync.
        let Ok(entry) = entry else {
            return false;
        };
        let name = entry.file_name();
        let path = format!("{prefix}{}", name.to_string_lossy());
        let meta = entry.metadata().ok();
        let kind = match meta.as_ref().map(fs::Metadata::file_type) {
            Some(ty) if ty.is_symlink() => EntryKind::Symlink,
            Some(ty) if ty.is_dir() => EntryKind::Dir,
            Some(ty) if ty.is_file() => EntryKind::File,
            _ => EntryKind::Other,
        };
        let size = match (&meta, kind) {
            (Some(meta), EntryKind::File) => meta.len(),
            _ => 0,
        };
        let index = out.len();
        out.push(Entry {
            path: path.clone(),
            kind,
            size,
            unreadable: meta.is_none() || name.to_str().is_none(),
        });
        if kind == EntryKind::Dir && !walk(&entry.path(), &format!("{path}/"), out) {
            out[index].unreadable = true;
        }
    }
    true
}

/// Follows symlinks to the final path, which may not exist.
fn resolve_link(path: &Path) -> std::io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..16 {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&current)?;
                current = current.parent().unwrap_or(Path::new("")).join(link);
            }
            _ => return Ok(current),
        }
    }
    Err(std::io::Error::other("too many levels of symbolic links"))
}

fn read_state(path: &Path) -> Result<Option<(Vec<u8>, Hash)>, FileError> {
    match fs::read(path) {
        Ok(bytes) => {
            let hash = hash_bytes(&bytes);
            Ok(Some((bytes, hash)))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_err(path, err)),
    }
}

fn check_expect(name: &str, current: Option<Hash>, expect: Expect) -> Result<(), FileError> {
    let ok = match expect {
        Expect::Any => true,
        Expect::Absent => current.is_none(),
        Expect::Hash(hash) => current == Some(hash),
    };
    if ok {
        Ok(())
    } else {
        Err(FileError::Changed(name.to_owned()))
    }
}

/// Removes the temp file unless the rename succeeded.
struct TempGuard<'a>(&'a Path);

impl Drop for TempGuard<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_path(path: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(
        ".{}.{nanos}.{}{TEMP_SUFFIX}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

/// Atomic write of `path` (already resolved, parent directory existing).
pub(crate) fn atomic_write_at(
    path: &Path,
    bytes: &[u8],
    access: Access,
    expect: Expect,
) -> Result<Hash, FileError> {
    let tmp = temp_path(path);
    let guard = TempGuard(&tmp);
    let mut file = create_temp(&tmp, access).map_err(|err| io_err(&tmp, err))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|err| io_err(&tmp, err))?;
    drop(file);
    let current = read_state(path)?.map(|(_, hash)| hash);
    check_expect(&path.display().to_string(), current, expect)?;
    let attempts = if cfg!(windows) { 6 } else { 1 };
    rename_with_retry(&tmp, path, attempts).map_err(|err| io_err(path, err))?;
    std::mem::forget(guard);
    sync_dir(path.parent());
    Ok(hash_bytes(bytes))
}

/// Whether a failed rename may succeed later: Windows reports a target that
/// another process holds open as access denied (5), a sharing violation (32)
/// or a lock violation (33); `std` maps only the first to `PermissionDenied`.
fn is_busy(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || (cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32 | 33)))
}

/// Renames, retrying while another process holds the target.
fn rename_with_retry(from: &Path, to: &Path, attempts: u32) -> std::io::Result<()> {
    let mut attempt = 1;
    loop {
        match fs::rename(from, to) {
            Err(err) if is_busy(&err) && attempt < attempts => {
                std::thread::sleep(Duration::from_millis(50 * u64::from(attempt)));
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// Creates the temp file with its final permissions, before any content.
fn create_temp(path: &Path, access: Access) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(file_mode(access));
    }
    let file = options.open(path)?;
    restrict_file(&file, path, access)?;
    Ok(file)
}

#[cfg(unix)]
fn file_mode(access: Access) -> u32 {
    match access {
        Access::Private => 0o600,
        Access::Public => 0o644,
    }
}

/// Sets the exact permissions; the creation mode is reduced by the umask.
fn restrict_file(file: &File, path: &Path, access: Access) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = path;
        file.set_permissions(fs::Permissions::from_mode(file_mode(access)))
    }
    #[cfg(windows)]
    {
        let _ = (file, access);
        acl::restrict(path, false)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (file, path, access);
        Ok(())
    }
}

/// Leaves only the owner with access to the open file at `path`, for secrets
/// written outside the ssh directory.
pub fn make_private(file: &File, path: &Path) -> std::io::Result<()> {
    restrict_file(file, path, Access::Private)
}

/// Creates `dir` and missing parents; new directories are private.
pub fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_dir(parent)?;
    }
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => {
            return Ok(());
        }
        Err(err) => return Err(err),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    acl::restrict(dir, true)?;
    Ok(())
}

fn sync_dir(dir: Option<&Path>) {
    #[cfg(unix)]
    if let Some(Ok(handle)) = dir.map(File::open) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Exclusive lock for read-modify-write cycles, in this and other processes.
///
/// Locking twice from one thread deadlocks; hold one guard per operation.
#[derive(Debug)]
pub struct WriteLock {
    file: File,
}

impl Drop for WriteLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Blocks until the lock on `lock_file` (in the app data directory) is held.
pub fn lock(lock_file: &Path) -> Result<WriteLock, FileError> {
    if let Some(parent) = lock_file.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_dir(parent).map_err(|err| io_err(parent, err))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_file)
        .map_err(|err| io_err(lock_file, err))?;
    file.lock().map_err(|err| io_err(lock_file, err))?;
    Ok(WriteLock { file })
}

/// Unified diff of `old` and `new` for previews.
pub fn diff_text(old: &str, new: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header("current", "new")
        .to_string()
}

#[cfg(test)]
mod tests;
