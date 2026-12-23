//! Access to the cloud services and the system keyring.
//!
//! [`CloudAccess`] is the seam for tests: the app uses [`SystemCloud`], tests
//! a directory and a key in memory.

use std::sync::Arc;

use oc_api::{NextcloudProvider, OpenCloudProvider};
use oc_auth::{KeyringStore, LoginOptions, LoginUrlHook};
use oc_storage::{StorageError, StorageProvider};
use sc_sync::key::SyncKey;
use zeroize::Zeroizing;

use crate::settings::{Provider, SyncAccount};

/// Service name of all keyring entries.
const KEYRING_SERVICE: &str = "ssh-connect";

/// Opens accounts and keeps the sync key. All calls may block; run them off
/// the GUI thread.
pub trait CloudAccess: Send + Sync {
    /// A provider for the account. Keep exactly one per account alive:
    /// OpenCloud invalidates the old token on every refresh, a second
    /// instance would log the first one out.
    fn provider(
        &self,
        account: &SyncAccount,
        on_login_url: Option<LoginUrlHook>,
    ) -> Result<Arc<dyn StorageProvider>, StorageError>;

    /// The sync key of the account, `None` if this machine has none yet.
    fn load_key(&self, account_id: &str) -> Result<Option<SyncKey>, KeyringError>;

    /// Stores the sync key.
    fn save_key(&self, account_id: &str, key: &SyncKey) -> Result<(), KeyringError>;

    /// Removes the sync key from this machine.
    fn delete_key(&self, account_id: &str) -> Result<(), KeyringError>;
}

/// The keyring cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum KeyringError {
    /// The system keyring is missing, locked or refused.
    #[error(
        "Der Schlüsselbund des Systems ist nicht verfügbar ({0}). Ohne ihn ist kein Sync möglich."
    )]
    Unavailable(String),
    /// The stored entry is not a sync key.
    #[error("Der im Schlüsselbund hinterlegte Sync-Schlüssel ist beschädigt.")]
    Damaged,
}

/// The real services and the system keyring.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCloud;

fn key_entry(account_id: &str) -> Result<keyring::Entry, KeyringError> {
    keyring::Entry::new(KEYRING_SERVICE, &format!("{account_id}:sync-key"))
        .map_err(|err| KeyringError::Unavailable(err.to_string()))
}

impl CloudAccess for SystemCloud {
    fn provider(
        &self,
        account: &SyncAccount,
        on_login_url: Option<LoginUrlHook>,
    ) -> Result<Arc<dyn StorageProvider>, StorageError> {
        let store = KeyringStore::with_service(KEYRING_SERVICE);
        let options = LoginOptions {
            app_name: "SSH-Connect".to_owned(),
            on_login_url,
            ..LoginOptions::default()
        };
        let (url, id) = (&account.server_url, &account.id);
        Ok(match account.provider {
            Provider::Nextcloud => {
                Arc::new(NextcloudProvider::with_options(url, store, id, options)?)
            }
            Provider::OpenCloud => {
                Arc::new(OpenCloudProvider::with_options(url, store, id, options)?)
            }
        })
    }

    fn load_key(&self, account_id: &str) -> Result<Option<SyncKey>, KeyringError> {
        match key_entry(account_id)?.get_password() {
            Ok(text) => {
                let text = Zeroizing::new(text);
                SyncKey::parse(&text)
                    .map(Some)
                    .map_err(|_| KeyringError::Damaged)
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(KeyringError::Unavailable(err.to_string())),
        }
    }

    fn save_key(&self, account_id: &str, key: &SyncKey) -> Result<(), KeyringError> {
        let text = Zeroizing::new(key.to_text());
        key_entry(account_id)?
            .set_password(&text)
            .map_err(|err| KeyringError::Unavailable(err.to_string()))
    }

    fn delete_key(&self, account_id: &str) -> Result<(), KeyringError> {
        match key_entry(account_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(KeyringError::Unavailable(err.to_string())),
        }
    }
}

/// Completes a typed server address. Plain `http` would expose the login, so
/// it is only accepted for this machine itself.
pub fn normalize_server_url(input: &str) -> Result<String, String> {
    let input = input.trim().trim_end_matches('/');
    if input.is_empty() {
        return Err("Bitte die Adresse des Servers eingeben.".into());
    }
    let text = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let url = reqwest::Url::parse(&text).map_err(|_| "Die Adresse ist ungültig.".to_owned())?;
    let Some(host) = url.host_str() else {
        return Err("Die Adresse ist ungültig.".into());
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Die Adresse darf keine Zugangsdaten enthalten.".into());
    }
    match url.scheme() {
        "https" => Ok(text),
        "http" if matches!(host, "localhost" | "127.0.0.1" | "[::1]") => Ok(text),
        "http" => {
            Err("Die Adresse muss mit https:// beginnen, sonst wäre der Login lesbar.".into())
        }
        _ => Err("Die Adresse muss mit https:// beginnen.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_server_url as normalize;

    #[test]
    fn server_urls() {
        assert_eq!(
            normalize(" cloud.example.org/ ").unwrap(),
            "https://cloud.example.org"
        );
        assert_eq!(
            normalize("https://example.org/nextcloud/").unwrap(),
            "https://example.org/nextcloud"
        );
        assert_eq!(
            normalize("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        for bad in [
            "",
            "http://cloud.example.org",
            "ftp://x",
            "https://u:p@example.org",
        ] {
            assert!(normalize(bad).is_err(), "{bad}");
        }
    }
}
