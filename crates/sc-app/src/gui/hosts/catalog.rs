//! What the host list shows: concrete aliases with their summary, general
//! rules (blocks that are not plain hosts) and the hints around a block.
//! No GUI code, so everything here is tested directly.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sc_sshdir::config::{
    BlockKind, ConfigTree, Effective, FileId, Location, Overridden, RiskKind, RiskyLine,
    UnknownKeyword,
};
use sc_sshdir::meta::Meta;

use super::model::is_concrete;

/// One alias in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRow {
    /// The alias.
    pub alias: String,
    /// Group from the metadata.
    pub group: Option<String>,
    /// Favourite.
    pub favorite: bool,
    /// Tags from the metadata.
    pub tags: Vec<String>,
    /// `HostName` as configured, empty if unset.
    pub host_name: String,
    /// `user@host:port`.
    pub summary: String,
}

/// The first value of `keyword` that is certain to apply.
pub fn first_value(effective: &Effective, keyword: &str) -> Option<String> {
    let found = effective.get(keyword)?;
    let value = found.values.iter().find(|value| !value.uncertain)?;
    value.args.first().cloned()
}

/// All concrete aliases, each once (the first definition counts).
pub fn host_rows(tree: &ConfigTree, meta: &Meta) -> Vec<HostRow> {
    let mut rows: Vec<HostRow> = Vec::new();
    for entry in tree.hosts() {
        if rows.iter().any(|row| row.alias == entry.alias) {
            continue;
        }
        let effective = tree.effective(&entry.alias);
        let host_name = first_value(&effective, "hostname").unwrap_or_default();
        let user = first_value(&effective, "user");
        let port = first_value(&effective, "port");
        let mut summary = String::new();
        if let Some(user) = user {
            summary.push_str(&user);
            summary.push('@');
        }
        summary.push_str(if host_name.is_empty() {
            &entry.alias
        } else {
            &host_name
        });
        if let Some(port) = port {
            summary.push(':');
            summary.push_str(&port);
        }
        let host_meta = meta.hosts.get(&entry.alias);
        rows.push(HostRow {
            group: host_meta
                .and_then(|m| m.group.clone())
                .filter(|group| !group.trim().is_empty()),
            favorite: host_meta.is_some_and(|m| m.favorite),
            tags: host_meta.map(|m| m.tags.clone()).unwrap_or_default(),
            alias: entry.alias,
            host_name,
            summary,
        });
    }
    rows
}

/// A group of rows under one heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Group name; `None` for hosts without a group.
    pub group: Option<String>,
    /// Indices into the rows.
    pub rows: Vec<usize>,
}

/// Whether the row matches every word of `query` (alias, `HostName`, tags).
pub fn matches(row: &HostRow, query: &str) -> bool {
    let lower = query.to_lowercase();
    lower.split_whitespace().all(|word| {
        row.alias.to_lowercase().contains(word)
            || row.host_name.to_lowercase().contains(word)
            || row.tags.iter().any(|tag| tag.to_lowercase().contains(word))
    })
}

/// Groups the matching rows: groups alphabetically, hosts without a group
/// last, favourites first inside a group.
pub fn sections(rows: &[HostRow], query: &str) -> Vec<Section> {
    let mut found: Vec<Section> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if !matches(row, query) {
            continue;
        }
        match found.iter_mut().find(|section| section.group == row.group) {
            Some(section) => section.rows.push(index),
            None => found.push(Section {
                group: row.group.clone(),
                rows: vec![index],
            }),
        }
    }
    for section in &mut found {
        section
            .rows
            .sort_by_key(|&index| (!rows[index].favorite, rows[index].alias.to_lowercase()));
    }
    found.sort_by_key(|section| {
        (
            section.group.is_none(),
            section.group.as_deref().map(str::to_lowercase),
        )
    });
    found
}

/// Identifies a block that is no plain host: by file, normalized header and
/// position among blocks with the same header, never by block index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRef {
    /// The file.
    pub path: PathBuf,
    /// [`sc_sshdir::config::BlockInfo::key`].
    pub key: String,
    /// Which of the blocks with this key.
    pub ordinal: usize,
}

/// An entry of "Allgemeine Regeln".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleEntry {
    /// How to find it again.
    pub rule: RuleRef,
    /// The header line or a description of the global section.
    pub label: String,
    /// File name relative to `~/.ssh`, empty for the main config.
    pub file: String,
}

/// Name of a file for messages: relative to `~/.ssh`, else the full path.
pub fn file_label(path: &Path, relative: &dyn Fn(&Path) -> Option<String>) -> String {
    relative(path).unwrap_or_else(|| path.display().to_string())
}

/// Wildcard `Host` blocks, `Match` blocks and the global section (if it has
/// directives).
pub fn rules(tree: &ConfigTree, relative: &dyn Fn(&Path) -> Option<String>) -> Vec<RuleEntry> {
    let mut out = Vec::new();
    for (id, file) in tree.files().iter().enumerate() {
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (index, info) in file.doc.blocks().into_iter().enumerate() {
            let ordinal = {
                let count = seen.entry(info.key.clone()).or_insert(0);
                *count += 1;
                *count - 1
            };
            let label = match info.kind {
                BlockKind::Global if file.doc.directives(index).is_empty() => continue,
                BlockKind::Global => "Einstellungen vor dem ersten Host".to_owned(),
                BlockKind::Host if info.args.iter().any(|a| is_concrete(a)) => continue,
                BlockKind::Host | BlockKind::Match => info.header.trim().to_owned(),
            };
            let name = file_label(&file.path, relative);
            out.push(RuleEntry {
                rule: RuleRef {
                    path: file.path.clone(),
                    key: info.key,
                    ordinal,
                },
                label,
                file: if id == 0 { String::new() } else { name },
            });
        }
    }
    out
}

/// The file and block index of a rule, found by content.
pub fn find_rule(tree: &ConfigTree, rule: &RuleRef) -> Option<(FileId, usize)> {
    let (id, file) = tree
        .files()
        .iter()
        .enumerate()
        .find(|(_, file)| file.path == rule.path)?;
    let block = file
        .doc
        .blocks()
        .iter()
        .enumerate()
        .filter(|(_, info)| info.key == rule.key)
        .nth(rule.ordinal)
        .map(|(index, _)| index)?;
    Some((id, block))
}

/// "config, Zeile 3".
pub fn place(location: &Location, relative: &dyn Fn(&Path) -> Option<String>) -> String {
    format!(
        "{}, Zeile {}",
        file_label(&location.file, relative),
        location.line
    )
}

/// Hint texts by line index for directives that an earlier line outranks.
pub fn override_hints(
    overridden: &[Overridden],
    relative: &dyn Fn(&Path) -> Option<String>,
) -> HashMap<usize, String> {
    overridden
        .iter()
        .map(|entry| {
            let by = place(&entry.by, relative);
            let text = if entry.uncertain {
                format!("wird möglicherweise überschrieben durch {by}")
            } else {
                format!("wird überschrieben durch {by}")
            };
            (entry.index, text)
        })
        .collect()
}

/// Values of `keyword` that come from outside the block `lines` of `path`
/// (e.g. from `Host *`), with their place.
pub fn inherited(
    effective: &Effective,
    keyword: &str,
    block: Option<(&Path, std::ops::Range<usize>)>,
    relative: &dyn Fn(&Path) -> Option<String>,
) -> Vec<(String, String)> {
    let Some(found) = effective.get(keyword) else {
        return Vec::new();
    };
    found
        .values
        .iter()
        .filter(|value| !value.uncertain)
        .filter(|value| match &block {
            Some((path, lines)) => {
                value.at.file != *path || !lines.contains(&value.at.line.saturating_sub(1))
            }
            None => true,
        })
        .map(|value| {
            (
                super::model::join_args(&value.args),
                place(&value.at, relative),
            )
        })
        .collect()
}

/// Whether any `Match` block uses `exec`, which `ssh -G` would run.
pub fn has_match_exec(tree: &ConfigTree) -> bool {
    tree.files().iter().any(|file| {
        file.doc.blocks().iter().any(|info| {
            info.kind == BlockKind::Match
                && info.args.iter().any(|arg| arg.eq_ignore_ascii_case("exec"))
        })
    })
}

/// A warning about the configuration for the list footer.
pub fn notes(
    tree: &ConfigTree,
    ssh_dir: &Path,
    home: &Path,
    relative: &dyn Fn(&Path) -> Option<String>,
) -> Vec<String> {
    let at = |file: FileId, index: usize| -> String {
        let path = tree.files().get(file).map(|f| f.path.as_path());
        format!(
            "{}, Zeile {}",
            path.map_or_else(String::new, |path| file_label(path, relative)),
            index + 1
        )
    };
    let unknown = |(file, item): (FileId, UnknownKeyword)| {
        let what = if item.platform_specific {
            "nur auf manchen Systemen bekannt"
        } else {
            "unbekannte Option"
        };
        format!("{}: {what} „{}“", at(file, item.index), item.keyword)
    };
    let risky = |(file, item): (FileId, RiskyLine)| {
        let what = match item.kind {
            RiskKind::Command => "führt einen Befehl aus",
            RiskKind::Provider => "lädt Programmcode oder nutzt einen fremden Agenten",
            RiskKind::ExternalInclude => "bindet eine Datei außerhalb von ~/.ssh ein",
            RiskKind::HostKeyCheck => "schwächt die Prüfung des Server-Schlüssels",
        };
        format!("{}: „{}“ {what}", at(file, item.index), item.keyword)
    };
    let mut out: Vec<String> = tree.unknown_keywords().into_iter().map(unknown).collect();
    out.extend(tree.risky_lines(ssh_dir, home).into_iter().map(risky));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_sshdir::meta::HostMeta;

    fn tree(config: &str) -> (tempfile::TempDir, ConfigTree) {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir(&ssh).unwrap();
        std::fs::write(ssh.join("config"), config).unwrap();
        let tree = ConfigTree::load_dir(&ssh, dir.path()).unwrap();
        (dir, tree)
    }

    const CONFIG: &str = "ServerAliveInterval 30\n\nHost web\n  HostName web.example.com\n  \
        User bob\n  Port 2222\n\nHost db other\n  User root\n\nMatch host x exec \"true\"\n  \
        User m\n\nHost *\n  User fallback\n";

    #[test]
    fn rows_summarise_the_effective_settings() {
        let (_dir, tree) = tree(CONFIG);
        let rows = host_rows(&tree, &Meta::default());
        let summary: Vec<(&str, &str)> = rows
            .iter()
            .map(|row| (row.alias.as_str(), row.summary.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("web", "bob@web.example.com:2222"),
                ("db", "root@db"),
                ("other", "root@other")
            ]
        );
    }

    #[test]
    fn sections_group_search_and_put_favourites_first() {
        let (_dir, tree) = tree(CONFIG);
        let mut meta = Meta::default();
        meta.hosts.insert(
            "other".into(),
            HostMeta {
                group: Some("Kunden".into()),
                tags: vec!["Produktion".into()],
                ..HostMeta::default()
            },
        );
        meta.hosts.insert(
            "web".into(),
            HostMeta {
                favorite: true,
                ..HostMeta::default()
            },
        );
        let rows = host_rows(&tree, &meta);
        let all = sections(&rows, "");
        assert_eq!(all[0].group.as_deref(), Some("Kunden"));
        assert_eq!(all[1].group, None);
        let names = |section: &Section| -> Vec<&str> {
            section
                .rows
                .iter()
                .map(|&i| rows[i].alias.as_str())
                .collect()
        };
        assert_eq!(names(&all[1]), ["web", "db"]);
        assert_eq!(names(&sections(&rows, "produktion")[0]), ["other"]);
        assert_eq!(names(&sections(&rows, "EXAMPLE.com")[0]), ["web"]);
        assert!(sections(&rows, "nothing").is_empty());
    }

    #[test]
    fn rules_list_everything_that_is_no_plain_host() {
        let (_dir, tree) = tree(CONFIG);
        let relative = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned());
        let found = rules(&tree, &relative);
        let labels: Vec<&str> = found.iter().map(|rule| rule.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Einstellungen vor dem ersten Host",
                "Match host x exec \"true\"",
                "Host *"
            ]
        );
        let (file, block) = find_rule(&tree, &found[2].rule).unwrap();
        assert_eq!(tree.files()[file].doc.blocks()[block].header, "Host *");
        assert!(has_match_exec(&tree));
    }

    #[test]
    fn inherited_values_come_from_other_blocks() {
        let (_dir, tree) = tree(CONFIG);
        let relative = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned());
        let effective = tree.effective("db");
        let file = &tree.files()[0];
        let block = file.doc.blocks()[2].lines.clone();
        let hits = inherited(
            &effective,
            "serveraliveinterval",
            Some((&file.path, block.clone())),
            &relative,
        );
        assert_eq!(hits, [("30".to_owned(), "config, Zeile 1".to_owned())]);
        let own = inherited(&effective, "user", Some((&file.path, block)), &relative);
        assert!(own.is_empty(), "the block's own value is not inherited");
    }
}
