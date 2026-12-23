//! The asynchronous work behind the sync page: starting the runner,
//! checking keys, maintenance with a stopped runner, tearing an account
//! down. Everything here may block or wait for the network and must run off
//! the GUI thread.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oc_auth::LoginUrlHook;
use oc_storage::{RemoteStorage, StorageError, StorageProvider, StorageRoot};
use sc_sshdir::files::{Backups, SshDir};
use sc_sync::engine::{DeviceInfo, DeviceStatus, Engine, EngineConfig};
use sc_sync::ids::DeviceId;
use sc_sync::key::SyncKey;
use sc_sync::runner::{RunnerConfig, RunnerHandle, spawn};
use sc_sync::vault;
use tokio::sync::OnceCell;
use zeroize::Zeroizing;

use crate::cloud::{CloudAccess, KeyringError};
use crate::messages::Message;
use crate::paths::AppPaths;
use crate::settings::SyncAccount;

/// How long a browser login may take.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// The last login URL, for the case that the browser does not open.
pub type LoginUrl = Arc<Mutex<Option<String>>>;

/// The one provider of an account. OpenCloud invalidates the old token on
/// every refresh, so engine, login and root list must share a single
/// instance for the whole run of the app.
pub struct SharedProvider {
    cloud: Arc<dyn CloudAccess>,
    account: SyncAccount,
    hook: LoginUrlHook,
    cell: OnceCell<Arc<dyn StorageProvider>>,
}

impl SharedProvider {
    /// Prepares the provider; it is created on first use.
    pub fn new(cloud: Arc<dyn CloudAccess>, account: SyncAccount, hook: LoginUrlHook) -> Self {
        Self {
            cloud,
            account,
            hook,
            cell: OnceCell::new(),
        }
    }

    /// The provider, created (off the calling thread) on the first call.
    pub async fn get(&self) -> Result<Arc<dyn StorageProvider>, StorageError> {
        let created = self
            .cell
            .get_or_try_init(|| async {
                let cloud = self.cloud.clone();
                let account = self.account.clone();
                let hook = self.hook.clone();
                tokio::task::spawn_blocking(move || cloud.provider(&account, Some(hook)))
                    .await
                    .map_err(|err| StorageError::protocol(err.to_string()))?
            })
            .await?;
        Ok(created.clone())
    }

    /// The storage of a root, without network access.
    pub async fn storage(&self, root_id: &str) -> Result<Arc<dyn RemoteStorage>, StorageError> {
        self.get().await?.storage(root_id)
    }
}

/// Everything a background job needs; cheap to clone.
#[derive(Clone)]
pub struct Env {
    /// Keyring and services.
    pub cloud: Arc<dyn CloudAccess>,
    /// The provider of the account.
    pub provider: Arc<SharedProvider>,
    /// File locations.
    pub paths: AppPaths,
    /// The account as in the settings.
    pub account: SyncAccount,
    /// Timing of the runner.
    pub runner: RunnerConfig,
}

/// Runs blocking code on the blocking pool.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| format!("Die Hintergrundaufgabe ist abgestürzt: {err}"))
}

/// Reads the key from the keyring.
pub async fn load_key(
    cloud: &Arc<dyn CloudAccess>,
    account_id: &str,
) -> Result<Option<SyncKey>, KeyringError> {
    let (cloud, id) = (cloud.clone(), account_id.to_owned());
    tokio::task::spawn_blocking(move || cloud.load_key(&id))
        .await
        .map_err(|err| KeyringError::Unavailable(err.to_string()))?
}

/// Stores the key in the keyring.
pub async fn save_key(
    cloud: &Arc<dyn CloudAccess>,
    account_id: &str,
    key: &SyncKey,
) -> Result<(), KeyringError> {
    let (cloud, id, key) = (cloud.clone(), account_id.to_owned(), key.clone());
    tokio::task::spawn_blocking(move || cloud.save_key(&id, &key))
        .await
        .map_err(|err| KeyringError::Unavailable(err.to_string()))?
}

/// The engine settings of this machine for an account.
pub fn engine_config(paths: &AppPaths, account: &SyncAccount) -> EngineConfig {
    EngineConfig {
        ssh_dir: SshDir::new(paths.ssh_dir.clone()),
        backups: Backups::new(paths.backups_dir()),
        lock_file: paths.lock_file(),
        data_dir: paths.sync_dir(),
        folder: account.folder.clone(),
        device_name: account.device_name.clone(),
        include_authorized_keys: account.include_authorized_keys,
    }
}

/// Opens an engine; it reads and may create the state file.
pub async fn open_engine(
    config: EngineConfig,
    storage: Arc<dyn RemoteStorage>,
    key: SyncKey,
) -> Result<Engine, String> {
    blocking(move || Engine::open(config, storage, key))
        .await?
        .map_err(|err| err.message())
}

/// How a start ended.
pub enum StartOutcome {
    /// The runner syncs.
    Running(RunnerHandle),
    /// The sync is paused, nothing was started.
    Paused,
    /// This machine has no key (any more).
    NoKey,
    /// The stored key is unusable.
    DamagedKey,
    /// The keyring cannot be used.
    Keyring(String),
    /// Opening the storage or the engine failed.
    Failed(String),
}

/// Loads the key, opens storage and engine and starts the runner.
pub async fn start(env: Env) -> StartOutcome {
    if !env.account.enabled {
        return StartOutcome::Paused;
    }
    let key = match load_key(&env.cloud, &env.account.id).await {
        Ok(Some(key)) => key,
        Ok(None) => return StartOutcome::NoKey,
        Err(KeyringError::Damaged) => return StartOutcome::DamagedKey,
        Err(err) => return StartOutcome::Keyring(err.to_string()),
    };
    if env.account.root_id.is_empty() {
        return StartOutcome::Failed(
            "Für das Konto ist kein Speicherbereich festgelegt. Entferne das Konto und \
             richte den Sync neu ein."
                .into(),
        );
    }
    let storage = match env.provider.storage(&env.account.root_id).await {
        Ok(storage) => storage,
        Err(err) => return StartOutcome::Failed(err.message()),
    };
    let config = engine_config(&env.paths, &env.account);
    match open_engine(config, storage, key).await {
        Ok(engine) => StartOutcome::Running(spawn(engine, env.runner)),
        Err(message) => StartOutcome::Failed(message),
    }
}

/// What a key check found out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCheck {
    /// The folder holds no vaults.
    Empty,
    /// The key opens this many vaults.
    Matches(usize),
    /// Vaults exist, but none was written with this key.
    WrongKey,
    /// Vaults exist but none could be read at all.
    Unreadable(String),
}

/// Decides from the device list whether a key belongs to the folder.
pub fn judge_devices(devices: &[DeviceInfo]) -> KeyCheck {
    if devices.is_empty() {
        return KeyCheck::Empty;
    }
    let readable = devices
        .iter()
        .filter(|device| device.status == DeviceStatus::Ok)
        .count();
    if readable > 0 {
        return KeyCheck::Matches(readable);
    }
    if devices
        .iter()
        .any(|device| device.status == DeviceStatus::WrongKey)
    {
        return KeyCheck::WrongKey;
    }
    let reason = devices
        .iter()
        .find_map(|device| match &device.status {
            DeviceStatus::Unreadable(reason) => Some(reason.clone()),
            _ => None,
        })
        .unwrap_or_default();
    KeyCheck::Unreadable(reason)
}

/// Opens the vaults of the folder with `key` in a throw-away engine that
/// keeps its state and the ssh directory in a temporary directory, so that
/// nothing of this machine is touched.
pub async fn check_key(
    storage: Arc<dyn RemoteStorage>,
    folder: &str,
    key: SyncKey,
) -> Result<KeyCheck, String> {
    let temp = blocking(tempfile::tempdir)
        .await?
        .map_err(|err| format!("Kein temporärer Ordner möglich: {err}"))?;
    let root = temp.path().to_path_buf();
    let config = EngineConfig {
        ssh_dir: SshDir::new(root.join("ssh")),
        backups: Backups::new(root.join("backups")),
        lock_file: root.join("write.lock"),
        data_dir: root.join("data"),
        folder: folder.to_owned(),
        device_name: String::new(),
        include_authorized_keys: false,
    };
    let engine = open_engine(config, storage, key).await?;
    let devices = engine.list_devices().await.map_err(|err| err.message())?;
    Ok(judge_devices(&devices))
}

/// Names of the vault files in the folder; empty if there is none.
pub async fn vault_files(
    storage: &Arc<dyn RemoteStorage>,
    folder: &str,
) -> Result<Vec<String>, StorageError> {
    let path = format!("{}/devices", folder.trim_matches('/'));
    let listing = match storage.list(&path).await {
        Ok(listing) => listing,
        Err(StorageError::NotFound) => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut names: Vec<String> = listing
        .children
        .into_iter()
        .filter(|entry| !entry.is_dir && vault::parse_file_name(&entry.name).is_some())
        .map(|entry| entry.server_path)
        .collect();
    names.sort();
    Ok(names)
}

/// Deletes the vault files found by [`vault_files`].
pub async fn delete_vaults(
    storage: &Arc<dyn RemoteStorage>,
    paths: &[String],
) -> Result<(), StorageError> {
    for path in paths {
        storage.delete(path).await?;
    }
    Ok(())
}

/// The storage roots of the account.
pub async fn roots(provider: &SharedProvider) -> Result<Vec<StorageRoot>, String> {
    let provider = provider.get().await.map_err(|err| err.message())?;
    provider.roots().await.map_err(|err| err.message())
}

/// Browser login; the URL is passed on through the provider's hook.
pub async fn login(provider: &SharedProvider) -> Result<(), String> {
    let provider = provider.get().await.map_err(|err| err.message())?;
    provider
        .login(true, LOGIN_TIMEOUT)
        .await
        .map_err(|err| err.message())
}

/// What a read-only look at the engine state found.
#[derive(Debug, Default)]
pub struct Peek {
    /// The devices with a vault, or why they cannot be listed.
    pub devices: Option<Result<Vec<DeviceInfo>, String>>,
    /// Paths kept on this machine only.
    pub local_only: BTreeSet<String>,
    /// The id of this installation.
    pub own_device: Option<DeviceId>,
}

/// Lists devices and local-only paths with a second, short-lived engine
/// next to the running one. This only reads: the vaults are read, the state
/// file is read, nothing is written.
pub async fn peek(env: Env) -> Peek {
    let mut out = Peek::default();
    let key = match load_key(&env.cloud, &env.account.id).await {
        Ok(Some(key)) => key,
        Ok(None) | Err(_) => return out,
    };
    let storage = match env.provider.storage(&env.account.root_id).await {
        Ok(storage) => storage,
        Err(err) => {
            out.devices = Some(Err(err.message()));
            return out;
        }
    };
    let engine = match open_engine(engine_config(&env.paths, &env.account), storage, key).await {
        Ok(engine) => engine,
        Err(message) => {
            out.devices = Some(Err(message));
            return out;
        }
    };
    out.local_only = engine.local_only().clone();
    out.own_device = Some(engine.device_id());
    out.devices = Some(engine.list_devices().await.map_err(|err| err.message()));
    out
}

/// A change that needs the runner stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Only restart (new settings, resume, `~/.ssh` appeared).
    Restart,
    /// Sync a path again that was set to "this device only".
    ForgetLocalOnly(String),
    /// Delete the data of another device.
    RemoveDevice(DeviceId),
    /// Switch to a new sync key.
    Rotate,
}

/// Result of a maintenance job.
pub struct Maintained {
    /// A German error text, `None` on success.
    pub error: Option<String>,
    /// A note for success that is not quite complete.
    pub warning: Option<String>,
    /// The key text to show (new key after a rotation, or the old one if it
    /// could not be put back into the keyring).
    pub key: Option<Zeroizing<String>>,
    /// What the stopped runner still had to say.
    pub late: Vec<sc_sync::runner::Event>,
    /// The runner started again.
    pub started: StartOutcome,
}

/// Stops a runner; returns its unread events.
pub async fn stop(runner: Option<RunnerHandle>) -> Vec<sc_sync::runner::Event> {
    match runner {
        Some(runner) => runner.stop().await,
        None => Vec::new(),
    }
}

/// Stops the runner (letting a running write finish), carries out `op` with
/// a fresh engine and starts the runner again.
pub async fn maintain(env: Env, runner: Option<RunnerHandle>, op: Op) -> Maintained {
    let late = stop(runner).await;
    let mut done = Maintained {
        late,
        error: None,
        warning: None,
        key: None,
        started: StartOutcome::NoKey,
    };
    match run_op(&env, &op).await {
        Ok(extra) => {
            done.warning = extra.warning;
            done.key = extra.key;
        }
        Err(failure) => {
            done.error = Some(failure.message);
            done.key = failure.key;
        }
    }
    done.started = start(env).await;
    done
}

#[derive(Default)]
struct Extra {
    warning: Option<String>,
    key: Option<Zeroizing<String>>,
}

struct Failure {
    message: String,
    key: Option<Zeroizing<String>>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self { message, key: None }
    }
}

async fn engine_for(env: &Env, key: SyncKey) -> Result<Engine, String> {
    let storage = env
        .provider
        .storage(&env.account.root_id)
        .await
        .map_err(|err| err.message())?;
    open_engine(engine_config(&env.paths, &env.account), storage, key).await
}

async fn current_key(env: &Env) -> Result<SyncKey, String> {
    match load_key(&env.cloud, &env.account.id).await {
        Ok(Some(key)) => Ok(key),
        Ok(None) => Err("Auf diesem Rechner ist kein Sync-Schlüssel hinterlegt.".into()),
        Err(err) => Err(err.to_string()),
    }
}

async fn run_op(env: &Env, op: &Op) -> Result<Extra, Failure> {
    match op {
        Op::Restart => Ok(Extra::default()),
        Op::ForgetLocalOnly(path) => {
            let mut engine = engine_for(env, current_key(env).await?).await?;
            engine
                .forget_local_only(path)
                .map_err(|err| err.message())?;
            Ok(Extra::default())
        }
        Op::RemoveDevice(device) => {
            let engine = engine_for(env, current_key(env).await?).await?;
            engine
                .remove_device(device)
                .await
                .map_err(|err| err.message())?;
            Ok(Extra::default())
        }
        Op::Rotate => rotate(env).await,
    }
}

/// The order keeps this machine able to read its data at every point: the
/// new key goes into the keyring first (so that a refusal of the keyring
/// stops everything before the cloud is touched), then the cloud is
/// switched, and if that fails the old key goes back.
async fn rotate(env: &Env) -> Result<Extra, Failure> {
    let old = current_key(env).await?;
    // A machine that never synced has nothing in the cloud under any key:
    // switching would only change the keyring and lock it out.
    if engine_for(env, old.clone()).await?.is_first_sync() {
        return Err(
            "Der Schlüssel lässt sich erst wechseln, wenn dieser Rechner einmal abgeglichen \
             hat. Nimm zuerst den ersten Abgleich an."
                .to_owned()
                .into(),
        );
    }
    let new = SyncKey::generate().map_err(|_| {
        "Das System liefert keine Zufallszahlen für einen neuen Schlüssel.".to_owned()
    })?;
    if let Err(err) = save_key(&env.cloud, &env.account.id, &new).await {
        return Err(format!(
            "Der neue Schlüssel konnte nicht im Schlüsselbund gespeichert werden. Es wurde \
             nichts geändert. {err}"
        )
        .into());
    }
    let switched = match engine_for(env, old.clone()).await {
        Ok(mut engine) => engine
            .rotate_key(new.clone())
            .await
            .map_err(|err| err.message()),
        Err(message) => Err(message),
    };
    let Err(problem) = switched else {
        return Ok(Extra {
            warning: None,
            key: Some(Zeroizing::new(new.to_text())),
        });
    };
    // The upload may have worked although cleaning up after it failed.
    let published = match env.provider.storage(&env.account.root_id).await {
        Ok(storage) => matches!(
            check_key(storage, &env.account.folder, new.clone()).await,
            Ok(KeyCheck::Matches(_))
        ),
        Err(_) => false,
    };
    if published {
        return Ok(Extra {
            warning: Some(format!(
                "Der Schlüssel wurde gewechselt, aber die alten Daten der anderen Rechner \
                 konnten nicht alle gelöscht werden: {problem} Du kannst den Wechsel \
                 wiederholen."
            )),
            key: Some(Zeroizing::new(new.to_text())),
        });
    }
    match save_key(&env.cloud, &env.account.id, &old).await {
        Ok(()) => Err(format!("Der Schlüssel wurde nicht gewechselt. {problem}").into()),
        Err(err) => Err(Failure {
            message: format!(
                "Der Schlüssel wurde nicht gewechselt ({problem}), aber der bisherige Schlüssel \
                 konnte nicht in den Schlüsselbund zurückgeschrieben werden ({err}). Bewahre \
                 den hier gezeigten bisherigen Schlüssel auf und gib ihn unter „Schlüssel \
                 eingeben“ wieder ein."
            ),
            key: Some(Zeroizing::new(old.to_text())),
        }),
    }
}

/// Removes an account from this machine (the runner must be stopped):
/// optionally deletes this machine's vault, logs out, deletes the key and
/// the sync state. Returns problems (German); the account stays set up if the key
/// could not be removed.
pub async fn remove_account(env: Env, also_vault: bool) -> Result<(), String> {
    if also_vault {
        let engine = engine_for(&env, current_key(&env).await?).await?;
        let own = engine.device_id();
        let storage = env
            .provider
            .storage(&env.account.root_id)
            .await
            .map_err(|err| err.message())?;
        let path = format!(
            "{}/devices/{}",
            env.account.folder.trim_matches('/'),
            vault::file_name(&own)
        );
        storage.delete(&path).await.map_err(|err| err.message())?;
    }
    teardown(
        &env.cloud,
        Some(&env.provider),
        &env.account.id,
        env.paths.sync_dir(),
    )
    .await
    .map_or(Ok(()), Err)
}

/// Removes login, key and sync state of an account. Returns the first
/// problem with the keyring; failing to log out (the server may be gone) is
/// not a problem.
pub async fn teardown(
    cloud: &Arc<dyn CloudAccess>,
    provider: Option<&SharedProvider>,
    account_id: &str,
    sync_dir: PathBuf,
) -> Option<String> {
    if let Some(provider) = provider
        && let Ok(provider) = provider.get().await
        && let Err(err) = provider.logout().await
    {
        tracing::warn!("logout: {err}");
    }
    let (cloud, id) = (cloud.clone(), account_id.to_owned());
    let deleted = tokio::task::spawn_blocking(move || cloud.delete_key(&id)).await;
    let problem = match deleted {
        Ok(Ok(())) => None,
        Ok(Err(err)) => Some(err.to_string()),
        Err(err) => Some(err.to_string()),
    };
    if problem.is_none() {
        let _ = tokio::task::spawn_blocking(move || remove_dir_retrying(&sync_dir)).await;
    }
    problem
}

/// Removes `dir`; handles of a just stopped engine, a virus scanner or the
/// indexer can keep a file locked for a moment on Windows, so it retries.
fn remove_dir_retrying(dir: &Path) {
    for attempt in 0..20 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) if attempt == 19 => tracing::warn!("{}: {err}", dir.display()),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(status: DeviceStatus) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::from_bytes([1; 16]),
            name: None,
            counter: None,
            size: None,
            is_self: false,
            status,
        }
    }

    #[test]
    fn keys_are_judged_by_the_vaults() {
        assert_eq!(judge_devices(&[]), KeyCheck::Empty);
        assert_eq!(
            judge_devices(&[device(DeviceStatus::Ok), device(DeviceStatus::WrongKey)]),
            KeyCheck::Matches(1)
        );
        assert_eq!(
            judge_devices(&[device(DeviceStatus::WrongKey)]),
            KeyCheck::WrongKey
        );
        assert_eq!(
            judge_devices(&[device(DeviceStatus::Unreadable("kaputt".into()))]),
            KeyCheck::Unreadable("kaputt".into())
        );
    }
}
