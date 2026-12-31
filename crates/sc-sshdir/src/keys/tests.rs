use std::process::Command;

use super::*;

struct Env {
    _tmp: tempfile::TempDir,
    ssh: SshDir,
    backups: Backups,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    Env {
        ssh: SshDir::new(tmp.path().join(".ssh")),
        backups: Backups::new(tmp.path().join("data/backups")),
        _tmp: tmp,
    }
}

fn pass(text: &str) -> Passphrase {
    Zeroizing::new(text.to_owned())
}

/// The `ssh-keygen` to compare with. On Windows the one of Windows OpenSSH,
/// which accepts the ACLs `sc-sshdir` sets; a `ssh-keygen` of Git for Windows
/// (MSYS) may come first in `PATH` and judge them like POSIX modes.
fn keygen_program() -> std::path::PathBuf {
    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot")
    {
        let system = Path::new(&root).join("System32/OpenSSH/ssh-keygen.exe");
        if system.is_file() {
            return system;
        }
    }
    "ssh-keygen".into()
}

/// Runs the real `ssh-keygen`; `None` if it is not installed.
fn keygen(args: &[&str]) -> Option<std::process::Output> {
    match Command::new(keygen_program()).args(args).output() {
        Ok(out) => Some(out),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => panic!("{err}"),
    }
}

fn first_two_fields(text: &str) -> String {
    text.split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

/// `ssh-keygen -y` public key (type and data) of a private key file.
fn keygen_public(path: &Path, passphrase: &str) -> Option<String> {
    let out = keygen(&["-y", "-P", passphrase, "-f", path.to_str().unwrap()])?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(first_two_fields(&String::from_utf8_lossy(&out.stdout)))
}

/// Checks that `ssh-keygen` reads the key with this passphrase; does nothing
/// if it is not installed.
fn assert_keygen_reads(path: &Path, passphrase: &str, expected: &str) {
    if let Some(public) = keygen_public(path, passphrase) {
        assert_eq!(public, expected);
    }
}

/// `ssh-keygen -l` fingerprint of a public key file.
fn keygen_fingerprint(path: &Path) -> Option<String> {
    let out = keygen(&["-l", "-f", path.to_str().unwrap()])?;
    assert!(out.status.success());
    Some(
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .nth(1)?
            .to_owned(),
    )
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn generated_keys_agree_with_ssh_keygen() {
    let kinds = [
        (KeyKind::Ed25519, "ssh-ed25519", 256),
        (KeyKind::EcdsaP256, "ecdsa-sha2-nistp256", 256),
        (KeyKind::EcdsaP384, "ecdsa-sha2-nistp384", 384),
        (KeyKind::EcdsaP521, "ecdsa-sha2-nistp521", 521),
        (KeyKind::Rsa { bits: 2048 }, "ssh-rsa", 2048),
    ];
    for (kind, algorithm, bits) in kinds {
        for passphrase in [None, Some(pass("correct horse"))] {
            let env = env();
            let info = generate(&env.ssh, "id_test", kind, "me@host", passphrase.as_ref()).unwrap();
            assert_eq!(info.algorithm, algorithm);
            assert_eq!(info.bits, Some(bits));
            assert_eq!(info.comment, "me@host");
            assert!(info.has_pub && !info.is_fido);
            assert_eq!(
                info.encrypted,
                if passphrase.is_some() {
                    Encrypted::Yes
                } else {
                    Encrypted::No
                }
            );
            let private = env.ssh.path("id_test").unwrap();
            let public = env.ssh.path("id_test.pub").unwrap();
            #[cfg(unix)]
            {
                assert_eq!(mode(&private), 0o600);
                assert_eq!(mode(&public), 0o644);
            }
            let line = public_key_line(&env.ssh, "id_test").unwrap();
            assert_eq!(Some(&line), info.public_openssh.as_ref());
            if let Some(from_keygen) =
                keygen_public(&private, passphrase.as_ref().map_or("", |p| p.as_str()))
            {
                assert_eq!(from_keygen, first_two_fields(&line));
            }
            if let Some(fingerprint) = keygen_fingerprint(&public) {
                assert_eq!(Some(fingerprint), info.fingerprint_sha256);
            }
        }
    }
}

#[test]
fn generate_never_overwrites_and_validates_input() {
    let env = env();
    generate(&env.ssh, "k", KeyKind::Ed25519, "c", None).unwrap();
    let before = env.ssh.read("k").unwrap().unwrap();
    assert!(matches!(
        generate(&env.ssh, "k", KeyKind::Ed25519, "c", None),
        Err(KeyError::Exists(_))
    ));
    env.ssh
        .write("only.pub", b"x", Access::Public, Expect::Absent)
        .unwrap();
    assert!(matches!(
        generate(&env.ssh, "only", KeyKind::Ed25519, "c", None),
        Err(KeyError::Exists(_))
    ));
    assert!(env.ssh.read("only").unwrap().is_none());
    assert_eq!(env.ssh.read("k").unwrap().unwrap(), before);

    assert!(matches!(
        generate(&env.ssh, "n", KeyKind::Ed25519, "a\nb", None),
        Err(KeyError::InvalidComment)
    ));
    assert!(matches!(
        generate(&env.ssh, "n", KeyKind::Ed25519, "c", Some(&pass(""))),
        Err(KeyError::EmptyPassphrase)
    ));
    for bits in [1024, 16385] {
        assert!(
            matches!(
                generate(&env.ssh, "n", KeyKind::Rsa { bits }, "c", None),
                Err(KeyError::Key(_))
            ),
            "{bits}"
        );
    }
    for bad in ["x.pub", "../x", ".hidden", "a/.b", "", "k.sc-tmp"] {
        assert!(
            matches!(
                generate(&env.ssh, bad, KeyKind::Ed25519, "c", None),
                Err(KeyError::InvalidName(_) | KeyError::File(FileError::InvalidPath(_)))
            ),
            "{bad:?}"
        );
    }
    assert!(env.ssh.read("n").unwrap().is_none());
}

#[test]
fn scan_recognises_keys_made_by_ssh_keygen_by_content() {
    let env = env();
    std::fs::create_dir_all(env.ssh.root()).unwrap();
    let root = env.ssh.root();
    let make = |args: &[&str]| -> bool {
        keygen(args).is_some_and(|out| {
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            true
        })
    };
    let p = |name: &str| root.join(name).to_str().unwrap().to_owned();
    if !make(&[
        "-q",
        "-t",
        "ed25519",
        "-N",
        "",
        "-C",
        "plain",
        "-f",
        &p("anyname"),
    ]) {
        return;
    }
    std::fs::create_dir_all(root.join("work")).unwrap();
    assert!(make(&[
        "-q",
        "-t",
        "ed25519",
        "-N",
        "secret",
        "-C",
        "enc",
        "-f",
        &p("work/id_enc")
    ]));
    assert!(make(&[
        "-q",
        "-t",
        "rsa",
        "-b",
        "2048",
        "-N",
        "",
        "-C",
        "rsa",
        "-f",
        &p("id_rsa")
    ]));
    assert!(make(&[
        "-q",
        "-t",
        "ecdsa",
        "-b",
        "384",
        "-N",
        "",
        "-C",
        "ec",
        "-f",
        &p("id_ecdsa")
    ]));
    assert!(make(&[
        "-q",
        "-t",
        "rsa",
        "-b",
        "2048",
        "-m",
        "PEM",
        "-N",
        "",
        "-C",
        "pem",
        "-f",
        &p("legacy")
    ]));
    assert!(make(&[
        "-q",
        "-t",
        "rsa",
        "-b",
        "2048",
        "-m",
        "PEM",
        "-N",
        "passw",
        "-C",
        "pem",
        "-f",
        &p("legacy_enc")
    ]));
    std::fs::remove_file(root.join("id_ecdsa.pub")).unwrap();
    env.ssh
        .write("config", b"Host a\n", Access::Private, Expect::Any)
        .unwrap();
    env.ssh
        .write(
            "known_hosts",
            b"h ssh-ed25519 AAAA\n",
            Access::Private,
            Expect::Any,
        )
        .unwrap();
    env.ssh
        .write("stray.pub", b"x", Access::Public, Expect::Any)
        .unwrap();

    let keys = scan(&env.ssh).unwrap();
    let names: Vec<_> = keys.iter().map(|k| k.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "anyname",
            "id_ecdsa",
            "id_rsa",
            "legacy",
            "legacy_enc",
            "work/id_enc"
        ]
    );
    let by = |name: &str| keys.iter().find(|k| k.name == name).unwrap();

    assert_eq!(
        (by("anyname").encrypted, by("anyname").comment.as_str()),
        (Encrypted::No, "plain")
    );
    assert_eq!(by("work/id_enc").encrypted, Encrypted::Yes);
    assert_eq!(
        (by("id_rsa").bits, by("id_rsa").algorithm.as_str()),
        (Some(2048), "ssh-rsa")
    );
    assert!(!by("id_ecdsa").has_pub);
    assert_eq!(by("id_ecdsa").bits, Some(384));
    assert!(by("id_ecdsa").public_openssh.is_some());

    assert_eq!(by("legacy").encrypted, Encrypted::Unknown);
    assert_eq!(by("legacy_enc").encrypted, Encrypted::Yes);
    assert_eq!(by("legacy").algorithm, "ssh-rsa");
    assert_eq!(by("legacy").bits, Some(2048));
    assert!(by("legacy").fingerprint_sha256.is_some());

    for key in &keys {
        if key.has_pub {
            let fp = keygen_fingerprint(&root.join(format!("{}.pub", key.name))).unwrap();
            assert_eq!(Some(fp), key.fingerprint_sha256, "{}", key.name);
        }
    }
    let fp = keygen_fingerprint(&root.join("id_rsa.pub")).unwrap();
    assert_eq!(
        by("id_rsa").fingerprint_sha256.as_deref(),
        Some(fp.as_str())
    );
}

#[test]
fn rsa_keys_from_ssh_keygen_can_be_reencrypted_in_process() {
    let env = env();
    std::fs::create_dir_all(env.ssh.root()).unwrap();
    let path = env.ssh.path("id_rsa").unwrap();
    let Some(made) = keygen(&[
        "-q",
        "-t",
        "rsa",
        "-b",
        "2048",
        "-N",
        "",
        "-C",
        "rsa",
        "-f",
        path.to_str().unwrap(),
    ]) else {
        return;
    };
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let before = scan(&env.ssh).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].algorithm, "ssh-rsa");
    assert_eq!(before[0].bits, Some(2048));
    let expected = first_two_fields(before[0].public_openssh.as_deref().unwrap());

    let a = pass("alpha");
    let info = change_passphrase(&env.ssh, &env.backups, "id_rsa", None, Some(&a)).unwrap();
    assert_eq!(info.encrypted, Encrypted::Yes);
    assert_eq!(info.fingerprint_sha256, before[0].fingerprint_sha256);
    assert_keygen_reads(&path, "alpha", &expected);

    let info = change_passphrase(&env.ssh, &env.backups, "id_rsa", Some(&a), None).unwrap();
    assert_eq!(info.encrypted, Encrypted::No);
    assert_keygen_reads(&path, "", &expected);
}

#[test]
fn change_passphrase_round_trips_with_ssh_keygen() {
    let env = env();
    let first = generate(&env.ssh, "k", KeyKind::EcdsaP256, "c", None).unwrap();
    let path = env.ssh.path("k").unwrap();
    let original = env.ssh.read("k").unwrap().unwrap();
    let pub_before = env.ssh.read("k.pub").unwrap().unwrap();

    let a = pass("alpha");
    let info = change_passphrase(&env.ssh, &env.backups, "k", None, Some(&a)).unwrap();
    assert_eq!(info.encrypted, Encrypted::Yes);
    assert_eq!(info.fingerprint_sha256, first.fingerprint_sha256);
    assert_eq!(info.comment, "c");
    #[cfg(unix)]
    assert_eq!(mode(&path), 0o600);
    let expected = first_two_fields(first.public_openssh.as_deref().unwrap());
    assert_keygen_reads(&path, "alpha", &expected);

    let b = pass("beta");
    change_passphrase(&env.ssh, &env.backups, "k", Some(&a), Some(&b)).unwrap();
    assert_keygen_reads(&path, "beta", &expected);

    let info = change_passphrase(&env.ssh, &env.backups, "k", Some(&b), None).unwrap();
    assert_eq!(info.encrypted, Encrypted::No);
    assert_keygen_reads(&path, "", &expected);
    assert_eq!(env.ssh.read("k.pub").unwrap().unwrap(), pub_before);

    let saved = env.backups.list("k").unwrap();
    assert_eq!(saved.len(), 3);
    assert_eq!(env.backups.restore(&saved[0]).unwrap(), original.bytes);
}

#[test]
fn change_passphrase_errors_leave_the_key_untouched() {
    let env = env();
    let a = pass("alpha");
    generate(&env.ssh, "enc", KeyKind::Ed25519, "c", Some(&a)).unwrap();
    generate(&env.ssh, "plain", KeyKind::Ed25519, "c", None).unwrap();
    env.ssh
        .write("note", b"hello", Access::Private, Expect::Any)
        .unwrap();
    let before = env.ssh.read("enc").unwrap().unwrap();
    let change = |name: &str, old: Option<&Passphrase>, new: Option<&Passphrase>| {
        change_passphrase(&env.ssh, &env.backups, name, old, new)
    };

    assert!(matches!(
        change("enc", Some(&pass("wrong")), None),
        Err(KeyError::BadPassphrase)
    ));
    assert!(matches!(
        change("enc", None, None),
        Err(KeyError::PassphraseRequired)
    ));
    assert!(matches!(
        change("plain", Some(&a), None),
        Err(KeyError::NotEncrypted)
    ));
    assert!(matches!(
        change("enc", Some(&a), Some(&pass(""))),
        Err(KeyError::EmptyPassphrase)
    ));
    assert!(matches!(
        change("note", None, None),
        Err(KeyError::NotAKey(_))
    ));
    assert!(matches!(
        change("missing", None, None),
        Err(KeyError::NotAKey(_))
    ));
    assert_eq!(env.ssh.read("enc").unwrap().unwrap(), before);
    assert!(env.backups.list_all().unwrap().is_empty());
}

#[test]
fn legacy_pem_keys_cannot_be_modified_in_process() {
    let env = env();
    std::fs::create_dir_all(env.ssh.root()).unwrap();
    let path = env.ssh.path("pem").unwrap();
    if keygen(&[
        "-q",
        "-t",
        "rsa",
        "-b",
        "2048",
        "-m",
        "PEM",
        "-N",
        "",
        "-f",
        path.to_str().unwrap(),
    ])
    .is_none()
    {
        return;
    }
    assert!(matches!(
        change_passphrase(&env.ssh, &env.backups, "pem", None, Some(&pass("x"))),
        Err(KeyError::Unsupported(_))
    ));
    delete(&env.ssh, &env.backups, "pem").unwrap();
    assert!(env.ssh.read("pem").unwrap().is_none());
}

#[test]
fn delete_backs_up_both_halves() {
    let env = env();
    generate(&env.ssh, "k", KeyKind::Ed25519, "c", None).unwrap();
    let private = env.ssh.read("k").unwrap().unwrap();
    let public = env.ssh.read("k.pub").unwrap().unwrap();
    env.ssh
        .write("note", b"hello", Access::Private, Expect::Any)
        .unwrap();
    assert!(matches!(
        delete(&env.ssh, &env.backups, "note"),
        Err(KeyError::NotAKey(_))
    ));
    assert!(env.ssh.read("note").unwrap().is_some());

    delete(&env.ssh, &env.backups, "k").unwrap();
    assert!(env.ssh.read("k").unwrap().is_none() && env.ssh.read("k.pub").unwrap().is_none());
    let restore = |rel: &str| {
        let entries = env.backups.list(rel).unwrap();
        assert_eq!(entries.len(), 1, "{rel}");
        env.backups.restore(&entries[0]).unwrap()
    };
    assert_eq!(restore("k"), private.bytes);
    assert_eq!(restore("k.pub"), public.bytes);
}

#[test]
fn public_key_line_is_normalised_and_rejects_control_characters() {
    let env = env();
    let info = generate(&env.ssh, "k", KeyKind::Ed25519, "c", None).unwrap();
    let line = info.public_openssh.unwrap();

    env.ssh
        .write(
            "k.pub",
            format!("  {line}  \n\n").as_bytes(),
            Access::Public,
            Expect::Any,
        )
        .unwrap();
    assert_eq!(public_key_line(&env.ssh, "k").unwrap(), line);

    let (head, _) = line.rsplit_once(' ').unwrap();
    for evil in ["c\u{1b}[2J", "c\nssh-rsa AAAA", "c\rd", "c\u{7}"] {
        env.ssh
            .write(
                "k.pub",
                format!("{head} {evil}\n").as_bytes(),
                Access::Public,
                Expect::Any,
            )
            .unwrap();
        assert!(public_key_line(&env.ssh, "k").is_err(), "{evil:?}");
    }

    env.ssh.remove("k.pub", Expect::Any).unwrap();
    assert_eq!(public_key_line(&env.ssh, "k").unwrap(), line);
    assert!(matches!(
        public_key_line(&env.ssh, "missing"),
        Err(KeyError::NotAKey(_))
    ));
}

#[test]
fn keygen_argv_is_a_plain_vector() {
    let path = Path::new("/home/u/.ssh/id_rsa");
    assert_eq!(
        keygen_argv(InteractiveKind::Rsa { bits: 4096 }, path, "me@host").unwrap(),
        [
            "ssh-keygen",
            "-t",
            "rsa",
            "-b",
            "4096",
            "-f",
            "/home/u/.ssh/id_rsa",
            "-C",
            "me@host"
        ]
    );
    assert_eq!(
        keygen_argv(InteractiveKind::LegacyPem { bits: 2048 }, path, "").unwrap(),
        [
            "ssh-keygen",
            "-t",
            "rsa",
            "-b",
            "2048",
            "-m",
            "PEM",
            "-f",
            "/home/u/.ssh/id_rsa",
            "-C",
            ""
        ]
    );
    assert_eq!(
        keygen_argv(
            InteractiveKind::Fido {
                ecdsa: false,
                resident: true
            },
            path,
            "c"
        )
        .unwrap(),
        [
            "ssh-keygen",
            "-t",
            "ed25519-sk",
            "-O",
            "resident",
            "-f",
            "/home/u/.ssh/id_rsa",
            "-C",
            "c"
        ]
    );
    assert_eq!(
        keygen_argv(
            InteractiveKind::Fido {
                ecdsa: true,
                resident: false
            },
            path,
            "c"
        )
        .unwrap()[2],
        "ecdsa-sk"
    );
    assert!(keygen_argv(InteractiveKind::Rsa { bits: 512 }, path, "c").is_err());
    assert!(keygen_argv(InteractiveKind::Rsa { bits: 4096 }, path, "a\nb").is_err());
    assert!(
        keygen_argv(
            InteractiveKind::Rsa { bits: 4096 },
            Path::new("-oProxy"),
            "c"
        )
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn key_with_symlinked_pub_is_still_listed() {
    let e = env();
    generate(&e.ssh, "k", KeyKind::Ed25519, "c", None).unwrap();
    let other = e._tmp.path().join("elsewhere.pub");
    std::fs::rename(e.ssh.root().join("k.pub"), &other).unwrap();
    std::os::unix::fs::symlink(&other, e.ssh.root().join("k.pub")).unwrap();
    let keys = scan(&e.ssh).unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].name, "k");
}
