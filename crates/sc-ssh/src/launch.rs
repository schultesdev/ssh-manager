//! Command lines for the launch modes: direct, local shell, external terminal.
//!
//! Everything that builds a command line is a pure function so that the
//! forms for every platform are tested on Linux.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::exe::{SshError, locate, validate_alias};

/// A program with arguments, ready to be handed to a PTY or `Command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    /// Program to run.
    pub program: PathBuf,
    /// Arguments, quoted by the process API of the caller.
    pub args: Vec<String>,
    /// Windows only: appended to the command line verbatim (needed for the
    /// quoting rules of `cmd.exe`). Empty on other platforms.
    pub raw_args: Vec<String>,
    /// Windows only: start in a new console window.
    pub new_console: bool,
}

impl LaunchCommand {
    fn new(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            raw_args: Vec::new(),
            new_console: false,
        }
    }

    /// A `std` command with the arguments (and raw arguments on Windows) applied.
    pub fn to_command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            for raw in &self.raw_args {
                cmd.raw_arg(raw);
            }
        }
        cmd
    }
}

/// Shell families the local-shell mode can start `ssh` from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    /// bash, zsh, sh, dash, ksh, csh and friends: `-i -c 'cmd; exec shell -i'`.
    Posix,
    /// fish: like POSIX, with fish quoting.
    Fish,
    /// `pwsh` and `powershell`: `-NoExit -Command`.
    PowerShell,
    /// `cmd.exe`: `/K`.
    Cmd,
}

impl ShellKind {
    /// Shell family of a program, by file name; `None` if unsupported.
    pub fn of(shell: &Path) -> Option<Self> {
        // Split by hand so that Windows paths are understood on any host.
        let name = shell
            .to_str()?
            .rsplit(['/', '\\'])
            .next()?
            .to_ascii_lowercase();
        let stem = name.strip_suffix(".exe").unwrap_or(&name).to_owned();
        match stem.as_str() {
            "bash" | "zsh" | "sh" | "dash" | "ash" | "ksh" | "mksh" | "csh" | "tcsh" => {
                Some(Self::Posix)
            }
            "fish" => Some(Self::Fish),
            "pwsh" | "powershell" => Some(Self::PowerShell),
            "cmd" => Some(Self::Cmd),
            _ => None,
        }
    }
}

/// `ssh -- alias`, run directly.
pub fn direct(ssh: &Path, alias: &str) -> Result<LaunchCommand, SshError> {
    validate_alias(alias)?;
    Ok(LaunchCommand::new(ssh, vec!["--".into(), alias.into()]))
}

/// The user's shell running `ssh -- alias` and staying open afterwards.
pub fn local_shell(ssh: &Path, alias: &str, shell: &Path) -> Result<LaunchCommand, SshError> {
    validate_alias(alias)?;
    let ssh_text = utf8(ssh)?;
    let shell_text = utf8(shell)?;
    let kind = ShellKind::of(shell)
        .ok_or_else(|| SshError::Invalid(format!("unsupported shell {shell_text}")))?;
    let mut cmd = match kind {
        ShellKind::Posix => LaunchCommand::new(
            shell,
            vec![
                "-i".into(),
                "-c".into(),
                format!(
                    "{} -- {}; exec {} -i",
                    quote_posix(ssh_text),
                    quote_posix(alias),
                    quote_posix(shell_text)
                ),
            ],
        ),
        ShellKind::Fish => LaunchCommand::new(
            shell,
            vec![
                "-i".into(),
                "-c".into(),
                format!(
                    "{} -- {}; exec {} -i",
                    quote_fish(ssh_text),
                    quote_fish(alias),
                    quote_fish(shell_text)
                ),
            ],
        ),
        ShellKind::PowerShell => LaunchCommand::new(
            shell,
            vec![
                "-NoExit".into(),
                "-Command".into(),
                format!(
                    "& {} -- {}",
                    quote_powershell(ssh_text),
                    quote_powershell(alias)
                ),
            ],
        ),
        ShellKind::Cmd => {
            // Inside double quotes `%` is still expanded and `"` cannot be escaped.
            if ssh_text.contains(['"', '%']) || alias.contains('%') {
                return Err(SshError::Invalid(
                    "path or alias not usable with cmd.exe".into(),
                ));
            }
            let mut cmd = LaunchCommand::new(shell, vec!["/S".into(), "/K".into()]);
            cmd.raw_args.push(format!("\"\"{ssh_text}\" -- {alias}\""));
            cmd
        }
    };
    if kind == ShellKind::Cmd && !cfg!(windows) {
        // Off Windows there is no raw argument support; keep the line usable.
        cmd.args.extend(std::mem::take(&mut cmd.raw_args));
    }
    Ok(cmd)
}

/// The shell to use for the local-shell mode on this machine.
///
/// Unix: `$SHELL`, then the passwd entry, then `/bin/sh`; unsupported shells
/// (nushell, xonsh, ...) are skipped. Windows: `pwsh`, Windows PowerShell,
/// then `cmd.exe`.
pub fn detect_shell() -> PathBuf {
    #[cfg(unix)]
    {
        let passwd = nix::unistd::User::from_uid(nix::unistd::Uid::current())
            .ok()
            .flatten()
            .map(|user| user.shell);
        pick_unix_shell(
            std::env::var_os("SHELL")
                .map(PathBuf::from)
                .into_iter()
                .chain(passwd),
        )
    }
    #[cfg(windows)]
    {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let system32 = Path::new(&system).join("System32");
        locate("pwsh", std::env::split_paths(&path))
            .or_else(|| {
                locate(
                    "powershell",
                    [system32.join("WindowsPowerShell").join("v1.0")],
                )
            })
            .unwrap_or_else(|| system32.join("cmd.exe"))
    }
}

/// First candidate that is absolute, exists and has a supported shell kind.
#[cfg(any(unix, test))]
fn pick_unix_shell(candidates: impl IntoIterator<Item = PathBuf>) -> PathBuf {
    candidates
        .into_iter()
        .find(|c| c.is_absolute() && c.is_file() && ShellKind::of(c).is_some())
        .unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

/// Setting for the external-terminal mode, stored in the app config.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ExternalTerminal {
    /// First known terminal that is installed.
    #[default]
    Auto,
    /// A terminal program by name or absolute path. Known names (see
    /// [`TERMINALS`]) get their own argument form, others are run with `-e`.
    Program {
        /// Program name or path.
        program: String,
    },
    /// Own command line; the element `{ssh}` expands to the `ssh` argv,
    /// inside a longer element to the quoted command line.
    Custom {
        /// The command line.
        argv: Vec<String>,
    },
}

/// Known terminals and the arguments that precede the command to run, in
/// the order `Auto` tries them on Linux.
pub const TERMINALS: &[(&str, &[&str])] = &[
    ("xdg-terminal-exec", &[]),
    ("ptyxis", &["--"]),
    ("gnome-terminal", &["--"]),
    ("konsole", &["-e"]),
    ("kitty", &[]),
    ("alacritty", &["-e"]),
    ("foot", &[]),
    ("wezterm", &["start", "--"]),
    ("xfce4-terminal", &["-x"]),
    ("xterm", &["-e"]),
    ("wt", &["new-tab"]),
];

/// Command that opens `ssh -- alias` in an external terminal.
pub fn external(
    ssh: &Path,
    alias: &str,
    config: &ExternalTerminal,
) -> Result<LaunchCommand, SshError> {
    validate_alias(alias)?;
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    external_with(ssh, alias, config, &dirs, std::env::consts::OS)
}

/// [`external`] with the `PATH` directories and the OS name given.
pub(crate) fn external_with(
    ssh: &Path,
    alias: &str,
    config: &ExternalTerminal,
    path_dirs: &[PathBuf],
    os: &str,
) -> Result<LaunchCommand, SshError> {
    let ssh_argv = vec![utf8(ssh)?.to_owned(), "--".to_owned(), alias.to_owned()];
    match config {
        ExternalTerminal::Custom { argv } => expand_template(argv, &ssh_argv),
        ExternalTerminal::Program { program } => {
            let path = Path::new(program);
            let resolved = if path.is_absolute() {
                path.to_path_buf()
            } else {
                locate(program, path_dirs.iter().cloned())
                    .ok_or_else(|| SshError::NotInstalled(program.clone()))?
            };
            Ok(terminal_command(resolved, &ssh_argv))
        }
        ExternalTerminal::Auto => match os {
            "macos" => Ok(macos_terminal_app(ssh, alias)),
            "windows" => match locate("wt", path_dirs.iter().cloned()) {
                Some(wt) => Ok(terminal_command(wt, &ssh_argv)),
                None => {
                    let mut cmd = local_shell(ssh, alias, Path::new("cmd.exe"))?;
                    cmd.new_console = true;
                    Ok(cmd)
                }
            },
            _ => TERMINALS
                .iter()
                .filter(|(name, _)| *name != "wt")
                .find_map(|(name, _)| locate(name, path_dirs.iter().cloned()))
                .map(|found| terminal_command(found, &ssh_argv))
                .ok_or_else(|| SshError::NotInstalled("terminal emulator".into())),
        },
    }
}

fn terminal_command(program: PathBuf, ssh_argv: &[String]) -> LaunchCommand {
    let stem = program
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let prefix: &[&str] = TERMINALS
        .iter()
        .find(|(name, _)| *name == stem)
        .map_or(&["-e"], |(_, prefix)| prefix);
    let mut args: Vec<String> = prefix.iter().map(|s| (*s).to_owned()).collect();
    // wt's own parser may swallow the `--`; the alias cannot start with `-` anyway.
    let drop_dashes = stem == "wt";
    args.extend(
        ssh_argv
            .iter()
            .filter(|a| !(drop_dashes && *a == "--"))
            .cloned(),
    );
    LaunchCommand::new(program, args)
}

/// Terminal.app through `osascript`, running the command in a new window.
pub fn macos_terminal_app(ssh: &Path, alias: &str) -> LaunchCommand {
    let line = format!(
        "{} -- {}",
        quote_posix(&ssh.to_string_lossy()),
        quote_posix(alias)
    );
    LaunchCommand::new(
        "/usr/bin/osascript",
        vec![
            "-e".into(),
            format!(
                "tell application \"Terminal\" to do script \"{}\"",
                escape_applescript(&line)
            ),
            "-e".into(),
            "tell application \"Terminal\" to activate".into(),
        ],
    )
}

fn expand_template(template: &[String], ssh_argv: &[String]) -> Result<LaunchCommand, SshError> {
    const PLACEHOLDER: &str = "{ssh}";
    if !template.iter().any(|t| t.contains(PLACEHOLDER)) {
        return Err(SshError::Invalid(format!(
            "the command line needs a {PLACEHOLDER} placeholder"
        )));
    }
    let joined = ssh_argv
        .iter()
        .map(|a| quote_posix(a))
        .collect::<Vec<_>>()
        .join(" ");
    let mut out: Vec<String> = Vec::new();
    for item in template {
        if item == PLACEHOLDER {
            out.extend_from_slice(ssh_argv);
        } else {
            out.push(item.replace(PLACEHOLDER, &joined));
        }
    }
    if template
        .first()
        .is_some_and(|first| first.contains(PLACEHOLDER))
    {
        return Err(SshError::Invalid(
            "the program itself cannot be the placeholder".into(),
        ));
    }
    let program = out.remove(0);
    Ok(LaunchCommand::new(program, out))
}

/// Starts a command fully detached from the app.
///
/// The child gets no stdio (except in a new Windows console), none of the
/// askpass variables, its own process group (Unix) or console/process group
/// outside any job (Windows), and keeps running when the app exits.
pub fn spawn_external(launch: &LaunchCommand) -> std::io::Result<()> {
    let mut child = match detached_command(launch, true).spawn() {
        Ok(child) => child,
        // The app itself may run in a job that forbids breakaway.
        Err(_) if cfg!(windows) => detached_command(launch, false).spawn()?,
        Err(err) => return Err(err),
    };
    // Reap the child (a terminal launcher usually exits at once).
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn detached_command(launch: &LaunchCommand, breakaway: bool) -> Command {
    let mut cmd = launch.to_command();
    // A new Windows console needs its own standard handles: with NUL
    // redirected the shell in it would read end-of-file and exit at once.
    if !(cfg!(windows) && launch.new_console) {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
    for var in crate::askpass::INHERITED_VARS {
        cmd.env_remove(var);
    }
    detach(&mut cmd, launch.new_console, breakaway);
    cmd
}

#[cfg(unix)]
fn detach(cmd: &mut Command, _new_console: bool, _breakaway: bool) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(windows)]
fn detach(cmd: &mut Command, new_console: bool, breakaway: bool) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let mut flags = CREATE_NEW_PROCESS_GROUP;
    flags |= if new_console {
        CREATE_NEW_CONSOLE
    } else {
        DETACHED_PROCESS
    };
    if breakaway {
        flags |= CREATE_BREAKAWAY_FROM_JOB;
    }
    cmd.creation_flags(flags);
}

fn utf8(path: &Path) -> Result<&str, SshError> {
    path.to_str()
        .ok_or_else(|| SshError::Invalid(format!("path is not valid UTF-8: {}", path.display())))
}

fn is_plain(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
        })
}

/// Quotes for POSIX shells: single quotes, `'` becomes `'\''`.
pub fn quote_posix(s: &str) -> String {
    if is_plain(s) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Quotes for fish: inside single quotes only `\` and `'` are escaped.
pub fn quote_fish(s: &str) -> String {
    if is_plain(s) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// Quotes for PowerShell: single quotes, `'` is doubled.
pub fn quote_powershell(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Escapes for a double-quoted AppleScript string.
pub fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| (*i).to_owned()).collect()
    }

    #[test]
    fn direct_is_ssh_dash_dash_alias() {
        let cmd = direct(Path::new("/usr/bin/ssh"), "web").unwrap();
        assert_eq!(cmd.program, Path::new("/usr/bin/ssh"));
        assert_eq!(cmd.args, s(&["--", "web"]));
        assert!(direct(Path::new("/usr/bin/ssh"), "-oProxyCommand=x").is_err());
    }

    #[test]
    fn posix_shell_quotes_paths_with_spaces() {
        let cmd = local_shell(
            Path::new("/opt/my tools/ssh"),
            "web",
            Path::new("/usr/bin/zsh"),
        )
        .unwrap();
        assert_eq!(cmd.program, Path::new("/usr/bin/zsh"));
        assert_eq!(
            cmd.args,
            s(&[
                "-i",
                "-c",
                "'/opt/my tools/ssh' -- web; exec /usr/bin/zsh -i"
            ])
        );
        let plain = local_shell(Path::new("/usr/bin/ssh"), "web", Path::new("/bin/bash")).unwrap();
        assert_eq!(plain.args[2], "/usr/bin/ssh -- web; exec /bin/bash -i");
    }

    #[test]
    fn fish_uses_backslash_escapes() {
        let cmd = local_shell(
            Path::new("/opt/it's\\here/ssh"),
            "web",
            Path::new("/usr/bin/fish"),
        )
        .unwrap();
        assert_eq!(
            cmd.args[2],
            "'/opt/it\\'s\\\\here/ssh' -- web; exec /usr/bin/fish -i"
        );
        assert_eq!(quote_posix("it's"), "'it'\\''s'");
    }

    #[test]
    fn powershell_uses_no_exit_command() {
        let cmd = local_shell(
            Path::new("C:\\Program Files\\OpenSSH\\ssh.exe"),
            "web",
            Path::new("C:\\Program Files\\PowerShell\\7\\pwsh.exe"),
        )
        .unwrap();
        assert_eq!(cmd.args[0], "-NoExit");
        assert_eq!(cmd.args[1], "-Command");
        assert_eq!(
            cmd.args[2],
            "& 'C:\\Program Files\\OpenSSH\\ssh.exe' -- 'web'"
        );
        assert_eq!(quote_powershell("a'b"), "'a''b'");
    }

    #[test]
    fn cmd_uses_raw_tail_with_outer_quotes() {
        let cmd = local_shell(
            Path::new("C:\\Windows\\System32\\OpenSSH\\ssh.exe"),
            "web",
            Path::new("C:\\Windows\\System32\\cmd.exe"),
        )
        .unwrap();
        if cfg!(windows) {
            assert_eq!(cmd.args, s(&["/S", "/K"]));
            assert_eq!(
                cmd.raw_args,
                s(&["\"\"C:\\Windows\\System32\\OpenSSH\\ssh.exe\" -- web\""])
            );
        }
        assert!(local_shell(Path::new("C:\\a%b\\ssh.exe"), "web", Path::new("cmd.exe")).is_err());
        assert!(local_shell(Path::new("C:\\ssh.exe"), "a%b", Path::new("cmd.exe")).is_err());
    }

    #[test]
    fn unsupported_shell_is_rejected_and_detection_skips_it() {
        assert!(local_shell(Path::new("/usr/bin/ssh"), "web", Path::new("/usr/bin/nu")).is_err());
        let dir = tempfile::tempdir().unwrap();
        let nu = dir.path().join("nu");
        let zsh = dir.path().join("zsh");
        std::fs::write(&nu, "").unwrap();
        std::fs::write(&zsh, "").unwrap();
        let picked = pick_unix_shell([
            PathBuf::from("relative/bash"),
            dir.path().join("missing"),
            nu,
            zsh.clone(),
        ]);
        assert_eq!(picked, zsh);
        assert_eq!(pick_unix_shell([]), Path::new("/bin/sh"));
    }

    #[cfg(unix)]
    fn fake_path(names: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            let file = dir.path().join(name);
            std::fs::write(&file, "").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let dirs = vec![dir.path().to_path_buf()];
        (dir, dirs)
    }

    #[test]
    fn terminal_forms() {
        let ssh = ["/usr/bin/ssh".to_owned(), "--".to_owned(), "web".to_owned()];
        let cases: &[(&str, &[&str])] = &[
            ("xdg-terminal-exec", &["/usr/bin/ssh", "--", "web"]),
            ("ptyxis", &["--", "/usr/bin/ssh", "--", "web"]),
            ("gnome-terminal", &["--", "/usr/bin/ssh", "--", "web"]),
            ("konsole", &["-e", "/usr/bin/ssh", "--", "web"]),
            ("kitty", &["/usr/bin/ssh", "--", "web"]),
            ("alacritty", &["-e", "/usr/bin/ssh", "--", "web"]),
            ("foot", &["/usr/bin/ssh", "--", "web"]),
            ("wezterm", &["start", "--", "/usr/bin/ssh", "--", "web"]),
            ("xfce4-terminal", &["-x", "/usr/bin/ssh", "--", "web"]),
            ("xterm", &["-e", "/usr/bin/ssh", "--", "web"]),
            ("wt", &["new-tab", "/usr/bin/ssh", "web"]),
            ("unknown-term", &["-e", "/usr/bin/ssh", "--", "web"]),
        ];
        for (name, args) in cases {
            let cmd = terminal_command(PathBuf::from(format!("/bin/{name}")), &ssh);
            assert_eq!(cmd.args, s(args), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn auto_picks_first_known_terminal_on_linux() {
        let (_dir, dirs) = fake_path(&["xterm", "konsole"]);
        let cmd = external_with(
            Path::new("/usr/bin/ssh"),
            "web",
            &ExternalTerminal::Auto,
            &dirs,
            "linux",
        )
        .unwrap();
        assert_eq!(cmd.program.file_name().unwrap(), "konsole");
        let none = external_with(
            Path::new("/usr/bin/ssh"),
            "web",
            &ExternalTerminal::Auto,
            &[],
            "linux",
        );
        assert!(matches!(none, Err(SshError::NotInstalled(_))));
    }

    #[cfg(unix)]
    #[test]
    fn named_program_is_looked_up() {
        let (_dir, dirs) = fake_path(&["alacritty"]);
        let config = ExternalTerminal::Program {
            program: "alacritty".into(),
        };
        let cmd = external_with(Path::new("/usr/bin/ssh"), "web", &config, &dirs, "linux").unwrap();
        assert_eq!(cmd.args, s(&["-e", "/usr/bin/ssh", "--", "web"]));
        let missing = ExternalTerminal::Program {
            program: "nope".into(),
        };
        assert!(external_with(Path::new("/usr/bin/ssh"), "web", &missing, &dirs, "linux").is_err());
    }

    #[test]
    fn macos_uses_osascript_with_escaping() {
        let cmd = macos_terminal_app(Path::new("/opt/a \"b\"/ssh"), "web");
        assert_eq!(cmd.program, Path::new("/usr/bin/osascript"));
        assert_eq!(
            cmd.args[1],
            "tell application \"Terminal\" to do script \"'/opt/a \\\"b\\\"/ssh' -- web\""
        );
        assert_eq!(escape_applescript("a\\b\"c"), "a\\\\b\\\"c");
        let auto = external_with(
            Path::new("/usr/bin/ssh"),
            "web",
            &ExternalTerminal::Auto,
            &[],
            "macos",
        )
        .unwrap();
        assert_eq!(auto.program, Path::new("/usr/bin/osascript"));
    }

    #[test]
    fn windows_falls_back_to_new_console_without_wt() {
        let fallback = external_with(
            Path::new("C:\\ssh.exe"),
            "web",
            &ExternalTerminal::Auto,
            &[],
            "windows",
        )
        .unwrap();
        assert!(fallback.new_console);
        assert_eq!(fallback.program, Path::new("cmd.exe"));
    }

    #[test]
    fn custom_template_expands_placeholder() {
        let ssh = s(&["/usr/bin/ssh", "--", "web"]);
        let cmd = expand_template(&s(&["mytterm", "--run", "{ssh}"]), &ssh).unwrap();
        assert_eq!(cmd.program, Path::new("mytterm"));
        assert_eq!(cmd.args, s(&["--run", "/usr/bin/ssh", "--", "web"]));
        let cmd = expand_template(&s(&["term", "-c", "{ssh}; read"]), &ssh).unwrap();
        assert_eq!(cmd.args, s(&["-c", "/usr/bin/ssh -- web; read"]));
        assert!(expand_template(&s(&["term", "-e", "ssh"]), &ssh).is_err());
        assert!(expand_template(&s(&["{ssh}"]), &ssh).is_err());
        assert!(expand_template(&[], &ssh).is_err());
    }

    #[test]
    fn external_terminal_config_round_trips() {
        let json = serde_json::to_string(&ExternalTerminal::Custom {
            argv: s(&["a", "{ssh}"]),
        })
        .unwrap();
        assert_eq!(json, r#"{"mode":"custom","argv":["a","{ssh}"]}"#);
        let back: ExternalTerminal = serde_json::from_str(r#"{"mode":"auto"}"#).unwrap();
        assert_eq!(back, ExternalTerminal::Auto);
    }

    #[cfg(unix)]
    #[test]
    fn spawned_terminal_is_detached_without_askpass_variables() {
        let cmd = LaunchCommand::new("/bin/sh", vec!["-c".into(), "exit 0".into()]);
        let built = detached_command(&cmd, true);
        let removed: Vec<_> = built
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        for var in ["SSH_ASKPASS", "SSH_ASKPASS_REQUIRE", "SC_ASKPASS_TOKEN"] {
            assert!(removed.iter().any(|r| r == var), "{var} not removed");
        }
        spawn_external(&cmd).unwrap();
    }
}
