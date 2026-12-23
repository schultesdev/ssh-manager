//! A [`RemoteStorage`] over a local directory, and a wrapper that injects
//! errors and delays.
//!
//! The directory can be a USB stick or a mounted share. ETags are content
//! hashes; this is meant for small files.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use oc_storage::{
    ByteRange, Download, Listing, ProgressFn, RemoteEntry, RemoteStorage, StorageError,
    StorageResult, WriteCondition,
};
use sha2::{Digest, Sha256};

/// Remote storage in a local directory.
#[derive(Debug, Clone)]
pub struct DirStorage {
    root: PathBuf,
}

fn io_error(err: &std::io::Error) -> StorageError {
    StorageError::Network {
        message: err.to_string(),
        connectivity: false,
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> StorageResult<T> + Send + 'static,
) -> StorageResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| StorageError::protocol(err.to_string()))?
}

fn etag_of(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("\"{}\"", data_encoding::HEXLOWER.encode(&digest[..12]))
}

impl DirStorage {
    /// Uses `root` as the storage root; it must exist.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn resolve(&self, path: &str) -> StorageResult<PathBuf> {
        let mut out = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if part == "." || part == ".." || part.contains(['\0', '\\']) {
                return Err(StorageError::InvalidPath {
                    path: path.to_owned(),
                    reason: "invalid segment".to_owned(),
                });
            }
            out.push(part);
        }
        Ok(out)
    }
}

fn entry_of(root: &Path, full: &Path, file: bool) -> StorageResult<RemoteEntry> {
    let rel = full
        .strip_prefix(root)
        .map_err(|_| StorageError::protocol("outside the root"))?
        .to_string_lossy()
        .replace('\\', "/");
    let name = rel.rsplit('/').next().unwrap_or("").to_owned();
    let (size, etag) = if file {
        let bytes = fs::read(full).map_err(|err| io_error(&err))?;
        (Some(bytes.len() as u64), Some(etag_of(&bytes)))
    } else {
        (None, None)
    };
    Ok(RemoteEntry {
        path: rel.clone(),
        server_path: rel,
        name,
        is_dir: !file,
        size,
        etag,
        sha1: None,
    })
}

impl RemoteStorage for DirStorage {
    fn stat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, StorageResult<Option<RemoteEntry>>> {
        Box::pin(async move {
            let full = self.resolve(path)?;
            let root = self.root.clone();
            blocking(move || match fs::metadata(&full) {
                Ok(meta) => entry_of(&root, &full, meta.is_file()).map(Some),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
                Err(err) => Err(io_error(&err)),
            })
            .await
        })
    }

    fn list<'a>(&'a self, path: &'a str) -> BoxFuture<'a, StorageResult<Listing>> {
        Box::pin(async move {
            let full = self.resolve(path)?;
            let root = self.root.clone();
            blocking(move || {
                let dir = match fs::read_dir(&full) {
                    Ok(dir) => dir,
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        return Err(StorageError::NotFound);
                    }
                    Err(err) => return Err(io_error(&err)),
                };
                let mut children = Vec::new();
                for item in dir {
                    let item = item.map_err(|err| io_error(&err))?;
                    let is_file = item.file_type().map_err(|err| io_error(&err))?.is_file();
                    if is_file
                        && item
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".dirstorage-")
                    {
                        continue;
                    }
                    children.push(entry_of(&root, &item.path(), is_file)?);
                }
                children.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(Listing {
                    dir: entry_of(&root, &full, false)?,
                    children,
                })
            })
            .await
        })
    }

    fn download<'a>(
        &'a self,
        path: &'a str,
        range: Option<ByteRange>,
        if_match: Option<&'a str>,
    ) -> BoxFuture<'a, StorageResult<Download>> {
        Box::pin(async move {
            let full = self.resolve(path)?;
            let if_match = if_match.map(str::to_owned);
            let (bytes, partial) = blocking(move || {
                let bytes = match fs::read(&full) {
                    Ok(bytes) => bytes,
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        return Err(StorageError::NotFound);
                    }
                    Err(err) => return Err(io_error(&err)),
                };
                if if_match.is_some_and(|tag| tag != etag_of(&bytes)) {
                    return Err(StorageError::PreconditionFailed);
                }
                Ok(match range {
                    Some(r) => {
                        let end = usize::try_from(r.end)
                            .unwrap_or(usize::MAX)
                            .saturating_add(1);
                        let start = usize::try_from(r.start).unwrap_or(usize::MAX);
                        let end = end.min(bytes.len());
                        (bytes[start.min(end)..end].to_vec(), true)
                    }
                    None => (bytes, false),
                })
            })
            .await?;
            let etag = Some(etag_of(&bytes));
            let chunks: Vec<StorageResult<Bytes>> = vec![Ok(Bytes::from(bytes))];
            Ok(Download::new(
                etag,
                partial,
                futures_util::stream::iter(chunks).boxed(),
            ))
        })
    }

    fn upload<'a>(
        &'a self,
        path: &'a str,
        source: &'a Path,
        length: u64,
        condition: Option<WriteCondition>,
        progress: ProgressFn,
    ) -> BoxFuture<'a, StorageResult<Option<String>>> {
        Box::pin(async move {
            let full = self.resolve(path)?;
            let source = source.to_path_buf();
            let etag = blocking(move || {
                let bytes = fs::read(&source).map_err(|err| io_error(&err))?;
                if bytes.len() as u64 != length {
                    return Err(StorageError::protocol("length does not match the source"));
                }
                let parent = full.parent().ok_or(StorageError::NotFound)?;
                if !parent.is_dir() {
                    return Err(StorageError::Status { code: 409 });
                }
                let current = fs::read(&full).ok().map(|b| etag_of(&b));
                match condition {
                    Some(WriteCondition::CreateNew) if current.is_some() => {
                        return Err(StorageError::PreconditionFailed);
                    }
                    Some(WriteCondition::IfMatch { etag }) if current.as_ref() != Some(&etag) => {
                        return Err(StorageError::PreconditionFailed);
                    }
                    _ => {}
                }
                static COUNTER: AtomicUsize = AtomicUsize::new(0);
                let tmp = parent.join(format!(
                    ".dirstorage-{}-{}",
                    std::process::id(),
                    COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                fs::write(&tmp, &bytes).map_err(|err| io_error(&err))?;
                fs::rename(&tmp, &full).map_err(|err| io_error(&err))?;
                Ok(Some(etag_of(&bytes)))
            })
            .await?;
            progress(length);
            Ok(etag)
        })
    }

    fn create_dir<'a>(&'a self, path: &'a str) -> BoxFuture<'a, StorageResult<()>> {
        Box::pin(async move {
            let full = self.resolve(path)?;
            blocking(move || match fs::create_dir(&full) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == ErrorKind::AlreadyExists && full.is_dir() => Ok(()),
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    Err(StorageError::Status { code: 409 })
                }
                Err(err) => Err(io_error(&err)),
            })
            .await
        })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, StorageResult<()>> {
        Box::pin(async move {
            let full = self.resolve(path)?;
            blocking(move || {
                let result = if full.is_dir() {
                    fs::remove_dir_all(&full)
                } else {
                    fs::remove_file(&full)
                };
                match result {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(io_error(&err)),
                }
            })
            .await
        })
    }
}

/// The operations a [`FaultyStorage`] can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Op {
    /// `stat`
    Stat,
    /// `list`
    List,
    /// `download`
    Download,
    /// `upload`
    Upload,
    /// `create_dir`
    CreateDir,
    /// `delete`
    Delete,
}

/// Controls of a [`FaultyStorage`], shared between clones.
#[derive(Debug, Default)]
pub struct Faults {
    offline: AtomicBool,
    delay_ms: AtomicUsize,
    calls: AtomicUsize,
    blind: AtomicBool,
    queued: Mutex<BTreeMap<Op, VecDeque<StorageError>>>,
}

impl Faults {
    /// Makes every call fail like an unreachable server, or stops that.
    pub fn set_offline(&self, offline: bool) {
        self.offline.store(offline, Ordering::SeqCst);
    }

    /// Leaves everything that could reveal a change out of listings.
    pub fn hide_changes(&self, hide: bool) {
        self.blind.store(hide, Ordering::SeqCst);
    }

    /// Delays every call.
    pub fn set_delay(&self, delay: Duration) {
        let ms = usize::try_from(delay.as_millis()).unwrap_or(usize::MAX);
        self.delay_ms.store(ms, Ordering::SeqCst);
    }

    /// Fails the next call of `op` with `error`.
    pub fn fail_next(&self, op: Op, error: StorageError) {
        if let Ok(mut queued) = self.queued.lock() {
            queued.entry(op).or_default().push_back(error);
        }
    }

    /// Number of calls seen so far.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    async fn enter(&self, op: Op) -> StorageResult<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let delay = self.delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
        }
        if self.offline.load(Ordering::SeqCst) {
            return Err(StorageError::Network {
                message: "offline".to_owned(),
                connectivity: true,
            });
        }
        let queued = self
            .queued
            .lock()
            .ok()
            .and_then(|mut q| q.get_mut(&op).and_then(VecDeque::pop_front));
        queued.map_or(Ok(()), Err)
    }
}

/// Wraps a storage and fails or delays calls on demand.
pub struct FaultyStorage {
    inner: Arc<dyn RemoteStorage>,
    faults: Arc<Faults>,
}

impl FaultyStorage {
    /// Wraps `inner`; steer it through the returned [`Faults`].
    pub fn new(inner: Arc<dyn RemoteStorage>) -> (Self, Arc<Faults>) {
        let faults = Arc::new(Faults::default());
        (
            Self {
                inner,
                faults: faults.clone(),
            },
            faults,
        )
    }
}

impl RemoteStorage for FaultyStorage {
    fn stat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, StorageResult<Option<RemoteEntry>>> {
        Box::pin(async move {
            self.faults.enter(Op::Stat).await?;
            self.inner.stat(path).await
        })
    }

    fn list<'a>(&'a self, path: &'a str) -> BoxFuture<'a, StorageResult<Listing>> {
        Box::pin(async move {
            self.faults.enter(Op::List).await?;
            let mut listing = self.inner.list(path).await?;
            if self.faults.blind.load(Ordering::SeqCst) {
                for entry in &mut listing.children {
                    entry.etag = Some("same".into());
                    entry.size = None;
                }
            }
            Ok(listing)
        })
    }

    fn download<'a>(
        &'a self,
        path: &'a str,
        range: Option<ByteRange>,
        if_match: Option<&'a str>,
    ) -> BoxFuture<'a, StorageResult<Download>> {
        Box::pin(async move {
            self.faults.enter(Op::Download).await?;
            self.inner.download(path, range, if_match).await
        })
    }

    fn upload<'a>(
        &'a self,
        path: &'a str,
        source: &'a Path,
        length: u64,
        condition: Option<WriteCondition>,
        progress: ProgressFn,
    ) -> BoxFuture<'a, StorageResult<Option<String>>> {
        Box::pin(async move {
            self.faults.enter(Op::Upload).await?;
            self.inner
                .upload(path, source, length, condition, progress)
                .await
        })
    }

    fn create_dir<'a>(&'a self, path: &'a str) -> BoxFuture<'a, StorageResult<()>> {
        Box::pin(async move {
            self.faults.enter(Op::CreateDir).await?;
            self.inner.create_dir(path).await
        })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, StorageResult<()>> {
        Box::pin(async move {
            self.faults.enter(Op::Delete).await?;
            self.inner.delete(path).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read(storage: &dyn RemoteStorage, path: &str) -> StorageResult<Vec<u8>> {
        let mut download = storage.download(path, None, None).await?;
        let mut out = Vec::new();
        while let Some(chunk) = download.chunk().await? {
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    async fn put(storage: &dyn RemoteStorage, path: &str, data: &[u8]) -> StorageResult<()> {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        fs::write(tmp.path(), data).unwrap();
        storage
            .upload(path, tmp.path(), data.len() as u64, None, Arc::new(|_| {}))
            .await
            .map(|_| ())
    }

    #[tokio::test]
    async fn behaves_like_a_webdav_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let s = DirStorage::new(tmp.path().to_path_buf());
        assert_eq!(s.list("a").await.unwrap_err(), StorageError::NotFound);
        assert_eq!(
            put(&s, "a/f", b"x").await.unwrap_err(),
            StorageError::Status { code: 409 }
        );
        assert_eq!(
            s.create_dir("a/b").await.unwrap_err(),
            StorageError::Status { code: 409 }
        );
        s.create_dir("a").await.unwrap();
        s.create_dir("a").await.unwrap();
        put(&s, "a/f", b"hello").await.unwrap();
        assert_eq!(read(&s, "a/f").await.unwrap(), b"hello");
        let listing = s.list("a").await.unwrap();
        assert_eq!(listing.children.len(), 1);
        let entry = &listing.children[0];
        assert_eq!((entry.name.as_str(), entry.size), ("f", Some(5)));
        let etag = entry.etag.clone().unwrap();
        assert!(s.download("a/f", None, Some(&etag)).await.is_ok());
        assert!(matches!(
            s.download("a/f", None, Some("\"nope\"")).await,
            Err(StorageError::PreconditionFailed)
        ));
        assert_eq!(put(&s, "a/f", b"again").await, Ok(()));
        let spare = tmp.path().join("spare");
        fs::write(&spare, b"abc").unwrap();
        assert_eq!(
            s.upload(
                "a/g",
                &spare,
                3,
                Some(WriteCondition::CreateNew),
                Arc::new(|_| {})
            )
            .await
            .map(|etag| etag.is_some()),
            Ok(true)
        );
        assert_eq!(
            s.upload(
                "a/g",
                &spare,
                3,
                Some(WriteCondition::CreateNew),
                Arc::new(|_| {})
            )
            .await,
            Err(StorageError::PreconditionFailed)
        );
        assert!(s.stat("a/f").await.unwrap().is_some());
        s.delete("a").await.unwrap();
        s.delete("a").await.unwrap();
        assert!(s.stat("a/f").await.unwrap().is_none());
        assert!(matches!(
            s.stat("../x").await,
            Err(StorageError::InvalidPath { .. })
        ));
    }

    #[tokio::test]
    async fn faults_fail_and_delay() {
        let tmp = tempfile::tempdir().unwrap();
        let inner: Arc<dyn RemoteStorage> = Arc::new(DirStorage::new(tmp.path().to_path_buf()));
        let (s, faults) = FaultyStorage::new(inner);
        faults.fail_next(Op::List, StorageError::Server { code: 500 });
        assert_eq!(
            s.list("").await.unwrap_err(),
            StorageError::Server { code: 500 }
        );
        assert!(s.list("").await.is_ok());
        faults.set_offline(true);
        assert!(s.list("").await.unwrap_err().is_connectivity());
        faults.set_offline(false);
        faults.set_delay(Duration::from_millis(60));
        let start = std::time::Instant::now();
        s.list("").await.unwrap();
        assert!(start.elapsed() >= Duration::from_millis(60));
        assert_eq!(faults.calls(), 4);
    }
}
