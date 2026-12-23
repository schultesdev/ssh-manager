//! Three-way merge of two config documents, block by block.

use std::collections::{BTreeMap, BTreeSet};

use super::doc::{Document, Eol, Kind, Line};

/// A block both sides changed in different ways.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// Normalized header (`""` is the global section).
    pub key: String,
    /// Which of several blocks with the same header (0-based).
    pub occurrence: usize,
    /// The block in the common ancestor, `None` if absent or unknown.
    pub ancestor: Option<String>,
    /// The block in the first document, `None` if absent.
    pub a: Option<String>,
    /// The block in the second document, `None` if absent.
    pub b: Option<String>,
}

type Key = (String, usize);

/// A block as merged: header, attached comments and body (`core`), then
/// the blank lines separating it from the next block (`trail`).
struct Unit {
    core: Vec<Line>,
    trail: Vec<Line>,
    catch_all: bool,
}

fn units(doc: &Document) -> BTreeMap<Key, Unit> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    doc.spans()
        .into_iter()
        .zip(doc.blocks())
        .map(|(span, info)| {
            let occ = seen.entry(info.key.clone()).or_default();
            let key = (info.key.clone(), *occ);
            *occ += 1;
            let unit = Unit {
                core: doc.lines[span.seg_start..span.content_end].to_vec(),
                trail: doc.lines[span.content_end..span.seg_end].to_vec(),
                catch_all: info.is_catch_all(),
            };
            (key, unit)
        })
        .collect()
}

fn order(doc: &Document) -> Vec<Key> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    doc.blocks()
        .into_iter()
        .map(|info| {
            let occ = seen.entry(info.key.clone()).or_default();
            *occ += 1;
            (info.key, *occ - 1)
        })
        .collect()
}

/// Content with a missing final newline equal to a present one.
fn normalized(lines: &[Line]) -> Vec<(&[u8], Eol)> {
    let mut out: Vec<(&[u8], Eol)> = lines.iter().map(|l| (l.raw.as_slice(), l.eol)).collect();
    if let Some(last) = out.last_mut()
        && last.1 == Eol::None
    {
        last.1 = Eol::Lf;
    }
    out
}

fn same(x: Option<&Unit>, y: Option<&Unit>) -> bool {
    match (x, y) {
        (None, None) => true,
        (Some(x), Some(y)) => normalized(&x.core) == normalized(&y.core),
        _ => false,
    }
}

fn bytes(lines: &[Line]) -> Vec<u8> {
    Document {
        lines: lines.to_vec(),
    }
    .to_bytes()
}

fn text(unit: Option<&Unit>) -> Option<String> {
    unit.map(|u| String::from_utf8_lossy(&bytes(&u.core)).into_owned())
}

fn eol_style(doc: &Document) -> Eol {
    doc.lines
        .iter()
        .map(|l| l.eol)
        .find(|&e| e != Eol::None)
        .unwrap_or(Eol::Lf)
}

/// The longer of two blank runs, ties by content.
fn longer<'a>(x: &'a [Line], y: &'a [Line]) -> &'a [Line] {
    if (x.len(), bytes(x)) >= (y.len(), bytes(y)) {
        x
    } else {
        y
    }
}

/// Merges `a` and `b` against their common `ancestor`.
///
/// Blocks (keyed by normalized header and occurrence; the global section
/// and comments directly above a header belong to the block) are taken from
/// the side that changed them. Without ancestor nothing counts as deleted:
/// blocks only one side has are added, blocks with the same header but
/// different content conflict. The result does not depend on the order of
/// `a` and `b`. Blocks that only one side has added end up before the first
/// catch-all block.
pub fn merge3(
    ancestor: Option<&Document>,
    a: &Document,
    b: &Document,
) -> Result<Document, Vec<Conflict>> {
    let empty = Document::default();
    let anc = ancestor.unwrap_or(&empty);
    if a == b || anc == b {
        return Ok(a.clone());
    }
    if anc == a {
        return Ok(b.clone());
    }
    let (ua, ub, uanc) = (units(a), units(b), units(anc));
    let keys: BTreeSet<&Key> = ua.keys().chain(ub.keys()).chain(uanc.keys()).collect();

    let mut chosen: BTreeMap<Key, (Vec<Line>, Vec<Line>)> = BTreeMap::new();
    let mut conflicts = Vec::new();
    for key in keys {
        let (x, p, q) = (uanc.get(key), ua.get(key), ub.get(key));
        let core = if same(p, q) {
            match (p, q) {
                (Some(p), Some(q)) => Some(if bytes(&p.core) >= bytes(&q.core) {
                    &p.core
                } else {
                    &q.core
                }),
                _ => None,
            }
        } else if same(x, p) {
            q.map(|u| &u.core)
        } else if same(x, q) {
            p.map(|u| &u.core)
        } else {
            conflicts.push(Conflict {
                key: key.0.clone(),
                occurrence: key.1,
                ancestor: text(x),
                a: text(p),
                b: text(q),
            });
            continue;
        };
        if let Some(core) = core {
            let trail = match (p, q) {
                (Some(p), Some(q)) => longer(&p.trail, &q.trail),
                (Some(u), None) | (None, Some(u)) => &u.trail,
                (None, None) => &[],
            };
            chosen.insert(key.clone(), (core.clone(), trail.to_vec()));
        }
    }
    if !conflicts.is_empty() {
        return Err(conflicts);
    }

    let global: Key = (String::new(), 0);
    let sequence = sequence(&chosen, &order(a), &order(b), &global, |k| {
        let one_sided = ua.contains_key(k) != ub.contains_key(k) && !uanc.contains_key(k);
        let catch_all = ua.get(k).or(ub.get(k)).is_some_and(|u| u.catch_all);
        (one_sided, catch_all)
    });

    let style = if eol_style(a) == eol_style(b) {
        eol_style(a)
    } else {
        Eol::Lf
    };
    let mut lines: Vec<Line> = Vec::new();
    let all: Vec<&Key> = std::iter::once(&global).chain(sequence.iter()).collect();
    for (i, key) in all.iter().enumerate() {
        let Some((core, trail)) = chosen.get(*key) else {
            continue;
        };
        let mut unit: Vec<Line> = core.iter().chain(trail).cloned().collect();
        if i + 1 < all.len() {
            if let Some(last) = unit.last_mut()
                && last.eol == Eol::None
            {
                last.eol = style;
            }
            let new = !uanc.contains_key(*key);
            if new && unit.last().is_some_and(|l| l.kind != Kind::Blank) {
                unit.push(Line {
                    raw: Vec::new(),
                    eol: style,
                    kind: Kind::Blank,
                });
            }
        }
        lines.extend(unit);
    }
    Ok(Document { lines })
}

/// Orders the merged blocks: the union of both documents' orders, ties and
/// reordering conflicts resolved by key, one-sided additions kept before
/// the first catch-all.
fn sequence(
    chosen: &BTreeMap<Key, (Vec<Line>, Vec<Line>)>,
    order_a: &[Key],
    order_b: &[Key],
    global: &Key,
    info: impl Fn(&Key) -> (bool, bool),
) -> Vec<Key> {
    let alive = |k: &&Key| *k != global && chosen.contains_key(*k);
    let mut preds: BTreeMap<&Key, BTreeSet<&Key>> = chosen
        .keys()
        .filter(|k| *k != global)
        .map(|k| (k, BTreeSet::new()))
        .collect();
    for ord in [order_a, order_b] {
        let live: Vec<&Key> = ord.iter().filter(alive).collect();
        for pair in live.windows(2) {
            if let Some(set) = preds.get_mut(pair[1]) {
                set.insert(pair[0]);
            }
        }
    }
    let mut out: Vec<Key> = Vec::new();
    while !preds.is_empty() {
        let next = preds
            .iter()
            .find(|(_, p)| p.is_empty())
            .or_else(|| preds.iter().next())
            .map(|(k, _)| (*k).clone());
        let Some(next) = next else { break };
        preds.remove(&next);
        preds.values_mut().for_each(|p| {
            p.remove(&next);
        });
        out.push(next);
    }
    if let Some(first) = out.iter().position(|k| info(k).1) {
        let tail = out.split_off(first);
        let (moved, kept): (Vec<Key>, Vec<Key>) = tail.into_iter().partition(|k| {
            let (one_sided, catch_all) = info(k);
            one_sided && !catch_all
        });
        out.extend(moved);
        out.extend(kept);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn doc(s: &str) -> Document {
        Document::parse(s.as_bytes())
    }

    fn merged(anc: Option<&str>, a: &str, b: &str) -> Result<String, Vec<Conflict>> {
        let anc = anc.map(doc);
        let fwd = merge3(anc.as_ref(), &doc(a), &doc(b));
        let rev = merge3(anc.as_ref(), &doc(b), &doc(a));
        match (&fwd, &rev) {
            (Ok(x), Ok(y)) => assert_eq!(x.to_bytes(), y.to_bytes(), "not symmetric"),
            (Err(x), Err(y)) => assert_eq!(x.len(), y.len()),
            _ => panic!("one direction conflicts, the other does not"),
        }
        fwd.map(|d| String::from_utf8(d.to_bytes()).unwrap())
    }

    const BASE: &str = "# global\nInclude x\n\n# web\nHost web\n  User a\n\nHost db\n  Port 1\n\nHost *\n  Compression yes\n";

    #[test]
    fn independent_edits_are_combined() {
        let a = BASE.replace("User a", "User b");
        let b = BASE.replace("Port 1", "Port 2");
        let out = merged(Some(BASE), &a, &b).unwrap();
        assert_eq!(
            out,
            BASE.replace("User a", "User b").replace("Port 1", "Port 2")
        );
    }

    #[test]
    fn same_block_changed_differently_conflicts() {
        let a = BASE.replace("User a", "User b");
        let b = BASE.replace("User a", "User c");
        let err = merged(Some(BASE), &a, &b).unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!((err[0].key.as_str(), err[0].occurrence), ("host web", 0));
        assert!(err[0].ancestor.as_deref().unwrap().contains("User a"));
        assert!(err[0].a.as_deref().unwrap().contains("User b"));
        assert!(err[0].b.as_deref().unwrap().contains("User c"));
    }

    #[test]
    fn same_change_on_both_sides_is_fine() {
        let a = BASE.replace("User a", "User b");
        assert_eq!(merged(Some(BASE), &a, &a).unwrap(), a);
    }

    #[test]
    fn deletions_follow_the_untouched_side() {
        let a = BASE.replace("Host db\n  Port 1\n\n", "");
        let b = BASE.replace("User a", "User b");
        let out = merged(Some(BASE), &a, &b).unwrap();
        assert_eq!(out, a.replace("User a", "User b"));
        let b2 = BASE.replace("Port 1", "Port 2");
        let err = merged(Some(BASE), &a, &b2).unwrap_err();
        assert_eq!(err[0].key, "host db");
        assert!(err[0].a.is_none());
    }

    #[test]
    fn global_section_and_comments_are_part_of_the_merge() {
        let a = BASE.replace("# global", "# mine");
        let b = BASE.replace("# web\n", "# web server\n");
        let out = merged(Some(BASE), &a, &b).unwrap();
        assert_eq!(
            out,
            BASE.replace("# global", "# mine")
                .replace("# web\n", "# web server\n")
        );
        let c = BASE.replace("# global", "# yours");
        let err = merged(Some(BASE), &a, &c).unwrap_err();
        assert_eq!(err[0].key, "");
    }

    #[test]
    fn new_blocks_stay_before_the_catch_all() {
        let a = BASE.replace("Host *", "Host one\n  User o\n\nHost *");
        let b = format!("{BASE}\nHost two\n  User t\n");
        let out = merged(Some(BASE), &a, &b).unwrap();
        let pos = |needle: &str| out.find(needle).unwrap();
        assert!(pos("Host one") < pos("Host *"));
        assert!(pos("Host two") < pos("Host *"));
        assert_eq!(out.matches("Host *").count(), 1);
        assert!(out.contains("User t\n\nHost *") || out.contains("User o\n\nHost *"));
    }

    #[test]
    fn without_ancestor_only_additions_are_allowed() {
        let a = "Host a\n  User x\n\nHost *\n  Port 1\n";
        let b = "Host b\n  User y\n\nHost *\n  Port 1\n";
        let out = merged(None, a, b).unwrap();
        assert_eq!(
            out,
            "Host a\n  User x\n\nHost b\n  User y\n\nHost *\n  Port 1\n"
        );
        let c = "Host a\n  User z\n";
        let err = merged(None, a, c).unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].key, "host a");
        assert!(err[0].ancestor.is_none());
    }

    #[test]
    fn without_ancestor_a_deleted_block_comes_back() {
        let out = merged(None, "Host a\n  X 1\n\nHost b\n  Y 1\n", "Host a\n  X 1\n").unwrap();
        assert_eq!(out, "Host a\n  X 1\n\nHost b\n  Y 1\n");
    }

    #[test]
    fn duplicate_headers_merge_by_occurrence() {
        let base = "Host a\n  X 1\n\nHost a\n  X 2\n";
        let a = base.replace("X 1", "X 3");
        let b = base.replace("X 2", "X 4");
        assert_eq!(
            merged(Some(base), &a, &b).unwrap(),
            "Host a\n  X 3\n\nHost a\n  X 4\n"
        );
    }

    #[test]
    fn host_pattern_order_does_not_matter_for_the_key() {
        let base = "Host a b\n  X 1\n";
        let a = "Host b a\n  X 1\n  Y 1\n";
        let out = merged(Some(base), a, base).unwrap();
        assert_eq!(out, a);
    }

    #[test]
    fn missing_final_newline_and_crlf() {
        let base = "Host a\r\n  X 1\r\n";
        let a = "Host a\r\n  X 1\r\n\r\nHost b\r\n  Y 1";
        let b = "Host a\r\n  X 2\r\n";
        let out = merged(Some(base), a, b).unwrap();
        assert_eq!(out, "Host a\r\n  X 2\r\n\r\nHost b\r\n  Y 1");
        let c = "Host c\r\n  Z 1";
        let out = merged(None, a, c).unwrap();
        assert_eq!(
            out,
            "Host a\r\n  X 1\r\n\r\nHost b\r\n  Y 1\r\n\r\nHost c\r\n  Z 1"
        );
    }

    #[test]
    fn unchanged_sides_return_the_other_bytes_exactly() {
        let b = "weird\u{0}\r\nHost  a\t# c\n";
        let out = merge3(Some(&doc(BASE)), &doc(BASE), &doc(b)).unwrap();
        assert_eq!(out.to_bytes(), b.as_bytes());
    }

    const POOL: &[&str] = &[
        "Host a\n  User 1\n",
        "Host a\n  User 2\n",
        "Host b\n  Port 1\n",
        "Host b b2\n  Port 2\n",
        "Host c\n",
        "Match host x\n  User q\n",
        "Host *\n  Port 9\n",
        "Host *\n  Port 10\n",
        "# note\nHost d\n  X 1\n",
        "Match all\n  Y 1\n",
    ];
    const GLOBAL: &[&str] = &["", "# hi\n", "Include x\n\n"];

    fn doc_strategy() -> impl Strategy<Value = String> {
        (
            0..GLOBAL.len(),
            proptest::collection::vec(0..POOL.len(), 0..6),
            any::<bool>(),
            any::<bool>(),
        )
            .prop_map(|(g, blocks, blank, strip)| {
                let sep = if blank { "\n" } else { "" };
                let mut out = GLOBAL[g].to_owned();
                out.push_str(
                    &blocks
                        .iter()
                        .map(|&i| POOL[i])
                        .collect::<Vec<_>>()
                        .join(sep),
                );
                if strip && out.ends_with('\n') {
                    out.pop();
                }
                out
            })
    }

    proptest! {
        #[test]
        fn merge_is_symmetric_and_idempotent(x in doc_strategy(), a in doc_strategy(), b in doc_strategy(), with_anc in any::<bool>()) {
            let anc = with_anc.then(|| doc(&x));
            let ab = merge3(anc.as_ref(), &doc(&a), &doc(&b));
            let ba = merge3(anc.as_ref(), &doc(&b), &doc(&a));
            match (&ab, &ba) {
                (Ok(p), Ok(q)) => prop_assert_eq!(p.to_bytes(), q.to_bytes()),
                (Err(p), Err(q)) => prop_assert_eq!(p.len(), q.len()),
                _ => prop_assert!(false, "asymmetric outcome"),
            }
            let aa = merge3(anc.as_ref(), &doc(&a), &doc(&a)).unwrap();
            prop_assert_eq!(aa.to_bytes(), a.as_bytes());
            if let Ok(merged) = ab && anc.is_none() {
                let keys: BTreeSet<String> = merged.blocks().into_iter().map(|b| b.key).collect();
                for side in [&a, &b] {
                    for block in doc(side).blocks() {
                        prop_assert!(keys.contains(&block.key));
                    }
                }
            }
        }
    }
}
