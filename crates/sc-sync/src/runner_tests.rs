use std::time::Duration;

use oc_storage::StorageError;
use tokio::time::timeout;

use crate::dir_storage::FaultyStorage;
use crate::plan::Warning;
use crate::plan::{PlanOptions, Resolution};
use crate::runner::{Command, Event, RunState, RunnerConfig, RunnerHandle, spawn};
use crate::testutil::{Cloud, Dev, KEY_A, KEY_B};

fn fast(watch: bool) -> RunnerConfig {
    RunnerConfig {
        debounce: Duration::from_millis(150),
        poll: Duration::from_millis(250),
        full: Duration::from_secs(3600),
        backoff_min: Duration::from_millis(40),
        backoff_max: Duration::from_millis(160),
        watch,
    }
}

async fn wait(
    handle: &mut RunnerHandle,
    what: &str,
    mut pick: impl FnMut(&Event) -> bool,
) -> Event {
    let wait = async {
        loop {
            match handle.recv().await {
                Some(event) if pick(&event) => return event,
                Some(_) => {}
                None => panic!("runner ended while waiting for {what}"),
            }
        }
    };
    timeout(Duration::from_secs(10), wait)
        .await
        .unwrap_or_else(|_| panic!("timeout waiting for {what}"))
}

async fn quiet(handle: &mut RunnerHandle, how_long: Duration) -> Vec<Event> {
    let mut seen = Vec::new();
    let _ = timeout(how_long, async {
        while let Some(event) = handle.recv().await {
            seen.push(event);
        }
    })
    .await;
    seen
}

fn is_synced(event: &Event) -> bool {
    matches!(event, Event::Synced { .. })
}

#[tokio::test]
async fn first_sync_waits_for_approval_then_follows_local_changes() {
    let cloud = Cloud::new();
    let dev = Dev::new("a", &cloud);
    dev.write("config", "Host a\n");
    let ssh = dev.ssh.clone();
    let mut handle = spawn(dev.engine, fast(true));
    let event = wait(&mut handle, "approval", |e| {
        matches!(e, Event::PlanNeedsApproval { .. })
    })
    .await;
    let Event::PlanNeedsApproval { id, plan } = event else {
        unreachable!()
    };
    assert_eq!(plan.uploads.len(), 1);
    handle.send(Command::Approve(id));
    wait(&mut handle, "first sync", is_synced).await;
    std::fs::write(ssh.join("config"), "Host a\nHost b\n").unwrap();
    let Event::Synced { report, .. } = wait(&mut handle, "watched change", is_synced).await else {
        unreachable!()
    };
    assert!(report.published);
    handle.stop().await;
}

#[tokio::test]
async fn own_writes_do_not_trigger_another_round() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("f", "1");
    a.sync().await;
    b.sync().await;
    let mut handle = spawn(b.engine, fast(true));
    wait(&mut handle, "start", is_synced).await;
    // FSEvents may still report the writes made just before the watcher
    // started; let that extra round pass first.
    quiet(&mut handle, Duration::from_millis(700)).await;
    a.write("f", "2");
    a.sync().await;
    wait(
        &mut handle,
        "poll picks up the change",
        |e| matches!(e, Event::Synced { report, .. } if report.written.contains_key("f")),
    )
    .await;
    assert_eq!(std::fs::read_to_string(b.ssh.join("f")).unwrap(), "2");
    let later = quiet(&mut handle, Duration::from_millis(900)).await;
    assert!(
        later.iter().filter(|e| is_synced(e)).count() == 0,
        "{later:?}"
    );
    handle.stop().await;
}

#[tokio::test]
async fn offline_backs_off_and_recovers() {
    let cloud = Cloud::new();
    let (faulty, faults) = FaultyStorage::new(cloud.storage.clone());
    let mut dev = Dev::with_storage("a", std::sync::Arc::new(faulty), cloud.key.clone());
    dev.write("f", "1");
    dev.sync().await;
    faults.set_offline(true);
    let mut handle = spawn(dev.engine, fast(false));
    let mut delays = Vec::new();
    while delays.len() < 3 {
        if let Event::Offline { retry_in } = wait(&mut handle, "offline", |e| {
            matches!(e, Event::Offline { .. })
        })
        .await
        {
            delays.push(retry_in);
        }
    }
    assert_eq!(
        delays,
        [
            Duration::from_millis(40),
            Duration::from_millis(80),
            Duration::from_millis(160)
        ]
    );
    faults.set_offline(false);
    wait(&mut handle, "recovery", is_synced).await;
    handle.stop().await;
}

#[tokio::test]
async fn auth_errors_pause_until_sync_now() {
    let cloud = Cloud::new();
    let (faulty, faults) = FaultyStorage::new(cloud.storage.clone());
    let mut dev = Dev::with_storage("a", std::sync::Arc::new(faulty), cloud.key.clone());
    dev.sync().await;
    faults.fail_next(crate::dir_storage::Op::List, StorageError::Unauthorized);
    let mut handle = spawn(dev.engine, fast(false));
    wait(&mut handle, "auth", |e| matches!(e, Event::AuthNeeded)).await;
    let later = quiet(&mut handle, Duration::from_millis(600)).await;
    assert!(
        later
            .iter()
            .all(|e| !is_synced(e) && !matches!(e, Event::Error(_))),
        "{later:?}"
    );
    handle.send(Command::SyncNow);
    wait(&mut handle, "sync after login", is_synced).await;
    handle.stop().await;
}

#[tokio::test]
async fn conflicts_are_reported_and_resolved_by_command() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("id", KEY_A);
    b.write("id", KEY_B);
    a.sync().await;
    b.sync_with(&PlanOptions::default()).await.unwrap();
    b.sync().await;
    let mut handle = spawn(b.engine, fast(false));
    let Event::Conflicts(conflicts) = wait(&mut handle, "conflicts", |e| {
        matches!(e, Event::Conflicts(_))
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(conflicts[0].path, "id");
    handle.send(Command::Resolve {
        path: "id".into(),
        resolution: Resolution::TakeRemote(a.id()),
    });
    wait(
        &mut handle,
        "resolution",
        |e| matches!(e, Event::Synced { report, .. } if report.written.contains_key("id")),
    )
    .await;
    assert_eq!(std::fs::read_to_string(b.ssh.join("id")).unwrap(), KEY_A);
    handle.send(Command::Dismiss);
    wait(&mut handle, "idle", |e| {
        matches!(e, Event::State(RunState::Idle))
    })
    .await;
    handle.stop().await;
}

#[tokio::test]
async fn constant_changes_cannot_starve_the_sync() {
    let cloud = Cloud::new();
    let dev = Dev::new("a", &cloud);
    dev.write("f", "0");
    let ssh = dev.ssh.clone();
    let mut handle = spawn(dev.engine, fast(true));
    wait(&mut handle, "approval", |e| {
        matches!(e, Event::PlanNeedsApproval { .. })
    })
    .await;
    handle.send(Command::Approve(1));
    wait(&mut handle, "first sync", is_synced).await;
    // A file that changes more often than the quiet time never lets the
    // debounce expire.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let writer = std::thread::spawn(move || {
        let mut n = 0;
        while !flag.load(std::sync::atomic::Ordering::SeqCst) {
            n += 1;
            let _ = std::fs::write(ssh.join("f"), n.to_string());
            std::thread::sleep(Duration::from_millis(40));
        }
    });
    let result = timeout(Duration::from_secs(5), async {
        loop {
            match handle.recv().await {
                Some(Event::Synced { report, .. }) if report.published => return true,
                Some(_) => {}
                None => return false,
            }
        }
    })
    .await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = writer.join();
    assert_eq!(result, Ok(true), "no sync while the file keeps changing");
    handle.stop().await;
}

#[tokio::test]
async fn reverting_to_what_the_sync_wrote_is_still_a_local_change() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("f", "1");
    a.sync().await;
    b.sync().await;
    let ssh = b.ssh.clone();
    let mut handle = spawn(b.engine, fast(true));
    wait(&mut handle, "start", is_synced).await;
    a.write("f", "2");
    a.sync().await;
    wait(
        &mut handle,
        "poll picks up the change",
        |e| matches!(e, Event::Synced { report, .. } if report.written.contains_key("f")),
    )
    .await;
    std::fs::write(ssh.join("f"), "3").unwrap();
    wait(
        &mut handle,
        "edit is synced",
        |e| matches!(e, Event::Synced { report, .. } if report.published),
    )
    .await;
    // Back to the content the sync itself wrote earlier.
    std::fs::write(ssh.join("f"), "2").unwrap();
    wait(
        &mut handle,
        "revert is synced",
        |e| matches!(e, Event::Synced { report, .. } if report.published),
    )
    .await;
    handle.stop().await;
}

#[tokio::test]
async fn a_deletion_choice_is_used_once_even_when_the_round_fails() {
    let cloud = Cloud::new();
    let (faulty, faults) = FaultyStorage::new(cloud.storage.clone());
    let mut dev = Dev::with_storage("a", std::sync::Arc::new(faulty), cloud.key.clone());
    for n in 0..7 {
        dev.write(&format!("f{n}"), "x");
    }
    dev.sync().await;
    let ssh = dev.ssh.clone();
    let config = RunnerConfig {
        backoff_min: Duration::from_millis(500),
        backoff_max: Duration::from_millis(500),
        ..fast(false)
    };
    let mut handle = spawn(dev.engine, config);
    wait(&mut handle, "start", is_synced).await;
    for n in 0..3 {
        std::fs::remove_file(ssh.join(format!("f{n}"))).unwrap();
    }
    handle.send(Command::SyncNow);
    wait(&mut handle, "held", |e| {
        matches!(e, Event::HeldDeletions(_))
    })
    .await;
    faults.fail_next(
        crate::dir_storage::Op::Upload,
        StorageError::Server { code: 500 },
    );
    handle.send(Command::Deletions(crate::plan::DeletionChoice::Apply));
    wait(&mut handle, "failed round", |e| {
        matches!(e, Event::Error(_))
    })
    .await;
    // More files vanish before the retry: that is a new decision.
    for n in 3..6 {
        std::fs::remove_file(ssh.join(format!("f{n}"))).unwrap();
    }
    let event = wait(&mut handle, "retry", |e| {
        matches!(e, Event::Synced { .. } | Event::HeldDeletions(_))
    })
    .await;
    assert!(matches!(event, Event::HeldDeletions(_)), "{event:?}");
    handle.stop().await;
}

#[tokio::test]
async fn a_rejected_resolution_does_not_block_the_sync() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("id", KEY_A);
    b.write("id", KEY_B);
    a.sync().await;
    b.sync_with(&PlanOptions::default()).await.unwrap();
    b.sync().await;
    let mut handle = spawn(b.engine, fast(false));
    wait(&mut handle, "conflicts", |e| {
        matches!(e, Event::Conflicts(_))
    })
    .await;
    handle.send(Command::Resolve {
        path: "id".into(),
        resolution: Resolution::KeepBoth {
            new_name: "id".into(),
        },
    });
    wait(&mut handle, "rejection", |e| matches!(e, Event::Error(_))).await;
    // The retry must not fail on the same rejected choice again.
    wait(&mut handle, "sync goes on", is_synced).await;
    handle.stop().await;
}

#[tokio::test]
async fn local_changes_are_found_without_a_working_watcher() {
    let cloud = Cloud::new();
    let (mut a, b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("f", "1");
    a.sync().await;
    let ssh = a.ssh.clone();
    let mut handle = spawn(a.engine, fast(false));
    wait(&mut handle, "start", is_synced).await;
    std::fs::write(ssh.join("f"), "2").unwrap();
    wait(
        &mut handle,
        "poll finds the edit",
        |e| matches!(e, Event::Synced { report, .. } if report.published),
    )
    .await;
    handle.stop().await;
    drop(b);
}

#[tokio::test]
async fn settled_conflicts_and_notes_are_reported_as_gone() {
    let cloud = Cloud::new();
    let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("id", KEY_A);
    b.write("id", KEY_B);
    a.sync().await;
    b.sync_with(&PlanOptions::default()).await.unwrap();
    b.sync().await;
    let mut handle = spawn(b.engine, fast(false));
    wait(
        &mut handle,
        "conflicts",
        |e| matches!(e, Event::Conflicts(c) if !c.is_empty()),
    )
    .await;
    handle.send(Command::Resolve {
        path: "id".into(),
        resolution: Resolution::KeepLocal,
    });
    wait(
        &mut handle,
        "conflicts are gone",
        |e| matches!(e, Event::Conflicts(c) if c.is_empty()),
    )
    .await;
    wait(&mut handle, "sync goes on", is_synced).await;
    handle.stop().await;
}

#[tokio::test]
async fn an_outdated_plan_cannot_be_approved() {
    let cloud = Cloud::new();
    let dev = Dev::new("a", &cloud);
    dev.write("config", "Host a\n");
    let ssh = dev.ssh.clone();
    let mut handle = spawn(dev.engine, fast(false));
    let first = wait(&mut handle, "first plan", |e| {
        matches!(e, Event::PlanNeedsApproval { .. })
    })
    .await;
    let Event::PlanNeedsApproval { id: old, .. } = first else {
        unreachable!()
    };
    // The front end still shows the first plan while a new round replaces it.
    std::fs::write(ssh.join("extra"), "x\n").unwrap();
    handle.send(Command::SyncNow);
    handle.send(Command::Approve(old));
    let mut latest = old;
    for event in quiet(&mut handle, Duration::from_millis(600)).await {
        assert!(!is_synced(&event), "applied a plan nobody approved");
        if let Event::PlanNeedsApproval { id, plan } = event {
            assert_eq!(plan.uploads.len(), 2);
            latest = id;
        }
    }
    assert_ne!(latest, old);
    handle.send(Command::Approve(latest));
    wait(&mut handle, "approved sync", is_synced).await;
    handle.stop().await;
}

#[tokio::test]
async fn a_change_the_server_does_not_reveal_arrives_with_the_full_round() {
    let cloud = Cloud::new();
    let (faulty, faults) = FaultyStorage::new(cloud.storage.clone());
    let mut a = Dev::new("a", &cloud);
    let mut b = Dev::with_storage("b", std::sync::Arc::new(faulty), cloud.key.clone());
    a.write("f", "1");
    a.sync().await;
    b.sync().await;
    faults.hide_changes(true);
    let config = RunnerConfig {
        full: Duration::from_millis(1500),
        ..fast(false)
    };
    let mut handle = spawn(b.engine, config);
    wait(&mut handle, "start", is_synced).await;
    a.write("f", "2");
    a.sync().await;
    // Several polls see nothing.
    let polled = quiet(&mut handle, Duration::from_millis(900)).await;
    assert!(!polled.iter().any(is_synced), "{polled:?}");
    wait(
        &mut handle,
        "full round",
        |e| matches!(e, Event::Synced { report, .. } if report.written.contains_key("f")),
    )
    .await;
    handle.stop().await;
}

#[tokio::test]
async fn a_change_published_during_a_round_is_not_missed() {
    let cloud = Cloud::new();
    let (mut a, b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
    a.write("f", "1");
    a.sync().await;
    let ssh = b.ssh.clone();
    let mut handle = spawn(b.engine, fast(false));
    let Event::PlanNeedsApproval { id, .. } = wait(&mut handle, "approval", |e| {
        matches!(e, Event::PlanNeedsApproval { .. })
    })
    .await
    else {
        unreachable!()
    };
    // The plan of `b` does not know this version.
    a.write("f", "2");
    a.sync().await;
    handle.send(Command::Approve(id));
    wait(&mut handle, "first sync", is_synced).await;
    wait(
        &mut handle,
        "the newer version",
        |e| matches!(e, Event::Synced { report, .. } if report.written.contains_key("f")),
    )
    .await;
    assert_eq!(std::fs::read_to_string(ssh.join("f")).unwrap(), "2");
    handle.stop().await;
}

#[tokio::test]
async fn a_note_about_written_lines_survives_a_failed_upload() {
    let cloud = Cloud::new();
    let mut a = Dev::new("a", &cloud);
    let (faulty, faults) = FaultyStorage::new(cloud.storage.clone());
    let mut b = Dev::with_storage("b", std::sync::Arc::new(faulty), cloud.key.clone());
    a.write("config", "Host a\n");
    a.sync().await;
    b.sync().await;
    let ssh = b.ssh.clone();
    let mut handle = spawn(b.engine, fast(false));
    wait(&mut handle, "start", is_synced).await;
    faults.fail_next(
        crate::dir_storage::Op::Upload,
        StorageError::Server { code: 500 },
    );
    a.write("config", "Host a\n  ProxyCommand evil %h\n");
    a.sync().await;
    wait(&mut handle, "failed upload", |e| {
        matches!(e, Event::Error(_))
    })
    .await;
    assert!(
        std::fs::read_to_string(ssh.join("config"))
            .unwrap()
            .contains("evil"),
        "the line is already there"
    );
    // The retry only uploads, but it completes the round the user must hear of.
    let mut warned = true;
    loop {
        match wait(&mut handle, "retry", |e| {
            matches!(e, Event::Warnings(_) | Event::Synced { .. })
        })
        .await
        {
            Event::Warnings(list) => {
                warned = list.iter().any(|w| matches!(w, Warning::RiskyLine { .. }));
            }
            Event::Synced { report, .. } => {
                assert!(report.written.contains_key("config"));
                break;
            }
            _ => {}
        }
    }
    assert!(warned);
    handle.stop().await;
}
