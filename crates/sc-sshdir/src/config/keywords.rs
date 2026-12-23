//! Keyword tables of the OpenSSH 10.6 client (`readconf.c`).

/// How a known keyword is classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeywordClass {
    /// Understood by OpenSSH 10.6 on every platform.
    Standard,
    /// Understood only by some builds (Apple's `UseKeychain`): other
    /// platforms need `IgnoreUnknown` for it.
    PlatformSpecific,
}

/// Every keyword in the `keywords[]` table of `readconf.c`, lowercase,
/// including deprecated and unsupported ones that ssh accepts silently.
const STANDARD: &[&str] = &[
    "addkeystoagent",
    "addressfamily",
    "afstokenpassing",
    "batchmode",
    "bindaddress",
    "bindinterface",
    "canonicaldomains",
    "canonicalizefallbacklocal",
    "canonicalizehostname",
    "canonicalizemaxdots",
    "canonicalizepermittedcnames",
    "casignaturealgorithms",
    "certificatefile",
    "challengeresponseauthentication",
    "channeltimeout",
    "checkhostip",
    "cipher",
    "ciphers",
    "clearallforwardings",
    "compression",
    "compressionlevel",
    "connectionattempts",
    "connecttimeout",
    "controlmaster",
    "controlpath",
    "controlpersist",
    "dsaauthentication",
    "dynamicforward",
    "enableescapecommandline",
    "enablesshkeysign",
    "escapechar",
    "exitonforwardfailure",
    "fallbacktorsh",
    "fingerprinthash",
    "forkafterauthentication",
    "forwardagent",
    "forwardx11",
    "forwardx11timeout",
    "forwardx11trusted",
    "gatewayports",
    "globalknownhostsfile",
    "globalknownhostsfile2",
    "gssapiauthentication",
    "gssapidelegatecredentials",
    "hashknownhosts",
    "host",
    "hostbasedacceptedalgorithms",
    "hostbasedauthentication",
    "hostbasedkeytypes",
    "hostkeyalgorithms",
    "hostkeyalias",
    "hostname",
    "identitiesonly",
    "identityagent",
    "identityfile",
    "identityfile2",
    "ignoreunknown",
    "include",
    "ipqos",
    "kbdinteractiveauthentication",
    "kbdinteractivedevices",
    "keepalive",
    "kerberosauthentication",
    "kerberostgtpassing",
    "kexalgorithms",
    "knownhostscommand",
    "localcommand",
    "localforward",
    "loglevel",
    "logverbose",
    "macs",
    "match",
    "nohostauthenticationforlocalhost",
    "numberofpasswordprompts",
    "obscurekeystroketiming",
    "passwordauthentication",
    "permitlocalcommand",
    "permitremoteopen",
    "pkcs11provider",
    "port",
    "preferredauthentications",
    "protocol",
    "proxycommand",
    "proxyjump",
    "proxyusefdpass",
    "pubkeyacceptedalgorithms",
    "pubkeyacceptedkeytypes",
    "pubkeyauthentication",
    "refuseconnection",
    "rekeylimit",
    "remotecommand",
    "remoteforward",
    "requesttty",
    "requiredrsasize",
    "revokedhostkeys",
    "rhostsauthentication",
    "rhostsrsaauthentication",
    "rsaauthentication",
    "securitykeyprovider",
    "sendenv",
    "serveralivecountmax",
    "serveraliveinterval",
    "sessiontype",
    "setenv",
    "skeyauthentication",
    "smartcarddevice",
    "stdinnull",
    "streamlocalbindmask",
    "streamlocalbindunlink",
    "stricthostkeychecking",
    "syslogfacility",
    "tag",
    "tcpkeepalive",
    "tisauthentication",
    "tunnel",
    "tunneldevice",
    "updatehostkeys",
    "useprivilegedport",
    "user",
    "userknownhostsfile",
    "userknownhostsfile2",
    "useroaming",
    "usersh",
    "verifyhostkeydns",
    "versionaddendum",
    "visualhostkey",
    "warnweakcrypto",
    "xauthlocation",
];

/// Keywords of vendor builds.
const PLATFORM: &[&str] = &["usekeychain"];

/// Classifies a keyword (any case); `None` if OpenSSH would reject it as a
/// bad configuration option. `IgnoreUnknown` is not considered here, see
/// [`super::Document::unknown_keywords`].
pub fn known_keyword(name: &str) -> Option<KeywordClass> {
    let lower = name.to_ascii_lowercase();
    if STANDARD.contains(&lower.as_str()) {
        Some(KeywordClass::Standard)
    } else if PLATFORM.contains(&lower.as_str()) {
        Some(KeywordClass::PlatformSpecific)
    } else {
        None
    }
}

/// Maps the obsolete aliases of `readconf.c` to the current keyword
/// (lowercase in, lowercase out).
pub(super) fn canonical_keyword(lower: &str) -> &str {
    match lower {
        "challengeresponseauthentication" | "skeyauthentication" | "tisauthentication" => {
            "kbdinteractiveauthentication"
        }
        "dsaauthentication" => "pubkeyauthentication",
        "identityfile2" => "identityfile",
        "keepalive" => "tcpkeepalive",
        "hostbasedkeytypes" => "hostbasedacceptedalgorithms",
        "pubkeyacceptedkeytypes" => "pubkeyacceptedalgorithms",
        "smartcarddevice" => "pkcs11provider",
        other => other,
    }
}

/// How repeated occurrences of a keyword combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Policy {
    /// The first active line wins.
    First,
    /// Every active line adds a value (duplicates are dropped).
    Append,
    /// Appends names; `-name` removes earlier ones.
    SendEnv,
    /// The first active line wins as a whole, repeated names inside it are
    /// dropped.
    SetEnv,
}

pub(super) fn policy(canonical: &str) -> Policy {
    match canonical {
        "identityfile" | "certificatefile" | "localforward" | "remoteforward"
        | "dynamicforward" => Policy::Append,
        "sendenv" => Policy::SendEnv,
        "setenv" => Policy::SetEnv,
        _ => Policy::First,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_keywords() {
        assert_eq!(known_keyword("HostName"), Some(KeywordClass::Standard));
        assert_eq!(known_keyword("proxyjump"), Some(KeywordClass::Standard));
        assert_eq!(known_keyword("Match"), Some(KeywordClass::Standard));
        assert_eq!(
            known_keyword("UseKeychain"),
            Some(KeywordClass::PlatformSpecific)
        );
        assert_eq!(
            known_keyword("GSSAPIAuthentication"),
            Some(KeywordClass::Standard)
        );
        assert_eq!(known_keyword("Frobnicate"), None);
    }

    #[test]
    fn aliases_and_policies() {
        assert_eq!(canonical_keyword("identityfile2"), "identityfile");
        assert_eq!(canonical_keyword("user"), "user");
        assert_eq!(policy("localforward"), Policy::Append);
        assert_eq!(policy("setenv"), Policy::SetEnv);
        assert_eq!(policy("user"), Policy::First);
    }
}
