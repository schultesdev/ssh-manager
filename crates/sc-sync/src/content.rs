//! Looking at file content: private keys, text, config files.

use data_encoding::BASE64;
use sc_sshdir::meta::META_FILE;

/// Which merge strategy a path gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `config`: merged per host block.
    Config,
    /// `ssh-connect.yaml`: merged per key.
    Meta,
    /// Anything else: taken whole.
    Other,
}

/// The merge strategy for `path`.
pub fn kind_of(path: &str) -> Kind {
    match path {
        sc_sshdir::files::CONFIG_FILE => Kind::Config,
        META_FILE => Kind::Meta,
        _ => Kind::Other,
    }
}

/// Valid UTF-8 without NUL bytes.
pub fn is_text(bytes: &[u8]) -> bool {
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// The line that marks a private key. It need not come first: PEM files may
/// start with attributes or a byte order mark.
fn is_key_marker(line: &[u8]) -> bool {
    let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
    let line = line.trim_ascii();
    (line.starts_with(b"-----BEGIN ") && line.ends_with(b"PRIVATE KEY-----"))
        || line.starts_with(b"PuTTY-User-Key-File-")
}

/// Whether the bytes look like a private key (OpenSSH, PEM or PuTTY).
pub fn is_private_key(bytes: &[u8]) -> bool {
    bytes.split(|&b| b == b'\n').any(is_key_marker)
}

/// Content that keeps a version history: text that is not a key.
pub fn keeps_history(bytes: &[u8]) -> bool {
    is_text(bytes) && !is_private_key(bytes)
}

/// Whether a private key can be told to have no passphrase.
pub fn key_unencrypted(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .skip_while(|line| !is_key_marker(line.as_bytes()));
    let Some(first) = lines.next() else {
        return false;
    };
    if first.starts_with("PuTTY-User-Key-File-") {
        return text.lines().any(|l| l.trim() == "Encryption: none");
    }
    let first = first.trim_end();
    if first == "-----BEGIN OPENSSH PRIVATE KEY-----" {
        let body: String = lines
            .take_while(|l| !l.starts_with("-----END"))
            .flat_map(|l| l.trim().chars())
            .collect();
        return BASE64
            .decode(body.as_bytes())
            .ok()
            .is_some_and(|raw| openssh_cipher_is_none(&raw));
    }
    first.ends_with("PRIVATE KEY-----")
        && first != "-----BEGIN ENCRYPTED PRIVATE KEY-----"
        && !text.contains("Proc-Type: 4,ENCRYPTED")
}

fn openssh_cipher_is_none(raw: &[u8]) -> bool {
    const MAGIC: &[u8] = b"openssh-key-v1\0";
    let Some(rest) = raw.strip_prefix(MAGIC) else {
        return false;
    };
    let Some((len, rest)) = rest.split_first_chunk::<4>() else {
        return false;
    };
    let len = u32::from_be_bytes(*len) as usize;
    rest.get(..len) == Some(b"none")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openssh(cipher: &str) -> Vec<u8> {
        let mut raw = b"openssh-key-v1\0".to_vec();
        raw.extend((cipher.len() as u32).to_be_bytes());
        raw.extend(cipher.as_bytes());
        raw.extend([0u8; 8]);
        format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
            BASE64.encode(&raw)
        )
        .into_bytes()
    }

    #[test]
    fn detects_private_keys() {
        assert!(is_private_key(&openssh("none")));
        assert!(is_private_key(b"-----BEGIN RSA PRIVATE KEY-----\nabc\n"));
        assert!(is_private_key(b"PuTTY-User-Key-File-3: ssh-ed25519\n"));
        assert!(!is_private_key(b"ssh-ed25519 AAAA comment\n"));
        assert!(!is_private_key(b"-----BEGIN CERTIFICATE-----\n"));
        assert!(!is_private_key(b""));
        assert!(is_private_key(
            b"\xef\xbb\xbf-----BEGIN PRIVATE KEY-----\r\nabc\n"
        ));
        let attributes = b"Bag Attributes\n  x: y\n-----BEGIN PRIVATE KEY-----\nabc\n";
        assert!(is_private_key(attributes));
        assert!(key_unencrypted(attributes));
    }

    #[test]
    fn detects_missing_passphrase() {
        assert!(key_unencrypted(&openssh("none")));
        assert!(!key_unencrypted(&openssh("aes256-ctr")));
        assert!(key_unencrypted(b"-----BEGIN RSA PRIVATE KEY-----\nabc\n"));
        assert!(!key_unencrypted(
            b"-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nabc\n"
        ));
        assert!(!key_unencrypted(
            b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nabc\n"
        ));
        assert!(!key_unencrypted(b"garbage"));
    }
}
