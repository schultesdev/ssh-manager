//! Tokenizer and pattern matchers that mirror OpenSSH (`argv_split`, `match.c`).

/// One argument as split by `argv_split`, with the byte offset where it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Token {
    pub text: String,
    pub end: usize,
}

/// Characters OpenSSH strips from the end of a config line.
pub(super) const LINE_END_WS: [char; 5] = [' ', '\t', '\r', '\n', '\x0c'];

/// `argv_split(s, terminate_on_comment = 1)`. `None` means unbalanced quotes.
///
/// A `#` starts a comment only where a token would start. Backslash escapes
/// `\`, `'` and `"`, and a space outside of quotes; other backslashes stay.
pub(super) fn argv_split(s: &str) -> Option<Vec<Token>> {
    let b = s.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b' ' || b[i] == b'\t' {
            i += 1;
            continue;
        }
        if b[i] == b'#' {
            break;
        }
        let mut quote = 0u8;
        let mut out = Vec::new();
        while i < b.len() {
            let c = b[i];
            if c == b'\\' {
                match b.get(i + 1) {
                    Some(&n)
                        if n == b'\'' || n == b'"' || n == b'\\' || (quote == 0 && n == b' ') =>
                    {
                        i += 1;
                        out.push(n);
                    }
                    _ => out.push(c),
                }
            } else if quote == 0 && (c == b' ' || c == b'\t') {
                break;
            } else if quote == 0 && (c == b'"' || c == b'\'') {
                quote = c;
            } else if quote != 0 && c == quote {
                quote = 0;
            } else {
                out.push(c);
            }
            i += 1;
        }
        if quote != 0 {
            return None;
        }
        tokens.push(Token {
            text: String::from_utf8(out).ok()?,
            end: i,
        });
    }
    Some(tokens)
}

/// Writes an argument so that [`argv_split`] reads it back unchanged.
pub(super) fn quote_arg(arg: &str) -> String {
    let chars: Vec<char> = arg.chars().collect();
    let risky_backslash = chars.iter().enumerate().any(|(i, &c)| {
        c == '\\'
            && chars
                .get(i + 1)
                .is_none_or(|n| matches!(n, '\\' | '"' | '\'' | ' '))
    });
    let plain = !arg.is_empty()
        && !risky_backslash
        && !arg.starts_with(['#', '='])
        && !arg.contains([' ', '\t', '\r', '\x0c', '"', '\'']);
    if plain {
        return arg.to_owned();
    }
    let mut out = String::from("\"");
    for (i, &c) in chars.iter().enumerate() {
        let next = chars.get(i + 1);
        match c {
            '"' => out.push_str("\\\""),
            '\\' if next.is_none_or(|n| matches!(n, '\\' | '"' | '\'')) => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `match_pattern`: `*` and `?` wildcards, case-sensitive, byte-wise.
pub(super) fn match_pattern(text: &str, pattern: &str) -> bool {
    let (t, p) = (text.as_bytes(), pattern.as_bytes());
    let (mut ti, mut pi) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

/// `match_pattern_list(text, list, dolower = 1)`: comma separated patterns,
/// `!` negates, a negated hit rejects the whole list.
pub(super) fn match_pattern_list_ci(text: &str, list: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let mut hit = false;
    for item in list.split(',') {
        let item = item.to_ascii_lowercase();
        let (negated, pat) = match item.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, item.as_str()),
        };
        if match_pattern(&text, pat) {
            if negated {
                return false;
            }
            hit = true;
        }
    }
    hit
}

/// Whether a `Host` line with these patterns applies to `alias`: a
/// positive hit activates, any negated hit vetoes.
pub(super) fn host_matches(alias: &str, patterns: &[String]) -> bool {
    let mut active = false;
    for arg in patterns {
        let (negated, pat) = match arg.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, arg.as_str()),
        };
        if match_pattern(alias, pat) {
            if negated {
                return false;
            }
            active = true;
        }
    }
    active
}

/// `glob(3)` matching of one path component (`*`, `?`, `[...]`, leading dot
/// must be matched explicitly).
pub(super) fn glob_component(name: &str, pattern: &str) -> bool {
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    let n: Vec<char> = name.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    glob_rec(&n, &p)
}

fn glob_rec(n: &[char], p: &[char]) -> bool {
    match p.first() {
        None => n.is_empty(),
        Some('*') => (0..=n.len()).any(|k| glob_rec(&n[k..], &p[1..])),
        Some('?') => !n.is_empty() && glob_rec(&n[1..], &p[1..]),
        Some('[') => match (n.first(), class_end(p)) {
            (Some(&c), Some(end)) => class_has(&p[1..end], c) && glob_rec(&n[1..], &p[end + 1..]),
            (Some(&c), None) => c == '[' && glob_rec(&n[1..], &p[1..]),
            _ => false,
        },
        Some(&c) => n.first() == Some(&c) && glob_rec(&n[1..], &p[1..]),
    }
}

/// Index of the `]` closing the class that starts at `p[0]`.
fn class_end(p: &[char]) -> Option<usize> {
    let mut i = 1;
    if matches!(p.get(i), Some('!' | '^')) {
        i += 1;
    }
    if p.get(i) == Some(&']') {
        i += 1;
    }
    p[i..].iter().position(|&c| c == ']').map(|k| k + i)
}

fn class_has(class: &[char], c: char) -> bool {
    let (negated, class) = match class.first() {
        Some('!' | '^') => (true, &class[1..]),
        _ => (false, class),
    };
    let mut found = false;
    let mut i = 0;
    while i < class.len() {
        if class.get(i + 1) == Some(&'-') && i + 2 < class.len() {
            found |= class[i] <= c && c <= class[i + 2];
            i += 3;
        } else {
            found |= class[i] == c;
            i += 1;
        }
    }
    found != negated
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn split(s: &str) -> Vec<String> {
        argv_split(s).unwrap().into_iter().map(|t| t.text).collect()
    }

    #[test]
    fn argv_split_rules() {
        assert_eq!(split("a b\tc"), ["a", "b", "c"]);
        assert_eq!(split(r#"a "b c" 'd e'"#), ["a", "b c", "d e"]);
        assert_eq!(split(r#"a\ b c"#), ["a b", "c"]);
        assert_eq!(split(r#""a\"b" c\\d"#), ["a\"b", "c\\d"]);
        assert_eq!(split(r#"C:\Users\me"#), [r#"C:\Users\me"#]);
        assert_eq!(split(r#""a\ b""#), [r#"a\ b"#]);
        assert_eq!(split(r#"x"y z"w"#), ["xy zw"]);
        assert_eq!(split(r#""""#), [""]);
    }

    #[test]
    fn comment_only_at_token_start() {
        assert_eq!(split("a #b c"), ["a"]);
        assert_eq!(split("a#b c"), ["a#b", "c"]);
        assert_eq!(split("a \"#b\""), ["a", "#b"]);
        assert!(split("# only").is_empty());
    }

    #[test]
    fn unbalanced_quotes_fail() {
        assert!(argv_split("a \"b").is_none());
        assert!(argv_split("a 'b").is_none());
    }

    #[test]
    fn token_end_offsets() {
        let t = argv_split("ab  \"c d\"  # x").unwrap();
        assert_eq!(t[0].end, 2);
        assert_eq!(t[1].end, 9);
    }

    #[test]
    fn pattern_matching() {
        assert!(match_pattern("web1", "web*"));
        assert!(match_pattern("web1", "w?b1"));
        assert!(match_pattern("web1", "*"));
        assert!(match_pattern("", "*"));
        assert!(!match_pattern("web1", "web"));
        assert!(!match_pattern("Web1", "web*"));
        assert!(match_pattern("a.b.c", "*.c"));
        assert!(!match_pattern("abc", "a*d"));
    }

    #[test]
    fn host_negation_vetoes() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(host_matches("a", &p(&["*", "!b"])));
        assert!(!host_matches("b", &p(&["*", "!b"])));
        assert!(!host_matches("b", &p(&["!b", "*"])));
        assert!(!host_matches("a", &p(&["!b"])));
    }

    #[test]
    fn pattern_list_ci() {
        assert!(match_pattern_list_ci("UseKeychain", "usekeychain,addkeys*"));
        assert!(!match_pattern_list_ci("foo", "*,!foo"));
        assert!(match_pattern_list_ci("bar", "*,!foo"));
    }

    #[test]
    fn glob_components() {
        assert!(glob_component("a.conf", "*.conf"));
        assert!(!glob_component(".hidden.conf", "*.conf"));
        assert!(glob_component(".x", ".*"));
        assert!(glob_component("a1", "a[0-9]"));
        assert!(!glob_component("ab", "a[0-9]"));
        assert!(glob_component("ab", "a[!0-9]"));
        assert!(glob_component("a[", "a["));
    }

    proptest! {
        #[test]
        fn quote_round_trips(args in proptest::collection::vec("[ -~\t\u{e4}\\\\\"']{0,8}", 1..4)) {
            let line = args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ");
            let back: Vec<String> = argv_split(&line).unwrap().into_iter().map(|t| t.text).collect();
            prop_assert_eq!(back, args);
        }
    }
}
