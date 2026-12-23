use super::*;
use crate::model::Perm;

fn dev(n: u8) -> DeviceId {
    DeviceId::from_bytes([n; 16])
}

fn vv(pairs: &[(u8, u64)]) -> VersionVector {
    pairs.iter().fold(VersionVector::default(), |acc, (d, c)| {
        acc.join(&VersionVector::single(dev(*d), *c))
    })
}

fn file(pairs: &[(u8, u64)], text: &str) -> Entry {
    Entry {
        vv: vv(pairs),
        state: State::file(text.as_bytes(), Perm::Private),
        history: Vec::new(),
    }
}

fn deleted(pairs: &[(u8, u64)]) -> Entry {
    Entry {
        vv: vv(pairs),
        state: State::Deleted,
        history: Vec::new(),
    }
}

fn text(entry: &Entry) -> String {
    String::from_utf8(entry.state.content().unwrap().to_vec()).unwrap()
}

/// Edits `entry` the way a device does.
fn edit(entry: &Entry, device: u8, new: &str) -> Entry {
    edit_entry(
        &dev(device),
        Some(entry),
        State::file(new.as_bytes(), Perm::Private),
    )
}

fn merge(me: u8, path: &str, a: &Entry, b: &Entry) -> Result<Merged, ConflictReason> {
    merge_entry(&dev(me), path, a, b)
}

// Rule 1

#[test]
fn rule1_equal_content_joins_vectors_without_a_bump() {
    let a = file(&[(1, 2)], "x");
    let b = file(&[(2, 1)], "x");
    let merged = merge(1, "notes", &a, &b).unwrap();
    assert_eq!(merged.verdict, Verdict::Same);
    assert_eq!(merged.entry.vv, vv(&[(1, 2), (2, 1)]));
    let again = merge(2, "notes", &merged.entry, &b).unwrap();
    assert_eq!(again.entry, merged.entry);
}

#[test]
fn rule1_newer_vector_wins_without_looking_at_content() {
    let old = file(&[(1, 1)], "old");
    let new = edit(&old, 2, "new");
    assert_eq!(merge(1, "n", &old, &new).unwrap().entry, new);
    assert_eq!(merge(2, "n", &new, &old).unwrap().entry, new);
}

#[test]
fn rule1_deletion_marker_dominates_older_file() {
    let old = file(&[(1, 1)], "x");
    let marker = edit_entry(&dev(2), Some(&old), State::Deleted);
    let merged = merge(1, "n", &old, &marker).unwrap();
    assert_eq!(merged.entry.state, State::Deleted);
}

// Rule 2

#[test]
fn rule2_history_keeps_twenty_text_versions() {
    let mut entry = file(&[(1, 1)], "v0");
    for n in 1..=30 {
        entry = edit(&entry, 1, &format!("v{n}"));
    }
    assert_eq!(entry.history.len(), HISTORY_LEN);
    assert_eq!(
        entry
            .history
            .last()
            .map(|v| v.state.content().unwrap().to_vec()),
        Some(b"v29".to_vec())
    );
    assert_eq!(text(&entry), "v30");
}

#[test]
fn rule2_ancestor_is_the_newest_common_version() {
    let v1 = file(&[(1, 1)], "one");
    let v2 = edit(&v1, 1, "two");
    let a = edit(&v2, 1, "three");
    let b = edit(&v2, 2, "other");
    assert_eq!(ancestor(&a, &b), Some(&v2.state));
    assert_eq!(ancestor(&b, &a), Some(&v2.state));
    let unrelated = file(&[(3, 1)], "x");
    assert_eq!(ancestor(&a, &unrelated), None);
}

#[test]
fn rule2_without_ancestor_only_additions_merge() {
    let a = file(&[(1, 1)], "Host a\n  HostName a\n");
    let b = file(&[(2, 1)], "Host b\n  HostName b\n");
    let merged = merge(1, "config", &a, &b).unwrap();
    let merged_text = text(&merged.entry);
    assert!(merged_text.contains("Host a") && merged_text.contains("Host b"));
    let clash = file(&[(2, 1)], "Host a\n  HostName other\n");
    assert!(matches!(
        merge(1, "config", &a, &clash),
        Err(ConflictReason::ConfigBlocks(_))
    ));
}

// Rule 3

#[test]
fn rule3_config_merges_per_host_block_and_is_symmetric() {
    let base = file(&[(1, 1)], "Host a\n  HostName a\n\nHost b\n  HostName b\n");
    let a = edit(&base, 1, "Host a\n  HostName a2\n\nHost b\n  HostName b\n");
    let b = edit(&base, 2, "Host a\n  HostName a\n\nHost b\n  HostName b2\n");
    let ab = merge(1, "config", &a, &b).unwrap();
    let ba = merge(2, "config", &b, &a).unwrap();
    assert_eq!(ab.verdict, Verdict::Merged);
    assert_eq!(text(&ab.entry), text(&ba.entry));
    assert!(text(&ab.entry).contains("a2") && text(&ab.entry).contains("b2"));
    assert!(ab.entry.vv.covers(&a.vv) && ab.entry.vv.covers(&b.vv));
    assert_ne!(ab.entry.vv, a.vv);
    // Both devices merging independently end up equal in content.
    let joined = merge(1, "config", &ab.entry, &ba.entry).unwrap();
    assert_eq!(joined.verdict, Verdict::Same);
}

#[test]
fn rule3_config_conflict_names_the_block() {
    let base = file(&[(1, 1)], "Host a\n  HostName a\n");
    let a = edit(&base, 1, "Host a\n  HostName x\n");
    let b = edit(&base, 2, "Host a\n  HostName y\n");
    assert_eq!(
        merge(1, "config", &a, &b),
        Err(ConflictReason::ConfigBlocks(vec!["host a".to_owned()]))
    );
}

#[test]
fn rule3_yaml_merges_recursively_per_key() {
    let base = file(
        &[(1, 1)],
        "version: 1\nhosts:\n  web:\n    group: A\n    notes: n\ntunnels:\n  t1:\n    name: db\n",
    );
    let a = edit(
        &base,
        1,
        "version: 1\nhosts:\n  web:\n    group: B\n    notes: n\ntunnels:\n  t1:\n    name: db\n",
    );
    let b = edit(
        &base,
        2,
        "version: 1\nhosts:\n  web:\n    group: A\n    notes: m\n  db:\n    group: C\ntunnels:\n  t1:\n    name: db\n  t2:\n    name: x\n",
    );
    let ab = merge(1, "ssh-connect.yaml", &a, &b).unwrap();
    let ba = merge(2, "ssh-connect.yaml", &b, &a).unwrap();
    assert_eq!(text(&ab.entry), text(&ba.entry));
    let value: Value = serde_norway::from_str(&text(&ab.entry)).unwrap();
    assert_eq!(value["hosts"]["web"]["group"], Value::from("B"));
    assert_eq!(value["hosts"]["web"]["notes"], Value::from("m"));
    assert_eq!(value["hosts"]["db"]["group"], Value::from("C"));
    assert_eq!(value["tunnels"]["t1"]["name"], Value::from("db"));
    assert_eq!(value["tunnels"]["t2"]["name"], Value::from("x"));
}

#[test]
fn rule3_yaml_same_key_changed_differently_conflicts() {
    let base = file(&[(1, 1)], "hosts:\n  web:\n    group: A\n");
    let a = edit(&base, 1, "hosts:\n  web:\n    group: B\n");
    let b = edit(&base, 2, "hosts:\n  web:\n    group: C\n");
    assert_eq!(
        merge(1, "ssh-connect.yaml", &a, &b),
        Err(ConflictReason::YamlKeys)
    );
    let broken = edit(&base, 2, "hosts: [");
    assert_eq!(
        merge(1, "ssh-connect.yaml", &a, &broken),
        Err(ConflictReason::YamlKeys)
    );
}

#[test]
fn rule3_yaml_removed_key_stays_removed() {
    let base = file(
        &[(1, 1)],
        "hosts:\n  a:\n    group: A\n  b:\n    group: B\n",
    );
    let a = edit(&base, 1, "hosts:\n  b:\n    group: B\n");
    let b = edit(
        &base,
        2,
        "hosts:\n  a:\n    group: A\n  b:\n    group: B2\n",
    );
    let merged = merge(1, "ssh-connect.yaml", &a, &b).unwrap();
    let value: Value = serde_norway::from_str(&text(&merged.entry)).unwrap();
    assert!(value["hosts"].get("a").is_none());
    assert_eq!(value["hosts"]["b"]["group"], Value::from("B2"));
}

#[test]
fn rule3_other_text_is_taken_whole() {
    let base = file(&[(1, 1)], "one\n");
    let a = edit(&base, 1, "two\n");
    let b = edit(&base, 2, "three\n");
    assert_eq!(
        merge(1, "notes.txt", &a, &b),
        Err(ConflictReason::BothModified)
    );
    let unchanged = Entry {
        vv: vv(&[(1, 1), (2, 1)]),
        ..base.clone()
    };
    let merged = merge(1, "notes.txt", &a, &unchanged).unwrap();
    assert_eq!(text(&merged.entry), "two\n");
    assert_eq!(merged.verdict, Verdict::Local);
    assert!(merged.entry.vv.covers(&unchanged.vv));
}

#[test]
fn rule3_delete_against_unchanged_file_deletes_but_against_edit_conflicts() {
    let base = file(&[(1, 1)], "x\n");
    let marker = edit_entry(&dev(1), Some(&base), State::Deleted);
    let untouched = Entry {
        vv: vv(&[(1, 1), (2, 1)]),
        ..base.clone()
    };
    let merged = merge(2, "notes.txt", &marker, &untouched).unwrap();
    assert_eq!(merged.entry.state, State::Deleted);
    let edited = edit(&base, 2, "y\n");
    assert_eq!(
        merge(1, "notes.txt", &marker, &edited),
        Err(ConflictReason::DeleteVsModify)
    );
    assert_eq!(
        merge(2, "notes.txt", &edited, &marker),
        Err(ConflictReason::DeleteVsModify)
    );
}

#[test]
fn rule3_delete_without_ancestor_conflicts() {
    assert_eq!(
        merge(1, "notes.txt", &deleted(&[(1, 2)]), &file(&[(2, 1)], "x")),
        Err(ConflictReason::DeleteVsModify)
    );
}

// Rule 4

const KEY_A: &str =
    "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n";
const KEY_B: &str =
    "-----BEGIN OPENSSH PRIVATE KEY-----\nBBBB\n-----END OPENSSH PRIVATE KEY-----\n";

#[test]
fn rule4_private_keys_are_never_merged_and_carry_no_history() {
    let a = file(&[(1, 1)], KEY_A);
    let b = file(&[(2, 1)], KEY_B);
    assert_eq!(
        merge(1, "id_ed25519", &a, &b),
        Err(ConflictReason::PrivateKey)
    );
    let changed = edit(&a, 1, KEY_B);
    assert!(changed.history.is_empty());
    let after_text = edit(&file(&[(1, 1)], "plain"), 1, KEY_A);
    assert!(after_text.history.is_empty());
}

// Rule 5

fn base_with(entries: &[(&str, Entry)]) -> Snapshot {
    Snapshot {
        device_name: "d".into(),
        entries: entries
            .iter()
            .map(|(p, e)| ((*p).to_owned(), e.clone()))
            .collect(),
    }
}

#[test]
fn rule5_marker_only_for_a_provably_missing_file() {
    let base = base_with(&[
        ("gone", file(&[(1, 1)], "x")),
        ("kept", file(&[(1, 1)], "x")),
        ("same", file(&[(1, 1)], "x")),
        ("known_hosts", file(&[(1, 1)], "x")),
        ("link/inner", file(&[(1, 1)], "x")),
    ]);
    let mut scan = Scan::of(&[("same", b"x")]);
    scan.kept.insert("kept".into());
    scan.kept.insert("link".into());
    let out = derive_local(&dev(1), Some(&base), &scan, false, &BTreeSet::new());
    assert_eq!(out.deleted.keys().collect::<Vec<_>>(), ["gone"]);
    assert_eq!(out.deleted["gone"].state, State::Deleted);
    assert!(out.deleted["gone"].vv.covers(&vv(&[(1, 2)])));
    assert!(out.entries.contains_key("kept") && out.entries.contains_key("link/inner"));
    assert!(!out.entries.contains_key("known_hosts"));
}

#[test]
fn rule5_edits_and_new_files_get_a_bump() {
    let base = base_with(&[("a", file(&[(1, 1)], "x"))]);
    let scan = Scan::of(&[("a", b"y"), ("b", b"z")]);
    let out = derive_local(&dev(1), Some(&base), &scan, false, &BTreeSet::new());
    assert_eq!(out.entries["a"].vv, vv(&[(1, 2)]));
    assert_eq!(out.entries["b"].vv, vv(&[(1, 1)]));
    let unchanged = Scan::of(&[("a", b"x")]);
    let out = derive_local(&dev(1), Some(&base), &unchanged, false, &BTreeSet::new());
    assert_eq!(out.entries["a"], base.entries["a"]);
    assert!(out.deleted.is_empty());
}

#[test]
fn rule5_no_base_means_no_deletions() {
    let out = derive_local(&dev(1), None, &Scan::default(), false, &BTreeSet::new());
    assert!(out.entries.is_empty() && out.deleted.is_empty());
}

#[test]
fn rule5_reappearing_file_dominates_its_marker() {
    let marker = deleted(&[(1, 3)]);
    let base = base_with(&[("a", marker.clone())]);
    let out = derive_local(
        &dev(2),
        Some(&base),
        &Scan::of(&[("a", b"back")]),
        false,
        &BTreeSet::new(),
    );
    assert!(out.entries["a"].vv.covers(&marker.vv));
    assert_ne!(out.entries["a"].vv, marker.vv);
}

// Rule 6

#[test]
fn rule6_brake_triggers() {
    let few: [&[u8]; 2] = [b"a", b"b"];
    assert!(!brake(few, false));
    assert!(brake(few, true), "directory is empty");
    assert!(brake([&b"a"[..], b"b", b"c"], false), "several files");
    assert!(brake([KEY_A.as_bytes()], false), "a private key");
    assert!(
        !brake(std::iter::empty::<&[u8]>(), true),
        "nothing to delete"
    );
}

// Rule 7

#[test]
fn rule7_resolution_dominates_everything() {
    let local = file(&[(1, 1)], KEY_A);
    let remote = file(&[(2, 3)], KEY_B);
    let r = [(dev(2), &remote)];
    let keep = resolve_entry(&dev(1), Some(&local), &r, Pick::Local).unwrap();
    assert_eq!(text(&keep), KEY_A);
    assert!(keep.vv.covers(&local.vv) && keep.vv.covers(&remote.vv));
    assert_ne!(keep.vv, remote.vv);
    let take = resolve_entry(&dev(1), Some(&local), &r, Pick::Remote(dev(2))).unwrap();
    assert_eq!(text(&take), KEY_B);
    assert!(take.vv.covers(&local.vv) && take.vv.covers(&remote.vv));
    // The other side accepts the resolution without any further conflict.
    assert_eq!(merge(2, "id", &remote, &keep).unwrap().entry, keep);
    assert_eq!(merge(1, "id", &local, &take).unwrap().entry, take);
    assert!(resolve_entry(&dev(1), None, &[], Pick::Local).is_none());
}

// Rule 8

#[test]
fn rule8_rejoin_conditions() {
    assert!(!needs_rejoin(true, 5, Some(5)));
    assert!(!needs_rejoin(true, 5, Some(3)));
    assert!(!needs_rejoin(true, 5, None));
    assert!(needs_rejoin(true, 5, Some(6)), "own vault is newer");
    assert!(needs_rejoin(false, 0, Some(1)), "base is missing");
    assert!(!needs_rejoin(false, 0, None), "fresh install");
}

// Review: three concurrent versions merge to the same content in any order.

fn fold3(path: &str, order: [&Entry; 3]) -> Result<Entry, ConflictReason> {
    let mut acc = order[0].clone();
    for next in order[1..].iter() {
        acc = merge(9, path, &acc, next)?.entry;
    }
    Ok(acc)
}

fn all_orders(path: &str, e: [&Entry; 3]) -> Vec<Result<String, ConflictReason>> {
    [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ]
    .iter()
    .map(|o| fold3(path, [e[o[0]], e[o[1]], e[o[2]]]).map(|m| text(&m)))
    .collect()
}

#[test]
fn three_concurrent_config_edits_merge_in_any_order() {
    let base = file(&[(1, 1)], "Host a\n  HostName 1\n\nHost b\n  HostName 2\n");
    let e1 = edit(&base, 1, "Host a\n  HostName 11\n\nHost b\n  HostName 2\n");
    let e2 = edit(&base, 2, "Host a\n  HostName 1\n\nHost b\n  HostName 22\n");
    let e3 = edit(
        &base,
        3,
        "Host a\n  HostName 1\n\nHost b\n  HostName 2\n\nHost c\n  HostName 3\n",
    );
    let results = all_orders("config", [&e1, &e2, &e3]);
    assert!(results.iter().all(|r| *r == results[0]), "{results:?}");
    assert!(results[0].is_ok());
}

#[test]
fn three_concurrent_yaml_edits_merge_in_any_order() {
    let base = file(&[(1, 1)], "version: 1\na: 1\nb: 2\n");
    let e1 = edit(&base, 1, "version: 1\na: 10\nb: 2\n");
    let e2 = edit(&base, 2, "version: 1\na: 1\nb: 20\n");
    let e3 = edit(&base, 3, "version: 1\na: 1\nb: 2\nc: 3\n");
    let results = all_orders("ssh-connect.yaml", [&e1, &e2, &e3]);
    assert!(results.iter().all(|r| *r == results[0]), "{results:?}");
    assert!(results[0].is_ok());
}

#[test]
fn yaml_type_changes_and_lists_conflict_instead_of_mixing() {
    let anc = "a:\n  x: 1\nl: [1, 2]\n";
    let a = "a: scalar\nl: [1, 2, 3]\n";
    let b = "a:\n  x: 1\n  y: 2\nl: [1, 2]\n";
    let merged = merge_text(
        "ssh-connect.yaml",
        Some(anc.as_bytes()),
        a.as_bytes(),
        b.as_bytes(),
    );
    // a replaced the mapping by a scalar, b extended it: no silent winner.
    assert_eq!(merged, Err(ConflictReason::YamlKeys));
    let c = "a:\n  x: 1\nl: [1, 2, 4]\n";
    assert_eq!(
        merge_text(
            "ssh-connect.yaml",
            Some(anc.as_bytes()),
            a.as_bytes(),
            c.as_bytes()
        ),
        Err(ConflictReason::YamlKeys)
    );
}

#[test]
fn deletion_beats_nothing_but_loses_to_an_edit() {
    let base = file(&[(1, 1)], "x\n");
    let del = edit_entry(&dev(1), Some(&base), State::Deleted);
    let ed = edit(&base, 2, "y\n");
    assert_eq!(
        merge(1, "notes", &del, &ed).unwrap_err(),
        ConflictReason::DeleteVsModify
    );
    assert_eq!(
        merge(2, "notes", &ed, &del).unwrap_err(),
        ConflictReason::DeleteVsModify
    );
    let same = edit_entry(
        &dev(2),
        Some(&base),
        State::file(&b"x\n"[..], Perm::Private),
    );
    let merged = merge(1, "notes", &del, &same);
    // Unchanged content vs a deletion: either order gives a deletion.
    assert!(merged.is_ok_and(|m| m.entry.state == State::Deleted));
}

#[test]
fn yaml_alias_bombs_are_not_expanded() {
    // Each level repeats the previous one ten times: 10^6 values from a
    // few hundred bytes (a real bomb needs only a few more levels).
    let mut bomb = String::from("a: 1\nl0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
    for n in 1..6 {
        let prev = format!("*a{}", n - 1);
        bomb.push_str(&format!("l{n}: &a{n} [{}]\n", vec![prev; 10].join(", ")));
    }
    let started = std::time::Instant::now();
    let merged = merge_text(
        "ssh-connect.yaml",
        Some(b"a: 1\n"),
        bomb.as_bytes(),
        b"a: 1\nz: 2\n",
    );
    assert_eq!(merged, Err(ConflictReason::YamlKeys));
    assert!(started.elapsed() < std::time::Duration::from_millis(500));
}
