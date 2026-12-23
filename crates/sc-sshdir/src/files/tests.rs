use super::*;

fn dir() -> (tempfile::TempDir, SshDir) {
    let tmp = tempfile::tempdir().unwrap();
    let ssh = SshDir::new(tmp.path().join(".ssh"));
    (tmp, ssh)
}

fn temp_files(ssh: &SshDir) -> Vec<String> {
    ssh.list()
        .unwrap()
        .into_iter()
        .filter(|e| e.path.ends_with(TEMP_SUFFIX))
        .map(|e| e.path)
        .collect()
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn missing_directory_is_empty_and_created_lazily() {
    let (_tmp, ssh) = dir();
    assert!(ssh.list().unwrap().is_empty());
    assert!(ssh.read("config").unwrap().is_none());
    assert!(!ssh.root().exists());
    ssh.write("sub/key", b"x", Access::Private, Expect::Absent)
        .unwrap();
    let state = ssh.read("sub/key").unwrap().unwrap();
    assert_eq!(state.bytes, b"x");
    assert_eq!(state.hash, hash_bytes(b"x"));
    assert!(!state.is_symlink);
    #[cfg(unix)]
    {
        assert_eq!(mode(ssh.root()), 0o700);
        assert_eq!(mode(&ssh.root().join("sub")), 0o700);
        assert_eq!(mode(&ssh.root().join("sub/key")), 0o600);
    }
}

#[cfg(unix)]
#[test]
fn public_files_are_0644() {
    let (_tmp, ssh) = dir();
    ssh.write("id.pub", b"x", Access::Public, Expect::Any)
        .unwrap();
    assert_eq!(mode(&ssh.root().join("id.pub")), 0o644);
}

/// Runs in a child process whose umask is changed by the parent test.
#[cfg(unix)]
#[test]
fn umask_child() {
    let Some(root) = std::env::var_os("SC_UMASK_CHILD_DIR") else {
        return;
    };
    let ssh = SshDir::new(PathBuf::from(root).join(".ssh"));
    ssh.write("priv", b"x", Access::Private, Expect::Absent)
        .unwrap();
    ssh.write("pub", b"x", Access::Public, Expect::Absent)
        .unwrap();
}

#[cfg(unix)]
#[test]
fn permissions_are_exact_for_any_umask() {
    for umask in ["000", "077", "277"] {
        let tmp = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "umask {umask}; exec \"$0\" --exact files::tests::umask_child"
            ))
            .arg(exe)
            .env("SC_UMASK_CHILD_DIR", tmp.path())
            .output()
            .unwrap();
        assert!(status.status.success(), "umask {umask}: {status:?}");
        let root = tmp.path().join(".ssh");
        assert_eq!(mode(&root), 0o700, "umask {umask}");
        assert_eq!(mode(&root.join("priv")), 0o600, "umask {umask}");
        assert_eq!(mode(&root.join("pub")), 0o644, "umask {umask}");
    }
}

#[test]
fn expectations_are_enforced_and_leave_no_temp_files() {
    let (_tmp, ssh) = dir();
    let h1 = ssh
        .write("f", b"one", Access::Private, Expect::Absent)
        .unwrap();
    assert!(matches!(
        ssh.write("f", b"two", Access::Private, Expect::Absent),
        Err(FileError::Changed(_))
    ));
    assert!(matches!(
        ssh.write(
            "f",
            b"two",
            Access::Private,
            Expect::Hash(hash_bytes(b"other"))
        ),
        Err(FileError::Changed(_))
    ));
    assert!(matches!(
        ssh.write("g", b"two", Access::Private, Expect::Hash(h1)),
        Err(FileError::Changed(_))
    ));
    assert_eq!(ssh.read("f").unwrap().unwrap().bytes, b"one");
    assert!(ssh.read("g").unwrap().is_none());
    assert!(temp_files(&ssh).is_empty());
    ssh.write("f", b"two", Access::Private, Expect::Hash(h1))
        .unwrap();
    assert_eq!(ssh.read("f").unwrap().unwrap().bytes, b"two");
}

#[test]
fn remove_checks_expectation() {
    let (_tmp, ssh) = dir();
    let hash = ssh
        .write("f", b"one", Access::Private, Expect::Any)
        .unwrap();
    assert!(matches!(
        ssh.remove("f", Expect::Hash(hash_bytes(b"x"))),
        Err(FileError::Changed(_))
    ));
    assert!(matches!(
        ssh.remove("f", Expect::Absent),
        Err(FileError::Changed(_))
    ));
    assert!(ssh.remove("f", Expect::Hash(hash)).unwrap());
    assert!(!ssh.remove("f", Expect::Any).unwrap());
    assert!(ssh.remove("f", Expect::Absent).is_ok());
}

#[test]
fn concurrent_writers_with_hash_retry_lose_no_update() {
    let (tmp, ssh) = dir();
    ssh.write("n", b"0", Access::Private, Expect::Absent)
        .unwrap();
    let lock_file = tmp.path().join("data/lock");
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..10 {
                    let _guard = lock(&lock_file).unwrap();
                    let state = ssh.read("n").unwrap().unwrap();
                    let n: u32 = String::from_utf8(state.bytes).unwrap().parse().unwrap();
                    let next = (n + 1).to_string();
                    ssh.write(
                        "n",
                        next.as_bytes(),
                        Access::Private,
                        Expect::Hash(state.hash),
                    )
                    .unwrap();
                }
            });
        }
    });
    assert_eq!(ssh.read("n").unwrap().unwrap().bytes, b"40");
}

#[test]
fn lock_excludes_other_holders_until_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lock");
    let guard = lock(&path).unwrap();
    let other = File::options().write(true).open(&path).unwrap();
    assert!(other.try_lock().is_err());
    drop(guard);
    assert!(other.try_lock().is_ok());
}

#[test]
fn rejects_paths_outside_the_directory() {
    let (_tmp, ssh) = dir();
    for bad in [
        "",
        "/etc/passwd",
        "../x",
        "a/../b",
        "a//b",
        "a/",
        "./a",
        "a\\b",
        "c:x",
    ] {
        assert!(
            matches!(ssh.read(bad), Err(FileError::InvalidPath(_))),
            "{bad:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn symlinked_config_is_resolved_and_the_target_written() {
    let (tmp, ssh) = dir();
    let dotfiles = tmp.path().join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    fs::write(dotfiles.join("config"), b"Host a\n").unwrap();
    fs::create_dir_all(ssh.root()).unwrap();
    std::os::unix::fs::symlink(dotfiles.join("config"), ssh.root().join("config")).unwrap();

    let state = ssh.read("config").unwrap().unwrap();
    assert!(state.is_symlink && ssh.is_symlink("config").unwrap());
    ssh.write(
        "config",
        b"Host b\n",
        Access::Private,
        Expect::Hash(state.hash),
    )
    .unwrap();
    assert!(
        fs::symlink_metadata(ssh.root().join("config"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(dotfiles.join("config")).unwrap(), b"Host b\n");
    assert!(temp_files(&ssh).is_empty());
    assert!(fs::read_dir(&dotfiles).unwrap().count() == 1);

    assert!(ssh.remove("config", Expect::Any).unwrap());
    assert!(fs::symlink_metadata(ssh.root().join("config")).is_err());
    assert_eq!(fs::read(dotfiles.join("config")).unwrap(), b"Host b\n");
}

#[cfg(unix)]
#[test]
fn dangling_config_symlink_creates_the_target() {
    let (tmp, ssh) = dir();
    fs::create_dir_all(ssh.root()).unwrap();
    let target = tmp.path().join("target");
    std::os::unix::fs::symlink(&target, ssh.root().join("config")).unwrap();
    assert!(ssh.read("config").unwrap().is_none());
    ssh.write("config", b"x", Access::Private, Expect::Absent)
        .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"x");
}

#[cfg(unix)]
#[test]
fn other_symlinks_are_never_followed() {
    let (tmp, ssh) = dir();
    fs::create_dir_all(ssh.root()).unwrap();
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret"), b"s").unwrap();
    std::os::unix::fs::symlink(&outside, ssh.root().join("dir")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret"), ssh.root().join("id")).unwrap();
    for rel in ["id", "dir/secret"] {
        assert!(matches!(ssh.read(rel), Err(FileError::Symlink(_))), "{rel}");
        assert!(matches!(
            ssh.write(rel, b"x", Access::Private, Expect::Any),
            Err(FileError::Symlink(_))
        ));
    }
    assert_eq!(fs::read(outside.join("secret")).unwrap(), b"s");
    let kinds: Vec<_> = ssh
        .list()
        .unwrap()
        .into_iter()
        .map(|e| (e.path, e.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("dir".to_owned(), EntryKind::Symlink),
            ("id".to_owned(), EntryKind::Symlink)
        ]
    );
}

#[test]
fn list_reports_kinds_sizes_and_sorted_paths() {
    let (_tmp, ssh) = dir();
    ssh.write("b", b"123", Access::Private, Expect::Any)
        .unwrap();
    ssh.write("a/c", b"1", Access::Private, Expect::Any)
        .unwrap();
    let list = ssh.list().unwrap();
    let got: Vec<_> = list
        .iter()
        .map(|e| (e.path.as_str(), e.kind, e.size, e.unreadable))
        .collect();
    assert_eq!(
        got,
        [
            ("a", EntryKind::Dir, 0, false),
            ("a/c", EntryKind::File, 1, false),
            ("b", EntryKind::File, 3, false)
        ]
    );
}

#[cfg(unix)]
#[test]
fn unreadable_directories_are_marked() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, ssh) = dir();
    ssh.write("locked/f", b"1", Access::Private, Expect::Any)
        .unwrap();
    let locked = ssh.root().join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let readable_anyway = fs::read_dir(&locked).is_ok();
    let list = ssh.list().unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    if !readable_anyway {
        assert_eq!(list.len(), 1);
        assert!(list[0].unreadable && list[0].kind == EntryKind::Dir);
    }
}

#[test]
fn stale_temp_files_are_removed_but_fresh_ones_kept() {
    let (_tmp, ssh) = dir();
    ssh.write("f", b"x", Access::Private, Expect::Any).unwrap();
    let stale = ssh.root().join(format!("f.1.2.3{TEMP_SUFFIX}"));
    let fresh = ssh.root().join(format!("f.1.2.4{TEMP_SUFFIX}"));
    fs::write(&stale, b"partial").unwrap();
    fs::write(&fresh, b"partial").unwrap();
    let old = SystemTime::now() - Duration::from_secs(7200);
    File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(ssh.remove_stale_temp(Duration::from_secs(3600)).unwrap(), 1);
    assert!(!stale.exists() && fresh.exists());
    assert!(ssh.root().join("f").exists());
}

#[test]
fn backups_round_trip_prune_and_purge() {
    let tmp = tempfile::tempdir().unwrap();
    let backups = Backups::new(tmp.path().join("data/backups"));
    assert!(backups.list_all().unwrap().is_empty());
    let first = backups
        .save("sub/id_ed25519", b"one", "passphrase change")
        .unwrap();
    let second = backups.save("sub/id_ed25519", b"two", "delete").unwrap();
    backups.save(".hidden", b"h", "x").unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(first.reason, "passphrase-change");

    let list = backups.list("sub/id_ed25519").unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0], first);
    assert_eq!(backups.restore(&list[1]).unwrap(), b"two");
    assert_eq!(backups.list(".hidden").unwrap().len(), 1);

    #[cfg(unix)]
    {
        let folder = tmp.path().join("data/backups/sub%2Fid_ed25519");
        assert_eq!(mode(&tmp.path().join("data/backups")), 0o700);
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join(&first.id)), 0o600);
    }

    assert_eq!(backups.prune(Duration::from_secs(3600)).unwrap(), 0);
    assert_eq!(backups.purge("sub/id_ed25519").unwrap(), 2);
    assert_eq!(backups.list_all().unwrap().len(), 1);
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(backups.prune(Duration::from_millis(1)).unwrap(), 1);
    assert!(backups.list_all().unwrap().is_empty());
}

#[test]
fn backup_restore_rejects_forged_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let backups = Backups::new(tmp.path().join("b"));
    let mut entry = backups.save("f", b"x", "r").unwrap();
    entry.id = "../../etc/passwd".to_owned();
    assert!(matches!(
        backups.restore(&entry),
        Err(FileError::InvalidPath(_))
    ));
}

#[test]
fn diff_shows_changed_lines() {
    let diff = diff_text("a\nb\nc\n", "a\nB\nc\n");
    assert!(diff.contains("--- current") && diff.contains("+++ new"));
    assert!(diff.contains("-b\n") && diff.contains("+B\n"));
    assert!(diff_text("x\n", "x\n").is_empty());
}

#[test]
fn backup_folders_with_absurd_timestamps_do_not_panic() {
    let tmp = tempfile::tempdir().unwrap();
    let backups = Backups::new(tmp.path().join("b"));
    backups.save("config", b"x", "t").unwrap();
    let folder = tmp.path().join("b/config");
    for name in [
        "18446744073709551615.000000000-x.bak",
        "18446744073709551615.999999999-x.bak",
        "1.4294967295-x.bak",
    ] {
        fs::write(folder.join(name), b"y").unwrap();
    }
    let all = backups.list_all().unwrap();
    assert!(all.iter().any(|e| e.size == 1 && e.reason == "t"));
    backups.prune(Duration::from_secs(1)).unwrap();
}
