//! Which paths are synced and which are not.

use sc_sshdir::files::TEMP_SUFFIX;

use crate::model::Perm;

/// Largest synced file.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

const MAX_DEPTH: usize = 8;
const MAX_PATH_LEN: usize = 400;
const MAX_COMPONENT_LEN: usize = 255;

/// How a path is treated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathClass {
    /// Takes part in the sync.
    Synced,
    /// Never synced, by design.
    Excluded,
    /// Cannot be synced safely on every platform.
    Invalid(&'static str),
}

fn windows_reserved(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component);
    let stem = stem.to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit() && n != "0")
        })
}

fn excluded(path: &str, authorized_keys: bool) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let top = lower.split('/').next().unwrap_or(&lower);
    let single = !lower.contains('/');
    lower.split('/').any(|part| part.starts_with("known_hosts"))
        || (!authorized_keys && name.starts_with("authorized_keys"))
        || (top == "agent" && !single)
        || (single && matches!(name, "config.local" | "rc" | "environment" | "agent"))
        || name.ends_with(".old")
        || name.ends_with(".tmp")
        || name.ends_with(".lock")
        || name.ends_with('~')
        || name.ends_with(TEMP_SUFFIX)
        || matches!(name, ".ds_store" | "thumbs.db" | "desktop.ini")
}

/// Classifies a relative `/`-separated path.
pub fn classify(path: &str, authorized_keys: bool) -> PathClass {
    if excluded(path, authorized_keys) {
        return PathClass::Excluded;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if path.len() > MAX_PATH_LEN || parts.len() > MAX_DEPTH {
        return PathClass::Invalid("path too long or too deep");
    }
    for part in parts {
        if part.is_empty() || part.len() > MAX_COMPONENT_LEN {
            return PathClass::Invalid("empty or too long name");
        }
        if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+@=,".contains(&b))
        {
            return PathClass::Invalid("unsupported characters");
        }
        if part.ends_with('.') {
            return PathClass::Invalid("name ends with a dot");
        }
        if windows_reserved(part) {
            return PathClass::Invalid("reserved name on Windows");
        }
    }
    PathClass::Synced
}

/// Permissions for a synced path.
pub fn perm_for(path: &str) -> Perm {
    if path.ends_with(".pub") {
        Perm::Public
    } else {
        Perm::Private
    }
}

/// The private key path a public key or certificate file belongs to.
pub fn key_stem(path: &str) -> Option<&str> {
    path.strip_suffix("-cert.pub")
        .or_else(|| path.strip_suffix(".pub"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(path: &str) -> PathClass {
        classify(path, false)
    }

    #[test]
    fn plan_exclusions() {
        for path in [
            "known_hosts",
            "known_hosts.old",
            "Known_Hosts",
            "sub/known_hosts",
            "known_hosts.d/work",
            "sub/known_hosts/id_x",
            "authorized_keys",
            "config.local",
            "rc",
            "environment",
            "agent/sock",
            "agent",
            "config.old",
            "x.tmp",
            "x.lock",
            "config~",
            "config.sc-tmp",
            ".DS_Store",
        ] {
            assert_eq!(class(path), PathClass::Excluded, "{path}");
        }
        assert_eq!(classify("authorized_keys", true), PathClass::Synced);
        assert_eq!(classify("known_hosts", true), PathClass::Excluded);
    }

    #[test]
    fn ordinary_paths_are_synced() {
        for path in [
            "config",
            "id_ed25519",
            "id_ed25519.pub",
            "id_ed25519-cert.pub",
            "ssh-connect.yaml",
            "config.d/work.conf",
            "keys/a_b-c+d@e=f,g",
            "rcfile",
            "sub/rc",
        ] {
            assert_eq!(class(path), PathClass::Synced, "{path}");
        }
    }

    #[test]
    fn unsafe_paths_are_invalid() {
        for path in [
            "",
            "a//b",
            "../x",
            "./x",
            "a/..",
            "x ",
            "x.",
            "a:b",
            "a\\b",
            "umlaut\u{e4}",
            "with space",
            "con",
            "NUL.txt",
            "keys/COM1",
            "lpt9.pub",
            "a/b/c/d/e/f/g/h/i",
        ] {
            assert!(matches!(class(path), PathClass::Invalid(_)), "{path}");
        }
        assert_eq!(class("com0"), PathClass::Synced);
        assert_eq!(class("console"), PathClass::Synced);
    }

    #[test]
    fn perms_and_key_units() {
        assert_eq!(perm_for("a.pub"), Perm::Public);
        assert_eq!(perm_for("a"), Perm::Private);
        assert_eq!(key_stem("a.pub"), Some("a"));
        assert_eq!(key_stem("a-cert.pub"), Some("a"));
        assert_eq!(key_stem("a"), None);
    }
}
