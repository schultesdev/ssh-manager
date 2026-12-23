//! Pure merge rules of the sync (rules 1 to 8 of the design).
//!
//! 1. Per path a version vector; equal content joins the vectors without
//!    raising a counter ([`merge_entry`]).
//! 2. Text files carry their last [`HISTORY_LEN`] versions; the ancestor is
//!    the newest version both sides contain ([`ancestor`]).
//! 3. Three-way merge: `config` per host block, YAML per key, other text whole
//!    ([`merge_entry`]).
//! 4. Private keys are never merged ([`merge_entry`]).
//! 5. Deletion markers only for provably missing files ([`derive_local`]).
//! 6. Deletion brake ([`brake`]).
//! 7. Conflicts freeze a path; a resolution dominates all versions
//!    ([`resolve_entry`]).
//! 8. Missing base or newer own vault: start over as a new device
//!    ([`needs_rejoin`]).

use std::collections::{BTreeMap, BTreeSet};

use sc_sshdir::config::{Document, merge3};
use serde_norway::Value;

use crate::content::{Kind, is_private_key, keeps_history, kind_of};
use crate::ids::DeviceId;
use crate::model::{Entry, HISTORY_LEN, Order, Snapshot, State, Version, VersionVector};
use crate::paths::{PathClass, classify, perm_for};
use crate::scan::Scan;

/// Why two versions of a path cannot be combined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictReason {
    /// Both sides changed a file that is taken as a whole.
    BothModified,
    /// One side deleted a file the other changed (or no ancestor is known).
    DeleteVsModify,
    /// Both sides have a private key; keys are never merged.
    PrivateKey,
    /// `config` blocks changed on both sides (normalized headers).
    ConfigBlocks(Vec<String>),
    /// Entries of `ssh-connect.yaml` changed on both sides.
    YamlKeys,
    /// The files of one key unit (private key, `.pub`, certificate) disagree.
    UnitMismatch,
}

/// Where the content of a merge result came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Both sides had the same content.
    Same,
    /// The local side is newer or was kept.
    Local,
    /// The remote side is newer or was taken.
    Remote,
    /// A merge produced content that neither side had.
    Merged,
}

/// Result of merging two entries of one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// The merged entry.
    pub entry: Entry,
    /// Where its content came from.
    pub verdict: Verdict,
}

type HistoryKey = (u64, VersionVector, (u8, [u8; 32]));

fn state_key(state: &State) -> (u8, [u8; 32]) {
    match state.hash() {
        Some(hash) => (1, hash),
        None => (0, [0; 32]),
    }
}

/// The history of a result: older versions of `pool` without `current`,
/// only for text (and deletion markers), the newest [`HISTORY_LEN`].
pub fn build_history<'a>(
    pool: impl IntoIterator<Item = (&'a VersionVector, &'a State)>,
    current: (&VersionVector, &State),
) -> Vec<Version> {
    if current.1.content().is_some_and(|c| !keeps_history(c)) {
        return Vec::new();
    }
    let mut sorted: BTreeMap<HistoryKey, Version> = BTreeMap::new();
    for (vv, state) in pool {
        if state.content().is_some_and(|c| !keeps_history(c)) {
            continue;
        }
        if *vv == *current.0 && state.same_content(current.1) {
            continue;
        }
        sorted
            .entry((vv.total(), vv.clone(), state_key(state)))
            .or_insert_with(|| Version {
                vv: vv.clone(),
                state: state.clone(),
            });
    }
    let skip = sorted.len().saturating_sub(HISTORY_LEN);
    sorted.into_values().skip(skip).collect()
}

/// The newest version contained in both entries, if any.
///
/// "Newest" is the largest counter sum; ties fall back to the content hash,
/// so the choice does not depend on the argument order.
pub fn ancestor<'a>(a: &'a Entry, b: &'a Entry) -> Option<&'a State> {
    a.versions()
        .chain(b.versions())
        .filter(|(vv, _)| a.vv.covers(vv) && b.vv.covers(vv))
        .max_by_key(|(vv, state)| (vv.total(), state_key(state)))
        .map(|(_, state)| state)
}

fn yaml_mapping(value: Option<&Value>) -> Option<&serde_norway::Mapping> {
    match value {
        Some(Value::Mapping(map)) => Some(map),
        _ => None,
    }
}

/// Three-way merge of YAML values; `None` as a value means "absent".
fn merge_value(
    anc: Option<&Value>,
    a: Option<&Value>,
    b: Option<&Value>,
) -> Result<Option<Value>, ()> {
    if a == b || anc == b {
        return Ok(a.cloned());
    }
    if anc == a {
        return Ok(b.cloned());
    }
    let (Some(ma), Some(mb)) = (yaml_mapping(a), yaml_mapping(b)) else {
        return Err(());
    };
    let manc = yaml_mapping(anc);
    let mut keys: Vec<&Value> = Vec::new();
    for key in ma
        .keys()
        .chain(mb.keys())
        .chain(manc.into_iter().flat_map(|m| m.keys()))
    {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.sort_by_cached_key(|k| serde_norway::to_string(k).unwrap_or_default());
    let mut out = serde_norway::Mapping::new();
    for key in keys {
        let merged = merge_value(manc.and_then(|m| m.get(key)), ma.get(key), mb.get(key))?;
        if let Some(value) = merged {
            out.insert(key.clone(), value);
        }
    }
    Ok(Some(Value::Mapping(out)))
}

fn merge_yaml(anc: Option<&[u8]>, a: &[u8], b: &[u8]) -> Result<Vec<u8>, ConflictReason> {
    let parse = |bytes: &[u8]| -> Result<Value, ()> {
        let text = std::str::from_utf8(bytes).map_err(|_| ())?;
        if text.trim().is_empty() {
            return Ok(Value::Mapping(serde_norway::Mapping::new()));
        }
        serde_norway::from_str(text).map_err(|_| ())
    };
    let fail = || ConflictReason::YamlKeys;
    let (va, vb) = (
        parse(a).map_err(|()| fail())?,
        parse(b).map_err(|()| fail())?,
    );
    let vanc = anc.map(parse).transpose().map_err(|()| fail())?;
    let merged = merge_value(vanc.as_ref(), Some(&va), Some(&vb)).map_err(|()| fail())?;
    let merged = merged.ok_or_else(fail)?;
    serde_norway::to_string(&merged)
        .map(String::into_bytes)
        .map_err(|_| fail())
}

fn merge_config(anc: Option<&[u8]>, a: &[u8], b: &[u8]) -> Result<Vec<u8>, ConflictReason> {
    let anc = anc.map(Document::parse);
    merge3(anc.as_ref(), &Document::parse(a), &Document::parse(b))
        .map(|doc| doc.to_bytes())
        .map_err(|conflicts| {
            let mut keys: Vec<String> = conflicts.into_iter().map(|c| c.key).collect();
            keys.sort();
            keys.dedup();
            ConflictReason::ConfigBlocks(keys)
        })
}

/// Merges file content of one path against an optional ancestor.
///
/// Without ancestor nothing counts as deleted: only additions merge.
pub fn merge_text(
    path: &str,
    ancestor: Option<&[u8]>,
    a: &[u8],
    b: &[u8],
) -> Result<Vec<u8>, ConflictReason> {
    if is_private_key(a) || is_private_key(b) {
        return Err(ConflictReason::PrivateKey);
    }
    match kind_of(path) {
        Kind::Config => merge_config(ancestor, a, b),
        Kind::Meta => merge_yaml(ancestor, a, b),
        Kind::Other => match ancestor {
            Some(anc) if anc == a => Ok(b.to_vec()),
            Some(anc) if anc == b => Ok(a.to_vec()),
            _ => Err(ConflictReason::BothModified),
        },
    }
}

fn join_history(a: &Entry, b: &Entry, current: (&VersionVector, &State)) -> Vec<Version> {
    build_history(a.versions().chain(b.versions()), current)
}

/// Builds the result of a merge: joined vectors, one bump if the content is
/// new, merged history.
fn finish(me: &DeviceId, a: &Entry, b: &Entry, state: State) -> Merged {
    let joined = a.vv.join(&b.vv);
    let (verdict, vv) = if state.same_content(&a.state) {
        (Verdict::Local, joined)
    } else if state.same_content(&b.state) {
        (Verdict::Remote, joined)
    } else {
        (Verdict::Merged, joined.bumped(me))
    };
    let history = join_history(a, b, (&vv, &state));
    Merged {
        entry: Entry { vv, state, history },
        verdict,
    }
}

/// Merges the local and a remote entry of `path` (rules 1 to 4).
///
/// Symmetric apart from the device that bumps the counter when the merge
/// creates new content; equal inputs give equal content on every device.
pub fn merge_entry(
    me: &DeviceId,
    path: &str,
    local: &Entry,
    remote: &Entry,
) -> Result<Merged, ConflictReason> {
    if local.state.same_content(&remote.state) {
        let mut entry = local.clone();
        entry.vv = local.vv.join(&remote.vv);
        if let (State::File { access: x, .. }, State::File { access: y, .. }) =
            (&mut entry.state, &remote.state)
        {
            *x = (*x).min(*y);
        }
        entry.history = join_history(local, remote, (&entry.vv, &entry.state));
        return Ok(Merged {
            entry,
            verdict: Verdict::Same,
        });
    }
    match local.vv.compare(&remote.vv) {
        Order::After => {
            return Ok(Merged {
                entry: local.clone(),
                verdict: Verdict::Local,
            });
        }
        Order::Before => {
            return Ok(Merged {
                entry: remote.clone(),
                verdict: Verdict::Remote,
            });
        }
        Order::Equal => return Err(ConflictReason::BothModified),
        Order::Concurrent => {}
    }
    let anc = ancestor(local, remote);
    let state = match (&local.state, &remote.state) {
        (
            State::File {
                content: a,
                access: pa,
            },
            State::File {
                content: b,
                access: pb,
            },
        ) => {
            let anc_content = anc.and_then(State::content);
            let content = merge_text(path, anc_content, a, b)?;
            State::file(content, (*pa).min(*pb))
        }
        (deleted_side, file_side) | (file_side, deleted_side)
            if matches!(deleted_side, State::Deleted) =>
        {
            match anc {
                Some(anc) if anc.same_content(file_side) => State::Deleted,
                _ => return Err(ConflictReason::DeleteVsModify),
            }
        }
        _ => return Err(ConflictReason::BothModified),
    };
    Ok(finish(me, local, remote, state))
}

/// A choice between the sides of a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// This device's version.
    Local,
    /// The version of a remote device.
    Remote(DeviceId),
}

/// The entry that resolves a conflict (rule 7): the chosen state with a
/// vector that dominates the local entry and all remote ones.
///
/// A chosen side without an entry means "gone": the result is a deletion
/// marker. `None` only if nobody has an entry.
pub fn resolve_entry(
    me: &DeviceId,
    local: Option<&Entry>,
    remotes: &[(DeviceId, &Entry)],
    pick: Pick,
) -> Option<Entry> {
    if local.is_none() && remotes.is_empty() {
        return None;
    }
    // A side that has no entry here votes for "gone".
    let chosen = match pick {
        Pick::Remote(device) => remotes.iter().find(|(d, _)| *d == device).map(|(_, e)| *e),
        Pick::Local => local,
    };
    let state = chosen.map_or(State::Deleted, |e| e.state.clone());
    let all = || local.into_iter().chain(remotes.iter().map(|(_, e)| *e));
    let vv = all()
        .fold(VersionVector::default(), |acc, e| acc.join(&e.vv))
        .bumped(me);
    let history = build_history(all().flat_map(Entry::versions), (&vv, &state));
    Some(Entry { vv, state, history })
}

/// The entry for a new local state of a path (a user's edit or deletion).
pub fn edit_entry(me: &DeviceId, previous: Option<&Entry>, state: State) -> Entry {
    let vv = previous.map_or_else(|| VersionVector::single(*me, 1), |prev| prev.vv.bumped(me));
    let history = build_history(
        previous.into_iter().flat_map(Entry::versions),
        (&vv, &state),
    );
    Entry { vv, state, history }
}

/// Entries of this device derived from the base and the files on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Derived {
    /// The entries as they are if no deletion is announced.
    pub entries: BTreeMap<String, Entry>,
    /// Deletion markers for files of the base that are provably gone.
    pub deleted: BTreeMap<String, Entry>,
}

/// Compares the base with the disk (rule 5).
///
/// A deletion marker is only offered for a file of the base that is not
/// there, not excluded, not unreadable, oversized or behind a symlink.
/// Excluded and invalid paths leave the snapshot without a marker.
pub fn derive_local(
    me: &DeviceId,
    base: Option<&Snapshot>,
    scan: &Scan,
    authorized_keys: bool,
    local_only: &BTreeSet<String>,
) -> Derived {
    let mut out = Derived::default();
    let empty = BTreeMap::new();
    let base_entries = base.map_or(&empty, |b| &b.entries);
    let paths: BTreeSet<&String> = base_entries.keys().chain(scan.files.keys()).collect();
    for path in paths {
        if local_only.contains(path) || classify(path, authorized_keys) != PathClass::Synced {
            continue;
        }
        let previous = base_entries.get(path);
        match (previous, scan.files.get(path)) {
            (Some(prev), Some(file)) if prev.state.content() == Some(&file.content[..]) => {
                out.entries.insert(path.clone(), prev.clone());
            }
            (prev, Some(file)) => {
                let state = State::file(file.content.clone(), perm_for(path));
                out.entries
                    .insert(path.clone(), edit_entry(me, prev, state));
            }
            (Some(prev), None) => {
                out.entries.insert(path.clone(), prev.clone());
                if prev.state.content().is_some() && !scan.is_kept(path) {
                    out.deleted
                        .insert(path.clone(), edit_entry(me, Some(prev), State::Deleted));
                }
            }
            (None, None) => {}
        }
    }
    out
}

/// Files whose disappearance stops the sync at this many.
pub const BRAKE_COUNT: usize = 3;

/// The deletion brake (rule 6): too many files, a private key, or nothing
/// left at all.
pub fn brake<'a>(contents: impl IntoIterator<Item = &'a [u8]>, nothing_left: bool) -> bool {
    let mut count = 0;
    let mut key = false;
    for content in contents {
        count += 1;
        key |= is_private_key(content);
    }
    count > 0 && (nothing_left || key || count >= BRAKE_COUNT)
}

/// Rule 8: the own vault in the cloud is newer than the local counter, or
/// the base is missing while the cloud has a vault of this device.
pub fn needs_rejoin(has_base: bool, local_counter: u64, own_remote_counter: Option<u64>) -> bool {
    own_remote_counter.is_some_and(|remote| remote > local_counter || !has_base)
}

#[cfg(test)]
mod tests;
