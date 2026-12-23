//! The sync key: 32 random bytes, shown to the user as grouped text.

use std::fmt;

use data_encoding::BASE32_NOPAD;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::ids::{KeyId, RandomError, VaultId, random_bytes};

const TEXT_PREFIX: &str = "SC1";
const CHECKSUM_LEN: usize = 4;
const GROUP: usize = 6;

/// A sync key text could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyParseError {
    /// The text was written by a newer version.
    #[error("the key has an unknown version")]
    Version,
    /// The text has the wrong shape (length, characters).
    #[error("the key text is malformed")]
    Format,
    /// The checksum does not match: a typo.
    #[error("the key checksum does not match, check for typos")]
    Checksum,
}

/// The secret shared by all devices of one sync. Zeroized on drop; `Debug`
/// shows only the [`KeyId`].
#[derive(Clone)]
pub struct SyncKey(Zeroizing<[u8; 32]>);

impl PartialEq for SyncKey {
    fn eq(&self, other: &Self) -> bool {
        self.0
            .iter()
            .zip(other.0.iter())
            .fold(0, |d, (a, b)| d | (a ^ b))
            == 0
    }
}

impl Eq for SyncKey {}

impl fmt::Debug for SyncKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncKey")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

fn checksum(key: &[u8; 32]) -> [u8; CHECKSUM_LEN] {
    let digest = Sha256::new()
        .chain_update(b"ssh-connect sync key v1")
        .chain_update(key)
        .finalize();
    let mut out = [0u8; CHECKSUM_LEN];
    out.copy_from_slice(&digest[..CHECKSUM_LEN]);
    out
}

fn expand<const N: usize>(salt: Option<&[u8]>, key: &[u8; 32], info: &[u8]) -> [u8; N] {
    let mut out = [0u8; N];
    // Only fails for outputs over 255 hash lengths.
    let _ = Hkdf::<Sha256>::new(salt, key).expand(info, &mut out);
    out
}

impl SyncKey {
    /// A new random key.
    pub fn generate() -> Result<Self, RandomError> {
        random_bytes().map(|bytes| Self(Zeroizing::new(bytes)))
    }

    /// Wraps raw key bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// The text form: `SC1-` and groups of six characters, with checksum.
    pub fn to_text(&self) -> String {
        let mut raw = Zeroizing::new(Vec::with_capacity(32 + CHECKSUM_LEN));
        raw.extend_from_slice(&*self.0);
        raw.extend_from_slice(&checksum(&self.0));
        let encoded = Zeroizing::new(BASE32_NOPAD.encode(&raw));
        let mut out = String::from(TEXT_PREFIX);
        for chunk in encoded.as_bytes().chunks(GROUP) {
            out.push('-');
            out.extend(chunk.iter().map(|&b| char::from(b)));
        }
        out
    }

    /// Reads the text form; case, spaces and dashes do not matter.
    pub fn parse(text: &str) -> Result<Self, KeyParseError> {
        let compact: Zeroizing<String> = Zeroizing::new(
            text.chars()
                .filter(|c| !c.is_whitespace() && *c != '-')
                .map(|c| c.to_ascii_uppercase())
                .collect(),
        );
        let Some(body) = compact.strip_prefix(TEXT_PREFIX) else {
            let mut chars = compact.chars();
            return Err(match (chars.next(), chars.next(), chars.next()) {
                (Some('S'), Some('C'), Some(d)) if d.is_ascii_digit() => KeyParseError::Version,
                _ => KeyParseError::Format,
            });
        };
        let raw = Zeroizing::new(
            BASE32_NOPAD
                .decode(body.as_bytes())
                .map_err(|_| KeyParseError::Format)?,
        );
        if raw.len() != 32 + CHECKSUM_LEN {
            return Err(KeyParseError::Format);
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&raw[..32]);
        let key = Zeroizing::new(key);
        if raw[32..] != checksum(&key) {
            return Err(KeyParseError::Checksum);
        }
        Ok(Self(key))
    }

    /// The public identifier of this key.
    pub fn id(&self) -> KeyId {
        KeyId::from_bytes(expand(None, &self.0, b"ssh-connect/sync/key-id"))
    }

    /// The vault set of this key: all devices with the key share it, so
    /// devices that start at the same time still find each other.
    pub fn vault_id(&self) -> VaultId {
        VaultId::from_bytes(expand(None, &self.0, b"ssh-connect/sync/vault-id"))
    }

    /// The vault encryption key for one vault.
    pub(crate) fn file_key(&self, vault: &VaultId) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(expand(
            Some(vault.as_bytes()),
            &self.0,
            b"ssh-connect/sync/file-key/v1",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trip_tolerates_case_spaces_and_dashes() {
        let key = SyncKey::generate().unwrap();
        let text = key.to_text();
        assert!(text.starts_with("SC1-"));
        assert_eq!(SyncKey::parse(&text).unwrap(), key);
        let messy = text.to_lowercase().replace('-', "  ");
        assert_eq!(SyncKey::parse(&messy).unwrap(), key);
        assert_eq!(SyncKey::parse(&text.replace('-', "")).unwrap(), key);
    }

    #[test]
    fn typos_and_foreign_text_are_rejected() {
        let key = SyncKey::from_bytes([7; 32]);
        let text = key.to_text();
        let mut chars: Vec<char> = text.chars().collect();
        let i = chars.len() - 3;
        chars[i] = if chars[i] == 'A' { 'B' } else { 'A' };
        let typo: String = chars.into_iter().collect();
        assert_eq!(SyncKey::parse(&typo), Err(KeyParseError::Checksum));
        assert_eq!(SyncKey::parse("hello"), Err(KeyParseError::Format));
        assert_eq!(SyncKey::parse("SC2-AAAA"), Err(KeyParseError::Version));
        assert_eq!(SyncKey::parse("SC1-AAAA"), Err(KeyParseError::Format));
        assert_eq!(SyncKey::parse(""), Err(KeyParseError::Format));
    }

    #[test]
    fn debug_never_shows_the_key() {
        let key = SyncKey::from_bytes([0xAB; 32]);
        let shown = format!("{key:?}");
        assert!(shown.contains(&key.id().to_string()));
        assert!(!shown.contains("171") && !shown.to_lowercase().contains("abab"));
        assert!(!shown.contains(&key.to_text()));
    }

    #[test]
    fn ids_and_file_keys_depend_on_inputs() {
        let a = SyncKey::from_bytes([1; 32]);
        let b = SyncKey::from_bytes([2; 32]);
        assert_ne!(a.id(), b.id());
        assert_ne!(a.vault_id(), b.vault_id());
        assert_eq!(a.vault_id(), SyncKey::from_bytes([1; 32]).vault_id());
        assert_eq!(a.id(), SyncKey::from_bytes([1; 32]).id());
        let v1 = VaultId::from_bytes([1; 16]);
        let v2 = VaultId::from_bytes([2; 16]);
        assert_ne!(*a.file_key(&v1), *a.file_key(&v2));
        assert_ne!(*a.file_key(&v1), *b.file_key(&v1));
    }
}
