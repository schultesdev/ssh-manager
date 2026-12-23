//! The sync engine: reads the cloud and the disk, plans, applies, publishes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use oc_storage::{RemoteEntry, RemoteStorage, StorageError, StorageResult};
use sc_sshdir::files::{Access, Backups, Expect, Hash, SshDir, hash_bytes, hash_hex, lock};
use serde::{Deserialize, Serialize};

use crate::error::SyncError;
use crate::ids::DeviceId;
use crate::key::SyncKey;
use crate::merge::needs_rejoin;
use crate::model::Snapshot;
use crate::plan::{Input, Peer, Plan, PlanData, PlanOptions, Warning, compute};
use crate::scan::Scan;
use crate::vault::{self, Header, MAX_VAULT_BYTES, VaultError};

const STATE_FILE: &str = "sync-state.json";
const JOURNAL_FILE: &str = "sync-journal.json";
const STATE_FORMAT: u32 = 1;
const DEVICES_DIR: &str = "devices";

/// Where everything lives.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// The ssh directory to sync.
    pub ssh_dir: SshDir,
    /// Backups of files the sync overwrites or deletes.
    pub backups: Backups,
    /// The lock file shared with editor and key management.
    pub lock_file: PathBuf,
    /// Private app data directory for state and journal (outside `~/.ssh`).
    pub data_dir: PathBuf,
    /// Remote folder below the storage root, `/`-separated.
    pub folder: String,
    /// Display name of this device.
    pub device_name: String,
    /// Also sync `authorized_keys`.
    pub include_authorized_keys: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalState {
    format: u32,
    device_id: DeviceId,
    counter: u64,
    #[serde(default)]
    pending_upload: bool,
    #[serde(default)]
    seen: BTreeMap<DeviceId, u64>,
    #[serde(default)]
    local_only: BTreeSet<String>,
    base: Option<Snapshot>,
}

impl LocalState {
    fn fresh() -> Result<Self, SyncError> {
        Ok(Self {
            format: STATE_FORMAT,
            device_id: DeviceId::generate()?,
            counter: 0,
            pending_upload: false,
            seen: BTreeMap::new(),
            local_only: BTreeSet::new(),
            base: None,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    paths: Vec<String>,
}

/// What an applied plan did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApplyReport {
    /// Local files written (new hash) or deleted (`None`).
    pub written: BTreeMap<String, Option<Hash>>,
    /// The own vault was uploaded.
    pub published: bool,
    /// Counter of this device's vault.
    pub counter: u64,
}

/// A device that has a vault in the cloud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Its id.
    pub id: DeviceId,
    /// Display name, if the vault could be read.
    pub name: Option<String>,
    /// Counter of its vault, if readable.
    pub counter: Option<u64>,
    /// Size of the vault file.
    pub size: Option<u64>,
    /// This installation.
    pub is_self: bool,
    /// Whether the vault could be read.
    pub status: DeviceStatus,
}

/// State of a device's vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceStatus {
    /// Readable.
    Ok,
    /// Written with another sync key.
    WrongKey,
    /// Damaged, newer, unreachable.
    Unreadable(String),
}

struct Remote {
    peers: Vec<Peer>,
    own: Option<Peer>,
    own_unreadable: bool,
    warnings: Vec<Warning>,
}

fn fatal(err: &StorageError) -> bool {
    err.is_connectivity()
        || err.is_throttled()
        || matches!(
            err,
            StorageError::Unauthorized | StorageError::Auth { .. } | StorageError::Forbidden
        )
}

/// The sync engine of one device.
pub struct Engine {
    cfg: EngineConfig,
    storage: Arc<dyn RemoteStorage>,
    key: SyncKey,
    state: LocalState,
    state_dir: SshDir,
    interrupted: bool,
    /// Local changes of rounds that failed later on, for example during the
    /// upload. The next successful round reports them.
    unreported: BTreeMap<String, Option<Hash>>,
    dirs_ready: AtomicBool,
    #[cfg(test)]
    pub(crate) crash_at: Option<usize>,
    #[cfg(test)]
    ticks: usize,
}

impl Engine {
    /// Loads (or creates) the local state and recovers from an interrupted
    /// apply. A damaged state file counts as a lost state: the device
    /// re-joins with a new id.
    pub fn open(
        cfg: EngineConfig,
        storage: Arc<dyn RemoteStorage>,
        key: SyncKey,
    ) -> Result<Self, SyncError> {
        let state_dir = SshDir::new(cfg.data_dir.clone());
        let stored = state_dir.read(STATE_FILE)?;
        let parsed = stored
            .as_ref()
            .and_then(|f| serde_json::from_slice::<LocalState>(&f.bytes).ok())
            .filter(|s| s.format == STATE_FORMAT);
        if stored.is_some() && parsed.is_none() {
            tracing::warn!("sync state is unreadable, starting over as a new device");
        }
        let fresh = parsed.is_none();
        let state = match parsed {
            Some(state) => state,
            None => LocalState::fresh()?,
        };
        let interrupted = state_dir.read(JOURNAL_FILE)?.is_some();
        let engine = Self {
            cfg,
            storage,
            key,
            state,
            state_dir,
            interrupted,
            unreported: BTreeMap::new(),
            dirs_ready: AtomicBool::new(false),
            #[cfg(test)]
            crash_at: None,
            #[cfg(test)]
            ticks: 0,
        };
        if fresh {
            engine.save_state()?;
        }
        let _ = engine
            .cfg
            .ssh_dir
            .remove_stale_temp(Duration::from_secs(3600));
        Ok(engine)
    }

    /// This installation's device id.
    pub fn device_id(&self) -> DeviceId {
        self.state.device_id
    }

    /// Whether the next plan is a first sync that needs approval.
    pub fn is_first_sync(&self) -> bool {
        self.state.base.is_none()
    }

    /// Paths kept on this device only.
    pub fn local_only(&self) -> &BTreeSet<String> {
        &self.state.local_only
    }

    /// Syncs a path again that was set to "this device only".
    pub fn forget_local_only(&mut self, path: &str) -> Result<(), SyncError> {
        if self.state.local_only.remove(path) {
            self.save_state()?;
        }
        Ok(())
    }

    /// Switches syncing of `authorized_keys` on or off.
    pub fn set_include_authorized_keys(&mut self, on: bool) {
        self.cfg.include_authorized_keys = on;
    }

    /// Renames this device (published with the next sync).
    pub fn set_device_name(&mut self, name: String) {
        self.cfg.device_name = name;
    }

    #[cfg(test)]
    fn tick(&mut self) -> Result<(), SyncError> {
        if let Some(limit) = self.crash_at {
            if self.ticks >= limit {
                return Err(SyncError::Crashed);
            }
            self.ticks += 1;
        }
        Ok(())
    }

    #[cfg(not(test))]
    fn tick(&mut self) -> Result<(), SyncError> {
        Ok(())
    }

    fn save_state(&self) -> Result<(), SyncError> {
        let bytes =
            serde_json::to_vec(&self.state).map_err(|err| SyncError::State(err.to_string()))?;
        self.state_dir
            .write(STATE_FILE, &bytes, Access::Private, Expect::Any)?;
        Ok(())
    }

    fn devices_dir(&self) -> String {
        let mut parts: Vec<&str> = self
            .cfg
            .folder
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        parts.push(DEVICES_DIR);
        parts.join("/")
    }

    fn vault_path(&self, device: &DeviceId) -> String {
        format!("{}/{}", self.devices_dir(), vault::file_name(device))
    }

    async fn ensure_remote_dirs(&self) -> Result<(), SyncError> {
        if self.dirs_ready.load(Ordering::Relaxed) {
            return Ok(());
        }
        let full = self.devices_dir();
        let mut prefix = String::new();
        for part in full.split('/') {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            self.storage.create_dir(&prefix).await?;
        }
        self.dirs_ready.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn list_vaults(&self) -> Result<Vec<(DeviceId, RemoteEntry)>, SyncError> {
        let listing = match self.storage.list(&self.devices_dir()).await {
            Ok(listing) => listing,
            Err(StorageError::NotFound) => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut files: Vec<(DeviceId, RemoteEntry)> = listing
            .children
            .into_iter()
            .filter(|c| !c.is_dir)
            .filter_map(|c| vault::parse_file_name(&c.name).map(|id| (id, c)))
            .collect();
        files.sort_by_key(|(id, _)| *id);
        files.dedup_by_key(|(id, _)| *id);
        Ok(files)
    }

    async fn download(&self, entry: &RemoteEntry) -> StorageResult<Vec<u8>> {
        if entry.size.is_some_and(|s| s > MAX_VAULT_BYTES as u64) {
            return Err(StorageError::protocol("vault file too large"));
        }
        let mut download = self
            .storage
            .download(&entry.server_path, None, None)
            .await?;
        let mut out = Vec::new();
        while let Some(chunk) = download.chunk().await? {
            out.extend_from_slice(&chunk);
            if out.len() > MAX_VAULT_BYTES {
                return Err(StorageError::protocol("vault file too large"));
            }
        }
        Ok(out)
    }

    async fn fetch(&self) -> Result<Remote, SyncError> {
        let own_id = self.state.device_id;
        let mut decoded: Vec<(DeviceId, Header, Snapshot)> = Vec::new();
        let mut warnings = Vec::new();
        let (mut peer_files, mut wrong_key, mut own_unreadable) = (0, 0, false);
        for (id, entry) in self.list_vaults().await? {
            let is_own = id == own_id;
            peer_files += usize::from(!is_own);
            let skip = |reason: String| Warning::PeerSkipped { device: id, reason };
            let bytes = match self.download(&entry).await {
                Ok(bytes) => bytes,
                Err(err) if fatal(&err) => return Err(err.into()),
                // Without the own vault rule 8 (cloud newer than this
                // state) cannot be checked, and publishing blindly could
                // replace newer data. A vanished file is fine.
                Err(err) if is_own && err != StorageError::NotFound => return Err(err.into()),
                Err(err) => {
                    own_unreadable |= is_own;
                    warnings.push(skip(err.to_string()));
                    continue;
                }
            };
            match vault::decode(&self.key, &bytes, &id) {
                Ok((header, snapshot)) => decoded.push((id, header, snapshot)),
                Err(VaultError::WrongKey) => {
                    own_unreadable |= is_own;
                    wrong_key += usize::from(!is_own);
                    warnings.push(Warning::KeyChanged { device: id });
                }
                Err(err) => {
                    own_unreadable |= is_own;
                    warnings.push(skip(err.to_string()));
                }
            }
        }
        if peer_files > 0 && wrong_key == peer_files {
            return Err(SyncError::KeyChanged);
        }
        let vault_id = self.key.vault_id();
        let (mut peers, mut own) = (Vec::new(), None);
        for (id, header, snapshot) in decoded {
            let skip = |reason: &str| Warning::PeerSkipped {
                device: id,
                reason: reason.to_owned(),
            };
            if header.vault_id != vault_id {
                own_unreadable |= id == own_id;
                warnings.push(skip("belongs to another vault set"));
                continue;
            }
            let peer = Peer {
                device: id,
                counter: header.counter,
                snapshot,
            };
            if id == own_id {
                own = Some(peer);
                continue;
            }
            match self.state.seen.get(&id) {
                Some(&seen) if header.counter < seen => warnings.push(Warning::CounterRegression {
                    device: id,
                    seen,
                    found: header.counter,
                }),
                _ => peers.push(peer),
            }
        }
        Ok(Remote {
            peers,
            own,
            own_unreadable,
            warnings,
        })
    }

    /// Computes what a sync round would do, without changing anything.
    pub async fn plan(&self, options: &PlanOptions) -> Result<Plan, SyncError> {
        let scan = Scan::read(
            &self.cfg.ssh_dir,
            self.cfg.include_authorized_keys,
            &self.state.local_only,
        )?;
        let mut remote = self.fetch().await?;
        let own_counter = remote.own.as_ref().map(|p| p.counter);
        let rejoin = needs_rejoin(self.state.base.is_some(), self.state.counter, own_counter);
        let (me, base) = if rejoin {
            if let Some(old) = remote.own.take() {
                remote.peers.push(old);
                remote.peers.sort_by_key(|p| p.device);
            }
            (DeviceId::generate()?, None)
        } else {
            (self.state.device_id, self.state.base.as_ref())
        };
        let stale_own = remote
            .own
            .as_ref()
            .is_none_or(|p| p.counter < self.state.counter);
        let mut warnings = remote.warnings;
        if self.interrupted {
            warnings.push(Warning::InterruptedApply);
        }
        compute(Input {
            me,
            device_name: &self.cfg.device_name,
            new_identity: rejoin,
            base,
            scan: &scan,
            peers: &remote.peers,
            authorized_keys: self.cfg.include_authorized_keys,
            local_only: &self.state.local_only,
            options,
            first_sync: base.is_none(),
            force_publish: self.state.pending_upload || remote.own_unreadable || stale_own,
            ssh_root: self.cfg.ssh_dir.root(),
            warnings,
        })
    }

    /// Carries out a plan: journal, backups, local writes, state, upload.
    ///
    /// Holds the shared write lock (blocking) while local files change, but
    /// not during the upload. A local file changed since planning aborts the
    /// round with [`SyncError::Changed`]; plan again then.
    pub async fn apply(&mut self, plan: Plan, approved: bool) -> Result<ApplyReport, SyncError> {
        if plan.needs_approval() && !approved {
            return Err(SyncError::ApprovalRequired);
        }
        let data = plan.data;
        let mut report = ApplyReport::default();
        {
            let _lock = lock(&self.cfg.lock_file)?;
            self.tick()?;
            let journal = Journal {
                paths: data
                    .writes
                    .iter()
                    .map(|w| w.path.clone())
                    .chain(data.deletes.iter().map(|d| d.path.clone()))
                    .collect(),
            };
            let bytes =
                serde_json::to_vec(&journal).map_err(|err| SyncError::State(err.to_string()))?;
            self.state_dir
                .write(JOURNAL_FILE, &bytes, Access::Private, Expect::Any)?;
            self.apply_local(&data)?;
            self.tick()?;
            self.commit(&data);
            self.save_state()?;
        }
        self.tick()?;
        self.state_dir.remove(JOURNAL_FILE, Expect::Any)?;
        self.interrupted = false;
        report.counter = self.state.counter;
        if self.state.pending_upload {
            self.tick()?;
            self.upload_own().await?;
            self.state.pending_upload = false;
            self.tick()?;
            self.save_state()?;
            report.published = true;
        }
        report.written = std::mem::take(&mut self.unreported);
        Ok(report)
    }

    /// Whether a failed round changed this local file.
    pub(crate) fn is_unreported(&self, path: &str) -> bool {
        self.unreported.contains_key(path)
    }

    fn apply_local(&mut self, data: &PlanData) -> Result<(), SyncError> {
        let dir = self.cfg.ssh_dir.clone();
        let backups = self.cfg.backups.clone();
        let changed = |err: sc_sshdir::files::FileError, path: &str| match err {
            sc_sshdir::files::FileError::Changed(_) => SyncError::Changed(path.to_owned()),
            other => SyncError::Files(other),
        };
        for op in &data.writes {
            self.tick()?;
            let Some(content) = op.state.content() else {
                continue;
            };
            if let Some(old) = dir.read(&op.path)? {
                backups.save(&op.path, &old.bytes, "sync")?;
            }
            let access = match &op.state {
                crate::model::State::File { access, .. } => access.access(),
                crate::model::State::Deleted => Access::Private,
            };
            let hash = dir
                .write(&op.path, content, access, op.expect)
                .map_err(|err| changed(err, &op.path))?;
            self.unreported.insert(op.path.clone(), Some(hash));
        }
        for op in &data.deletes {
            self.tick()?;
            if let Some(old) = dir.read(&op.path)? {
                backups.save(&op.path, &old.bytes, "sync-delete")?;
            }
            dir.remove(&op.path, op.expect)
                .map_err(|err| changed(err, &op.path))?;
            self.unreported.insert(op.path.clone(), None);
        }
        Ok(())
    }

    fn commit(&mut self, data: &PlanData) {
        let state = &mut self.state;
        if data.new_identity {
            state.device_id = data.me;
            state.counter = 0;
            state.pending_upload = false;
        }
        for (device, counter) in &data.seen {
            let slot = state.seen.entry(*device).or_default();
            *slot = (*slot).max(*counter);
        }
        state.local_only.clone_from(&data.local_only);
        state.base = Some(data.snapshot.clone());
        if data.publish {
            if !state.pending_upload {
                state.counter += 1;
            }
            state.pending_upload = true;
        }
    }

    async fn upload_own(&self) -> Result<(), SyncError> {
        let Some(base) = &self.state.base else {
            return Err(SyncError::State("nothing to publish".to_owned()));
        };
        let header = Header {
            vault_id: self.key.vault_id(),
            key_id: self.key.id(),
            device_id: self.state.device_id,
            counter: self.state.counter,
        };
        let bytes = vault::encode(&self.key, &header, base)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.cfg.data_dir)
            .map_err(|err| SyncError::State(err.to_string()))?;
        tmp.write_all(&bytes)
            .and_then(|()| tmp.flush())
            .map_err(|err| SyncError::State(err.to_string()))?;
        let path = self.vault_path(&self.state.device_id);
        let length = bytes.len() as u64;
        let mut retried = false;
        loop {
            self.ensure_remote_dirs().await?;
            let result = self
                .storage
                .upload(&path, tmp.path(), length, None, Arc::new(|_| {}))
                .await;
            match result {
                Ok(_) => return Ok(()),
                Err(StorageError::NotFound | StorageError::Status { code: 409 }) if !retried => {
                    retried = true;
                    self.dirs_ready.store(false, Ordering::Relaxed);
                }
                Err(err) => {
                    self.dirs_ready.store(false, Ordering::Relaxed);
                    return Err(err.into());
                }
            }
        }
    }

    /// Lists the devices that have a vault in the cloud.
    pub async fn list_devices(&self) -> Result<Vec<DeviceInfo>, SyncError> {
        let mut out = Vec::new();
        for (id, entry) in self.list_vaults().await? {
            let mut info = DeviceInfo {
                id,
                name: None,
                counter: None,
                size: entry.size,
                is_self: id == self.state.device_id,
                status: DeviceStatus::Ok,
            };
            match self.download(&entry).await {
                Err(err) if fatal(&err) => return Err(err.into()),
                Err(err) => info.status = DeviceStatus::Unreadable(err.to_string()),
                Ok(bytes) => match vault::decode(&self.key, &bytes, &id) {
                    Ok((header, snapshot)) => {
                        info.name = Some(snapshot.device_name);
                        info.counter = Some(header.counter);
                    }
                    Err(VaultError::WrongKey) => info.status = DeviceStatus::WrongKey,
                    Err(err) => info.status = DeviceStatus::Unreadable(err.to_string()),
                },
            }
            out.push(info);
        }
        Ok(out)
    }

    /// Deletes the vault of another device (lost or retired).
    pub async fn remove_device(&self, device: &DeviceId) -> Result<(), SyncError> {
        if *device == self.state.device_id {
            return Err(SyncError::OwnDevice);
        }
        let path = self.vault_path(device);
        if self.storage.stat(&path).await?.is_none() {
            return Err(SyncError::UnknownDevice);
        }
        self.storage.delete(&path).await?;
        Ok(())
    }

    /// Switches to a new sync key: publishes the own vault with it, then
    /// deletes the vaults of all other devices. They report "key was
    /// changed" until the new key is entered there.
    pub async fn rotate_key(&mut self, new_key: SyncKey) -> Result<(), SyncError> {
        let others: Vec<RemoteEntry> = self
            .list_vaults()
            .await?
            .into_iter()
            .filter(|(id, _)| *id != self.state.device_id)
            .map(|(_, entry)| entry)
            .collect();
        let old_key = std::mem::replace(&mut self.key, new_key);
        if self.state.base.is_none() {
            return Ok(());
        }
        if !self.state.pending_upload {
            self.state.counter += 1;
        }
        self.state.pending_upload = true;
        // Until the own vault is in the cloud with the new key, the cloud
        // still uses the old one; a failed attempt must not leave the engine
        // unable to read it.
        let published = match self.save_state() {
            Ok(()) => self.upload_own().await,
            Err(err) => Err(err),
        };
        if let Err(err) = published {
            self.key = old_key;
            return Err(err);
        }
        self.state.pending_upload = false;
        self.save_state()?;
        for entry in others {
            self.storage.delete(&entry.server_path).await?;
        }
        Ok(())
    }

    /// A short text that changes when another device published; cheap
    /// enough to poll.
    pub async fn remote_fingerprint(&self) -> Result<String, SyncError> {
        let mut out = String::new();
        for (id, entry) in self.list_vaults().await? {
            if id != self.state.device_id {
                // Without any content marker a change of equal size would
                // go unnoticed: make the fingerprint differ every time, so
                // the poll syncs.
                let marker = match (&entry.etag, &entry.sha1) {
                    (Some(etag), _) => etag.clone(),
                    (None, Some(sha1)) => sha1.clone(),
                    (None, None) => {
                        static UNKNOWN: AtomicU64 = AtomicU64::new(0);
                        format!("?{}", UNKNOWN.fetch_add(1, Ordering::Relaxed))
                    }
                };
                out.push_str(&format!("{id}:{marker}:{};", entry.size.unwrap_or(0)));
            }
        }
        Ok(out)
    }

    /// A short text that changes when a synced file of the ssh directory
    /// changes; the safety net for a watcher that missed events or never
    /// started.
    pub fn local_fingerprint(&self) -> Result<String, SyncError> {
        let scan = Scan::read(
            &self.cfg.ssh_dir,
            self.cfg.include_authorized_keys,
            &self.state.local_only,
        )?;
        let mut text = String::new();
        for (path, file) in &scan.files {
            text.push_str(&format!("{path}:{};", hash_hex(&file.hash)));
        }
        Ok(hash_hex(&hash_bytes(text.as_bytes())))
    }

    /// Whether a file change at `rel` is relevant for the sync.
    pub fn is_synced_path(&self, rel: &str) -> bool {
        crate::paths::classify(rel, self.cfg.include_authorized_keys)
            == crate::paths::PathClass::Synced
            && !self.state.local_only.contains(rel)
    }

    /// The ssh directory this engine syncs (for watchers).
    pub fn ssh_dir(&self) -> &SshDir {
        &self.cfg.ssh_dir
    }
}
