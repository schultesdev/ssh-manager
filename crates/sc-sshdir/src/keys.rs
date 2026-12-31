//! Listing, creating and re-encrypting private keys.
//!
//! Keys are recognised by content, not by name. Nothing here locks: callers
//! hold the [`files::lock`](crate::files::lock) around each operation.
//! Everything that is written goes through [`SshDir`] and never overwrites
//! an existing key.

use std::path::Path;

use ssh_key::getrandom::{SysRng, rand_core::UnwrapErr};
use ssh_key::private::RsaKeypair;
use ssh_key::{Algorithm, EcdsaCurve, HashAlg, LineEnding, PrivateKey, PublicKey};
use zeroize::Zeroizing;

use crate::files::{
    Access, Backups, EntryKind, Expect, FileError, SshDir, TEMP_SUFFIX, hash_bytes, validate_rel,
};

/// A passphrase; wiped from memory when dropped.
pub type Passphrase = Zeroizing<String>;

/// Largest file considered a key (a 16384-bit RSA PEM is about 13 KiB).
const MAX_KEY_FILE: u64 = 64 * 1024;

/// Errors of the key operations.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// A file operation failed.
    #[error(transparent)]
    File(#[from] FileError),
    /// The key library rejected the data.
    #[error("key error: {0}")]
    Key(String),
    /// The file is not a private key.
    #[error("{0} is not a private key")]
    NotAKey(String),
    /// A key or `.pub` file with this name exists already.
    #[error("{0} already exists")]
    Exists(String),
    /// The name is not usable for a key.
    #[error("invalid key name: {0}")]
    InvalidName(String),
    /// The passphrase does not decrypt the key.
    #[error("wrong passphrase")]
    BadPassphrase,
    /// The key is encrypted and no passphrase was given.
    #[error("the key is encrypted, the current passphrase is required")]
    PassphraseRequired,
    /// A passphrase was given for a key without one.
    #[error("the key is not encrypted")]
    NotEncrypted,
    /// An empty passphrase; pass `None` for a key without passphrase.
    #[error("an empty passphrase is not allowed, use no passphrase instead")]
    EmptyPassphrase,
    /// The comment contains control characters.
    #[error("the comment contains control characters")]
    InvalidComment,
    /// The key is in a format that cannot be modified in process.
    #[error("{0} is in a legacy format, use ssh-keygen in a terminal")]
    Unsupported(String),
    /// Reading the written key back did not give the expected result.
    #[error("verification failed: {0}")]
    Verify(String),
}

impl From<ssh_key::Error> for KeyError {
    fn from(err: ssh_key::Error) -> Self {
        Self::Key(err.to_string())
    }
}

/// Whether a private key is protected by a passphrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encrypted {
    /// Protected.
    Yes,
    /// Not protected.
    No,
    /// Cannot be told without parsing a legacy PEM file.
    Unknown,
}

/// A private key found in the ssh directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    /// Path of the private key relative to the ssh directory.
    pub name: String,
    /// Algorithm identifier, such as `ssh-ed25519`.
    pub algorithm: String,
    /// Key size in bits, if known.
    pub bits: Option<u32>,
    /// Comment of the key.
    pub comment: String,
    /// `SHA256:...`; `None` for a legacy PEM key without usable `.pub`.
    pub fingerprint_sha256: Option<String>,
    /// Passphrase protection.
    pub encrypted: Encrypted,
    /// A `<name>.pub` file exists.
    pub has_pub: bool,
    /// The key lives on a FIDO token.
    pub is_fido: bool,
    /// The public key as one `authorized_keys` line; `None` as above.
    pub public_openssh: Option<String>,
}

/// Algorithms that can be generated in process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// Ed25519.
    Ed25519,
    /// ECDSA with NIST P-256.
    EcdsaP256,
    /// ECDSA with NIST P-384.
    EcdsaP384,
    /// ECDSA with NIST P-521.
    EcdsaP521,
    /// RSA with the given modulus size in bits (2048..=16384).
    Rsa {
        /// Modulus size.
        bits: u32,
    },
}

impl KeyKind {
    /// The algorithm identifier. RSA keys are generated with an explicit bit
    /// size in [`generate`], not through [`PrivateKey::random`], which would
    /// fall back to a fixed default size.
    fn algorithm(self) -> Algorithm {
        match self {
            Self::Ed25519 => Algorithm::Ed25519,
            Self::EcdsaP256 => Algorithm::Ecdsa {
                curve: EcdsaCurve::NistP256,
            },
            Self::EcdsaP384 => Algorithm::Ecdsa {
                curve: EcdsaCurve::NistP384,
            },
            Self::EcdsaP521 => Algorithm::Ecdsa {
                curve: EcdsaCurve::NistP521,
            },
            Self::Rsa { .. } => Algorithm::Rsa { hash: None },
        }
    }
}

/// Checks an RSA modulus size against the range `ssh-keygen` accepts.
fn check_rsa_bits(bits: u32) -> Result<(), KeyError> {
    if (2048..=16384).contains(&bits) {
        Ok(())
    } else {
        Err(KeyError::Key(format!("unsupported RSA size {bits}")))
    }
}

/// Keys that interactive `ssh-keygen` creates in a terminal.
///
/// RSA in the OpenSSH format can also be generated in process via
/// [`KeyKind::Rsa`]; this variant stays for the desktop terminal flow.
/// FIDO tokens and the legacy PEM format remain interactive-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractiveKind {
    /// RSA in the OpenSSH format.
    Rsa {
        /// Modulus size.
        bits: u32,
    },
    /// FIDO2 security key.
    Fido {
        /// ECDSA instead of Ed25519.
        ecdsa: bool,
        /// Store the key on the token (discoverable credential).
        resident: bool,
    },
    /// RSA in the legacy PEM format.
    LegacyPem {
        /// Modulus size.
        bits: u32,
    },
}

/// Argument vector (program first) for creating a key with `ssh-keygen` in a
/// terminal, where it prompts for the passphrase itself.
pub fn keygen_argv(
    kind: InteractiveKind,
    key_path: &Path,
    comment: &str,
) -> Result<Vec<String>, KeyError> {
    check_comment(comment)?;
    let path = key_path
        .to_str()
        .filter(|p| !p.starts_with('-'))
        .ok_or_else(|| KeyError::InvalidName(key_path.display().to_string()))?;
    if let InteractiveKind::Rsa { bits } | InteractiveKind::LegacyPem { bits } = kind {
        check_rsa_bits(bits)?;
    }
    let mut argv = vec!["ssh-keygen".to_owned(), "-t".to_owned()];
    let type_args: Vec<String> = match kind {
        InteractiveKind::Rsa { bits } => vec!["rsa".into(), "-b".into(), bits.to_string()],
        InteractiveKind::LegacyPem { bits } => {
            vec![
                "rsa".into(),
                "-b".into(),
                bits.to_string(),
                "-m".into(),
                "PEM".into(),
            ]
        }
        InteractiveKind::Fido { ecdsa, resident } => {
            let mut args = vec![if ecdsa { "ecdsa-sk" } else { "ed25519-sk" }.to_owned()];
            if resident {
                args.extend(["-O".to_owned(), "resident".to_owned()]);
            }
            args
        }
    };
    argv.extend(type_args);
    argv.extend([
        "-f".to_owned(),
        path.to_owned(),
        "-C".to_owned(),
        comment.to_owned(),
    ]);
    Ok(argv)
}

/// Finds all private keys in the directory, sorted by name. Unreadable and
/// unrecognised files are skipped.
pub fn scan(dir: &SshDir) -> Result<Vec<KeyInfo>, KeyError> {
    let entries = dir.list()?;
    let mut keys = Vec::new();
    for entry in &entries {
        if entry.kind != EntryKind::File
            || entry.unreadable
            || entry.size > MAX_KEY_FILE
            || entry.path.ends_with(".pub")
            || entry.path.ends_with(TEMP_SUFFIX)
        {
            continue;
        }
        if let Ok(Some(info)) = inspect(dir, &entry.path) {
            keys.push(info);
        }
    }
    Ok(keys)
}

/// Reads one key; `None` if the file is missing or not a private key.
fn inspect(dir: &SshDir, name: &str) -> Result<Option<KeyInfo>, KeyError> {
    let Some(state) = dir.read(name)? else {
        return Ok(None);
    };
    // An unreadable or symlinked .pub must not hide the key itself.
    let pub_text = dir
        .read(&format!("{name}.pub"))
        .ok()
        .flatten()
        .map(|state| String::from_utf8_lossy(&state.bytes).into_owned());
    Ok(describe(name, &state.bytes, pub_text.as_deref()))
}

/// Builds the key description from the file contents.
fn describe(name: &str, bytes: &[u8], pub_text: Option<&str>) -> Option<KeyInfo> {
    let has_pub = pub_text.is_some();
    let public = pub_text.and_then(|text| PublicKey::from_openssh(text.trim()).ok());
    if let Ok(key) = PrivateKey::from_openssh(bytes) {
        let own = key.public_key();
        // The comment of an encrypted key is only readable from a matching .pub file.
        let shown = match &public {
            Some(p) if key.is_encrypted() && p.key_data() == own.key_data() => p,
            _ => own,
        };
        return Some(KeyInfo {
            name: name.to_owned(),
            algorithm: key.algorithm().as_str().to_owned(),
            bits: key_bits(own),
            comment: shown.comment().as_str_lossy().to_owned(),
            fingerprint_sha256: Some(key.fingerprint(HashAlg::Sha256).to_string()),
            encrypted: if key.is_encrypted() {
                Encrypted::Yes
            } else {
                Encrypted::No
            },
            has_pub,
            is_fido: matches!(
                key.algorithm(),
                Algorithm::SkEd25519 | Algorithm::SkEcdsaSha2NistP256
            ),
            public_openssh: shown.to_openssh().ok(),
        });
    }
    let (legacy_algorithm, encrypted) = legacy_header(bytes)?;
    Some(KeyInfo {
        name: name.to_owned(),
        algorithm: public.as_ref().map_or_else(
            || legacy_algorithm.to_owned(),
            |p| p.algorithm().as_str().to_owned(),
        ),
        bits: public.as_ref().and_then(key_bits),
        comment: public
            .as_ref()
            .map(|p| p.comment().as_str_lossy().to_owned())
            .unwrap_or_default(),
        fingerprint_sha256: public
            .as_ref()
            .map(|p| p.fingerprint(HashAlg::Sha256).to_string()),
        encrypted,
        has_pub,
        is_fido: false,
        public_openssh: public.and_then(|p| p.to_openssh().ok()),
    })
}

/// Algorithm and protection of a legacy PEM private key, from its markers.
fn legacy_header(bytes: &[u8]) -> Option<(&'static str, Encrypted)> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
    let first = head.trim_start().lines().next()?;
    let label = first
        .strip_prefix("-----BEGIN ")?
        .strip_suffix("PRIVATE KEY-----")?;
    let algorithm = match label {
        "RSA " => "ssh-rsa",
        "EC " => "ecdsa",
        "DSA " => "ssh-dss",
        "" | "ENCRYPTED " => "unknown",
        _ => return None,
    };
    let encrypted = if label == "ENCRYPTED " || head.contains("Proc-Type: 4,ENCRYPTED") {
        Encrypted::Yes
    } else {
        Encrypted::Unknown
    };
    Some((algorithm, encrypted))
}

fn key_bits(public: &PublicKey) -> Option<u32> {
    match public.algorithm() {
        Algorithm::Ed25519 | Algorithm::SkEd25519 | Algorithm::SkEcdsaSha2NistP256 => Some(256),
        Algorithm::Ecdsa { curve } => Some(match curve {
            EcdsaCurve::NistP256 => 256,
            EcdsaCurve::NistP384 => 384,
            EcdsaCurve::NistP521 => 521,
        }),
        Algorithm::Rsa { .. } => public.key_data().rsa().map(|rsa| rsa.key_size()),
        Algorithm::Dsa => Some(1024),
        _ => None,
    }
}

fn check_comment(comment: &str) -> Result<(), KeyError> {
    if comment.chars().any(char::is_control) {
        return Err(KeyError::InvalidComment);
    }
    Ok(())
}

fn check_passphrase(passphrase: Option<&Passphrase>) -> Result<(), KeyError> {
    match passphrase {
        Some(p) if p.is_empty() => Err(KeyError::EmptyPassphrase),
        _ => Ok(()),
    }
}

fn check_name(name: &str) -> Result<(), KeyError> {
    let file = name.rsplit('/').next().unwrap_or(name);
    if name.ends_with(".pub") || file.starts_with('.') || name.ends_with(TEMP_SUFFIX) {
        return Err(KeyError::InvalidName(name.to_owned()));
    }
    validate_rel(name)?;
    Ok(())
}

fn rng() -> UnwrapErr<SysRng> {
    UnwrapErr(SysRng)
}

/// Generates a key pair and writes `<name>` (0600) and `<name>.pub` (0644).
///
/// `passphrase: None` is an explicit choice for an unprotected key. Existing
/// files are never overwritten. The result is read back and verified.
pub fn generate(
    dir: &SshDir,
    name: &str,
    kind: KeyKind,
    comment: &str,
    passphrase: Option<&Passphrase>,
) -> Result<KeyInfo, KeyError> {
    check_name(name)?;
    check_comment(comment)?;
    check_passphrase(passphrase)?;
    let pub_name = format!("{name}.pub");
    if dir.read(name)?.is_some() || dir.read(&pub_name)?.is_some() {
        return Err(KeyError::Exists(name.to_owned()));
    }

    let mut key = match kind {
        KeyKind::Rsa { bits } => {
            check_rsa_bits(bits)?;
            PrivateKey::from(RsaKeypair::random(&mut rng(), bits as usize)?)
        }
        _ => PrivateKey::random(&mut rng(), kind.algorithm())?,
    };
    key.set_comment(comment);
    let public_line = key.public_key().to_openssh()?;
    let stored = match passphrase {
        Some(p) => key.encrypt(&mut rng(), p.as_bytes())?,
        None => key.clone(),
    };
    let pem = stored.to_openssh(LineEnding::LF)?;

    let private_hash = dir
        .write(name, pem.as_bytes(), Access::Private, Expect::Absent)
        .map_err(|err| exists_or(err, name))?;
    let line = format!("{public_line}\n");
    if let Err(err) = dir.write(&pub_name, line.as_bytes(), Access::Public, Expect::Absent) {
        let _ = dir.remove(name, Expect::Hash(private_hash));
        return Err(exists_or(err, &pub_name));
    }

    let verified = verify_key(dir, name, passphrase, &key);
    if verified.is_err() {
        let _ = dir.remove(name, Expect::Hash(private_hash));
        let _ = dir.remove(&pub_name, Expect::Hash(hash_bytes(line.as_bytes())));
    }
    verified
}

fn exists_or(err: FileError, name: &str) -> KeyError {
    match err {
        FileError::Changed(_) => KeyError::Exists(name.to_owned()),
        other => other.into(),
    }
}

/// Re-reads `name` and compares it with `expected` (the unencrypted key).
fn verify_key(
    dir: &SshDir,
    name: &str,
    passphrase: Option<&Passphrase>,
    expected: &PrivateKey,
) -> Result<KeyInfo, KeyError> {
    let verify = |what: &str| KeyError::Verify(what.to_owned());
    let state = dir.read(name)?.ok_or_else(|| verify("file is missing"))?;
    let stored = PrivateKey::from_openssh(&state.bytes)?;
    if stored.is_encrypted() != passphrase.is_some() {
        return Err(verify("encryption state differs from the request"));
    }
    if stored.public_key().key_data() != expected.public_key().key_data() {
        return Err(verify("public key differs"));
    }
    if let Some(p) = passphrase {
        let plain = stored
            .decrypt(p.as_bytes())
            .map_err(|_| verify("cannot decrypt with the new passphrase"))?;
        if plain.key_data() != expected.key_data() {
            return Err(verify("private key data differs"));
        }
    } else if stored.key_data() != expected.key_data() {
        return Err(verify("private key data differs"));
    }
    inspect(dir, name)?.ok_or_else(|| verify("key is not recognised"))
}

/// Re-encrypts a key with `new` (or removes the passphrase for `None`).
///
/// `old` must be given exactly when the key is encrypted. The previous file
/// is backed up first and only replaced if it is unchanged since reading.
pub fn change_passphrase(
    dir: &SshDir,
    backups: &Backups,
    name: &str,
    old: Option<&Passphrase>,
    new: Option<&Passphrase>,
) -> Result<KeyInfo, KeyError> {
    check_name(name)?;
    check_passphrase(old)?;
    check_passphrase(new)?;
    let state = dir
        .read(name)?
        .ok_or_else(|| KeyError::NotAKey(name.to_owned()))?;
    let stored = match PrivateKey::from_openssh(&state.bytes) {
        Ok(key) => key,
        Err(_) if legacy_header(&state.bytes).is_some() => {
            return Err(KeyError::Unsupported(name.to_owned()));
        }
        Err(_) => return Err(KeyError::NotAKey(name.to_owned())),
    };
    let plain = match (stored.is_encrypted(), old) {
        (true, Some(p)) => stored
            .decrypt(p.as_bytes())
            .map_err(|_| KeyError::BadPassphrase)?,
        (true, None) => return Err(KeyError::PassphraseRequired),
        (false, Some(_)) => return Err(KeyError::NotEncrypted),
        (false, None) => stored,
    };
    let replacement = match new {
        Some(p) => plain.encrypt(&mut rng(), p.as_bytes())?,
        None => plain.clone(),
    };
    let pem = replacement.to_openssh(LineEnding::LF)?;

    backups.save(name, &state.bytes, "passphrase-change")?;
    dir.write(
        name,
        pem.as_bytes(),
        Access::Private,
        Expect::Hash(state.hash),
    )?;
    verify_key(dir, name, new, &plain)
}

/// Deletes a key pair after backing up both halves.
pub fn delete(dir: &SshDir, backups: &Backups, name: &str) -> Result<(), KeyError> {
    check_name(name)?;
    let state = dir
        .read(name)?
        .ok_or_else(|| KeyError::NotAKey(name.to_owned()))?;
    if describe(name, &state.bytes, None).is_none() {
        return Err(KeyError::NotAKey(name.to_owned()));
    }
    let pub_name = format!("{name}.pub");
    let public = dir.read(&pub_name)?;
    backups.save(name, &state.bytes, "delete")?;
    if let Some(public) = &public {
        backups.save(&pub_name, &public.bytes, "delete")?;
    }
    dir.remove(name, Expect::Hash(state.hash))?;
    if let Some(public) = public {
        dir.remove(&pub_name, Expect::Hash(public.hash))?;
    }
    Ok(())
}

/// The public key of `name` as a single `authorized_keys` line without
/// newline: the `.pub` file if present, else derived from the private key.
/// The text is parsed and re-serialised; control characters are rejected.
pub fn public_key_line(dir: &SshDir, name: &str) -> Result<String, KeyError> {
    check_name(name)?;
    let public = match dir.read(&format!("{name}.pub"))? {
        Some(state) => {
            let text = std::str::from_utf8(&state.bytes)
                .map_err(|_| KeyError::Key("public key is not UTF-8".to_owned()))?
                .trim();
            PublicKey::from_openssh(text)?
        }
        None => {
            let state = dir
                .read(name)?
                .ok_or_else(|| KeyError::NotAKey(name.to_owned()))?;
            PrivateKey::from_openssh(&state.bytes)
                .map_err(|_| KeyError::NotAKey(name.to_owned()))?
                .public_key()
                .clone()
        }
    };
    check_comment(public.comment().as_str_lossy())?;
    Ok(public.to_openssh()?)
}

#[cfg(test)]
mod tests;
