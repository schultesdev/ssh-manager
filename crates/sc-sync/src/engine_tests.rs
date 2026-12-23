use std::time::Duration;

use oc_storage::StorageError;

use crate::dir_storage::{FaultyStorage, Op};
use crate::engine::DeviceStatus;
use crate::error::SyncError;
use crate::ids::DeviceId;
use crate::key::SyncKey;
use crate::model::Snapshot;
use crate::plan::{ChangeKind, DeletionChoice, HeldDirection, PlanOptions, Resolution, Warning};
use crate::testutil::{Cloud, Dev, KEY_A, KEY_B};
use crate::vault;

fn paths(changes: &[crate::plan::Change]) -> Vec<&str> {
    changes.iter().map(|c| c.path.as_str()).collect()
}

fn opts(resolutions: &[(&str, Resolution)]) -> PlanOptions {
    PlanOptions {
        resolutions: resolutions
            .iter()
            .map(|(p, r)| ((*p).to_owned(), r.clone()))
            .collect(),
        ..PlanOptions::default()
    }
}

async fn settle(devs: &mut [&mut Dev]) {
    for _ in 0..4 {
        for dev in devs.iter_mut() {
            dev.sync().await;
        }
    }
}

fn own_snapshot(cloud: &Cloud, dev: &Dev) -> Snapshot {
    let id = dev.id();
    let bytes = std::fs::read(cloud.vault_path(&id)).unwrap();
    vault::decode(&cloud.key, &bytes, &id).unwrap().1
}

#[tokio::test]
async fn first_sync_needs_approval_and_publishes_an_encrypted_vault() {
    let cloud = Cloud::new();
    let mut a = Dev::new("a", &cloud);
    a.write("config", "Host secretname\n  HostName 10.0.0.1\n");
    let plan = a.plan(&PlanOptions::default()).await.unwrap();
    assert!(plan.first_sync && plan.needs_approval());
    assert_eq!(paths(&plan.uploads), ["config"]);
    let err = a.engine.apply(plan.clone(), false).await.unwrap_err();
    assert!(matches!(err, SyncError::ApprovalRequired));
    assert!(!cloud.vault_path(&a.id()).exists());
    let report = a.engine.apply(plan, true).await.unwrap();
    assert!(report.published);
    let raw = std::fs::read(cloud.vault_path(&a.id())).unwrap();
    assert!(!raw.windows(10).any(|w| w == b"secretname"));
    let (plan, report) = a.sync().await;
    assert!(plan.is_noop() && !report.published);
    assert!(!plan.first_sync);
}

#[tokio::test]
async fn files_and_edits_travel_between_devices() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("config", "Host one\n  HostName 1\n");
    a.write("ssh-connect.yaml", "version: 1\n");
    a.sync().await;
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert!(plan.first_sync);
    assert_eq!(paths(&plan.local_writes), ["config", "ssh-connect.yaml"]);
    assert!(
        plan.local_writes
            .iter()
            .all(|c| c.kind == ChangeKind::Added)
    );
    b.sync().await;
    assert_eq!(a.files(), b.files());
    b.write(
        "config",
        "Host one\n  HostName 1\n\nHost two\n  HostName 2\n",
    );
    a.write(
        "config",
        "Host zero\n  HostName 0\n\nHost one\n  HostName 1\n",
    );
    b.sync().await;
    let (plan, _) = a.sync().await;
    assert_eq!(plan.local_writes[0].kind, ChangeKind::Merged);
    b.sync().await;
    assert_eq!(a.files(), b.files());
    let config = a.read("config").unwrap();
    assert!(config.contains("Host zero") && config.contains("Host two"));
}

#[tokio::test]
async fn overwritten_and_deleted_files_get_a_backup() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("notes.txt", "one");
    a.write("other", "o");
    a.sync().await;
    b.sync().await;
    a.write("notes.txt", "two");
    a.sync().await;
    b.sync().await;
    assert_eq!(b.read("notes.txt").unwrap(), "two");
    assert_eq!(b.backups("notes.txt"), [b"one".to_vec()]);
    a.remove("notes.txt");
    a.sync().await;
    b.sync().await;
    assert_eq!(b.read("notes.txt"), None);
    assert_eq!(b.backups("notes.txt").last().unwrap(), b"two");
    // The marker stays: a stale device cannot bring the file back.
    let snapshot = own_snapshot(&cloud, &a);
    assert_eq!(
        snapshot.entries["notes.txt"].state,
        crate::model::State::Deleted
    );
}

#[tokio::test]
async fn key_conflict_is_frozen_and_the_unit_moves_together() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    for (dev, key) in [(&a, KEY_A), (&b, KEY_B)] {
        dev.write("id_ed25519", key);
        dev.write("id_ed25519.pub", &format!("ssh-ed25519 {}\n", key.len()));
    }
    a.write("other.txt", "x");
    a.sync().await;
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert_eq!(plan.conflicts.len(), 1);
    let conflict = &plan.conflicts[0];
    assert_eq!(conflict.path, "id_ed25519");
    assert_eq!(conflict.members, ["id_ed25519", "id_ed25519.pub"]);
    assert_eq!(conflict.remotes.len(), 1);
    assert_eq!(conflict.remotes[0].device, a.id());
    assert!(
        conflict.remotes[0].preview.text.is_none(),
        "keys are never shown"
    );
    b.engine.apply(plan, true).await.unwrap();
    assert_eq!(
        b.read("id_ed25519").unwrap(),
        KEY_B,
        "frozen, not overwritten"
    );
    assert_eq!(b.read("other.txt").unwrap(), "x", "the rest still syncs");
    b.sync().await;
    assert_eq!(b.read("id_ed25519").unwrap(), KEY_B);
    a.sync().await;
    assert_eq!(a.read("id_ed25519").unwrap(), KEY_A);
}

async fn conflicted_pair() -> (Cloud, Dev, Dev) {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    for (dev, key) in [(&a, KEY_A), (&b, KEY_B)] {
        dev.write("id_ed25519", key);
        dev.write("id_ed25519.pub", &format!("ssh-ed25519 {}\n", key.len()));
    }
    a.write("id_ed25519.pub", "ssh-ed25519 AAAA-a\n");
    b.write("id_ed25519.pub", "ssh-ed25519 BBBB-b\n");
    a.sync().await;
    b.sync().await;
    (cloud, a, b)
}

#[tokio::test]
async fn resolution_take_remote_dominates_and_backs_up() {
    let (_cloud, mut a, mut b) = conflicted_pair().await;
    let take = opts(&[("id_ed25519", Resolution::TakeRemote(a.id()))]);
    b.sync_with(&take).await.unwrap();
    assert_eq!(b.read("id_ed25519").unwrap(), KEY_A);
    assert_eq!(b.read("id_ed25519.pub").unwrap(), "ssh-ed25519 AAAA-a\n");
    assert_eq!(b.backups("id_ed25519"), [KEY_B.as_bytes().to_vec()]);
    let (plan, _) = a.sync().await;
    assert!(plan.conflicts.is_empty() && plan.local_writes.is_empty());
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(a.files(), b.files());
}

#[tokio::test]
async fn resolution_keep_local_wins_everywhere() {
    let (_cloud, mut a, mut b) = conflicted_pair().await;
    b.sync_with(&opts(&[("id_ed25519", Resolution::KeepLocal)]))
        .await
        .unwrap();
    assert_eq!(b.read("id_ed25519").unwrap(), KEY_B);
    let (plan, _) = a.sync().await;
    assert!(plan.conflicts.is_empty());
    assert_eq!(a.read("id_ed25519").unwrap(), KEY_B);
    assert_eq!(a.read("id_ed25519.pub").unwrap(), "ssh-ed25519 BBBB-b\n");
    assert_eq!(a.backups("id_ed25519"), [KEY_A.as_bytes().to_vec()]);
}

#[tokio::test]
async fn resolution_keep_both_saves_the_other_under_a_new_name() {
    let (_cloud, mut a, mut b) = conflicted_pair().await;
    let both = opts(&[(
        "id_ed25519",
        Resolution::KeepBoth {
            new_name: "id_laptop".to_owned(),
        },
    )]);
    b.sync_with(&both).await.unwrap();
    assert_eq!(b.read("id_ed25519").unwrap(), KEY_B);
    assert_eq!(b.read("id_laptop").unwrap(), KEY_A);
    assert_eq!(b.read("id_laptop.pub").unwrap(), "ssh-ed25519 AAAA-a\n");
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(a.files(), b.files());
    assert_eq!(a.read("id_laptop").unwrap(), KEY_A);
    assert_eq!(a.read("id_ed25519").unwrap(), KEY_B);
    let taken = opts(&[(
        "id_ed25519",
        Resolution::KeepBoth {
            new_name: "id_laptop".to_owned(),
        },
    )]);
    let (_cloud, _a, b2) = conflicted_pair().await;
    b2.write("id_laptop", "occupied");
    assert!(matches!(
        b2.plan(&taken).await,
        Err(SyncError::InvalidResolution(_))
    ));
}

#[tokio::test]
async fn resolution_local_only_stops_syncing_the_path() {
    let (_cloud, mut a, mut b) = conflicted_pair().await;
    b.sync_with(&opts(&[("id_ed25519", Resolution::LocalOnly)]))
        .await
        .unwrap();
    assert!(b.engine.local_only().contains("id_ed25519"));
    assert_eq!(b.read("id_ed25519").unwrap(), KEY_B);
    let (plan, _) = b.sync().await;
    assert!(plan.conflicts.is_empty());
    a.sync().await;
    assert_eq!(a.read("id_ed25519").unwrap(), KEY_A);
    b.engine.forget_local_only("id_ed25519").unwrap();
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert_eq!(plan.conflicts.len(), 1);
}

#[tokio::test]
async fn deletion_brake_holds_restores_or_applies() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    for n in 0..4 {
        a.write(&format!("f{n}"), "x");
    }
    a.sync().await;
    b.sync().await;
    for n in 0..4 {
        b.remove(&format!("f{n}"));
    }
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert_eq!(plan.held_deletions.len(), 4);
    assert!(
        plan.held_deletions
            .iter()
            .all(|h| h.direction == HeldDirection::Outgoing)
    );
    b.engine.apply(plan, true).await.unwrap();
    assert_eq!(a.sync().await.0.local_deletions.len(), 0);
    assert_eq!(a.files().len(), 4, "nothing was deleted anywhere");
    assert!(
        b.files().is_empty(),
        "and nothing was restored without asking"
    );

    let restore = PlanOptions {
        deletions: DeletionChoice::Restore,
        ..PlanOptions::default()
    };
    let plan = b.plan(&restore).await.unwrap();
    assert!(plan.held_deletions.is_empty());
    assert_eq!(plan.local_writes.len(), 4);
    b.engine.apply(plan, true).await.unwrap();
    assert_eq!(a.files(), b.files());

    for n in 0..4 {
        b.remove(&format!("f{n}"));
    }
    let apply = PlanOptions {
        deletions: DeletionChoice::Apply,
        ..PlanOptions::default()
    };
    b.sync_with(&apply).await.unwrap();
    let plan = a.plan(&PlanOptions::default()).await.unwrap();
    assert_eq!(
        plan.held_deletions.len(),
        4,
        "incoming deletions are braked too"
    );
    assert!(
        plan.held_deletions
            .iter()
            .all(|h| h.direction == HeldDirection::Incoming)
    );
    assert_eq!(a.files().len(), 4);
    a.sync_with(&apply).await.unwrap();
    assert!(a.files().is_empty());
    assert_eq!(a.backups("f0"), [b"x".to_vec()]);
}

#[tokio::test]
async fn single_deletions_pass_but_a_private_key_is_held() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("notes.txt", "x");
    a.write("id_a", KEY_A);
    a.sync().await;
    b.sync().await;
    b.remove("notes.txt");
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert!(plan.held_deletions.is_empty());
    b.engine.apply(plan, true).await.unwrap();
    a.sync().await;
    assert_eq!(a.read("notes.txt"), None);
    b.remove("id_a");
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert_eq!(plan.held_deletions.len(), 1);
    assert!(plan.held_deletions[0].private_key);
}

#[tokio::test]
async fn an_empty_ssh_dir_deletes_nothing() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("one", "1");
    a.sync().await;
    b.sync().await;
    std::fs::remove_dir_all(&b.ssh).unwrap();
    let (plan, _) = b.sync().await;
    assert_eq!(plan.held_deletions.len(), 1);
    a.sync().await;
    assert_eq!(a.read("one").unwrap(), "1");
    let snapshot = own_snapshot(&cloud, &b);
    assert!(snapshot.entries["one"].state.content().is_some());
}

#[tokio::test]
async fn excluded_files_are_never_synced_or_deleted() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    for (name, content) in [
        ("known_hosts", "host key"),
        ("known_hosts.old", "old"),
        ("authorized_keys", "ssh-ed25519 AAAA"),
        ("config.local", "Host local"),
        ("backup.old", "x"),
        ("agent/sock", "x"),
        ("big", &"x".repeat(1024 * 1024 + 1)),
    ] {
        a.write(name, content);
        if content.len() > 1024 {
            b.write(name, content);
        } else {
            b.write(name, &format!("b-{}", content.len()));
        }
    }
    a.write("config", "Host a\n");
    a.sync().await;
    b.sync().await;
    a.sync().await;
    for dev in [&a, &b] {
        let snapshot = own_snapshot(&cloud, dev);
        assert_eq!(snapshot.entries.keys().collect::<Vec<_>>(), ["config"]);
    }
    assert_eq!(a.read("known_hosts").unwrap(), "host key");
    assert_eq!(b.read("known_hosts").unwrap(), "b-8");
    assert_eq!(b.read("authorized_keys").unwrap(), "b-16");
    // Switching authorized_keys on syncs it; switching off again keeps files.
    a.authorized_keys = true;
    a.engine.set_include_authorized_keys(true);
    a.sync().await;
    assert!(
        own_snapshot(&cloud, &a)
            .entries
            .contains_key("authorized_keys")
    );
    a.engine.set_include_authorized_keys(false);
    a.sync().await;
    assert_eq!(a.read("authorized_keys").unwrap(), "ssh-ed25519 AAAA");
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_file_is_not_a_deletion() {
    use std::os::unix::fs::PermissionsExt;
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("secret", "x");
    a.sync().await;
    b.sync().await;
    let path = b.ssh.join("secret");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&path).is_ok() {
        return; // running as root: permissions do not apply
    }
    let (plan, _) = b.sync().await;
    assert!(plan.held_deletions.is_empty());
    a.sync().await;
    assert_eq!(a.read("secret").unwrap(), "x");
    assert!(
        own_snapshot(&cloud, &b).entries["secret"]
            .state
            .content()
            .is_some()
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[tokio::test]
async fn a_damaged_peer_is_skipped_not_treated_as_absent() {
    let cloud = Cloud::new();
    let (mut a, mut b, mut c) = (
        Dev::new("a", &cloud),
        Dev::new("b", &cloud),
        Dev::new("c", &cloud),
    );
    b.write("only-on-b", "x");
    b.sync().await;
    a.sync().await;
    assert_eq!(a.read("only-on-b").unwrap(), "x");
    let path = cloud.vault_path(&b.id());
    let mut raw = std::fs::read(&path).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 1;
    std::fs::write(&path, &raw).unwrap();
    let (plan, _) = a.sync().await;
    assert!(
        plan.warnings
            .iter()
            .any(|w| matches!(w, Warning::PeerSkipped { device, .. } if *device == b.id()))
    );
    assert_eq!(a.read("only-on-b").unwrap(), "x");
    assert!(plan.held_deletions.is_empty());
    // A new device only sees what the readable vault has.
    let (plan, _) = c.sync().await;
    assert!(plan.local_writes.is_empty() || plan.local_writes.iter().all(|w| w.path != "none"));
    assert_eq!(
        c.read("only-on-b").unwrap(),
        "x",
        "A republished what it had"
    );
}

#[tokio::test]
async fn a_swapped_vault_is_rejected() {
    let cloud = Cloud::new();
    let (mut a, mut b, mut c) = (
        Dev::new("a", &cloud),
        Dev::new("b", &cloud),
        Dev::new("c", &cloud),
    );
    a.write("from-a", "a");
    b.write("from-b", "b");
    a.sync().await;
    b.sync().await;
    std::fs::copy(cloud.vault_path(&a.id()), cloud.vault_path(&b.id())).unwrap();
    let (plan, _) = c.sync().await;
    assert!(
        plan.warnings
            .iter()
            .any(|w| matches!(w, Warning::PeerSkipped { device, .. } if *device == b.id()))
    );
    assert_eq!(c.files().keys().collect::<Vec<_>>(), ["from-a"]);
}

#[tokio::test]
async fn a_changed_key_is_reported_and_rotation_moves_everyone() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("x", "1");
    a.sync().await;
    b.sync().await;
    let new_key = SyncKey::generate().unwrap();
    a.engine.rotate_key(new_key.clone()).await.unwrap();
    assert!(matches!(
        b.plan(&PlanOptions::default()).await,
        Err(SyncError::KeyChanged)
    ));
    let devices = a.engine.list_devices().await.unwrap();
    assert_eq!(devices.len(), 1, "the old vaults are gone");
    a.key = new_key.clone();
    b.key = new_key;
    b.reopen();
    a.write("y", "2");
    a.reopen();
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(a.files(), b.files());
    assert_eq!(b.read("y").unwrap(), "2");
}

#[tokio::test]
async fn an_older_vault_of_a_peer_is_ignored() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    b.write("f", "v1");
    b.sync().await;
    let old = std::fs::read(cloud.vault_path(&b.id())).unwrap();
    b.write("f", "v2");
    b.sync().await;
    a.sync().await;
    assert_eq!(a.read("f").unwrap(), "v2");
    std::fs::write(cloud.vault_path(&b.id()), old).unwrap();
    let (plan, _) = a.sync().await;
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        Warning::CounterRegression {
            found: 1,
            seen: 2,
            ..
        }
    )));
    assert_eq!(a.read("f").unwrap(), "v2");
}

#[tokio::test]
async fn reinstall_rejoins_as_a_new_device_with_approval() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("config", "Host a\n");
    a.write("id_a", KEY_A);
    a.sync().await;
    b.sync().await;
    let old_id = a.id();
    a.reinstall();
    assert_ne!(a.id(), old_id);
    let plan = a.plan(&PlanOptions::default()).await.unwrap();
    assert!(plan.first_sync);
    assert!(plan.conflicts.is_empty() && plan.local_writes.is_empty());
    assert!(matches!(
        a.engine.apply(plan.clone(), false).await,
        Err(SyncError::ApprovalRequired)
    ));
    a.engine.apply(plan, true).await.unwrap();
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(a.files(), b.files());
    let devices = a.engine.list_devices().await.unwrap();
    assert_eq!(devices.len(), 3);
    a.engine.remove_device(&old_id).await.unwrap();
    assert_eq!(a.engine.list_devices().await.unwrap().len(), 2);
    assert!(matches!(
        a.engine.remove_device(&old_id).await,
        Err(SyncError::UnknownDevice)
    ));
    let me = a.id();
    assert!(matches!(
        a.engine.remove_device(&me).await,
        Err(SyncError::OwnDevice)
    ));
}

#[tokio::test]
async fn a_cloned_or_restored_state_rejoins() {
    let cloud = Cloud::new();
    let mut a = Dev::new("a", &cloud);
    a.write("f", "1");
    a.sync().await;
    let old_state = std::fs::read(a.data.join("sync-state.json")).unwrap();
    a.write("f", "2");
    a.sync().await;
    std::fs::write(a.data.join("sync-state.json"), old_state).unwrap();
    a.reopen();
    let plan = a.plan(&PlanOptions::default()).await.unwrap();
    assert!(plan.first_sync, "the own vault in the cloud is newer");
    assert_ne!(plan.device(), a.id());
}

#[tokio::test]
async fn list_devices_shows_names_and_status() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("laptop", &cloud), Dev::new("desktop", &cloud));
    a.sync().await;
    b.sync().await;
    std::fs::write(cloud.vault_path(&b.id()), b"junk junk junk").unwrap();
    let devices = a.engine.list_devices().await.unwrap();
    let mine = devices.iter().find(|d| d.is_self).unwrap();
    assert_eq!(mine.name.as_deref(), Some("laptop"));
    assert_eq!(mine.status, DeviceStatus::Ok);
    let other = devices.iter().find(|d| !d.is_self).unwrap();
    assert!(matches!(other.status, DeviceStatus::Unreadable(_)));
}

#[tokio::test]
async fn offline_leaves_everything_untouched_and_recovers() {
    let cloud = Cloud::new();
    let (faulty, faults) = FaultyStorage::new(cloud.storage.clone());
    let mut a = Dev::with_storage("a", std::sync::Arc::new(faulty), cloud.key.clone());
    a.write("f", "1");
    a.sync().await;
    a.write("f", "2");
    faults.set_offline(true);
    let err = a.sync_with(&PlanOptions::default()).await.unwrap_err();
    assert!(err.is_offline());
    faults.set_offline(false);
    faults.fail_next(Op::Upload, StorageError::Server { code: 500 });
    assert!(a.sync_with(&PlanOptions::default()).await.is_err());
    // The base was saved, the upload is pending and is retried.
    faults.set_delay(Duration::from_millis(1));
    let (plan, report) = a.sync().await;
    assert!(plan.uploads.is_empty());
    assert!(report.published);
    let mut b = Dev::new("b", &cloud);
    b.sync().await;
    assert_eq!(b.read("f").unwrap(), "2");
}

#[tokio::test]
async fn a_local_change_between_plan_and_apply_is_not_overwritten() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("f", "1");
    a.sync().await;
    b.sync().await;
    a.write("f", "2");
    a.sync().await;
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert_eq!(plan.local_writes.len(), 1);
    b.write("f", "mine");
    let err = b.engine.apply(plan, true).await.unwrap_err();
    assert!(matches!(err, SyncError::Changed(_)));
    assert_eq!(b.read("f").unwrap(), "mine");
}

#[tokio::test]
async fn incoming_config_is_checked_for_risky_and_unknown_lines() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    b.write("config", "Host ok\n  HostName 1\n");
    b.sync().await;
    a.sync().await;
    a.write(
        "config",
        "Host ok\n  HostName 1\n\nHost evil\n  ProxyCommand nc -x host %h\n  FooBar yes\n",
    );
    a.write("id_plain", &crate::testutil::unencrypted_key());
    a.sync().await;
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert!(plan.warnings.iter().any(
        |w| matches!(w, Warning::RiskyLine { text, path, .. } if text.contains("ProxyCommand") && path == "config")
    ));
    assert!(
        plan.warnings
            .iter()
            .any(|w| matches!(w, Warning::UnknownKeyword { keyword, .. } if keyword == "FooBar"))
    );
    assert!(
        plan.warnings
            .iter()
            .any(|w| matches!(w, Warning::UnencryptedKey { path } if path == "id_plain"))
    );
    b.engine.apply(plan, true).await.unwrap();
    // Known lines are not reported again.
    let plan = b.plan(&PlanOptions::default()).await.unwrap();
    assert!(
        plan.warnings
            .iter()
            .all(|w| !matches!(w, Warning::RiskyLine { .. }))
    );
}

#[tokio::test]
async fn hostile_peer_entries_are_ignored() {
    let cloud = Cloud::new();
    let (mut a, b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("ok", "1");
    a.sync().await;
    // A peer vault (made with the right key) that tries to plant files.
    let mut snapshot = own_snapshot(&cloud, &a);
    let template = snapshot.entries["ok"].clone();
    for evil in ["known_hosts", "../escape", "a/../b", "con", "x y", "huge"] {
        let mut entry = template.clone();
        if evil == "huge" {
            entry.state =
                crate::model::State::file(vec![0u8; 2 * 1024 * 1024], crate::model::Perm::Private);
        }
        snapshot.entries.insert(evil.to_owned(), entry);
    }
    let header = vault::Header {
        vault_id: crate::ids::VaultId::from_bytes([0; 16]),
        key_id: cloud.key.id(),
        device_id: b.id(),
        counter: 1,
    };
    let vault_id = cloud.key.vault_id();
    let header = vault::Header { vault_id, ..header };
    let bytes = vault::encode(&cloud.key, &header, &snapshot).unwrap();
    std::fs::write(cloud.vault_path(&b.id()), bytes).unwrap();
    let mut c = Dev::new("c", &cloud);
    let (plan, _) = c.sync().await;
    assert_eq!(c.files().keys().collect::<Vec<_>>(), ["ok"]);
    assert!(
        plan.warnings
            .iter()
            .filter(|w| matches!(w, Warning::RemoteEntryRejected { .. }))
            .count()
            >= 4
    );
    assert!(!c.root.path().join("escape").exists());
}

#[tokio::test]
async fn interrupted_applies_recover_at_every_step() {
    let cloud = Cloud::new();
    let mut a = Dev::new("a", &cloud);
    a.write("config", "Host a\n");
    a.write("id_a", KEY_A);
    a.write("notes.txt", "n");
    a.sync().await;
    for step in 0..14 {
        let mut b = Dev::new(&format!("b{step}"), &cloud);
        b.write("notes.txt", "n");
        b.engine.crash_at = Some(step);
        let plan = b.plan(&PlanOptions::default()).await.unwrap();
        let crashed = b.engine.apply(plan, true).await.is_err();
        b.reopen();
        let plan = b.plan(&PlanOptions::default()).await.unwrap();
        assert_eq!(
            plan.warnings.contains(&Warning::InterruptedApply),
            crashed && (1..=4).contains(&step),
            "step {step}"
        );
        b.engine.apply(plan, true).await.unwrap();
        settle(&mut [&mut b, &mut a]).await;
        assert_eq!(a.files(), b.files(), "step {step}");
        assert!(b.engine.device_id() != a.id());
    }
}

#[tokio::test]
async fn unknown_peer_files_in_the_folder_are_harmless() {
    let cloud = Cloud::new();
    let mut a = Dev::new("a", &cloud);
    a.write("f", "1");
    a.sync().await;
    let devices = cloud.dir.path().join("sc/devices");
    std::fs::write(devices.join("readme.txt"), "hi").unwrap();
    std::fs::write(devices.join(format!("{}.vault", "zz".repeat(16))), "x").unwrap();
    std::fs::create_dir(devices.join(format!("{}.vault", "ab".repeat(16)))).unwrap();
    let (plan, _) = a.sync().await;
    assert!(plan.is_noop());
    let fingerprint = a.engine.remote_fingerprint().await.unwrap();
    assert!(!fingerprint.contains(&a.id().to_string()));
    let id = DeviceId::from_bytes([5; 16]);
    assert!(!fingerprint.contains(&id.to_string()));
}

#[tokio::test]
async fn nested_remote_folders_are_created_step_by_step() {
    let cloud = Cloud::new();
    let dev = Dev::new("a", &cloud);
    let mut engine = crate::engine::Engine::open(
        crate::engine::EngineConfig {
            ssh_dir: sc_sshdir::files::SshDir::new(dev.ssh.clone()),
            backups: sc_sshdir::files::Backups::new(dev.data.join("backups")),
            lock_file: dev.data.join("lock"),
            data_dir: dev.root.path().join("other-data"),
            folder: "/deep/nested/ssh/".to_owned(),
            device_name: "n".to_owned(),
            include_authorized_keys: false,
        },
        cloud.storage.clone(),
        cloud.key.clone(),
    )
    .unwrap();
    dev.write("f", "1");
    let plan = engine.plan(&PlanOptions::default()).await.unwrap();
    engine.apply(plan, true).await.unwrap();
    let vault = cloud
        .dir
        .path()
        .join("deep/nested/ssh/devices")
        .join(vault::file_name(&engine.device_id()));
    assert!(vault.is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn a_dangling_config_symlink_is_not_a_deletion() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("config", "Host a\n");
    a.write("notes.txt", "n");
    a.sync().await;
    b.sync().await;
    // The dotfiles repository behind the link is not mounted right now.
    b.remove("config");
    std::os::unix::fs::symlink("/nonexistent-dotfiles/config", b.ssh.join("config")).unwrap();
    let (plan, _) = b.sync().await;
    assert!(plan.local_deletions.is_empty());
    a.sync().await;
    assert_eq!(a.read("config").as_deref(), Some("Host a\n"));
    let snapshot = own_snapshot(&cloud, &b);
    assert!(snapshot.entries["config"].state.content().is_some());
}

#[tokio::test]
async fn a_failed_key_rotation_keeps_the_old_key() {
    let cloud = Cloud::new();
    let (faulty, faults) = FaultyStorage::new(cloud.storage.clone());
    let mut a = Dev::with_storage("a", std::sync::Arc::new(faulty), cloud.key.clone());
    let mut b = Dev::new("b", &cloud);
    a.write("f", "1");
    a.sync().await;
    b.sync().await;
    faults.fail_next(Op::Upload, StorageError::Server { code: 500 });
    let new_key = SyncKey::generate().unwrap();
    assert!(a.engine.rotate_key(new_key).await.is_err());
    // Nothing happened in the cloud, so this device must still read it.
    a.sync().await;
    b.sync().await;
    assert_eq!(b.read("f").as_deref(), Some("1"));
}

/// Hides ETags and hashes like a server that does not report them.
struct NoEtag(std::sync::Arc<dyn oc_storage::RemoteStorage>);

impl oc_storage::RemoteStorage for NoEtag {
    fn stat<'a>(
        &'a self,
        path: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        oc_storage::StorageResult<Option<oc_storage::RemoteEntry>>,
    > {
        self.0.stat(path)
    }

    fn list<'a>(
        &'a self,
        path: &'a str,
    ) -> futures_util::future::BoxFuture<'a, oc_storage::StorageResult<oc_storage::Listing>> {
        Box::pin(async move {
            let mut listing = self.0.list(path).await?;
            for child in &mut listing.children {
                child.etag = None;
                child.sha1 = None;
            }
            Ok(listing)
        })
    }

    fn download<'a>(
        &'a self,
        path: &'a str,
        range: Option<oc_storage::ByteRange>,
        if_match: Option<&'a str>,
    ) -> futures_util::future::BoxFuture<'a, oc_storage::StorageResult<oc_storage::Download>> {
        self.0.download(path, range, if_match)
    }

    fn upload<'a>(
        &'a self,
        path: &'a str,
        source: &'a std::path::Path,
        length: u64,
        condition: Option<oc_storage::WriteCondition>,
        progress: oc_storage::ProgressFn,
    ) -> futures_util::future::BoxFuture<'a, oc_storage::StorageResult<Option<String>>> {
        self.0.upload(path, source, length, condition, progress)
    }

    fn create_dir<'a>(
        &'a self,
        path: &'a str,
    ) -> futures_util::future::BoxFuture<'a, oc_storage::StorageResult<()>> {
        self.0.create_dir(path)
    }

    fn delete<'a>(
        &'a self,
        path: &'a str,
    ) -> futures_util::future::BoxFuture<'a, oc_storage::StorageResult<()>> {
        self.0.delete(path)
    }
}

#[tokio::test]
async fn a_server_without_etags_still_shows_changes_of_equal_size() {
    let cloud = Cloud::new();
    let mut a = Dev::new("a", &cloud);
    let b = Dev::with_storage(
        "b",
        std::sync::Arc::new(NoEtag(cloud.storage.clone())),
        cloud.key.clone(),
    );
    a.write("f", "1");
    a.sync().await;
    let before = b.engine.remote_fingerprint().await.unwrap();
    let path = cloud.vault_path(&a.id());
    let mut bytes = std::fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let after = b.engine.remote_fingerprint().await.unwrap();
    assert_ne!(before, after, "a poll would never see this change");
}

#[tokio::test]
async fn an_unreachable_own_vault_stops_the_round_instead_of_overwriting_it() {
    let cloud = Cloud::new();
    let (faulty, faults) = FaultyStorage::new(cloud.storage.clone());
    let mut a = Dev::with_storage("a", std::sync::Arc::new(faulty), cloud.key.clone());
    a.write("f", "1");
    a.sync().await;
    // Rule 8 needs the own vault: without it a restored old state would
    // publish itself over newer data.
    faults.fail_next(Op::Download, StorageError::Server { code: 503 });
    let err = a.plan(&PlanOptions::default()).await.unwrap_err();
    assert!(matches!(err, SyncError::Storage(_)), "{err:?}");
}
