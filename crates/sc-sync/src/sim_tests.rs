//! Randomized simulation: 2 to 4 devices with edits, deletions, conflicts,
//! offline phases, crashes and reinstalls must converge without losing data.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use proptest::prelude::*;
use sc_sshdir::files::Backups;

use crate::dir_storage::{Faults, FaultyStorage};
use crate::error::SyncError;
use crate::model::Snapshot;
use crate::paths::{PathClass, classify};
use crate::plan::{DeletionChoice, PlanOptions, Resolution};
use crate::testutil::{Cloud, Dev, KEY_A, KEY_B};
use crate::vault;

const FILES: [&str; 6] = [
    "config",
    "ssh-connect.yaml",
    "id_a",
    "id_a.pub",
    "notes.txt",
    "config.d/w.conf",
];
const NOISE: [&str; 4] = ["known_hosts", "authorized_keys", "x.old", "config.local"];

#[derive(Debug, Clone)]
enum Op {
    Edit {
        dev: usize,
        file: usize,
        variant: u8,
    },
    Delete {
        dev: usize,
        file: usize,
    },
    Sync {
        dev: usize,
        choice: u8,
    },
    OfflineSync {
        dev: usize,
    },
    CrashSync {
        dev: usize,
        step: usize,
    },
    Reinstall {
        dev: usize,
        wipe_ssh: bool,
    },
    WipeSync {
        dev: usize,
    },
    Noise {
        dev: usize,
    },
}

fn content(file: usize, v: u8) -> String {
    match FILES[file] {
        "config" => {
            let mut out = String::new();
            for i in 0..3 {
                if v >> i & 1 == 1 {
                    let tail = v >> 3 & 1;
                    out.push_str(&format!("Host h{i}\n  HostName n{i}{tail}\n\n"));
                }
            }
            out
        }
        "ssh-connect.yaml" => {
            let mut out = String::from("version: 1\nhosts:\n");
            for i in 0..2 {
                if v >> i & 1 == 1 {
                    out.push_str(&format!("  h{i}:\n    group: g{}\n", v >> 2 & 1));
                }
            }
            if v >> 3 & 1 == 1 {
                out.push_str("tunnels:\n  t1:\n    name: db\n    host: h0\n");
            }
            out
        }
        "id_a" => [KEY_A, KEY_B][usize::from(v & 1)].to_owned(),
        "id_a.pub" => format!("ssh-ed25519 K{}\n", v & 1),
        _ => format!("text {}\n", v & 3),
    }
}

fn ops(n: usize) -> impl Strategy<Value = Vec<Op>> {
    let dev = 0..n;
    let op = prop_oneof![
        4 => (dev.clone(), 0..FILES.len(), 0u8..16)
            .prop_map(|(dev, file, variant)| Op::Edit { dev, file, variant }),
        2 => (dev.clone(), 0..FILES.len()).prop_map(|(dev, file)| Op::Delete { dev, file }),
        6 => (dev.clone(), any::<u8>()).prop_map(|(dev, choice)| Op::Sync { dev, choice }),
        1 => dev.clone().prop_map(|dev| Op::OfflineSync { dev }),
        2 => (dev.clone(), 0usize..16).prop_map(|(dev, step)| Op::CrashSync { dev, step }),
        1 => (dev.clone(), any::<bool>()).prop_map(|(dev, wipe_ssh)| Op::Reinstall { dev, wipe_ssh }),
        1 => dev.clone().prop_map(|dev| Op::WipeSync { dev }),
        1 => dev.prop_map(|dev| Op::Noise { dev }),
    ];
    prop::collection::vec(op, 1..40)
}

struct Sim {
    cloud: Cloud,
    devs: Vec<Dev>,
    faults: Vec<Arc<Faults>>,
    names: usize,
}

impl Sim {
    fn new(n: usize) -> Self {
        let cloud = Cloud::new();
        let mut devs = Vec::new();
        let mut faults = Vec::new();
        for i in 0..n {
            let (storage, f) = FaultyStorage::new(cloud.storage.clone());
            devs.push(Dev::with_storage(
                &format!("d{i}"),
                Arc::new(storage),
                cloud.key.clone(),
            ));
            faults.push(f);
        }
        Self {
            cloud,
            devs,
            faults,
            names: 0,
        }
    }

    fn vault_of(&self, device: &crate::ids::DeviceId) -> Option<Snapshot> {
        let bytes = std::fs::read(self.cloud.vault_path(device)).ok()?;
        vault::decode(&self.cloud.key, &bytes, device)
            .ok()
            .map(|(_, s)| s)
    }

    fn all_vaults(&self) -> Vec<(crate::ids::DeviceId, Snapshot)> {
        let dir = self.cloud.dir.path().join("sc/devices");
        let Ok(read) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        read.flatten()
            .filter_map(|e| {
                let id = vault::parse_file_name(&e.file_name().to_string_lossy())?;
                self.vault_of(&id).map(|s| (id, s))
            })
            .collect()
    }

    /// One plan and apply, with the check that nothing local vanished
    /// without a backup.
    async fn sync(
        &mut self,
        dev: usize,
        options: &PlanOptions,
        crash: Option<usize>,
    ) -> Result<(), SyncError> {
        let d = &mut self.devs[dev];
        let before = d.files();
        d.engine.crash_at = crash;
        let result = match d.engine.plan(options).await {
            Ok(plan) => d.engine.apply(plan, true).await.map(|_| ()),
            Err(err) => Err(err),
        };
        d.engine.crash_at = None;
        let after = d.files();
        let backups = Backups::new(d.data.join("backups"));
        for (path, old) in &before {
            if after.get(path) != Some(old) {
                let saved: Vec<Vec<u8>> = backups
                    .list(path)
                    .unwrap()
                    .iter()
                    .map(|e| backups.restore(e).unwrap())
                    .collect();
                assert!(
                    saved.contains(old),
                    "{path} changed on d{dev} without a backup"
                );
            }
        }
        result
    }

    async fn smart_sync(&mut self, dev: usize, choice: u8) {
        let mut options = PlanOptions::default();
        let plan = match self.devs[dev].engine.plan(&options).await {
            Ok(plan) => plan,
            Err(err) => panic!("plan failed: {err}"),
        };
        match choice % 6 {
            1 | 4 => {
                for c in &plan.conflicts {
                    options
                        .resolutions
                        .insert(c.path.clone(), Resolution::KeepLocal);
                }
            }
            2 => {
                for c in &plan.conflicts {
                    if let Some(r) = c.remotes.first() {
                        options
                            .resolutions
                            .insert(c.path.clone(), Resolution::TakeRemote(r.device));
                    }
                }
            }
            3 => {
                for c in &plan.conflicts {
                    self.names += 1;
                    options.resolutions.insert(
                        c.path.clone(),
                        Resolution::KeepBoth {
                            new_name: format!("{}_k{}", c.path, self.names),
                        },
                    );
                }
            }
            _ => {}
        }
        options.deletions = match choice % 6 {
            4 => DeletionChoice::Apply,
            5 => DeletionChoice::Restore,
            _ => DeletionChoice::Hold,
        };
        match self.sync(dev, &options, None).await {
            Ok(()) => {}
            Err(SyncError::InvalidResolution(_)) => {
                self.sync(dev, &PlanOptions::default(), None).await.unwrap();
            }
            Err(err) => panic!("sync failed: {err}"),
        }
    }

    async fn run(&mut self, op: &Op) {
        match op {
            Op::Edit { dev, file, variant } => {
                self.devs[*dev].write(FILES[*file], &content(*file, *variant));
            }
            Op::Delete { dev, file } => {
                let _ = std::fs::remove_file(self.devs[*dev].ssh.join(FILES[*file]));
            }
            Op::Sync { dev, choice } => self.smart_sync(*dev, *choice).await,
            Op::OfflineSync { dev } => {
                self.faults[*dev].set_offline(true);
                let result = self.sync(*dev, &PlanOptions::default(), None).await;
                self.faults[*dev].set_offline(false);
                assert!(result.is_err_and(|e| e.is_offline()));
            }
            Op::CrashSync { dev, step } => {
                let _ = self.sync(*dev, &PlanOptions::default(), Some(*step)).await;
                self.devs[*dev].reopen();
            }
            Op::Reinstall { dev, wipe_ssh } => {
                if *wipe_ssh {
                    let _ = std::fs::remove_dir_all(&self.devs[*dev].ssh);
                }
                self.devs[*dev].reinstall();
            }
            Op::WipeSync { dev } => self.wipe_and_sync(*dev).await,
            Op::Noise { dev } => {
                for name in NOISE {
                    self.devs[*dev].write(name, &format!("noise of d{dev}"));
                }
            }
        }
    }

    /// An emptied ssh directory must not become deletions for everybody.
    async fn wipe_and_sync(&mut self, dev: usize) {
        let id = self.devs[dev].id();
        let markers = |s: Option<Snapshot>| -> BTreeSet<String> {
            s.map(|s| {
                s.entries
                    .into_iter()
                    .filter(|(_, e)| e.state.content().is_none())
                    .map(|(p, _)| p)
                    .collect()
            })
            .unwrap_or_default()
        };
        let before = markers(self.vault_of(&id));
        let peer_markers: BTreeSet<String> = self
            .all_vaults()
            .into_iter()
            .filter(|(d, _)| *d != id)
            .flat_map(|(_, s)| markers(Some(s)))
            .collect();
        // A file the user already deleted (and whose marker a crash kept
        // from the cloud) may legitimately get its marker now.
        let present: BTreeSet<String> = self.devs[dev].files().into_keys().collect();
        let _ = std::fs::remove_dir_all(&self.devs[dev].ssh);
        std::fs::create_dir_all(&self.devs[dev].ssh).unwrap();
        self.sync(dev, &PlanOptions::default(), None).await.unwrap();
        let after = markers(self.vault_of(&id));
        for path in after.difference(&before) {
            assert!(
                peer_markers.contains(path) || !present.contains(path),
                "{path} was marked deleted because d{dev} was emptied"
            );
        }
    }

    /// Everybody syncs until nothing happens; d0 settles conflicts.
    async fn settle(&mut self) {
        let n = self.devs.len();
        for round in 0..60 {
            let mut quiet = true;
            for dev in 0..n {
                let mut options = PlanOptions {
                    deletions: DeletionChoice::Restore,
                    ..PlanOptions::default()
                };
                let plan = self.devs[dev].engine.plan(&options).await.unwrap();
                if dev == 0 {
                    for c in &plan.conflicts {
                        options
                            .resolutions
                            .insert(c.path.clone(), Resolution::KeepLocal);
                    }
                }
                let plan = self.devs[dev].engine.plan(&options).await.unwrap();
                quiet &= plan.is_noop()
                    && (dev == 0 || plan.conflicts.is_empty())
                    && !plan.needs_approval();
                self.sync(dev, &options, None).await.unwrap();
            }
            if quiet {
                return;
            }
            if round == 59 {
                panic!("no convergence\n{}", self.dump());
            }
        }
    }

    fn dump(&self) -> String {
        let mut out = String::new();
        for (i, dev) in self.devs.iter().enumerate() {
            out.push_str(&format!(
                "d{i} = {} files {:?}\n",
                dev.id(),
                dev.files().keys().collect::<Vec<_>>()
            ));
        }
        for (id, snap) in self.all_vaults() {
            for (path, e) in &snap.entries {
                let vv = format!("{:?}", e.vv)
                    .replace("DeviceId(", "")
                    .replace(')', "");
                out.push_str(&format!(
                    "vault {} {path}: {vv} {:?} hist={}\n",
                    &id.to_string()[..4],
                    e.state,
                    e.history.len()
                ));
            }
        }
        out
    }

    fn check(&self, noise_expected: &[BTreeMap<String, String>]) {
        let first = self.devs[0].files();
        for (i, dev) in self.devs.iter().enumerate().skip(1) {
            if dev.files() != first {
                panic!("d{i} differs from d0\n{}", self.dump());
            }
        }
        for (id, snapshot) in self.all_vaults() {
            for (path, entry) in &snapshot.entries {
                assert_eq!(
                    classify(path, false),
                    PathClass::Synced,
                    "{path} in the vault of {id}"
                );
                assert!(entry.history.len() <= crate::model::HISTORY_LEN);
            }
        }
        for (dev, expected) in self.devs.iter().zip(noise_expected) {
            for (name, text) in expected {
                assert_eq!(
                    dev.read(name).as_deref(),
                    Some(text.as_str()),
                    "{name} was touched"
                );
            }
        }
    }
}

async fn simulate(n: usize, ops: Vec<Op>) {
    let mut sim = Sim::new(n);
    let mut noise: Vec<BTreeMap<String, String>> = vec![BTreeMap::new(); n];
    for op in &ops {
        match op {
            Op::Noise { dev } => {
                for name in NOISE {
                    noise[*dev].insert(name.to_owned(), format!("noise of d{dev}"));
                }
            }
            Op::Reinstall {
                dev,
                wipe_ssh: true,
            }
            | Op::WipeSync { dev } => noise[*dev].clear(),
            _ => {}
        }
        sim.run(op).await;
    }
    sim.settle().await;
    sim.check(&noise);
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("SYNC_SIM_CASES").ok().and_then(|c| c.parse().ok()).unwrap_or(40),
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn devices_converge_without_losing_data(
        (n, ops) in (2usize..=4).prop_flat_map(|n| (Just(n), ops(n)))
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(simulate(n, ops));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn regression_reinstall_after_unsynced_edit() {
    let ops = vec![
        Op::Edit {
            dev: 1,
            file: 0,
            variant: 15,
        },
        Op::Sync { dev: 1, choice: 0 },
        Op::Edit {
            dev: 1,
            file: 0,
            variant: 6,
        },
        Op::Sync { dev: 0, choice: 1 },
        Op::Reinstall {
            dev: 1,
            wipe_ssh: false,
        },
    ];
    simulate(3, ops).await;
}

#[tokio::test(flavor = "current_thread")]
async fn regression_two_devices_differ_after_settle() {
    let ops = vec![
        Op::Sync {
            dev: 1,
            choice: 226,
        },
        Op::Sync { dev: 1, choice: 63 },
        Op::Edit {
            dev: 1,
            file: 2,
            variant: 8,
        },
        Op::OfflineSync { dev: 1 },
        Op::Sync {
            dev: 0,
            choice: 247,
        },
        Op::Delete { dev: 1, file: 4 },
        Op::Edit {
            dev: 0,
            file: 2,
            variant: 5,
        },
        Op::OfflineSync { dev: 0 },
        Op::Sync {
            dev: 0,
            choice: 162,
        },
        Op::Sync { dev: 0, choice: 60 },
        Op::Edit {
            dev: 0,
            file: 0,
            variant: 0,
        },
        Op::Sync {
            dev: 1,
            choice: 201,
        },
        Op::Sync { dev: 1, choice: 46 },
        Op::WipeSync { dev: 1 },
        Op::Reinstall {
            dev: 0,
            wipe_ssh: false,
        },
        Op::CrashSync { dev: 1, step: 11 },
        Op::CrashSync { dev: 0, step: 7 },
        Op::Sync { dev: 1, choice: 22 },
        Op::WipeSync { dev: 1 },
        Op::Edit {
            dev: 0,
            file: 3,
            variant: 13,
        },
        Op::Noise { dev: 1 },
        Op::Noise { dev: 1 },
        Op::Delete { dev: 1, file: 1 },
        Op::Sync { dev: 0, choice: 22 },
        Op::Reinstall {
            dev: 0,
            wipe_ssh: false,
        },
        Op::Reinstall {
            dev: 0,
            wipe_ssh: false,
        },
        Op::Edit {
            dev: 0,
            file: 4,
            variant: 15,
        },
        Op::Edit {
            dev: 1,
            file: 5,
            variant: 6,
        },
        Op::Edit {
            dev: 0,
            file: 0,
            variant: 2,
        },
        Op::Sync {
            dev: 1,
            choice: 235,
        },
        Op::Sync { dev: 0, choice: 50 },
        Op::Reinstall {
            dev: 1,
            wipe_ssh: true,
        },
    ];
    simulate(2, ops).await;
}

#[tokio::test(flavor = "current_thread")]
async fn regression_crash_after_delete_then_wipe() {
    let ops = vec![
        Op::Edit {
            dev: 1,
            file: 0,
            variant: 0,
        },
        Op::Edit {
            dev: 1,
            file: 5,
            variant: 0,
        },
        Op::Sync { dev: 1, choice: 0 },
        Op::Delete { dev: 1, file: 5 },
        Op::CrashSync { dev: 1, step: 2 },
        Op::WipeSync { dev: 1 },
    ];
    simulate(2, ops).await;
}
