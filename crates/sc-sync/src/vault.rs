//! The encrypted file each device writes to the cloud.
//!
//! Layout: magic, format version, header (vault id, key id, device id,
//! counter), 24-byte nonce, XChaCha20-Poly1305 ciphertext of the compact
//! JSON [`Snapshot`]. Everything before the nonce is authenticated as AAD.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::ids::{DeviceId, KeyId, RandomError, VaultId, random_bytes};
use crate::key::SyncKey;
use crate::model::Snapshot;

const MAGIC: &[u8; 8] = b"SCVAULT\0";
/// Format version written by this build.
pub const FORMAT_VERSION: u16 = 1;
/// Largest vault file accepted.
pub const MAX_VAULT_BYTES: usize = 64 * 1024 * 1024;
/// Suffix of vault file names.
pub const FILE_SUFFIX: &str = ".vault";

const HEADER_LEN: usize = 8 + 2 + 16 * 3 + 8;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

/// Why a vault could not be written or read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VaultError {
    /// The file exceeds [`MAX_VAULT_BYTES`].
    #[error("vault file is too large")]
    TooLarge,
    /// The file is shorter than its fixed parts.
    #[error("vault file is truncated")]
    Truncated,
    /// Not a vault file.
    #[error("not a vault file")]
    BadMagic,
    /// Written by a newer version of the app.
    #[error("vault has format version {0}, this build supports up to {FORMAT_VERSION}")]
    NewerFormat(u16),
    /// The header names another device than the file name.
    #[error("vault belongs to another device than its file name says")]
    DeviceMismatch,
    /// Encrypted with a different sync key.
    #[error("vault was encrypted with a different key")]
    WrongKey,
    /// Authentication failed: the file was changed or damaged.
    #[error("vault is damaged or was tampered with")]
    Damaged,
    /// Authenticated, but the content could not be understood.
    #[error("vault content is invalid: {0}")]
    Malformed(String),
    /// No random numbers.
    #[error(transparent)]
    Random(#[from] RandomError),
}

/// The authenticated, unencrypted part of a vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The vault set.
    pub vault_id: VaultId,
    /// The sync key used.
    pub key_id: KeyId,
    /// The writing device.
    pub device_id: DeviceId,
    /// Rises with every publish of that device.
    pub counter: u64,
}

/// The vault file name of a device.
pub fn file_name(device: &DeviceId) -> String {
    format!("{device}{FILE_SUFFIX}")
}

/// The device a vault file name belongs to.
pub fn parse_file_name(name: &str) -> Option<DeviceId> {
    let stem = name.strip_suffix(FILE_SUFFIX)?;
    // Only the canonical spelling: an upper-case twin of a file name must not
    // pass as a second copy of the same device.
    DeviceId::parse(stem)
        .ok()
        .filter(|id| id.to_string() == stem)
}

fn header_bytes(header: &Header) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + NONCE_LEN);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_be_bytes());
    out.extend_from_slice(header.vault_id.as_bytes());
    out.extend_from_slice(header.key_id.as_bytes());
    out.extend_from_slice(header.device_id.as_bytes());
    out.extend_from_slice(&header.counter.to_be_bytes());
    out
}

fn cipher(key: &SyncKey, vault: &VaultId) -> Result<XChaCha20Poly1305, VaultError> {
    XChaCha20Poly1305::new_from_slice(&*key.file_key(vault))
        .map_err(|_| VaultError::Malformed("bad key length".to_owned()))
}

/// Encrypts a snapshot; the header's key id must be `key.id()`.
pub fn encode(key: &SyncKey, header: &Header, snapshot: &Snapshot) -> Result<Vec<u8>, VaultError> {
    let plain = Zeroizing::new(
        serde_json::to_vec(snapshot).map_err(|err| VaultError::Malformed(err.to_string()))?,
    );
    let mut out = header_bytes(header);
    let nonce: [u8; NONCE_LEN] = random_bytes()?;
    let sealed = cipher(key, &header.vault_id)?
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: &plain,
                aad: &out,
            },
        )
        .map_err(|_| VaultError::Damaged)?;
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    if out.len() > MAX_VAULT_BYTES {
        return Err(VaultError::TooLarge);
    }
    Ok(out)
}

/// Reads and decrypts a vault file named for `file_device`.
///
/// Never panics on hostile input; the size is limited by [`MAX_VAULT_BYTES`].
pub fn decode(
    key: &SyncKey,
    bytes: &[u8],
    file_device: &DeviceId,
) -> Result<(Header, Snapshot), VaultError> {
    if bytes.len() > MAX_VAULT_BYTES {
        return Err(VaultError::TooLarge);
    }
    if bytes.len() < HEADER_LEN + NONCE_LEN + TAG_LEN {
        return Err(if bytes.starts_with(MAGIC) || MAGIC.starts_with(bytes) {
            VaultError::Truncated
        } else {
            VaultError::BadMagic
        });
    }
    if &bytes[..8] != MAGIC {
        return Err(VaultError::BadMagic);
    }
    let version = u16::from_be_bytes([bytes[8], bytes[9]]);
    if version > FORMAT_VERSION {
        return Err(VaultError::NewerFormat(version));
    }
    if version == 0 {
        return Err(VaultError::BadMagic);
    }
    let id = |at: usize| {
        let mut raw = [0u8; 16];
        raw.copy_from_slice(&bytes[at..at + 16]);
        raw
    };
    let mut counter = [0u8; 8];
    counter.copy_from_slice(&bytes[58..66]);
    let header = Header {
        vault_id: VaultId::from_bytes(id(10)),
        key_id: KeyId::from_bytes(id(26)),
        device_id: DeviceId::from_bytes(id(42)),
        counter: u64::from_be_bytes(counter),
    };
    if header.device_id != *file_device {
        return Err(VaultError::DeviceMismatch);
    }
    if header.key_id != key.id() {
        return Err(VaultError::WrongKey);
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&bytes[HEADER_LEN..HEADER_LEN + NONCE_LEN]);
    let plain = Zeroizing::new(
        cipher(key, &header.vault_id)?
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &bytes[HEADER_LEN + NONCE_LEN..],
                    aad: &bytes[..HEADER_LEN],
                },
            )
            .map_err(|_| VaultError::Damaged)?,
    );
    let snapshot =
        serde_json::from_slice(&plain).map_err(|err| VaultError::Malformed(err.to_string()))?;
    Ok((header, snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Entry, Perm, State, VersionVector};

    fn setup() -> (SyncKey, Header, Snapshot) {
        let key = SyncKey::from_bytes([9; 32]);
        let device = DeviceId::from_bytes([1; 16]);
        let header = Header {
            vault_id: VaultId::from_bytes([2; 16]),
            key_id: key.id(),
            device_id: device,
            counter: 5,
        };
        let mut snapshot = Snapshot {
            device_name: "laptop".into(),
            ..Snapshot::default()
        };
        snapshot.entries.insert(
            "config".into(),
            Entry {
                vv: VersionVector::single(device, 1),
                state: State::file(&b"Host a\n"[..], Perm::Private),
                history: vec![],
            },
        );
        (key, header, snapshot)
    }

    #[test]
    fn round_trip() {
        let (key, header, snapshot) = setup();
        let bytes = encode(&key, &header, &snapshot).unwrap();
        assert_eq!(
            decode(&key, &bytes, &header.device_id).unwrap(),
            (header, snapshot)
        );
        assert!(!bytes.windows(6).any(|w| w == b"Host a"));
    }

    #[test]
    fn nonce_is_random() {
        let (key, header, snapshot) = setup();
        assert_ne!(
            encode(&key, &header, &snapshot).unwrap(),
            encode(&key, &header, &snapshot).unwrap()
        );
    }

    #[test]
    fn wrong_key_damage_and_newer_format_are_distinct() {
        let (key, header, snapshot) = setup();
        let bytes = encode(&key, &header, &snapshot).unwrap();
        let dev = header.device_id;
        let other = SyncKey::from_bytes([8; 32]);
        assert_eq!(decode(&other, &bytes, &dev), Err(VaultError::WrongKey));
        let mut damaged = bytes.clone();
        let last = damaged.len() - 1;
        damaged[last] ^= 1;
        assert_eq!(decode(&key, &damaged, &dev), Err(VaultError::Damaged));
        let mut newer = bytes.clone();
        newer[9] = 2;
        assert_eq!(decode(&key, &newer, &dev), Err(VaultError::NewerFormat(2)));
    }

    #[test]
    fn every_header_byte_is_authenticated() {
        let (key, header, snapshot) = setup();
        let bytes = encode(&key, &header, &snapshot).unwrap();
        for i in 10..HEADER_LEN {
            let mut changed = bytes.clone();
            changed[i] ^= 1;
            let dev = DeviceId::from_bytes(*header.device_id.as_bytes());
            assert!(decode(&key, &changed, &dev).is_err(), "byte {i}");
        }
    }

    #[test]
    fn swapped_vaults_are_detected() {
        let (key, header, snapshot) = setup();
        let bytes = encode(&key, &header, &snapshot).unwrap();
        let other = DeviceId::from_bytes([3; 16]);
        assert_eq!(
            decode(&key, &bytes, &other),
            Err(VaultError::DeviceMismatch)
        );
        // A vault of another set cannot be passed off by editing its id.
        let mut forged = bytes;
        forged[10] ^= 1;
        assert_eq!(
            decode(&key, &forged, &header.device_id),
            Err(VaultError::Damaged)
        );
    }

    #[test]
    fn hostile_bytes_never_panic() {
        let (key, header, snapshot) = setup();
        let good = encode(&key, &header, &snapshot).unwrap();
        let dev = header.device_id;
        for len in 0..good.len() {
            let _ = decode(&key, &good[..len], &dev);
        }
        assert_eq!(decode(&key, b"", &dev), Err(VaultError::Truncated));
        assert_eq!(decode(&key, b"SCVA", &dev), Err(VaultError::Truncated));
        assert_eq!(decode(&key, &[0xFF; 200], &dev), Err(VaultError::BadMagic));
        let huge = vec![0u8; MAX_VAULT_BYTES + 1];
        assert_eq!(decode(&key, &huge, &dev), Err(VaultError::TooLarge));
    }

    #[test]
    fn file_names() {
        let id = DeviceId::from_bytes([0xAB; 16]);
        assert_eq!(parse_file_name(&file_name(&id)), Some(id));
        assert_eq!(parse_file_name("../x.vault"), None);
        assert_eq!(parse_file_name("abcd.vault"), None);
        assert_eq!(parse_file_name(&format!("{id}.txt")), None);
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_and_mutated_bytes_never_panic(
            junk in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..300),
            flips in proptest::collection::vec((0usize..400, 1u8..=255), 0..6),
        ) {
            let (key, header, snapshot) = setup();
            let dev = header.device_id;
            let _ = decode(&key, &junk, &dev);
            let mut bytes = encode(&key, &header, &snapshot).unwrap();
            for (at, xor) in flips {
                let at = at % bytes.len();
                bytes[at] ^= xor;
            }
            let _ = decode(&key, &bytes, &dev);
        }
    }
}
