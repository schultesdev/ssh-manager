//! Start with the system, per OS.
//!
//! - Windows: value `ssh-connect` in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! - macOS: `~/Library/LaunchAgents/ssh-connect.plist`
//! - Linux: `~/.config/autostart/ssh-connect.desktop`
//!
//! All of them start the executable given to [`Autostart::enable`]. The text of
//! the entries is produced by pure functions; [`Autostart`] only decides where
//! it is written, so that tests can use a temporary home directory.

use std::path::{Path, PathBuf};

/// Id of the entry: value name, file stem and launchd label.
pub const ID: &str = "ssh-connect";

/// Name shown in the autostart lists of the desktop environments.
pub const NAME: &str = "SSH-Connect";

/// The registry key of the autostart values (Windows).
#[cfg(windows)]
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

/// The mechanisms of the operating systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// The `Run` registry key.
    Windows,
    /// A launchd agent.
    MacOs,
    /// An XDG autostart entry.
    Linux,
}

impl Platform {
    /// The system the app runs on (anything but Windows and macOS counts as Linux).
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// How the entry refers to `exe`: quoted for the registry, XML-escaped in the
/// plist, quoted and escaped per the Desktop Entry specification on Linux.
pub fn entry_reference(platform: Platform, exe: &str) -> String {
    match platform {
        Platform::Windows => format!("\"{exe}\""),
        Platform::MacOs => xml_escape(exe),
        Platform::Linux => desktop_exec_quote(exe),
    }
}

/// File name and content of the entry; `None` on Windows, where it is a registry value.
pub fn entry_file(platform: Platform, exe: &str) -> Option<(String, String)> {
    let reference = entry_reference(platform, exe);
    match platform {
        Platform::Windows => None,
        Platform::MacOs => Some((
            format!("{ID}.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
                 \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n\
                 <key>Label</key><string>{ID}</string>\n\
                 <key>ProgramArguments</key><array><string>{reference}</string></array>\n\
                 <key>RunAtLoad</key><true/>\n\
                 </dict></plist>\n"
            ),
        )),
        Platform::Linux => Some((
            format!("{ID}.desktop"),
            format!(
                "[Desktop Entry]\n\
                 Type=Application\n\
                 Name={NAME}\n\
                 Exec={reference}\n\
                 Terminal=false\n\
                 X-GNOME-Autostart-enabled=true\n"
            ),
        )),
    }
}

/// The directory of the entry file below `home`; `None` on Windows.
pub fn entry_dir(platform: Platform, home: &Path) -> Option<PathBuf> {
    match platform {
        Platform::Windows => None,
        Platform::MacOs => Some(home.join("Library").join("LaunchAgents")),
        Platform::Linux => Some(home.join(".config").join("autostart")),
    }
}

/// Escapes text for an XML element.
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Quotes a program path for the `Exec` key: inside double quotes `"`, `` ` ``,
/// `$` and `\` are backslash-escaped; the value-level escaping then doubles
/// every backslash, and `%` (field codes) becomes `%%`.
fn desktop_exec_quote(path: &str) -> String {
    let mut quoted = String::from("\"");
    for character in path.chars() {
        match character {
            '"' | '`' | '$' => {
                quoted.push_str("\\\\");
                quoted.push(character);
            }
            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// Where the entry lives: the real mechanism of the system, or files in a
/// directory below a given home (sandbox and tests; never the registry).
#[derive(Debug, Clone)]
pub struct Autostart {
    home: PathBuf,
    platform: Platform,
}

impl Autostart {
    /// The mechanism of this system; files are written below `home`.
    pub fn system(home: PathBuf) -> Self {
        Self {
            home,
            platform: Platform::current(),
        }
    }

    /// Files below `home` in the style of this system; on Windows the style of
    /// Linux, so that the registry stays untouched.
    pub fn sandbox(home: PathBuf) -> Self {
        let platform = match Platform::current() {
            Platform::Windows => Platform::Linux,
            other => other,
        };
        Self { home, platform }
    }

    /// Path of the entry file, `None` for the registry.
    pub fn file(&self) -> Option<PathBuf> {
        let dir = entry_dir(self.platform, &self.home)?;
        let (name, _) = entry_file(self.platform, "")?;
        Some(dir.join(name))
    }

    /// Starts `exe` at login.
    pub fn enable(&self, exe: &Path) -> Result<(), String> {
        let exe = exe.display().to_string();
        match (self.file(), entry_file(self.platform, &exe)) {
            (Some(path), Some((_, content))) => {
                let dir = path.parent().unwrap_or(&self.home);
                std::fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
                std::fs::write(&path, content).map_err(|err| format!("{}: {err}", path.display()))
            }
            _ => registry::set(&entry_reference(self.platform, &exe)),
        }
    }

    /// Removes the entry; a missing one counts as removed.
    pub fn disable(&self) -> Result<(), String> {
        match self.file() {
            Some(path) => match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(format!("{}: {err}", path.display())),
            },
            None => registry::remove(),
        }
    }

    /// Whether an entry exists that starts `exe` (an entry of an older
    /// installation at another path does not count).
    pub fn is_enabled(&self, exe: &Path) -> bool {
        let exe = exe.display().to_string();
        let reference = entry_reference(self.platform, &exe);
        match self.file() {
            Some(path) => std::fs::read_to_string(path).is_ok_and(|text| text.contains(&reference)),
            None => registry::get().is_some_and(|value| value == reference || value == exe),
        }
    }
}

#[cfg(windows)]
mod registry {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};

    use super::{ID, RUN_KEY};

    pub(super) fn set(value: &str) -> Result<(), String> {
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
            .map_err(|err| err.to_string())?;
        key.set_value(ID, &value).map_err(|err| err.to_string())
    }

    pub(super) fn remove() -> Result<(), String> {
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
            .map_err(|err| err.to_string())?;
        match key.delete_value(ID) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    }

    pub(super) fn get() -> Option<String> {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|key| key.get_value::<String, _>(ID))
            .ok()
    }
}

/// Without a registry there is nothing to do; the entries are files.
#[cfg(not(windows))]
mod registry {
    pub(super) fn set(_value: &str) -> Result<(), String> {
        Err("Kein Autostart-Eintrag möglich.".into())
    }

    pub(super) fn remove() -> Result<(), String> {
        Err("Kein Autostart-Eintrag möglich.".into())
    }

    pub(super) fn get() -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_paths_are_quoted_and_escaped() {
        assert_eq!(
            entry_reference(Platform::Linux, "/opt/SSH Connect/bin"),
            "\"/opt/SSH Connect/bin\""
        );
        assert_eq!(
            entry_reference(Platform::Linux, "/a$b%c"),
            "\"/a\\\\$b%%c\""
        );
        assert_eq!(
            entry_reference(Platform::MacOs, "/A&B/<x>"),
            "/A&amp;B/&lt;x&gt;"
        );
        assert_eq!(
            entry_reference(Platform::Windows, "C:\\Program Files\\a.exe"),
            "\"C:\\Program Files\\a.exe\""
        );
    }

    #[test]
    fn entry_files_per_platform() {
        let (name, text) = entry_file(Platform::Linux, "/usr/bin/ssh-connect").unwrap();
        assert_eq!(name, "ssh-connect.desktop");
        assert!(text.contains("Name=SSH-Connect\n"));
        assert!(text.contains("Exec=\"/usr/bin/ssh-connect\"\n"));
        let (name, text) = entry_file(Platform::MacOs, "/Applications/x").unwrap();
        assert_eq!(name, "ssh-connect.plist");
        assert!(text.contains("<key>Label</key><string>ssh-connect</string>"));
        assert!(text.contains("<string>/Applications/x</string>"));
        assert_eq!(entry_file(Platform::Windows, "C:\\a.exe"), None);
    }

    #[test]
    fn entry_directories() {
        let home = Path::new("/home/x");
        assert_eq!(
            entry_dir(Platform::Linux, home),
            Some(PathBuf::from("/home/x/.config/autostart"))
        );
        assert_eq!(
            entry_dir(Platform::MacOs, home),
            Some(PathBuf::from("/home/x/Library/LaunchAgents"))
        );
        assert_eq!(entry_dir(Platform::Windows, home), None);
    }

    #[test]
    fn enable_and_disable_use_the_given_home_only() {
        let home = tempfile::tempdir().unwrap();
        let autostart = Autostart::sandbox(home.path().to_path_buf());
        let exe = Path::new("/opt/ssh-connect/ssh-connect");
        assert!(!autostart.is_enabled(exe));
        autostart.enable(exe).unwrap();
        assert!(autostart.is_enabled(exe));
        assert!(autostart.file().unwrap().starts_with(home.path()));
        assert!(!autostart.is_enabled(Path::new("/elsewhere/ssh-connect")));
        autostart.disable().unwrap();
        assert!(!autostart.is_enabled(exe));
        autostart.disable().unwrap();
    }
}
