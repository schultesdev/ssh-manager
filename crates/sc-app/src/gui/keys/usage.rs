//! Which hosts use which key: `IdentityFile` lines resolved to key files,
//! and the default keys `ssh` tries for hosts without any.

use std::collections::HashMap;
use std::path::Path;

use sc_sshdir::config::ConfigTree;
use sc_sshdir::keys::KeyInfo;

/// File names `ssh` tries when a host has no `IdentityFile`.
const DEFAULT_IDENTITIES: [&str; 5] = [
    "id_rsa",
    "id_ecdsa",
    "id_ecdsa_sk",
    "id_ed25519",
    "id_ed25519_sk",
];

/// One host that uses a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    /// The host alias.
    pub alias: String,
    /// The host has no `IdentityFile`; `ssh` finds the key by its default name.
    pub by_default: bool,
}

/// Hosts per key name (relative to `~/.ssh`), sorted by alias.
pub type Usage = HashMap<String, Vec<Use>>;

/// Resolves all hosts of `tree` against `keys`.
///
/// Costs one `effective` evaluation per host, so call it when the
/// configuration or the keys changed, not every frame.
pub fn compute(tree: &ConfigTree, ssh_dir: &Path, home: &Path, keys: &[KeyInfo]) -> Usage {
    let by_path: HashMap<String, &str> = keys
        .iter()
        .map(|key| {
            let path = ssh_dir.join(&key.name);
            (normalize(&path.to_string_lossy()), key.name.as_str())
        })
        .collect();
    let home = home.to_string_lossy();
    let mut usage = Usage::new();
    for host in tree.hosts() {
        let effective = tree.effective(&host.alias);
        let hostname = effective
            .get("hostname")
            .and_then(|k| k.values.first())
            .and_then(|v| v.args.first())
            .map_or(host.alias.as_str(), String::as_str);
        let mut files: Vec<&str> = Vec::new();
        let mut by_default = false;
        let configured: Vec<&str> = effective
            .get("identityfile")
            .into_iter()
            .flat_map(|k| &k.values)
            .filter_map(|v| v.args.first())
            .map(String::as_str)
            .filter(|arg| !arg.eq_ignore_ascii_case("none"))
            .collect();
        let resolved: Vec<String> = configured
            .iter()
            .filter_map(|arg| expand(arg, &home, &host.alias, hostname))
            .collect();
        if configured.is_empty() {
            by_default = true;
            files.extend(DEFAULT_IDENTITIES);
        }
        let default_paths: Vec<String> = files
            .iter()
            .map(|name| ssh_dir.join(name).to_string_lossy().into_owned())
            .collect();
        for path in resolved.iter().chain(&default_paths) {
            let path = normalize(path.strip_suffix(".pub").unwrap_or(path));
            let Some(name) = by_path.get(&path) else {
                continue;
            };
            let uses = usage.entry((*name).to_owned()).or_default();
            if !uses.iter().any(|u| u.alias == host.alias) {
                uses.push(Use {
                    alias: host.alias.clone(),
                    by_default,
                });
            }
        }
    }
    for uses in usage.values_mut() {
        uses.sort_by(|a, b| a.alias.cmp(&b.alias));
    }
    usage
}

/// Expands `~` and the `%` tokens of `IdentityFile` that can be known here
/// (`%d`, `%h`, `%n`, `%%`). `None` for relative results and unknown tokens.
pub fn expand(arg: &str, home: &str, alias: &str, hostname: &str) -> Option<String> {
    let tilde = if arg == "~" {
        Some("")
    } else {
        arg.strip_prefix("~/")
    };
    let mut out = String::new();
    let rest = match tilde {
        Some(rest) => {
            out.push_str(home);
            if !rest.is_empty() {
                out.push('/');
            }
            rest
        }
        None => arg,
    };
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '%' => out.push('%'),
            'd' => out.push_str(home),
            'h' => out.push_str(hostname),
            'n' => out.push_str(alias),
            _ => return None,
        }
    }
    let absolute = out.starts_with('/') || Path::new(&out).is_absolute();
    absolute.then_some(out)
}

/// Makes two spellings of the same path comparable.
fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            "" if !parts.is_empty() => {}
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if cfg!(windows) {
        joined.to_lowercase()
    } else {
        joined
    }
}

/// A short text for a list of hosts: the first few names and a count.
pub fn summary(uses: &[Use], shown: usize) -> String {
    let names: Vec<&str> = uses.iter().take(shown).map(|u| u.alias.as_str()).collect();
    let mut text = names.join(", ");
    if uses.len() > shown {
        text.push_str(&format!(" und {} weitere", uses.len() - shown));
    }
    text
}

#[cfg(test)]
mod tests {
    use sc_sshdir::keys::Encrypted;

    use super::*;

    fn key(name: &str) -> KeyInfo {
        KeyInfo {
            name: name.to_owned(),
            algorithm: "ssh-ed25519".into(),
            bits: Some(256),
            comment: String::new(),
            fingerprint_sha256: None,
            encrypted: Encrypted::No,
            has_pub: true,
            is_fido: false,
            public_openssh: None,
        }
    }

    /// Computes the usage of `config` in a sandbox home; `%H` in the config
    /// stands for the home directory.
    fn usage_of(config: &str, keys: &[&str]) -> Usage {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir(&ssh).unwrap();
        let text = config.replace("%H", &home.path().to_string_lossy());
        std::fs::write(ssh.join("config"), text).unwrap();
        let tree = ConfigTree::load_dir(&ssh, home.path()).unwrap();
        let keys: Vec<KeyInfo> = keys.iter().map(|name| key(name)).collect();
        compute(&tree, &ssh, home.path(), &keys)
    }

    fn names(usage: &Usage, key: &str) -> Vec<String> {
        usage
            .get(key)
            .map(|uses| uses.iter().map(|u| u.alias.clone()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn expands_tilde_and_tokens() {
        let e = |arg| expand(arg, "/h", "web", "1.2.3.4");
        assert_eq!(e("~/.ssh/k").as_deref(), Some("/h/.ssh/k"));
        assert_eq!(e("%d/.ssh/%n").as_deref(), Some("/h/.ssh/web"));
        assert_eq!(e("/k/%h/100%%").as_deref(), Some("/k/1.2.3.4/100%"));
        assert_eq!(e("~").as_deref(), Some("/h"));
        assert_eq!(e("/k/%u"), None);
        assert_eq!(e("relative/key"), None);
    }

    #[test]
    fn explicit_identity_files_are_matched() {
        let usage = usage_of(
            "Host web\n  IdentityFile ~/.ssh/work\nHost db\n  IdentityFile %d/.ssh/work.pub\n\
             Host other\n  IdentityFile /elsewhere/key\n",
            &["work", "id_ed25519"],
        );
        assert_eq!(names(&usage, "work"), ["db", "web"]);
        assert!(usage["work"].iter().all(|u| !u.by_default));
        assert!(names(&usage, "id_ed25519").is_empty());
    }

    #[test]
    fn absolute_identity_files_are_matched() {
        let usage = usage_of("Host web\n  IdentityFile %H/.ssh/work\n", &["work"]);
        assert_eq!(names(&usage, "work"), ["web"]);
    }

    #[test]
    fn hosts_without_identity_file_use_the_default_names() {
        let usage = usage_of(
            "Host plain\n  HostName x\nHost explicit\n  IdentityFile ~/.ssh/work\n",
            &["work", "id_ed25519", "id_custom"],
        );
        assert_eq!(names(&usage, "id_ed25519"), ["plain"]);
        assert!(usage["id_ed25519"][0].by_default);
        assert_eq!(names(&usage, "work"), ["explicit"]);
        assert!(names(&usage, "id_custom").is_empty());
    }

    #[test]
    fn identity_files_of_a_catch_all_block_apply_to_every_host() {
        let usage = usage_of(
            "Host a\nHost b\nHost *\n  IdentityFile ~/.ssh/shared\n",
            &["shared"],
        );
        assert_eq!(names(&usage, "shared"), ["a", "b"]);
    }

    #[test]
    fn paths_compare_regardless_of_spelling() {
        assert_eq!(normalize("/h/.ssh/./x"), normalize("/h//.ssh/x"));
        assert_eq!(normalize("/h/a/../.ssh/x"), normalize("/h/.ssh/x"));
    }

    #[test]
    fn summary_shortens_long_lists() {
        let uses: Vec<Use> = ["a", "b", "c"]
            .iter()
            .map(|alias| Use {
                alias: (*alias).into(),
                by_default: false,
            })
            .collect();
        assert_eq!(summary(&uses, 5), "a, b, c");
        assert_eq!(summary(&uses, 2), "a, b und 1 weitere");
    }
}
