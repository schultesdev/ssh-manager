//! Windows ACL handling. The argument building and SID parsing are
//! platform-independent so that they are tested everywhere.

use std::ffi::OsString;
use std::path::Path;

/// Well-known SIDs that always keep access: `SYSTEM` and `Administrators`.
const SYSTEM_SID: &str = "S-1-5-18";
const ADMINISTRATORS_SID: &str = "S-1-5-32-544";

/// Extracts the user SID from the output of `whoami /user` (table or CSV
/// format): the last token that looks like a SID.
pub(crate) fn parse_whoami_sid(output: &str) -> Option<String> {
    output
        .split(|c: char| c.is_whitespace() || c == ',' || c == '"')
        .rfind(|token| is_sid(token))
        .map(str::to_owned)
}

fn is_sid(token: &str) -> bool {
    let Some(rest) = token.strip_prefix("S-") else {
        return false;
    };
    let mut parts = rest.split('-');
    let revision_ok = parts
        .next()
        .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    let mut count = 0;
    let rest_ok = parts.all(|part| {
        count += 1;
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
    });
    revision_ok && rest_ok && count >= 1
}

/// Argument lists for the `icacls` calls that leave only the current user,
/// `SYSTEM` and `Administrators` with access and drop inherited entries.
pub(crate) fn icacls_args(path: &Path, user_sid: &str, is_dir: bool) -> Vec<OsString> {
    let text = path.as_os_str().to_string_lossy();
    let plain = match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_owned(),
        _ => text.into_owned(),
    };
    let rights = if is_dir { "(OI)(CI)F" } else { "F" };
    let mut args: Vec<OsString> = vec![plain.into(), "/inheritance:r".into()];
    for sid in [user_sid, SYSTEM_SID, ADMINISTRATORS_SID] {
        args.push("/grant:r".into());
        args.push(format!("*{sid}:{rights}").into());
    }
    args
}

/// Restricts `path` to the current user, `SYSTEM` and `Administrators`.
#[cfg(windows)]
pub(crate) fn restrict(path: &Path, is_dir: bool) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::OnceLock;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn tool(name: &str) -> std::io::Result<PathBuf> {
        let root = std::env::var_os("SystemRoot").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "SystemRoot is not set")
        })?;
        Ok(PathBuf::from(root).join("System32").join(name))
    }

    fn run(name: &str, args: &[OsString]) -> std::io::Result<String> {
        let output = Command::new(tool(name)?)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(std::io::Error::other(format!(
                "{name} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }

    static SID: OnceLock<Result<String, String>> = OnceLock::new();
    let sid = SID
        .get_or_init(|| {
            let args: Vec<OsString> =
                vec!["/user".into(), "/fo".into(), "csv".into(), "/nh".into()];
            let output = run("whoami.exe", &args).map_err(|err| err.to_string())?;
            parse_whoami_sid(&output).ok_or_else(|| "no SID in whoami output".to_owned())
        })
        .as_ref()
        .map_err(|err| std::io::Error::other(err.clone()))?;
    run("icacls.exe", &icacls_args(path, sid, is_dir)).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sid_is_found_in_csv_and_table_output() {
        let csv = "\"DESKTOP\\gregor\",\"S-1-5-21-1004336348-1177238915-682003330-1000\"\r\n";
        assert_eq!(
            parse_whoami_sid(csv).as_deref(),
            Some("S-1-5-21-1004336348-1177238915-682003330-1000")
        );
        let table = "USER INFORMATION\r\n----------------\r\n\r\nUser Name        SID\r\n=============== ====\r\ndesktop\\gregor S-1-5-21-1-2-3-1001\r\n";
        assert_eq!(
            parse_whoami_sid(table).as_deref(),
            Some("S-1-5-21-1-2-3-1001")
        );
        assert_eq!(parse_whoami_sid("no sid here S-x S-1 S-1-a"), None);
    }

    #[test]
    fn icacls_args_drop_inheritance_and_grant_three_sids() {
        let args = icacls_args(
            Path::new(r"\\?\C:\Users\a\.ssh\id"),
            "S-1-5-21-1-2-3-1001",
            false,
        );
        let args: Vec<_> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                r"C:\Users\a\.ssh\id",
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-21-1-2-3-1001:F",
                "/grant:r",
                "*S-1-5-18:F",
                "/grant:r",
                "*S-1-5-32-544:F",
            ]
        );
        let dir = icacls_args(Path::new(r"\\?\UNC\srv\share"), "S-1-5-21-1", true);
        assert_eq!(dir[0], r"\\?\UNC\srv\share");
        assert_eq!(dir[3], "*S-1-5-21-1:(OI)(CI)F");
    }
}
