//! Showing a sync key: text, QR code, copy and save as a file, and the
//! files behind it.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use egui::{Color32, RichText, Sense, Ui, Vec2};
use qrcode::{Color, QrCode};
use zeroize::{Zeroize, Zeroizing};

use crate::gui::theme;

/// Longest key file that is read; a key text has about 60 characters.
const MAX_KEY_FILE: u64 = 4096;

/// Modules per side of the quiet zone around the QR code.
const QUIET_ZONE: usize = 4;

/// The dark and light modules of a QR code. The content is the key, so the
/// modules are wiped when dropped.
pub struct Qr {
    width: usize,
    dark: Zeroizing<Vec<bool>>,
}

impl Qr {
    /// Encodes `text`; `None` if it does not fit into a QR code.
    pub fn new(text: &str) -> Option<Self> {
        let code = QrCode::new(text.as_bytes()).ok()?;
        let dark = code
            .to_colors()
            .into_iter()
            .map(|color| color == Color::Dark)
            .collect();
        Some(Self {
            width: code.width(),
            dark: Zeroizing::new(dark),
        })
    }

    /// Whether the module in `row` and `column` is dark.
    pub fn is_dark(&self, row: usize, column: usize) -> bool {
        row < self.width && column < self.width && self.dark[row * self.width + column]
    }

    /// Paints the code on a white square of `side` points.
    pub fn paint(&self, ui: &mut Ui, side: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::WHITE);
        let modules = (self.width + 2 * QUIET_ZONE) as f32;
        let unit = side / modules;
        for row in 0..self.width {
            for column in 0..self.width {
                if self.is_dark(row, column) {
                    let x = rect.left() + (column + QUIET_ZONE) as f32 * unit;
                    let y = rect.top() + (row + QUIET_ZONE) as f32 * unit;
                    let cell =
                        egui::Rect::from_min_size(egui::pos2(x, y), Vec2::splat(unit)).expand(0.25);
                    painter.rect_filled(cell, 0.0, Color32::BLACK);
                }
            }
        }
    }
}

/// A key that is shown to the user. Wiped when dropped.
pub struct KeyDisplay {
    text: Zeroizing<String>,
    qr: Option<Qr>,
}

/// What the user did with the shown key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyClicks {
    /// "Als Datei speichern…" was clicked.
    pub save: bool,
}

impl KeyDisplay {
    /// Prepares the key text for display.
    pub fn new(text: String) -> Self {
        let text = Zeroizing::new(text);
        let qr = Qr::new(&text);
        Self { text, qr }
    }

    /// The key text, for saving.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Draws text, QR code and the buttons for copying and saving.
    pub fn ui(&self, ui: &mut Ui) -> KeyClicks {
        let palette = theme::palette();
        let mut clicks = KeyClicks::default();
        ui.horizontal_top(|ui| {
            if let Some(qr) = &self.qr {
                qr.paint(ui, 190.0);
                ui.add_space(8.0);
            }
            ui.vertical(|ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(self.text.as_str())
                            .monospace()
                            .size(15.0)
                            .color(palette.text),
                    )
                    .selectable(true)
                    .wrap(),
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if theme::quiet(ui, "Kopieren").clicked() {
                        ui.ctx().copy_text(self.text.to_string());
                    }
                    if theme::quiet(ui, "Als Datei speichern…").clicked() {
                        clicks.save = true;
                    }
                });
                ui.label(
                    RichText::new(
                        "Die Zwischenablage wird nicht von selbst geleert. Ersetze sie \
                         nach dem Einfügen durch etwas anderes.",
                    )
                    .size(12.0)
                    .color(palette.text_dim),
                );
            });
        });
        clicks
    }
}

/// Writes a key file that only the owner can read.
pub fn write_key_file(path: &Path, text: &str) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    // A file that existed before keeps its old permissions otherwise. File
    // systems without permissions (USB sticks) refuse this.
    if let Err(err) = sc_sshdir::files::make_private(&file, path) {
        tracing::warn!("cannot restrict the exported key file: {err}");
    }
    file.write_all(text.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()
}

/// Reads a key file; anything larger than a key text is refused.
pub fn read_key_file(path: &Path) -> io::Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new(Vec::new());
    std::fs::File::open(path)?
        .take(MAX_KEY_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_KEY_FILE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Die Datei ist zu groß für einen Sync-Schlüssel.",
        ));
    }
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(err) => {
            let mut raw = err.into_bytes();
            raw.zeroize();
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Die Datei ist keine Textdatei.",
            ))
        }
    }
}

/// Asks where to save the key and writes it; `Ok(None)` if the dialog was
/// cancelled.
pub async fn save_key_dialog(text: Zeroizing<String>) -> Result<Option<PathBuf>, String> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("Sync-Schlüssel speichern")
        .set_file_name("ssh-connect-sync-key.txt")
        .save_file()
        .await;
    let Some(file) = picked else {
        return Ok(None);
    };
    let path = file.path().to_path_buf();
    let target = path.clone();
    tokio::task::spawn_blocking(move || write_key_file(&target, &text))
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(Some(path))
}

/// Asks for a key file and reads it; `Ok(None)` if the dialog was cancelled.
pub async fn open_key_dialog() -> Result<Option<Zeroizing<String>>, String> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("Datei mit dem Sync-Schlüssel wählen")
        .pick_file()
        .await;
    let Some(file) = picked else {
        return Ok(None);
    };
    let path = file.path().to_path_buf();
    tokio::task::spawn_blocking(move || read_key_file(&path))
        .await
        .map_err(|err| err.to_string())?
        .map(Some)
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_code_has_modules_and_quiet_zone_room() {
        let qr = Qr::new("SC1-AAAAAA-BBBBBB-CCCCCC-DDDDDD-EEEEEE-FFFFFF-GGGGGG-HHHHHH").unwrap();
        assert!(qr.width >= 21);
        let dark = (0..qr.width)
            .flat_map(|r| (0..qr.width).map(move |c| (r, c)))
            .filter(|&(r, c)| qr.is_dark(r, c))
            .count();
        assert!(dark > 50 && dark < qr.width * qr.width);
        // The top left finder pattern is always dark in its corner.
        assert!(qr.is_dark(0, 0));
        assert!(!qr.is_dark(qr.width, 0));
    }

    #[test]
    fn key_files_round_trip_and_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key.txt");
        std::fs::write(&path, "old content that is longer than the key").unwrap();
        write_key_file(&path, "SC1-ABC").unwrap();
        assert_eq!(read_key_file(&path).unwrap().trim(), "SC1-ABC");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "SC1-ABC\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn big_and_binary_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big");
        std::fs::write(&big, vec![b'a'; 10_000]).unwrap();
        assert!(read_key_file(&big).is_err());
        let binary = dir.path().join("bin");
        std::fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_key_file(&binary).is_err());
        assert!(read_key_file(&dir.path().join("missing")).is_err());
    }
}
