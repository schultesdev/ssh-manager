//! Parts of the settings page that need no GUI: command lines, choices and
//! texts.

use std::time::{SystemTime, UNIX_EPOCH};

use sc_ssh::launch::ExternalTerminal;

/// What the user picks for the external terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// The first known terminal that is installed.
    Auto,
    /// A terminal by name or path.
    Program(String),
    /// An own command line.
    Custom,
}

impl Choice {
    /// The choice that leads to `setting`.
    pub fn of(setting: &ExternalTerminal) -> Self {
        match setting {
            ExternalTerminal::Auto => Self::Auto,
            ExternalTerminal::Program { program } => Self::Program(program.clone()),
            ExternalTerminal::Custom { .. } => Self::Custom,
        }
    }
}

/// The template that "Eigene Befehlszeile" starts with.
pub const CUSTOM_EXAMPLE: &str = "xterm -e {ssh}";

/// Splits a command line into arguments: blanks separate, single quotes keep
/// everything, double quotes keep everything but `\"` and `\\`, a backslash
/// before a blank or quote outside of quotes escapes it (other backslashes
/// stay, so Windows paths survive).
pub fn split_command_line(text: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(other) => current.push(other),
                        None => {
                            return Err(
                                "Das einfache Anführungszeichen wird nicht geschlossen.".into()
                            );
                        }
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('"' | '\\')) => {
                            current.extend(chars.next());
                        }
                        Some(other) => current.push(other),
                        None => return Err("Das Anführungszeichen wird nicht geschlossen.".into()),
                    }
                }
            }
            '\\' if chars
                .peek()
                .is_some_and(|n| n.is_whitespace() || matches!(n, '"' | '\'')) =>
            {
                started = true;
                current.extend(chars.next());
            }
            other => {
                started = true;
                current.push(other);
            }
        }
    }
    if started {
        args.push(current);
    }
    Ok(args)
}

/// The inverse of [`split_command_line`]: quotes what needs it.
pub fn join_command_line(args: &[String]) -> String {
    let quote = |arg: &String| {
        if !arg.is_empty() && !arg.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
        {
            return arg.clone();
        }
        format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
    };
    args.iter().map(quote).collect::<Vec<_>>().join(" ")
}

/// Checks a command line for the external terminal and returns its arguments.
pub fn parse_custom(text: &str) -> Result<Vec<String>, String> {
    let args = split_command_line(text)?;
    if args.is_empty() {
        return Err("Die Befehlszeile ist leer.".into());
    }
    if !args.iter().any(|arg| arg.contains("{ssh}")) {
        return Err("Die Befehlszeile braucht {ssh}, dort wird der ssh-Aufruf eingesetzt.".into());
    }
    if args[0].contains("{ssh}") {
        return Err("Das Programm selbst darf nicht {ssh} sein.".into());
    }
    Ok(args)
}

/// The known terminals of `launch::TERMINALS` for which `installed` is true.
pub fn installed_terminals(installed: impl Fn(&str) -> bool) -> Vec<&'static str> {
    sc_ssh::launch::TERMINALS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| installed(name))
        .collect()
}

/// A size in bytes for people.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let number = format!("{value:.1}").replace('.', ",");
    format!("{} {}", number.trim_end_matches(",0"), UNITS[unit])
}

/// `23.12.2026 14:05 UTC`.
pub fn format_time(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0));
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let rest = secs.rem_euclid(86_400);
    format!(
        "{day:02}.{month:02}.{year} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
}

/// Date of a day count since 1970-01-01 (proleptic Gregorian calendar).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// How the content of a backup is shown before it is restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preview {
    /// As a text diff.
    Text,
    /// Not at all: a private key must not appear on the screen.
    Secret,
    /// Not at all: no text.
    Binary,
}

impl Preview {
    /// The kind of preview for the content of a file.
    pub fn of(bytes: &[u8]) -> Self {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Self::Binary;
        };
        if text.contains("PRIVATE KEY-----") {
            Self::Secret
        } else {
            Self::Text
        }
    }
}

impl Preview {
    /// Like [`Preview::of`], but the lines the restore removes count as well: a
    /// private key that is replaced by a text must not show up in the diff.
    pub fn of_change(bytes: &[u8], diff: &str) -> Self {
        match Self::of(bytes) {
            Self::Text if diff.contains("PRIVATE KEY-----") => Self::Secret,
            other => other,
        }
    }
}

/// `"1 Stand"`, `"3 Stände"`.
pub fn count_versions(count: usize) -> String {
    if count == 1 {
        "1 Stand".into()
    } else {
        format!("{count} Stände")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn command_lines_split_and_join() {
        assert_eq!(
            split_command_line("kitty -e  {ssh}").unwrap(),
            args(&["kitty", "-e", "{ssh}"])
        );
        assert_eq!(
            split_command_line(r#""C:\Program Files\wt\wt.exe" new-tab 'a b' x\ y """#).unwrap(),
            args(&["C:\\Program Files\\wt\\wt.exe", "new-tab", "a b", "x y", ""])
        );
        assert!(split_command_line("a 'b").is_err());
        assert!(split_command_line("a \"b").is_err());
        assert!(split_command_line("   ").unwrap().is_empty());
        for list in [
            args(&["kitty", "{ssh}"]),
            args(&["C:\\Program Files\\x.exe", "a\"b", "", "it's"]),
            args(&["sh", "-c", "echo \\ {ssh}"]),
        ] {
            assert_eq!(split_command_line(&join_command_line(&list)).unwrap(), list);
        }
    }

    #[test]
    fn custom_command_line_needs_the_placeholder() {
        assert_eq!(parse_custom(CUSTOM_EXAMPLE).unwrap().len(), 3);
        assert!(parse_custom("").is_err());
        assert!(parse_custom("xterm -e ssh").is_err());
        assert!(parse_custom("{ssh}").is_err());
        assert!(parse_custom("sh -c 'x {ssh}'").is_ok());
    }

    #[test]
    fn choices() {
        assert_eq!(Choice::of(&ExternalTerminal::Auto), Choice::Auto);
        let program = ExternalTerminal::Program {
            program: "kitty".into(),
        };
        assert_eq!(Choice::of(&program), Choice::Program("kitty".into()));
        let custom = ExternalTerminal::Custom { argv: Vec::new() };
        assert_eq!(Choice::of(&custom), Choice::Custom);
        let found = installed_terminals(|name| name == "kitty" || name == "xterm");
        assert_eq!(found, ["kitty", "xterm"]);
    }

    #[test]
    fn sizes_and_times() {
        assert_eq!(format_size(12), "12 B");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(1536), "1,5 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5 MB");
        let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);
        assert_eq!(format_time(at(0)), "01.01.1970 00:00 UTC");
        assert_eq!(format_time(at(1_782_223_500)), "23.06.2026 14:05 UTC");
        assert_eq!(
            format_time(at(951_782_400 + 86_400 * 59)),
            "28.04.2000 00:00 UTC"
        );
        assert_eq!(format_time(at(1_709_164_800)), "29.02.2024 00:00 UTC");
    }

    #[test]
    fn previews_hide_secrets() {
        assert_eq!(Preview::of(b"Host a\n"), Preview::Text);
        let key = b"-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----\n";
        assert_eq!(Preview::of(key), Preview::Secret);
        assert_eq!(Preview::of(&[0xff, 0xfe]), Preview::Binary);
        let diff = "-----BEGIN OPENSSH PRIVATE KEY-----\n";
        assert_eq!(Preview::of_change(b"x", diff), Preview::Secret);
        assert_eq!(Preview::of_change(b"x", "+x"), Preview::Text);
    }

    #[test]
    fn version_counts() {
        assert_eq!(count_versions(1), "1 Stand");
        assert_eq!(count_versions(4), "4 Stände");
    }
}
