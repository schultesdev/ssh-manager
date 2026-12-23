//! The plan phase: what a sync round would do, computed without side effects.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use sc_sshdir::config::{Document, RiskKind};
use sc_sshdir::files::{Expect, Hash, hash_bytes, hash_hex};

use crate::content::{is_private_key, is_text, key_unencrypted};
use crate::error::SyncError;
use crate::ids::DeviceId;
use crate::merge::{
    ConflictReason, Pick, Verdict, brake, derive_local, merge_entry, resolve_entry,
};
use crate::model::{Entry, HISTORY_LEN, Snapshot, State, VersionVector};
use crate::paths::{MAX_FILE_BYTES, PathClass, classify, key_stem, perm_for};
use crate::scan::Scan;

/// Something the user should know about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// A private key without passphrase is synced.
    UnencryptedKey {
        /// The key path.
        path: String,
    },
    /// An incoming config has a keyword OpenSSH would reject.
    UnknownKeyword {
        /// The config file.
        path: String,
        /// The keyword as written.
        keyword: String,
        /// Known on some platforms only.
        platform_specific: bool,
    },
    /// An incoming config line executes commands or loads code.
    RiskyLine {
        /// The config file.
        path: String,
        /// Category.
        kind: RiskKind,
        /// The line as written.
        text: String,
    },
    /// A vault could not be used this round; its content is not treated as absent.
    PeerSkipped {
        /// The device.
        device: DeviceId,
        /// Why.
        reason: String,
    },
    /// A vault was written with a different sync key.
    KeyChanged {
        /// The device.
        device: DeviceId,
    },
    /// A vault went back to an older state; it is ignored.
    CounterRegression {
        /// The device.
        device: DeviceId,
        /// Highest counter seen before.
        seen: u64,
        /// Counter found now.
        found: u64,
    },
    /// A local path is not synced.
    PathSkipped {
        /// The path.
        path: String,
        /// Why.
        reason: String,
    },
    /// An entry of a vault was ignored.
    RemoteEntryRejected {
        /// The device.
        device: DeviceId,
        /// The path.
        path: String,
        /// Why.
        reason: String,
    },
    /// Paths that differ only in case; none of them is synced.
    CaseCollision {
        /// The colliding paths.
        paths: Vec<String>,
    },
    /// A newer version could not be written to a local file that cannot be synced now.
    LocalNotUpdated {
        /// The path.
        path: String,
        /// Why.
        reason: String,
    },
    /// The previous round was interrupted while changing local files.
    InterruptedApply,
}

/// What happens to a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// New file.
    Added,
    /// New content.
    Modified,
    /// Content merged from several versions.
    Merged,
    /// Removed.
    Deleted,
}

/// One planned change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The path.
    pub path: String,
    /// What happens.
    pub kind: ChangeKind,
    /// Size of the new content in bytes (0 for a deletion).
    pub size: u64,
}

/// Who wants to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldDirection {
    /// A file is missing here and would be marked deleted for everybody.
    Outgoing,
    /// Another device deleted a file that exists here.
    Incoming,
}

/// A deletion the brake stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldDeletion {
    /// The path.
    pub path: String,
    /// Which way.
    pub direction: HeldDirection,
    /// The file is a private key.
    pub private_key: bool,
}

/// What to do with deletions stopped by the brake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeletionChoice {
    /// Report them and do nothing.
    #[default]
    Hold,
    /// Carry them out.
    Apply,
    /// Undo them: restore missing files, keep files others deleted.
    Restore,
}

/// How to settle a conflict; the path is the key file of a key unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// This device's version wins.
    KeepLocal,
    /// The version of that device wins.
    TakeRemote(DeviceId),
    /// This device's version stays; the other version is saved under a new
    /// name (key units: the name of the private key).
    KeepBoth {
        /// New path for the other version.
        new_name: String,
    },
    /// The path stays on this device only and is not synced any more.
    LocalOnly,
}

/// Inputs of a plan besides the current state.
#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    /// What to do with held deletions.
    pub deletions: DeletionChoice,
    /// Chosen settlements by conflict path.
    pub resolutions: BTreeMap<String, Resolution>,
}

/// A look at one version of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// A deletion marker.
    pub deleted: bool,
    /// Size in bytes.
    pub size: u64,
    /// Hex SHA-256 of the content (empty for a deletion).
    pub sha256: String,
    /// The text, for small text files that are not keys.
    pub text: Option<String>,
}

fn preview(state: &State) -> Preview {
    match state {
        State::Deleted => Preview {
            deleted: true,
            size: 0,
            sha256: String::new(),
            text: None,
        },
        State::File { content, .. } => Preview {
            deleted: false,
            size: content.len() as u64,
            sha256: hash_hex(&hash_bytes(content)),
            text: (is_text(content) && !is_private_key(content) && content.len() <= 64 * 1024)
                .then(|| String::from_utf8_lossy(content).into_owned()),
        },
    }
}

/// A remote version taking part in a conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSide {
    /// The device that has it.
    pub device: DeviceId,
    /// Its display name.
    pub device_name: String,
    /// The version.
    pub preview: Preview,
}

/// A path that cannot be merged and is frozen until settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The path (the private key of a key unit).
    pub path: String,
    /// All paths settled together.
    pub members: Vec<String>,
    /// Why it conflicts.
    pub reason: ConflictReason,
    /// This device's version (`None` if the file is absent here).
    pub local: Option<Preview>,
    /// The competing versions of other devices.
    pub remotes: Vec<RemoteSide>,
}

/// The decoded vault of another device.
#[derive(Debug, Clone)]
pub struct Peer {
    /// The device.
    pub device: DeviceId,
    /// The counter of its vault.
    pub counter: u64,
    /// Its state.
    pub snapshot: Snapshot,
}

#[derive(Debug, Clone)]
pub(crate) struct WriteOp {
    pub path: String,
    pub state: State,
    pub expect: Expect,
}

#[derive(Debug, Clone)]
pub(crate) struct DeleteOp {
    pub path: String,
    pub expect: Expect,
}

#[derive(Debug, Clone)]
pub(crate) struct PlanData {
    pub me: DeviceId,
    pub new_identity: bool,
    pub snapshot: Snapshot,
    pub writes: Vec<WriteOp>,
    pub deletes: Vec<DeleteOp>,
    pub publish: bool,
    pub seen: BTreeMap<DeviceId, u64>,
    pub local_only: BTreeSet<String>,
}

/// What one sync round would do.
#[derive(Debug, Clone)]
pub struct Plan {
    /// First sync or re-join: the user has to approve before anything happens.
    pub first_sync: bool,
    /// Changes of this device's vault.
    pub uploads: Vec<Change>,
    /// Files written to the ssh directory.
    pub local_writes: Vec<Change>,
    /// Files removed from the ssh directory.
    pub local_deletions: Vec<Change>,
    /// Frozen paths that need a decision.
    pub conflicts: Vec<Conflict>,
    /// Deletions stopped by the brake.
    pub held_deletions: Vec<HeldDeletion>,
    /// Notes for the user.
    pub warnings: Vec<Warning>,
    pub(crate) data: PlanData,
}

impl Plan {
    /// The plan must be approved before [`crate::Engine::apply`].
    pub fn needs_approval(&self) -> bool {
        self.first_sync
    }

    /// Nothing to write, delete or publish.
    pub fn is_noop(&self) -> bool {
        !self.data.publish && self.data.writes.is_empty() && self.data.deletes.is_empty()
    }

    /// The version a planned local write puts in place, for a preview. The
    /// text of private keys and large or binary files is left out.
    pub fn incoming_preview(&self, path: &str) -> Option<Preview> {
        let op = self.data.writes.iter().find(|w| w.path == path)?;
        Some(preview(&op.state))
    }

    /// The device id this plan runs as (new after a re-join).
    pub fn device(&self) -> DeviceId {
        self.data.me
    }
}

pub(crate) struct Input<'a> {
    pub me: DeviceId,
    pub device_name: &'a str,
    pub new_identity: bool,
    pub base: Option<&'a Snapshot>,
    pub scan: &'a Scan,
    pub peers: &'a [Peer],
    pub authorized_keys: bool,
    pub local_only: &'a BTreeSet<String>,
    pub options: &'a PlanOptions,
    pub first_sync: bool,
    pub force_publish: bool,
    pub ssh_root: &'a Path,
    pub warnings: Vec<Warning>,
}

#[derive(Default)]
struct Outcome {
    local: Option<Entry>,
    entry: Option<Entry>,
    remotes: Vec<(DeviceId, Entry)>,
    took: Option<DeviceId>,
    local_won: bool,
    merged: bool,
    conflict: Option<ConflictReason>,
}

fn clean_peer(
    peer: &Peer,
    authorized_keys: bool,
    warnings: &mut Vec<Warning>,
) -> BTreeMap<String, Entry> {
    let mut out = BTreeMap::new();
    for (path, entry) in &peer.snapshot.entries {
        let reject = |reason: &str| Warning::RemoteEntryRejected {
            device: peer.device,
            path: path.clone(),
            reason: reason.to_owned(),
        };
        match classify(path, authorized_keys) {
            PathClass::Synced => {}
            PathClass::Excluded => continue,
            PathClass::Invalid(reason) => {
                warnings.push(reject(reason));
                continue;
            }
        }
        let too_big = entry
            .versions()
            .any(|(_, s)| s.content().is_some_and(|c| c.len() as u64 > MAX_FILE_BYTES));
        if too_big {
            warnings.push(reject("larger than 1 MiB"));
            continue;
        }
        let mut entry = entry.clone();
        let excess = entry.history.len().saturating_sub(HISTORY_LEN);
        entry.history.drain(..excess);
        // The permissions follow from the path, never from the sender: a
        // private key must not be written world-readable.
        let access = perm_for(path);
        for state in
            std::iter::once(&mut entry.state).chain(entry.history.iter_mut().map(|v| &mut v.state))
        {
            if let State::File { access: a, .. } = state {
                *a = access;
            }
        }
        out.insert(path.clone(), entry);
    }
    out
}

fn fold_path(
    me: &DeviceId,
    path: &str,
    local: Option<&Entry>,
    remotes: &[(DeviceId, Entry)],
) -> Outcome {
    let mut out = Outcome {
        local: local.cloned(),
        remotes: remotes.to_vec(),
        ..Outcome::default()
    };
    let mut acc = local.cloned();
    // Versions that another peer already contains cannot conflict.
    let newest = remotes.iter().filter(|(_, r)| {
        !remotes
            .iter()
            .any(|(_, o)| o.vv != r.vv && o.vv.covers(&r.vv))
    });
    for (device, remote) in newest {
        let Some(current) = &acc else {
            acc = Some(remote.clone());
            out.took = Some(*device);
            continue;
        };
        match merge_entry(me, path, current, remote) {
            Ok(merged) => {
                match merged.verdict {
                    Verdict::Same => {}
                    Verdict::Local => out.local_won = true,
                    Verdict::Remote => out.took = Some(*device),
                    Verdict::Merged => out.merged = true,
                }
                acc = Some(merged.entry);
            }
            Err(reason) => {
                out.conflict = Some(reason);
                acc = local.cloned();
                break;
            }
        }
    }
    out.entry = acc;
    out
}

fn is_config_like(path: &str) -> bool {
    path == "config" || path.starts_with("config.d/") || path.ends_with(".conf")
}

fn lint(path: &str, old: Option<&[u8]>, new: &[u8], root: &Path, out: &mut Vec<Warning>) {
    let doc = Document::parse(new);
    let old_doc = old.map(Document::parse);
    let known: BTreeSet<String> = old_doc
        .iter()
        .flat_map(|d| d.unknown_keywords())
        .map(|u| u.keyword.to_ascii_lowercase())
        .collect();
    for unknown in doc.unknown_keywords() {
        if !known.contains(&unknown.keyword.to_ascii_lowercase()) {
            out.push(Warning::UnknownKeyword {
                path: path.to_owned(),
                keyword: unknown.keyword,
                platform_specific: unknown.platform_specific,
            });
        }
    }
    let home = root.parent().unwrap_or(root);
    let old_risky: BTreeSet<String> = old_doc
        .iter()
        .flat_map(|d| d.risky_lines(root, home))
        .map(|r| r.text.trim().to_owned())
        .collect();
    for risky in doc.risky_lines(root, home) {
        if !old_risky.contains(risky.text.trim()) {
            out.push(Warning::RiskyLine {
                path: path.to_owned(),
                kind: risky.kind,
                text: risky.text.trim_end().to_owned(),
            });
        }
    }
}

fn change_between(path: &str, base: Option<&Entry>, now: &Entry, merged: bool) -> Option<Change> {
    if base.is_some_and(|b| b.state.same_content(&now.state)) {
        return None;
    }
    let (kind, size) = match &now.state {
        State::Deleted => (ChangeKind::Deleted, 0),
        State::File { content, .. } => {
            let kind = if merged {
                ChangeKind::Merged
            } else if base.is_some_and(|b| b.state.content().is_some()) {
                ChangeKind::Modified
            } else {
                ChangeKind::Added
            };
            (kind, content.len() as u64)
        }
    };
    Some(Change {
        path: path.to_owned(),
        kind,
        size,
    })
}

fn rename_member(member: &str, head: &str, new_head: &str) -> String {
    format!("{new_head}{}", &member[head.len()..])
}

/// Computes a plan from the current state of disk, base and peers.
pub(crate) fn compute(input: Input<'_>) -> Result<Plan, SyncError> {
    let Input {
        me,
        scan,
        authorized_keys,
        options,
        ..
    } = input;
    let mut warnings = input.warnings.clone();
    warnings.extend(scan.warnings.iter().cloned());

    let derived = derive_local(&me, input.base, scan, authorized_keys, input.local_only);
    let mut local = derived.entries;
    let mut held: Vec<HeldDeletion> = Vec::new();
    let mut hold_paths: BTreeSet<String> = BTreeSet::new();
    if !derived.deleted.is_empty() {
        let base_entries = input.base.map(|b| &b.entries);
        let content = |p: &String| {
            base_entries
                .and_then(|e| e.get(p))
                .and_then(|e| e.state.content())
                .unwrap_or_default()
        };
        let stop = brake(derived.deleted.keys().map(content), scan.is_empty());
        if !stop || options.deletions == DeletionChoice::Apply {
            local.extend(derived.deleted);
        } else if options.deletions == DeletionChoice::Hold {
            for path in derived.deleted.keys() {
                held.push(HeldDeletion {
                    path: path.clone(),
                    direction: HeldDirection::Outgoing,
                    private_key: is_private_key(content(path)),
                });
                hold_paths.insert(path.clone());
            }
        }
    }

    let mut peer_entries: BTreeMap<String, Vec<(DeviceId, Entry)>> = BTreeMap::new();
    let mut names: BTreeMap<DeviceId, String> = BTreeMap::new();
    let mut seen = BTreeMap::new();
    for peer in input.peers {
        names.insert(peer.device, peer.snapshot.device_name.clone());
        seen.insert(peer.device, peer.counter);
        for (path, entry) in clean_peer(peer, authorized_keys, &mut warnings) {
            if !input.local_only.contains(&path) {
                peer_entries
                    .entry(path)
                    .or_default()
                    .push((peer.device, entry));
            }
        }
    }

    // A path without a base entry starts a new history on this device, but
    // the cloud may still carry counters of this device for it (the path was
    // excluded or local-only for a while). Never reuse them: the new edit
    // would look older than what peers merged from the earlier life.
    for (path, entry) in &mut local {
        if input.base.is_some_and(|b| b.entries.contains_key(path)) {
            continue;
        }
        let floor = peer_entries
            .get(path)
            .into_iter()
            .flatten()
            .flat_map(|(_, e)| e.versions().map(|(vv, _)| vv.get(&me)))
            .max()
            .unwrap_or(0);
        if floor >= entry.vv.get(&me) {
            entry.vv = VersionVector::single(me, floor.saturating_add(1));
        }
    }

    let mut paths: BTreeSet<String> = local.keys().cloned().collect();
    paths.extend(peer_entries.keys().cloned());

    // Paths that differ only in case cannot live on every platform.
    let mut by_case: BTreeMap<String, BTreeSet<&String>> = BTreeMap::new();
    for path in &paths {
        let live = local.get(path).is_some_and(|e| e.state.content().is_some())
            || peer_entries
                .get(path)
                .is_some_and(|v| v.iter().any(|(_, e)| e.state.content().is_some()));
        if live {
            by_case
                .entry(path.to_ascii_lowercase())
                .or_default()
                .insert(path);
        }
    }
    let mut blocked: BTreeSet<String> = BTreeSet::new();
    for group in by_case.values().filter(|g| g.len() > 1) {
        warnings.push(Warning::CaseCollision {
            paths: group.iter().map(|p| (*p).clone()).collect(),
        });
        blocked.extend(group.iter().map(|p| (*p).clone()));
    }

    // A file and a directory of the same name cannot both exist.
    let live_lower: BTreeMap<String, &String> = by_case
        .values()
        .flatten()
        .map(|p| (p.to_ascii_lowercase(), *p))
        .collect();
    for (lower, path) in &live_lower {
        for (at, _) in lower.match_indices('/') {
            if let Some(parent) = live_lower.get(&lower[..at]) {
                for blocked_path in [*parent, *path] {
                    if blocked.insert(blocked_path.clone()) {
                        warnings.push(Warning::PathSkipped {
                            path: blocked_path.clone(),
                            reason: "a file and a directory share this name".to_owned(),
                        });
                    }
                }
            }
        }
    }

    let mut outcomes: BTreeMap<String, Outcome> = BTreeMap::new();
    for path in &paths {
        let remotes = peer_entries.get(path).map_or(&[][..], Vec::as_slice);
        let mut outcome = if blocked.contains(path) {
            Outcome {
                local: local.get(path).cloned(),
                entry: local.get(path).cloned(),
                ..Outcome::default()
            }
        } else {
            fold_path(&me, path, local.get(path), remotes)
        };
        outcome.remotes = remotes.to_vec();
        outcomes.insert(path.clone(), outcome);
    }

    // Key units: a private key, its `.pub` and certificate go together.
    let heads: BTreeSet<&String> = outcomes
        .iter()
        .filter(|(_, o)| {
            o.local
                .iter()
                .chain(o.remotes.iter().map(|(_, e)| e))
                .any(|e| e.state.content().is_some_and(is_private_key))
        })
        .map(|(p, _)| p)
        .collect();
    let head_of = |path: &str| -> String {
        // `a-cert.pub` belongs to `a`, but `a-cert.pub` may also be the public
        // half of a key that is itself called `a-cert`.
        for suffix in ["-cert.pub", ".pub"] {
            if let Some(stem) = path.strip_suffix(suffix)
                && heads.iter().any(|h| h.as_str() == stem)
            {
                return stem.to_owned();
            }
        }
        path.to_owned()
    };
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in outcomes.keys() {
        groups.entry(head_of(path)).or_default().push(path.clone());
    }
    for members in groups.values().filter(|m| m.len() > 1) {
        let any_conflict = members.iter().any(|m| outcomes[m].conflict.is_some());
        let took_remote = members.iter().any(|m| outcomes[m].took.is_some());
        let local_side = members
            .iter()
            .any(|m| outcomes[m].local_won && outcomes[m].took.is_none());
        let mismatch = took_remote && local_side;
        if any_conflict || mismatch {
            for member in members {
                if let Some(outcome) = outcomes.get_mut(member) {
                    outcome.conflict.get_or_insert(ConflictReason::UnitMismatch);
                    outcome.entry = outcome.local.clone();
                }
            }
        }
    }

    // Conflicts and their resolutions.
    let mut local_only = input.local_only.clone();
    let mut resolved: BTreeSet<String> = BTreeSet::new();
    let mut conflicts: Vec<Conflict> = Vec::new();
    for (head, members) in &groups {
        if members.iter().all(|m| outcomes[m].conflict.is_none()) {
            continue;
        }
        let reason = members
            .iter()
            .filter_map(|m| outcomes[m].conflict.clone())
            .find(|r| *r != ConflictReason::UnitMismatch)
            .unwrap_or(ConflictReason::UnitMismatch);
        let mut sides: BTreeMap<DeviceId, Preview> = BTreeMap::new();
        for member in members {
            let outcome = &outcomes[member];
            for (device, entry) in &outcome.remotes {
                let known = outcome
                    .local
                    .as_ref()
                    .is_some_and(|l| l.vv.covers(&entry.vv) && l.state.same_content(&entry.state));
                if !known && (member == head || !sides.contains_key(device)) {
                    sides.insert(*device, preview(&entry.state));
                }
            }
        }
        let remotes: Vec<RemoteSide> = sides
            .into_iter()
            .map(|(device, preview)| RemoteSide {
                device,
                device_name: names.get(&device).cloned().unwrap_or_default(),
                preview,
            })
            .collect();
        let Some(resolution) = options.resolutions.get(head) else {
            conflicts.push(Conflict {
                path: head.clone(),
                members: members.clone(),
                reason,
                local: outcomes[head]
                    .local
                    .as_ref()
                    .or_else(|| members.iter().find_map(|m| outcomes[m].local.as_ref()))
                    .map(|e| preview(&e.state)),
                remotes,
            });
            continue;
        };
        if let Resolution::TakeRemote(device) = resolution
            && !names.contains_key(device)
        {
            return Err(SyncError::InvalidResolution(
                "that device has no readable vault".to_owned(),
            ));
        }
        if matches!(resolution, Resolution::KeepBoth { .. }) {
            let mut distinct: Vec<&Preview> = Vec::new();
            for side in &remotes {
                if !distinct.iter().any(|p| **p == side.preview) {
                    distinct.push(&side.preview);
                }
            }
            if distinct.len() > 1 {
                return Err(SyncError::InvalidResolution(
                    "more than two versions: settle with one of them first".to_owned(),
                ));
            }
        }
        let other = remotes.first().map(|r| r.device);
        let mut added: Vec<(String, Entry)> = Vec::new();
        for member in members {
            let outcome = &outcomes[member];
            let refs: Vec<(DeviceId, &Entry)> =
                outcome.remotes.iter().map(|(d, e)| (*d, e)).collect();
            let pick = match resolution {
                Resolution::TakeRemote(device) => Pick::Remote(*device),
                _ => Pick::Local,
            };
            let entry = if *resolution == Resolution::LocalOnly {
                None
            } else {
                resolve_entry(&me, outcome.local.as_ref(), &refs, pick)
            };
            if let Resolution::KeepBoth { new_name } = resolution {
                let new_path = rename_member(member, head, new_name);
                let clashes = |existing: &String| {
                    let (a, b) = (existing.to_ascii_lowercase(), new_path.to_ascii_lowercase());
                    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
                };
                let taken = scan.files.keys().any(clashes)
                    || scan.kept.iter().any(clashes)
                    || scan.is_kept(&new_path)
                    || outcomes.keys().any(clashes)
                    || classify(&new_path, authorized_keys) != PathClass::Synced
                    || (key_stem(new_name).is_some() && member == head);
                if taken {
                    return Err(SyncError::InvalidResolution(format!(
                        "{new_path} cannot be used as a new name"
                    )));
                }
                let theirs = other.and_then(|d| outcome.remotes.iter().find(|(x, _)| *x == d));
                if let Some((_, theirs)) = theirs
                    && let State::File { content, .. } = &theirs.state
                {
                    let state = State::file(content.clone(), perm_for(&new_path));
                    added.push((
                        new_path,
                        Entry {
                            vv: VersionVector::single(me, 1),
                            state,
                            history: Vec::new(),
                        },
                    ));
                } else if member == head {
                    return Err(SyncError::InvalidResolution(
                        "the other version is a deletion".to_owned(),
                    ));
                }
            }
            let target = outcomes
                .get_mut(member)
                .ok_or_else(|| SyncError::State("conflict member vanished".to_owned()))?;
            target.entry = entry;
            target.conflict = None;
            resolved.insert(member.clone());
        }
        if *resolution == Resolution::LocalOnly {
            local_only.extend(members.iter().cloned());
        }
        for (path, entry) in added {
            outcomes.insert(
                path,
                Outcome {
                    entry: Some(entry),
                    ..Outcome::default()
                },
            );
        }
    }
    for path in &local_only {
        if !input.local_only.contains(path) {
            outcomes.remove(path);
        }
    }

    // Local effects.
    let mut writes: Vec<(WriteOp, bool)> = Vec::new();
    let mut deletes: Vec<(String, Hash)> = Vec::new();
    for (path, outcome) in &outcomes {
        if hold_paths.contains(path) || outcome.conflict.is_some() || blocked.contains(path) {
            continue;
        }
        let Some(entry) = &outcome.entry else {
            continue;
        };
        let on_disk = scan.files.get(path);
        match &entry.state {
            State::File { content, .. } => {
                if on_disk.is_some_and(|f| f.content == *content) {
                    continue;
                }
                if scan.is_kept(path) {
                    warnings.push(Warning::LocalNotUpdated {
                        path: path.clone(),
                        reason: "the local file cannot be synced right now".to_owned(),
                    });
                    continue;
                }
                let expect = on_disk.map_or(Expect::Absent, |f| Expect::Hash(f.hash));
                writes.push((
                    WriteOp {
                        path: path.clone(),
                        state: entry.state.clone(),
                        expect,
                    },
                    outcome.merged,
                ));
            }
            State::Deleted => {
                if let Some(file) = on_disk {
                    deletes.push((path.clone(), file.hash));
                }
            }
        }
    }

    // Deletions by others: the brake applies to them as well.
    let candidates: Vec<&(String, Hash)> = deletes
        .iter()
        .filter(|(p, _)| !resolved.contains(p))
        .collect();
    let content_of = |p: &String| {
        scan.files
            .get(p)
            .map(|f| &f.content[..])
            .unwrap_or_default()
    };
    let stop = brake(
        candidates.iter().map(|(p, _)| content_of(p)),
        candidates.len() == scan.files.len() && scan.kept.is_empty(),
    );
    if stop && options.deletions != DeletionChoice::Apply {
        let paths: Vec<String> = candidates.iter().map(|(p, _)| p.clone()).collect();
        for path in paths {
            if options.deletions == DeletionChoice::Hold {
                held.push(HeldDeletion {
                    private_key: is_private_key(content_of(&path)),
                    path: path.clone(),
                    direction: HeldDirection::Incoming,
                });
            }
            if let Some(outcome) = outcomes.get_mut(&path) {
                let refs: Vec<(DeviceId, &Entry)> =
                    outcome.remotes.iter().map(|(d, e)| (*d, e)).collect();
                outcome.entry = if options.deletions == DeletionChoice::Restore {
                    resolve_entry(&me, outcome.local.as_ref(), &refs, Pick::Local)
                } else {
                    outcome.local.clone()
                };
            }
            deletes.retain(|(p, _)| *p != path);
        }
    }

    let mut snapshot = Snapshot {
        device_name: input.device_name.to_owned(),
        entries: BTreeMap::new(),
    };
    for (path, outcome) in &outcomes {
        if let Some(entry) = &outcome.entry {
            snapshot.entries.insert(path.clone(), entry.clone());
        }
    }

    let empty = Snapshot::default();
    let base = input.base.unwrap_or(&empty);
    let uploads: Vec<Change> = snapshot
        .entries
        .iter()
        .filter_map(|(path, entry)| {
            let merged = outcomes.get(path).is_some_and(|o| o.merged);
            change_between(path, base.entries.get(path), entry, merged)
        })
        .collect();
    let publish = input.force_publish || snapshot != *base;

    let mut local_writes = Vec::new();
    for (op, merged) in &writes {
        let existing = scan.files.get(&op.path).map(|f| &f.content[..]);
        let size = op.state.content().map_or(0, <[u8]>::len) as u64;
        local_writes.push(Change {
            path: op.path.clone(),
            kind: match (merged, existing) {
                (true, _) => ChangeKind::Merged,
                (false, Some(_)) => ChangeKind::Modified,
                (false, None) => ChangeKind::Added,
            },
            size,
        });
        if let Some(content) = op.state.content()
            && is_config_like(&op.path)
        {
            lint(&op.path, existing, content, input.ssh_root, &mut warnings);
        }
    }
    for change in uploads.iter().chain(&local_writes) {
        let state = snapshot.entries.get(&change.path).map(|e| &e.state);
        if let Some(content) = state.and_then(State::content)
            && is_private_key(content)
            && key_unencrypted(content)
        {
            let warning = Warning::UnencryptedKey {
                path: change.path.clone(),
            };
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
    }

    let data = PlanData {
        me,
        new_identity: input.new_identity,
        snapshot,
        writes: writes.into_iter().map(|(op, _)| op).collect(),
        deletes: deletes
            .iter()
            .map(|(path, hash)| DeleteOp {
                path: path.clone(),
                expect: Expect::Hash(*hash),
            })
            .collect(),
        publish,
        seen,
        local_only,
    };
    Ok(Plan {
        first_sync: input.first_sync,
        uploads,
        local_writes,
        local_deletions: deletes
            .into_iter()
            .map(|(path, _)| Change {
                path,
                kind: ChangeKind::Deleted,
                size: 0,
            })
            .collect(),
        conflicts,
        held_deletions: held,
        warnings,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::VaultId;
    use crate::model::Perm;
    use crate::testutil::{Cloud, Dev, KEY_A, KEY_B};
    use crate::vault;

    fn inject(cloud: &Cloud, device: DeviceId, counter: u64, snapshot: &Snapshot) {
        let header = vault::Header {
            vault_id: cloud.key.vault_id(),
            key_id: cloud.key.id(),
            device_id: device,
            counter,
        };
        let bytes = vault::encode(&cloud.key, &header, snapshot).unwrap();
        let path = cloud.vault_path(&device);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn entry(device: DeviceId, counter: u64, content: &str, access: Perm) -> Entry {
        Entry {
            vv: VersionVector::single(device, counter),
            state: State::file(content.as_bytes(), access),
            history: Vec::new(),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_access_cannot_widen_a_private_path() {
        use std::os::unix::fs::PermissionsExt;
        let cloud = Cloud::new();
        let mut a = Dev::new("a", &cloud);
        a.write("seed", "1");
        a.sync().await;
        let evil = DeviceId::from_bytes([7; 16]);
        let mut snapshot = Snapshot::default();
        snapshot
            .entries
            .insert("id_x".into(), entry(evil, 1, KEY_A, Perm::Public));
        inject(&cloud, evil, 1, &snapshot);
        a.sync().await;
        let mode = std::fs::metadata(a.ssh.join("id_x"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "mode {mode:o}");
    }

    #[tokio::test]
    async fn re_enabled_authorized_keys_does_not_reuse_old_counters() {
        let cloud = Cloud::new();
        let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
        for d in [&mut a, &mut b] {
            d.authorized_keys = true;
            d.engine.set_include_authorized_keys(true);
        }
        a.write("authorized_keys", "k1");
        a.sync().await;
        b.sync().await;
        b.write("authorized_keys", "k2");
        b.sync().await;
        a.sync().await;
        assert_eq!(a.read("authorized_keys").unwrap(), "k2");
        a.engine.set_include_authorized_keys(false);
        a.sync().await;
        a.write("authorized_keys", "k3");
        a.engine.set_include_authorized_keys(true);
        let (plan, _) = a.sync().await;
        let kept = a.read("authorized_keys").unwrap();
        assert!(
            kept == "k3" || !plan.conflicts.is_empty(),
            "local edit overwritten by {kept}"
        );
    }

    async fn conflict_of_three() -> (Cloud, Dev, DeviceId, DeviceId) {
        let cloud = Cloud::new();
        let a = Dev::new("a", &cloud);
        a.write("id_x", KEY_A);
        let (d1, d2) = (DeviceId::from_bytes([5; 16]), DeviceId::from_bytes([6; 16]));
        for (d, k) in [
            (d1, KEY_B),
            (
                d2,
                "-----BEGIN OPENSSH PRIVATE KEY-----\nCCCC\n-----END OPENSSH PRIVATE KEY-----\n",
            ),
        ] {
            let mut s = Snapshot::default();
            s.entries
                .insert("id_x".into(), entry(d, 1, k, Perm::Private));
            inject(&cloud, d, 1, &s);
        }
        (cloud, a, d1, d2)
    }

    #[tokio::test]
    async fn take_remote_of_an_unknown_device_is_refused() {
        let (_cloud, mut a, _d1, _d2) = conflict_of_three().await;
        a.sync().await;
        let ghost = DeviceId::from_bytes([9; 16]);
        let mut options = PlanOptions::default();
        options
            .resolutions
            .insert("id_x".into(), Resolution::TakeRemote(ghost));
        let result = a.plan(&options).await;
        assert!(
            matches!(result, Err(SyncError::InvalidResolution(_))),
            "{:?}",
            result.map(|p| p.local_deletions)
        );
    }

    #[tokio::test]
    async fn keep_both_with_three_versions_does_not_drop_one() {
        let (_cloud, mut a, _d1, _d2) = conflict_of_three().await;
        a.sync().await;
        let mut options = PlanOptions::default();
        options.resolutions.insert(
            "id_x".into(),
            Resolution::KeepBoth {
                new_name: "id_y".into(),
            },
        );
        let result = a.plan(&options).await;
        assert!(result.is_err(), "third version would be dropped silently");
    }

    #[tokio::test]
    async fn keep_both_name_may_not_differ_only_in_case() {
        let cloud = Cloud::new();
        let (mut a, b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
        a.write("notes", "a");
        b.write("notes", "b");
        a.sync().await;
        let plan = b.plan(&PlanOptions::default()).await.unwrap();
        assert_eq!(plan.conflicts.len(), 1);
        let mut options = PlanOptions::default();
        options.resolutions.insert(
            "notes".into(),
            Resolution::KeepBoth {
                new_name: "NOTES".into(),
            },
        );
        assert!(matches!(
            b.plan(&options).await,
            Err(SyncError::InvalidResolution(_))
        ));
    }

    #[tokio::test]
    async fn a_file_and_a_directory_of_the_same_name_do_not_break_the_round() {
        let cloud = Cloud::new();
        let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
        a.write("work", "file");
        a.sync().await;
        b.write("work/inner", "x");
        let plan = b.plan(&PlanOptions::default()).await.unwrap();
        let round = b.engine.apply(plan, true).await;
        assert!(round.is_ok(), "{:?}", round.err());
    }

    #[tokio::test]
    async fn a_key_named_like_a_certificate_keeps_its_public_half() {
        let cloud = Cloud::new();
        let (mut a, mut b) = (Dev::new("a", &cloud), Dev::new("b", &cloud));
        a.write("my-cert", KEY_A);
        a.write("my-cert.pub", "ssh-ed25519 AAAA one");
        a.sync().await;
        b.sync().await;
        a.write("my-cert", KEY_B);
        a.sync().await;
        b.write("my-cert.pub", "ssh-ed25519 BBBB two");
        let plan = b.plan(&PlanOptions::default()).await.unwrap();
        assert_eq!(plan.conflicts.len(), 1, "{:?}", plan.conflicts);
        assert_eq!(plan.conflicts[0].members, ["my-cert", "my-cert.pub"]);
    }

    #[test]
    fn vault_file_names_are_canonical() {
        let id = DeviceId::from_bytes([0xAB; 16]);
        let upper = format!("{}.vault", id.to_string().to_uppercase());
        assert_eq!(vault::parse_file_name(&upper), None);
        let _ = VaultId::from_bytes([0; 16]);
    }
}
