//! The error type of the sync engine.

use oc_storage::StorageError;
use sc_sshdir::files::FileError;

use crate::ids::RandomError;
use crate::vault::VaultError;

/// Everything that can stop a sync round.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// The cloud storage failed.
    #[error("storage: {0}")]
    Storage(#[from] StorageError),
    /// A local file operation failed.
    #[error(transparent)]
    Files(#[from] FileError),
    /// Our own vault could not be written.
    #[error(transparent)]
    Vault(#[from] VaultError),
    /// No random numbers.
    #[error(transparent)]
    Random(#[from] RandomError),
    /// The local sync state or journal could not be handled.
    #[error("sync state: {0}")]
    State(String),
    /// Every vault in the cloud was written with another key.
    #[error("the sync key was changed on another device")]
    KeyChanged,
    /// The plan has to be approved first (first sync or re-join).
    #[error("the plan needs approval")]
    ApprovalRequired,
    /// A local file changed between planning and applying.
    #[error("{0} was changed while syncing")]
    Changed(String),
    /// A conflict resolution cannot be carried out.
    #[error("invalid resolution: {0}")]
    InvalidResolution(String),
    /// No vault of that device exists.
    #[error("no such device")]
    UnknownDevice,
    /// This device's own vault cannot be removed.
    #[error("the own device cannot be removed")]
    OwnDevice,
    /// A simulated crash of a test.
    #[cfg(test)]
    #[error("simulated crash")]
    Crashed,
}

impl SyncError {
    /// The cloud cannot be reached: retry later with backoff.
    pub fn is_offline(&self) -> bool {
        matches!(self, Self::Storage(err) if err.is_connectivity())
    }

    /// A (new) login is needed.
    pub fn needs_login(&self) -> bool {
        matches!(
            self,
            Self::Storage(StorageError::Unauthorized | StorageError::Auth { .. })
        )
    }
}
