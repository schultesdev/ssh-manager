//! Forwardings as text: display, input fields, validation and the
//! forwardings an ssh config already contains. No GUI code in here.

use sc_ssh::tunnel::{is_loopback, validate_endpoint};
use sc_sshdir::config::Effective;
use sc_sshdir::meta::Forward;

/// Default bind address of new forwardings.
pub const DEFAULT_BIND: &str = "127.0.0.1";

/// The three sorts of forwardings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `-L`.
    Local,
    /// `-R`.
    Remote,
    /// `-D`.
    Dynamic,
}

impl Kind {
    /// All kinds, in the order of the selection.
    pub const ALL: [Kind; 3] = [Kind::Local, Kind::Remote, Kind::Dynamic];

    /// Short German name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "Lokal",
            Self::Remote => "Remote",
            Self::Dynamic => "SOCKS",
        }
    }
}

/// A forwarding as typed into the editor; nothing is checked yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The sort.
    pub kind: Kind,
    /// Bind address.
    pub bind: String,
    /// Port, as typed.
    pub port: String,
    /// Target host (not used by [`Kind::Dynamic`]).
    pub target_host: String,
    /// Target port, as typed (not used by [`Kind::Dynamic`]).
    pub target_port: String,
}

impl Draft {
    /// An empty forwarding of `kind` with the loopback address.
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            bind: DEFAULT_BIND.into(),
            port: String::new(),
            target_host: "localhost".into(),
            target_port: String::new(),
        }
    }

    /// The input fields for an existing forwarding.
    pub fn from_forward(forward: &Forward) -> Self {
        match forward {
            Forward::Local {
                bind,
                port,
                target_host,
                target_port,
            } => Self::filled(Kind::Local, bind, *port, target_host, Some(*target_port)),
            Forward::Remote {
                bind,
                port,
                target_host,
                target_port,
            } => Self::filled(Kind::Remote, bind, *port, target_host, Some(*target_port)),
            Forward::Dynamic { bind, port } => {
                Self::filled(Kind::Dynamic, bind, *port, "localhost", None)
            }
        }
    }

    fn filled(kind: Kind, bind: &str, port: u16, host: &str, target: Option<u16>) -> Self {
        Self {
            kind,
            bind: bind.into(),
            port: port.to_string(),
            target_host: host.into(),
            target_port: target.map(|port| port.to_string()).unwrap_or_default(),
        }
    }

    /// Checks the input and builds the forwarding; the error is German.
    pub fn to_forward(&self) -> Result<Forward, String> {
        let bind = self.bind.trim().to_owned();
        check_endpoint(&bind, "Bind-Adresse")?;
        let port = parse_port(&self.port, "Port")?;
        if self.kind == Kind::Dynamic {
            return Ok(Forward::Dynamic { bind, port });
        }
        let target_host = self.target_host.trim().to_owned();
        check_endpoint(&target_host, "Zieladresse")?;
        if target_host == "*" {
            return Err("Als Ziel ist „*“ nicht erlaubt.".into());
        }
        let target_port = parse_port(&self.target_port, "Zielport")?;
        Ok(match self.kind {
            Kind::Local => Forward::Local {
                bind,
                port,
                target_host,
                target_port,
            },
            _ => Forward::Remote {
                bind,
                port,
                target_host,
                target_port,
            },
        })
    }
}

fn check_endpoint(value: &str, what: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{what}: Bitte etwas eintragen."));
    }
    validate_endpoint(value).map_err(|_| {
        format!(
            "{what}: „{}“ ist nicht gültig (Name oder IP-Adresse, IPv6 in eckigen Klammern).",
            shorten(value)
        )
    })
}

fn parse_port(text: &str, what: &str) -> Result<u16, String> {
    if text.trim().is_empty() {
        return Err(format!("{what}: Bitte eine Portnummer eintragen."));
    }
    match text.trim().parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(format!(
            "{what}: „{}“ ist keine Portnummer (1 bis 65535).",
            shorten(text.trim())
        )),
    }
}

fn shorten(text: &str) -> String {
    let mut short: String = text.chars().filter(|c| !c.is_control()).take(40).collect();
    if text.chars().count() > 40 {
        short.push('…');
    }
    short
}

/// The forwarding in readable form, e.g. `Lokal 127.0.0.1:8080 → db:5432`.
pub fn describe(forward: &Forward) -> String {
    match forward {
        Forward::Local {
            bind,
            port,
            target_host,
            target_port,
        } => format!("Lokal {bind}:{port} → {target_host}:{target_port}"),
        Forward::Remote {
            bind,
            port,
            target_host,
            target_port,
        } => format!("Remote {bind}:{port} → {target_host}:{target_port}"),
        Forward::Dynamic { bind, port } => format!("SOCKS {bind}:{port}"),
    }
}

/// A forwarding of this host that is not loopback-only, in readable form.
pub fn open_binds(forwards: &[Forward]) -> Vec<String> {
    forwards
        .iter()
        .filter(|forward| !is_loopback(bind_of(forward)))
        .map(describe)
        .collect()
}

fn bind_of(forward: &Forward) -> &str {
    match forward {
        Forward::Local { bind, .. }
        | Forward::Remote { bind, .. }
        | Forward::Dynamic { bind, .. } => bind,
    }
}

/// Identifies host and forwardings, to remember what the user confirmed.
pub fn signature(host: &str, forwards: &[Forward]) -> String {
    let parts: Vec<String> = forwards.iter().map(describe).collect();
    format!("{host}|{}", parts.join("|"))
}

/// A port that is opened, and on which side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Listener<'a> {
    on_server: bool,
    bind: &'a str,
    port: u16,
}

fn listener(forward: &Forward) -> Listener<'_> {
    match forward {
        Forward::Local { bind, port, .. } | Forward::Dynamic { bind, port } => Listener {
            on_server: false,
            bind,
            port: *port,
        },
        Forward::Remote { bind, port, .. } => Listener {
            on_server: true,
            bind,
            port: *port,
        },
    }
}

fn is_wildcard(bind: &str) -> bool {
    matches!(bind, "*" | "0.0.0.0" | "[::]" | "::" | "")
}

/// Whether two bind addresses can collide on the same port.
fn binds_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    a == b
        || is_wildcard(&a)
        || is_wildcard(&b)
        || (a == "localhost" && is_loopback(&b))
        || (b == "localhost" && is_loopback(&a))
}

fn collide(a: &Listener<'_>, b: &Listener<'_>) -> bool {
    a.on_server == b.on_server && a.port == b.port && binds_overlap(a.bind, b.bind)
}

/// Ports that are used twice inside `forwards`, as German messages.
pub fn duplicates(forwards: &[Forward]) -> Vec<String> {
    let mut found = Vec::new();
    for (index, first) in forwards.iter().enumerate() {
        let a = listener(first);
        let repeated = forwards[index + 1..]
            .iter()
            .any(|second| collide(&a, &listener(second)));
        let reported = forwards[..index]
            .iter()
            .any(|earlier| collide(&a, &listener(earlier)));
        if repeated && !reported {
            found.push(format!(
                "Der Port {} wird in diesem Profil mehrfach geöffnet.",
                a.port
            ));
        }
    }
    found
}

/// Ports of `forwards` that `other` (a running profile called `name`) uses too.
pub fn clashes_with(forwards: &[Forward], name: &str, other: &[Forward]) -> Vec<String> {
    let mut found = Vec::new();
    for forward in forwards {
        let mine = listener(forward);
        if other.iter().any(|theirs| collide(&mine, &listener(theirs))) {
            found.push(format!(
                "Der Port {} wird schon vom laufenden Tunnel „{}“ benutzt.",
                mine.port,
                shorten(name)
            ));
        }
    }
    found.dedup();
    found
}

/// The forwardings an ssh config opens by itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigForwards {
    /// The ones that could be understood.
    pub forwards: Vec<Forward>,
    /// Lines that could not be turned into a forwarding.
    pub unparsed: usize,
}

impl ConfigForwards {
    /// Whether the config has no forwardings at all.
    pub fn is_empty(&self) -> bool {
        self.forwards.is_empty() && self.unparsed == 0
    }

    /// Number of lines in the config.
    pub fn count(&self) -> usize {
        self.forwards.len() + self.unparsed
    }
}

/// Reads `LocalForward`, `RemoteForward` and `DynamicForward` of a host.
pub fn config_forwards(effective: &Effective) -> ConfigForwards {
    let mut out = ConfigForwards::default();
    for (keyword, kind) in [
        ("LocalForward", Kind::Local),
        ("RemoteForward", Kind::Remote),
        ("DynamicForward", Kind::Dynamic),
    ] {
        let Some(found) = effective.get(keyword) else {
            continue;
        };
        for value in &found.values {
            match parse_config_forward(kind, &value.args) {
                Some(forward) => out.forwards.push(forward),
                None => out.unparsed += 1,
            }
        }
    }
    out
}

fn parse_config_forward(kind: Kind, args: &[String]) -> Option<Forward> {
    let (listen, target) = match (kind, args) {
        (Kind::Dynamic, [listen]) => (listen, None),
        (Kind::Local | Kind::Remote, [listen, target]) => (listen, Some(target)),
        _ => return None,
    };
    let (bind, port) = match listen.rsplit_once(':') {
        Some((bind, port)) => (bind.to_owned(), port.parse::<u16>().ok()?),
        None => (DEFAULT_BIND.to_owned(), listen.parse::<u16>().ok()?),
    };
    let draft = match target {
        None => Draft {
            kind,
            bind,
            port: port.to_string(),
            ..Draft::new(kind)
        },
        Some(target) => {
            let (host, target_port) = target.rsplit_once(':')?;
            Draft {
                kind,
                bind,
                port: port.to_string(),
                target_host: host.to_owned(),
                target_port: target_port.to_owned(),
            }
        }
    };
    draft.to_forward().ok()
}

#[cfg(test)]
mod tests {
    use sc_sshdir::config::ConfigTree;

    use super::*;

    fn local(bind: &str, port: u16) -> Forward {
        Forward::Local {
            bind: bind.into(),
            port,
            target_host: "db".into(),
            target_port: 5432,
        }
    }

    #[test]
    fn forwards_are_described_readably() {
        assert_eq!(
            describe(&local("127.0.0.1", 8080)),
            "Lokal 127.0.0.1:8080 → db:5432"
        );
        let remote = Forward::Remote {
            bind: "127.0.0.1".into(),
            port: 9000,
            target_host: "localhost".into(),
            target_port: 3000,
        };
        assert_eq!(describe(&remote), "Remote 127.0.0.1:9000 → localhost:3000");
        let socks = Forward::Dynamic {
            bind: "[::1]".into(),
            port: 1080,
        };
        assert_eq!(describe(&socks), "SOCKS [::1]:1080");
    }

    #[test]
    fn drafts_round_trip_and_reject_bad_input() {
        let forward = local("127.0.0.1", 8080);
        assert_eq!(Draft::from_forward(&forward).to_forward(), Ok(forward));
        let mut draft = Draft::new(Kind::Local);
        assert!(draft.to_forward().unwrap_err().contains("Port"));
        draft.port = "70000".into();
        assert!(draft.to_forward().is_err());
        draft.port = "0".into();
        assert!(draft.to_forward().is_err());
        draft.port = "80".into();
        draft.target_port = "abc".into();
        assert!(draft.to_forward().unwrap_err().contains("Zielport"));
        draft.target_port = "5432".into();
        draft.target_host = "a b".into();
        assert!(draft.to_forward().unwrap_err().contains("Zieladresse"));
        draft.target_host = "db".into();
        draft.bind = "".into();
        assert!(draft.to_forward().unwrap_err().contains("Bind-Adresse"));
        draft.bind = "::1".into();
        assert!(draft.to_forward().is_err(), "IPv6 needs brackets");
        draft.bind = "[::1]".into();
        assert!(draft.to_forward().is_ok());
    }

    #[test]
    fn dynamic_drafts_ignore_the_target() {
        let mut draft = Draft::new(Kind::Dynamic);
        draft.port = "1080".into();
        draft.target_host = "!!".into();
        assert_eq!(
            draft.to_forward(),
            Ok(Forward::Dynamic {
                bind: "127.0.0.1".into(),
                port: 1080
            })
        );
    }

    #[test]
    fn duplicate_listeners_are_found_once() {
        let forwards = [
            local("127.0.0.1", 8080),
            local("localhost", 8080),
            local("127.0.0.1", 9090),
        ];
        let found = duplicates(&forwards);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("8080"));
        assert!(duplicates(&[local("127.0.0.1", 1), local("127.0.0.2", 1)]).is_empty());
        assert_eq!(
            duplicates(&[local("0.0.0.0", 1), local("127.0.0.2", 1)]).len(),
            1
        );
        let remote = Forward::Remote {
            bind: "127.0.0.1".into(),
            port: 1,
            target_host: "x".into(),
            target_port: 1,
        };
        assert!(
            duplicates(&[local("127.0.0.1", 1), remote]).is_empty(),
            "a remote port lives on the server"
        );
    }

    #[test]
    fn clashes_with_running_profiles_are_named() {
        let found = clashes_with(
            &[local("127.0.0.1", 8080)],
            "Datenbank",
            &[local("*", 8080)],
        );
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("„Datenbank“"));
        assert!(clashes_with(&[local("127.0.0.1", 1)], "x", &[local("127.0.0.1", 2)]).is_empty());
    }

    #[test]
    fn open_binds_list_what_is_reachable_from_outside() {
        let forwards = [local("127.0.0.1", 1), local("0.0.0.0", 2)];
        assert_eq!(open_binds(&forwards), vec!["Lokal 0.0.0.0:2 → db:5432"]);
        assert_ne!(signature("a", &forwards), signature("b", &forwards));
        assert_ne!(signature("a", &forwards), signature("a", &forwards[..1]));
    }

    #[test]
    fn forwards_in_the_config_are_understood() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config"),
            "Host web\n  LocalForward 8080 db:5432\n  LocalForward 0.0.0.0:8081 [::1]:80\n  \
             RemoteForward 9000 localhost:3000\n  DynamicForward 1080\n  LocalForward broken\n",
        )
        .unwrap();
        let tree = ConfigTree::load_dir(dir.path(), dir.path()).unwrap();
        let found = config_forwards(&tree.effective("web"));
        assert_eq!(found.unparsed, 1);
        assert_eq!(found.count(), 5);
        assert_eq!(found.forwards.len(), 4);
        assert_eq!(
            describe(&found.forwards[0]),
            "Lokal 127.0.0.1:8080 → db:5432"
        );
        assert_eq!(
            describe(&found.forwards[1]),
            "Lokal 0.0.0.0:8081 → [::1]:80"
        );
        assert_eq!(describe(&found.forwards[3]), "SOCKS 127.0.0.1:1080");
        assert!(config_forwards(&tree.effective("other")).is_empty());
    }
}
