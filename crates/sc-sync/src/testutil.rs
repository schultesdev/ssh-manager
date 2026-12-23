//! Helpers for the engine tests: simulated devices over one shared storage.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use oc_storage::RemoteStorage;
use sc_sshdir::files::{Backups, SshDir};

use crate::dir_storage::DirStorage;
use crate::engine::{ApplyReport, Engine, EngineConfig};
use crate::error::SyncError;
use crate::key::SyncKey;
use crate::plan::{Plan, PlanOptions};
use crate::scan::Scan;

pub const KEY_A: &str =
    "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n";
pub const KEY_B: &str =
    "-----BEGIN OPENSSH PRIVATE KEY-----\nBBBB\n-----END OPENSSH PRIVATE KEY-----\n";

/// A cloud directory shared by all devices of a test.
pub struct Cloud {
    pub dir: tempfile::TempDir,
    pub storage: Arc<dyn RemoteStorage>,
    pub key: SyncKey,
}

impl Cloud {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let storage: Arc<dyn RemoteStorage> = Arc::new(DirStorage::new(dir.path().to_path_buf()));
        Self {
            dir,
            storage,
            key: SyncKey::generate().unwrap(),
        }
    }

    pub fn vault_path(&self, device: &crate::ids::DeviceId) -> PathBuf {
        self.dir
            .path()
            .join("sc/devices")
            .join(crate::vault::file_name(device))
    }
}

/// One simulated installation.
pub struct Dev {
    pub root: tempfile::TempDir,
    pub ssh: PathBuf,
    pub data: PathBuf,
    pub name: String,
    pub storage: Arc<dyn RemoteStorage>,
    pub key: SyncKey,
    pub authorized_keys: bool,
    pub engine: Engine,
}

impl Dev {
    pub fn new(name: &str, cloud: &Cloud) -> Self {
        Self::with_storage(name, cloud.storage.clone(), cloud.key.clone())
    }

    pub fn with_storage(name: &str, storage: Arc<dyn RemoteStorage>, key: SyncKey) -> Self {
        let root = tempfile::tempdir().unwrap();
        let ssh = root.path().join("ssh");
        let data = root.path().join("data");
        let engine = open(&ssh, &data, name, false, storage.clone(), key.clone());
        Self {
            root,
            ssh,
            data,
            name: name.to_owned(),
            storage,
            key,
            authorized_keys: false,
            engine,
        }
    }

    /// Restarts the program: a new engine from the state on disk.
    pub fn reopen(&mut self) {
        self.engine = open(
            &self.ssh,
            &self.data,
            &self.name,
            self.authorized_keys,
            self.storage.clone(),
            self.key.clone(),
        );
    }

    /// Loses the app data (state, backups), keeps `~/.ssh`.
    pub fn reinstall(&mut self) {
        std::fs::remove_dir_all(&self.data).unwrap();
        self.reopen();
    }

    pub fn write(&self, rel: &str, content: &str) {
        let path = self.ssh.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.ssh.join(rel)).ok()
    }

    pub fn remove(&self, rel: &str) {
        std::fs::remove_file(self.ssh.join(rel)).unwrap();
    }

    pub fn id(&self) -> crate::ids::DeviceId {
        self.engine.device_id()
    }

    /// The synced files on disk.
    pub fn files(&self) -> BTreeMap<String, Vec<u8>> {
        Scan::read(
            &SshDir::new(self.ssh.clone()),
            self.authorized_keys,
            &Default::default(),
        )
        .unwrap()
        .files
        .into_iter()
        .map(|(p, f)| (p, f.content))
        .collect()
    }

    pub async fn plan(&self, options: &PlanOptions) -> Result<Plan, SyncError> {
        self.engine.plan(options).await
    }

    /// Plans and applies, approving first syncs.
    pub async fn sync_with(
        &mut self,
        options: &PlanOptions,
    ) -> Result<(Plan, ApplyReport), SyncError> {
        let plan = self.engine.plan(options).await?;
        let report = self.engine.apply(plan.clone(), true).await?;
        Ok((plan, report))
    }

    pub async fn sync(&mut self) -> (Plan, ApplyReport) {
        self.sync_with(&PlanOptions::default()).await.unwrap()
    }

    /// Backups of `rel`, newest content last.
    pub fn backups(&self, rel: &str) -> Vec<Vec<u8>> {
        let backups = Backups::new(self.data.join("backups"));
        let mut entries = backups.list(rel).unwrap();
        entries.sort_by_key(|e| e.created);
        entries
            .iter()
            .map(|e| backups.restore(e).unwrap())
            .collect()
    }
}

fn open(
    ssh: &std::path::Path,
    data: &std::path::Path,
    name: &str,
    authorized_keys: bool,
    storage: Arc<dyn RemoteStorage>,
    key: SyncKey,
) -> Engine {
    Engine::open(
        EngineConfig {
            ssh_dir: SshDir::new(ssh.to_path_buf()),
            backups: Backups::new(data.join("backups")),
            lock_file: data.join("lock"),
            data_dir: data.to_path_buf(),
            folder: "sc".to_owned(),
            device_name: name.to_owned(),
            include_authorized_keys: authorized_keys,
        },
        storage,
        key,
    )
    .unwrap()
}

/// A well-formed OpenSSH private key header that claims no passphrase.
pub fn unencrypted_key() -> String {
    let mut raw = b"openssh-key-v1\0".to_vec();
    raw.extend(4u32.to_be_bytes());
    raw.extend(b"none");
    raw.extend([0u8; 8]);
    format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
        data_encoding::BASE64.encode(&raw)
    )
}
