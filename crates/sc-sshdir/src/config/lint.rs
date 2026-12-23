//! Lints: unknown keywords and lines that run commands, load code or weaken
//! the host key check.

use std::path::{Component, Path};

use super::doc::Document;
use super::keywords::{KeywordClass, known_keyword};
use super::lex::match_pattern_list_ci;
use super::tree::include_path;

/// A keyword OpenSSH would reject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownKeyword {
    /// Line index (0-based).
    pub index: usize,
    /// The keyword as written.
    pub keyword: String,
    /// Known on some platforms only (`UseKeychain`); safe with
    /// `IgnoreUnknown` or on that platform.
    pub platform_specific: bool,
}

/// Why a line is risky.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskKind {
    /// Runs a local command (`ProxyCommand`, `LocalCommand`, `Match exec`, ...).
    Command,
    /// Loads a provider library or talks to a freely chosen agent socket.
    Provider,
    /// `Include` of a file outside the ssh directory.
    ExternalInclude,
    /// Weakens the check of the server's host key.
    HostKeyCheck,
}

/// A line that executes commands, loads code, weakens the host key check or
/// reaches outside `~/.ssh`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskyLine {
    /// Line index (0-based).
    pub index: usize,
    /// The keyword as written.
    pub keyword: String,
    /// Category.
    pub kind: RiskKind,
    /// The whole line as written.
    pub text: String,
}

impl Document {
    /// Keywords OpenSSH would reject, minus those covered by an earlier
    /// `IgnoreUnknown` line.
    pub fn unknown_keywords(&self) -> Vec<UnknownKeyword> {
        self.unknown_keywords_with(&mut None)
    }

    /// Like [`Document::unknown_keywords`], carrying the `IgnoreUnknown`
    /// list across files.
    pub(super) fn unknown_keywords_with(
        &self,
        ignored: &mut Option<String>,
    ) -> Vec<UnknownKeyword> {
        let mut out = Vec::new();
        for (index, dir) in self.dirs() {
            if dir.keyword == "ignoreunknown" {
                if ignored.is_none() {
                    *ignored = dir.args.first().cloned();
                }
                continue;
            }
            let class = known_keyword(&dir.keyword);
            if class == Some(KeywordClass::Standard) {
                continue;
            }
            if ignored
                .as_deref()
                .is_some_and(|l| match_pattern_list_ci(&dir.keyword, l))
            {
                continue;
            }
            out.push(UnknownKeyword {
                index,
                keyword: self.keyword_text(index),
                platform_specific: class.is_some(),
            });
        }
        out
    }

    /// Lines that execute commands, load code or include files from outside
    /// `ssh_dir`.
    pub fn risky_lines(&self, ssh_dir: &Path, home: &Path) -> Vec<RiskyLine> {
        let mut out = Vec::new();
        for (index, dir) in self.dirs() {
            let first = dir.args.first().map(|a| a.to_ascii_lowercase());
            let kind = match dir.keyword.as_str() {
                "proxycommand" | "knownhostscommand" => {
                    (first.as_deref() != Some("none")).then_some(RiskKind::Command)
                }
                "localcommand" => Some(RiskKind::Command),
                "permitlocalcommand" => (first.as_deref() == Some("yes")
                    || first.as_deref() == Some("true"))
                .then_some(RiskKind::Command),
                "pkcs11provider" | "smartcarddevice" | "securitykeyprovider" | "identityagent" => {
                    (!matches!(first.as_deref(), Some("none" | "internal")))
                        .then_some(RiskKind::Provider)
                }
                "match" => match_has_exec(&dir.args).then_some(RiskKind::Command),
                "stricthostkeychecking" => matches!(first.as_deref(), Some("no" | "off" | "false"))
                    .then_some(RiskKind::HostKeyCheck),
                "nohostauthenticationforlocalhost" | "verifyhostkeydns" => {
                    matches!(first.as_deref(), Some("yes" | "true"))
                        .then_some(RiskKind::HostKeyCheck)
                }
                "userknownhostsfile" | "globalknownhostsfile" => dir
                    .args
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("none") || is_outside(a, ssh_dir, home))
                    .then_some(RiskKind::HostKeyCheck),
                "include" => dir
                    .args
                    .iter()
                    .any(|a| is_outside(a, ssh_dir, home))
                    .then_some(RiskKind::ExternalInclude),
                _ => None,
            };
            if let Some(kind) = kind {
                out.push(RiskyLine {
                    index,
                    keyword: self.keyword_text(index),
                    kind,
                    text: String::from_utf8_lossy(&self.lines[index].raw).into_owned(),
                });
            }
        }
        out
    }
}

fn is_outside(arg: &str, ssh_dir: &Path, home: &Path) -> bool {
    match include_path(arg, ssh_dir, home) {
        None => true,
        Some(p) => !p.starts_with(ssh_dir) || p.components().any(|c| c == Component::ParentDir),
    }
}

/// Walks the criteria of a `Match` line the way `match_cfg_line` does.
fn match_has_exec(args: &[String]) -> bool {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let lower = arg.trim_start_matches('!').to_ascii_lowercase();
        match lower.as_str() {
            "exec" => return true,
            "all" | "canonical" | "final" => {}
            l if l.starts_with("exec=") => return true,
            l if l.contains('=') => {}
            _ => {
                it.next();
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(s: &str) -> Document {
        Document::parse(s.as_bytes())
    }

    #[test]
    fn weakened_host_key_checks_are_risky() {
        let d = doc(
            "StrictHostKeyChecking no\nUserKnownHostsFile /dev/null\nStrictHostKeyChecking ask\n\
             UserKnownHostsFile ~/.ssh/known_hosts\nVerifyHostKeyDNS yes\n",
        );
        let risky = d.risky_lines(Path::new("/h/.ssh"), Path::new("/h"));
        assert!(risky.iter().all(|r| r.kind == RiskKind::HostKeyCheck));
        let lines: Vec<usize> = risky.iter().map(|r| r.index).collect();
        assert_eq!(lines, [0, 1, 4]);
    }

    #[test]
    fn unknown_keywords_are_listed() {
        let d = doc("Frob 1\nHost a\n  UseKeychain yes\n  User x\n  Bar2 y\n");
        let u = d.unknown_keywords();
        assert_eq!(u.len(), 3);
        assert_eq!(
            (u[0].index, u[0].keyword.as_str(), u[0].platform_specific),
            (0, "Frob", false)
        );
        assert_eq!(
            (u[1].keyword.as_str(), u[1].platform_specific),
            ("UseKeychain", true)
        );
        assert_eq!(u[2].index, 4);
    }

    #[test]
    fn ignore_unknown_applies_to_later_lines_only() {
        let d = doc(
            "Frob 1\nIgnoreUnknown usekeychain,Frob*\nFrob2 1\nUseKeychain yes\nOther 1\nIgnoreUnknown Other\n",
        );
        let kws: Vec<_> = d
            .unknown_keywords()
            .into_iter()
            .map(|u| u.keyword)
            .collect();
        assert_eq!(kws, ["Frob", "Other"]);
    }

    #[test]
    fn ignore_unknown_carries_over_files() {
        let a = doc("IgnoreUnknown Foo\n");
        let b = doc("Foo 1\nBar 1\n");
        let mut ig = None;
        assert!(a.unknown_keywords_with(&mut ig).is_empty());
        assert_eq!(b.unknown_keywords_with(&mut ig).len(), 1);
    }

    #[test]
    fn risky_lines_are_found() {
        let d = doc(concat!(
            "Include config.d/*\n",
            "Include ~/.ssh/more /etc/ssh/x ../up\n",
            "Host a\n",
            "  ProxyCommand ssh -W %h:%p j\n",
            "  ProxyCommand none\n",
            "  LocalCommand echo hi\n",
            "  PermitLocalCommand yes\n",
            "  PermitLocalCommand no\n",
            "  KnownHostsCommand /x\n",
            "  PKCS11Provider /lib/x.so\n",
            "  SecurityKeyProvider internal\n",
            "  IdentityAgent ~/sock\n",
            "  IdentityAgent none\n",
            "  ProxyJump j\n",
            "Match host x exec \"true\"\n",
            "Match host=exec user q\n",
            "Match !exec=true\n",
            "Match final all\n",
        ));
        let r = d.risky_lines(Path::new("/h/.ssh"), Path::new("/h"));
        let got: Vec<(usize, RiskKind)> = r.iter().map(|x| (x.index, x.kind)).collect();
        assert_eq!(
            got,
            [
                (1, RiskKind::ExternalInclude),
                (3, RiskKind::Command),
                (5, RiskKind::Command),
                (6, RiskKind::Command),
                (8, RiskKind::Command),
                (9, RiskKind::Provider),
                (11, RiskKind::Provider),
                (14, RiskKind::Command),
                (16, RiskKind::Command),
            ]
        );
        assert_eq!(r[1].text, "  ProxyCommand ssh -W %h:%p j");
    }
}
