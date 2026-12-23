//! Compares [`ConfigTree::effective`] with `ssh -G` on generated configs.
//!
//! `ssh -G` prints the resolved options without connecting. It runs with
//! `-F <temp file>`, an empty environment and a temp `HOME`. The tests are
//! skipped when no `ssh` is installed.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use proptest::prelude::*;

use super::ConfigTree;
use super::tree::memory::MemSource;

fn ssh_available() -> bool {
    Command::new("ssh").arg("-V").output().is_ok()
}

/// `ssh -G` output as keyword to values (in order).
fn ssh_g(dir: &Path, config: &Path, alias: &str) -> Result<BTreeMap<String, Vec<String>>, String> {
    let out = Command::new("ssh")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .arg("-G")
        .arg("-F")
        .arg(config)
        .arg("--")
        .arg(alias)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((k, v)) = line.split_once(' ') {
            map.entry(k.to_owned()).or_default().push(v.to_owned());
        }
    }
    Ok(map)
}

const SCALARS: &[&str] = &[
    "user",
    "hostname",
    "port",
    "connecttimeout",
    "serveraliveinterval",
    "proxyjump",
];

/// Compares every keyword our evaluation knows a certain answer for.
fn compare(tree: &ConfigTree, dir: &Path, config: &Path, alias: &str) -> Result<(), String> {
    let ssh = ssh_g(dir, config, alias)?;
    let ours = tree.effective(alias);
    let first_token = |v: &str| v.split(' ').next().unwrap_or_default().to_owned();
    for &kw in SCALARS {
        if let Some(v) = ours.get(kw).and_then(|k| k.values.first()) {
            let got = ssh
                .get(kw)
                .and_then(|v| v.first())
                .cloned()
                .unwrap_or_default();
            if got != v.args.join(" ") {
                return Err(format!("{alias}: {kw}: ssh {got:?}, ours {:?}", v.args));
            }
        }
    }
    let list = |kw: &str| -> Vec<String> {
        ours.get(kw)
            .map(|k| k.values.iter().map(|v| v.args[0].clone()).collect())
            .unwrap_or_default()
    };
    let ssh_list = |kw: &str| -> Vec<String> { ssh.get(kw).cloned().unwrap_or_default() };
    if !list("identityfile").is_empty() && ssh_list("identityfile") != list("identityfile") {
        return Err(format!(
            "{alias}: identityfile: ssh {:?}, ours {:?}",
            ssh_list("identityfile"),
            list("identityfile")
        ));
    }
    for kw in ["localforward", "remoteforward", "dynamicforward"] {
        let theirs: Vec<String> = ssh_list(kw).iter().map(|v| first_token(v)).collect();
        if theirs != list(kw) {
            return Err(format!(
                "{alias}: {kw}: ssh {theirs:?}, ours {:?}",
                list(kw)
            ));
        }
    }
    if ssh_list("sendenv") != list("sendenv") {
        return Err(format!(
            "{alias}: sendenv: ssh {:?}, ours {:?}",
            ssh_list("sendenv"),
            list("sendenv")
        ));
    }
    let setenv: Vec<String> = ours
        .get("setenv")
        .map(|k| k.values.iter().flat_map(|v| v.args.clone()).collect())
        .unwrap_or_default();
    if ssh_list("setenv") != setenv {
        return Err(format!(
            "{alias}: setenv: ssh {:?}, ours {setenv:?}",
            ssh_list("setenv")
        ));
    }
    Ok(())
}

fn check(text: &str, aliases: &[&str]) -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let config = dir.path().join("config");
    std::fs::write(&config, text).map_err(|e| e.to_string())?;
    let tree = ConfigTree::load_dir(dir.path(), dir.path()).map_err(|e| e.to_string())?;
    aliases
        .iter()
        .try_for_each(|a| compare(&tree, dir.path(), &config, a))
}

const PATTERNS: &[&str] = &["a", "b", "c", "a*", "?", "*", "!a", "b*", "ab", "!ab", "*b"];
const DIRECTIVES: &[&str] = &[
    "User u1",
    "User u2",
    "Port 1",
    "Port 2",
    "HostName h1",
    "HostName h2",
    "IdentityFile /k/1",
    "IdentityFile /k/2",
    "IdentityFile \"/k/ 3\"",
    "IdentityFile /k/1",
    "LocalForward 81 h:81",
    "LocalForward 82 h:82",
    "LocalForward 81 h:81",
    "RemoteForward 91 localhost:22",
    "DynamicForward 1080",
    "SendEnv FOO BAR",
    "SendEnv -FOO",
    "SendEnv LC_* BAZ",
    "SendEnv -LC_*",
    "SetEnv A=1",
    "SetEnv B=2 A=3 B=4",
    "ConnectTimeout 5",
    "ServerAliveInterval 3",
    "ProxyJump j1",
    "ProxyJump j2,j3",
    "user=u3",
    "  Port\t3  # comment",
    "IdentityFile2 /k/4",
    "KeepAlive yes",
];

fn config_strategy() -> impl Strategy<Value = String> {
    let dirs = || proptest::collection::vec(0..DIRECTIVES.len(), 0..4);
    let header = prop_oneof![
        4 => proptest::collection::vec(0..PATTERNS.len(), 1..3)
            .prop_map(|p| format!("Host {}", p.iter().map(|&i| PATTERNS[i]).collect::<Vec<_>>().join(" "))),
        1 => Just("Match all".to_owned()),
    ];
    (dirs(), proptest::collection::vec((header, dirs()), 0..5)).prop_map(|(global, blocks)| {
        let mut out = String::new();
        for i in global {
            out.push_str(DIRECTIVES[i]);
            out.push('\n');
        }
        for (h, d) in blocks {
            out.push_str(&h);
            out.push('\n');
            for i in d {
                out.push_str("  ");
                out.push_str(DIRECTIVES[i]);
                out.push('\n');
            }
        }
        out
    })
}

#[test]
fn matches_ssh_on_generated_configs() {
    if !ssh_available() {
        eprintln!("ssh not installed, skipping");
        return;
    }
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 48,
        ..ProptestConfig::default()
    });
    runner
        .run(&config_strategy(), |text| {
            check(&text, &["a", "b", "c", "ab", "zz"])
                .map_err(|e| TestCaseError::fail(format!("{e}\n---\n{text}")))
        })
        .unwrap();
}

#[test]
fn matches_ssh_with_includes() {
    if !ssh_available() {
        eprintln!("ssh not installed, skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display().to_string();
    std::fs::create_dir(dir.path().join("config.d")).unwrap();
    std::fs::write(
        dir.path().join("config.d/10-b"),
        "User from-b\nHost nested\n  Port 5\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("config.d/05-a"),
        "User from-a\nIdentityFile /k/inc\nPort 4\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("global"), "ConnectTimeout 7\nSendEnv INC\n").unwrap();
    let text = format!(
        "Host a\n  Include {d}/config.d/*\n  Port 1\nHost b\n  Include {d}/missing\n  User b\nInclude {d}/global\nHost nested\n  Port 9\nHost *\n  IdentityFile /k/star\n"
    );
    check(&text, &["a", "b", "nested", "zz"]).unwrap();
}

#[test]
fn memory_and_disk_agree_on_includes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config"), "Include more\nHost a\n").unwrap();
    std::fs::write(dir.path().join("more"), "Host b\n").unwrap();
    let disk = ConfigTree::load_dir(dir.path(), dir.path()).unwrap();
    let base = dir.path().display().to_string();
    let mem = ConfigTree::load(
        &MemSource::with(&[
            (&format!("{base}/config"), "Include more\nHost a\n"),
            (&format!("{base}/more"), "Host b\n"),
        ]),
        dir.path(),
        dir.path(),
    )
    .unwrap();
    assert_eq!(disk.hosts(), mem.hosts());
}
