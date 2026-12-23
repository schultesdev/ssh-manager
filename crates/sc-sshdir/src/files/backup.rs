//! Timestamped copies of files before they are changed or deleted.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Access, Expect, FileError, atomic_write_at, ensure_dir, io_err, validate_rel};

/// Extension of backup files.
const EXT: &str = ".bak";

/// One stored copy of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupEntry {
    /// Relative path of the original file inside the ssh directory.
    pub rel: String,
    /// File name of the copy; pass it to [`Backups::restore`].
    pub id: String,
    /// When the copy was made.
    pub created: SystemTime,
    /// Why the copy was made.
    pub reason: String,
    /// Size of the copy in bytes.
    pub size: u64,
}

/// Backup store in a private directory outside the ssh directory.
///
/// Layout: `<dir>/<escaped rel>/<secs>.<nanos>-<reason>.bak`.
#[derive(Debug, Clone)]
pub struct Backups {
    dir: PathBuf,
}

impl Backups {
    /// Uses `dir` as the store; it is created (0700) on the first save.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Stores a copy of `bytes` for `rel`.
    pub fn save(&self, rel: &str, bytes: &[u8], reason: &str) -> Result<BackupEntry, FileError> {
        validate_rel(rel)?;
        let folder = self.dir.join(escape(rel));
        ensure_dir(&folder).map_err(|err| io_err(&folder, err))?;
        let reason: String = reason
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let mut nanos = now.subsec_nanos();
        loop {
            let id = format!("{:012}.{nanos:09}-{reason}{EXT}", now.as_secs());
            let path = folder.join(&id);
            match atomic_write_at(&path, bytes, Access::Private, Expect::Absent) {
                Ok(_) => {
                    return Ok(BackupEntry {
                        rel: rel.to_owned(),
                        id,
                        created: UNIX_EPOCH + Duration::new(now.as_secs(), nanos),
                        reason,
                        size: bytes.len() as u64,
                    });
                }
                Err(FileError::Changed(_)) if nanos < 999_999_999 => nanos += 1,
                Err(err) => return Err(err),
            }
        }
    }

    /// All copies of all files, oldest first per file.
    pub fn list_all(&self) -> Result<Vec<BackupEntry>, FileError> {
        let folders = match fs::read_dir(&self.dir) {
            Ok(folders) => folders,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_err(&self.dir, err)),
        };
        let mut entries = Vec::new();
        for folder in folders {
            let folder = folder.map_err(|err| io_err(&self.dir, err))?;
            let Some(rel) = folder.file_name().to_str().and_then(unescape) else {
                continue;
            };
            let files = fs::read_dir(folder.path()).map_err(|err| io_err(&folder.path(), err))?;
            for file in files {
                let file = file.map_err(|err| io_err(&folder.path(), err))?;
                let Some(id) = file.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let Some((created, reason)) = parse_id(&id) else {
                    continue;
                };
                let size = file
                    .metadata()
                    .map_err(|err| io_err(&file.path(), err))?
                    .len();
                entries.push(BackupEntry {
                    rel: rel.clone(),
                    id,
                    created,
                    reason,
                    size,
                });
            }
        }
        entries.sort_by(|a, b| (&a.rel, &a.id).cmp(&(&b.rel, &b.id)));
        Ok(entries)
    }

    /// All copies of `rel`, oldest first.
    pub fn list(&self, rel: &str) -> Result<Vec<BackupEntry>, FileError> {
        Ok(self
            .list_all()?
            .into_iter()
            .filter(|e| e.rel == rel)
            .collect())
    }

    /// The bytes of a stored copy.
    pub fn restore(&self, entry: &BackupEntry) -> Result<Vec<u8>, FileError> {
        validate_rel(&entry.rel)?;
        if parse_id(&entry.id).is_none() {
            return Err(FileError::InvalidPath(entry.id.clone()));
        }
        let path = self.dir.join(escape(&entry.rel)).join(&entry.id);
        fs::read(&path).map_err(|err| io_err(&path, err))
    }

    /// Deletes copies older than `age`; returns how many were removed.
    pub fn prune(&self, age: Duration) -> Result<usize, FileError> {
        let Some(limit) = SystemTime::now().checked_sub(age) else {
            return Ok(0);
        };
        let mut removed = 0;
        for entry in self.list_all()? {
            if entry.created < limit {
                self.remove(&entry)?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Deletes all copies of `rel`; returns how many were removed.
    pub fn purge(&self, rel: &str) -> Result<usize, FileError> {
        let entries = self.list(rel)?;
        for entry in &entries {
            self.remove(entry)?;
        }
        Ok(entries.len())
    }

    fn remove(&self, entry: &BackupEntry) -> Result<(), FileError> {
        let folder = self.dir.join(escape(&entry.rel));
        let path = folder.join(&entry.id);
        fs::remove_file(&path).map_err(|err| io_err(&path, err))?;
        // Fails while other copies remain, which is fine.
        let _ = fs::remove_dir(&folder);
        Ok(())
    }
}

/// Encodes every byte outside `[A-Za-z0-9._-]` as `%XX`, so that the result
/// is a valid file name on every platform and the mapping is reversible.
fn escape(rel: &str) -> String {
    let mut out = String::new();
    for byte in rel.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    // A leading dot would hide the folder and "." / ".." are special.
    if out.starts_with('.') {
        out.replace_range(..1, "%2E");
    }
    out
}

fn unescape(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = name.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn parse_id(id: &str) -> Option<(SystemTime, String)> {
    let stem = id.strip_suffix(EXT)?;
    let (stamp, reason) = stem.split_once('-')?;
    let (secs, nanos) = stamp.split_once('.')?;
    let nanos: u32 = nanos.parse().ok().filter(|n| *n < 1_000_000_000)?;
    let created = UNIX_EPOCH.checked_add(Duration::new(secs.parse().ok()?, nanos))?;
    Some((created, reason.to_owned()))
}
