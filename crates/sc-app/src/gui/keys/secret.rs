//! Text buffers for passphrases: wiped on drop, never reallocated while
//! typing (a reallocation would leave a copy behind), and without the
//! undo history `egui` keeps for text fields.

use std::ops::Range;

use egui::text::CharIndex;
use egui::text_edit::TextEditState;
use egui::{Id, Response, TextBuffer, TextEdit, Ui};
use sc_sshdir::keys::Passphrase;
use zeroize::Zeroizing;

/// Room reserved up front; typing beyond it moves to a larger buffer and
/// wipes the old one.
const CAPACITY: usize = 256;

/// Shortest passphrase `ssh-keygen` accepts.
pub const MIN_PASSPHRASE: usize = 5;

/// What keeps a new passphrase from being accepted (German).
pub fn new_problem(pass: &Secret, repeat: &Secret) -> Option<&'static str> {
    if pass.chars() < MIN_PASSPHRASE {
        return Some("Die Passphrase braucht mindestens 5 Zeichen.");
    }
    if !pass.same_as(repeat) {
        return Some("Die beiden Eingaben stimmen nicht überein.");
    }
    None
}

/// A passphrase being typed.
pub struct Secret(Passphrase);

impl Default for Secret {
    fn default() -> Self {
        Self(Zeroizing::new(String::with_capacity(CAPACITY)))
    }
}

impl Secret {
    /// Whether nothing was typed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Number of characters.
    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }

    /// Whether both buffers hold the same text.
    pub fn same_as(&self, other: &Self) -> bool {
        *self.0 == *other.0
    }

    /// A wiped-on-drop copy, to hand to a background task.
    pub fn copy(&self) -> Passphrase {
        let mut copy = Zeroizing::new(String::with_capacity(self.0.len()));
        copy.push_str(&self.0);
        copy
    }

    /// Wipes the content.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

impl TextBuffer for Secret {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    fn insert_text(&mut self, text: &str, char_index: CharIndex) -> usize {
        let at = self.byte_index_from_char_index(char_index).0;
        if self.0.len() + text.len() > self.0.capacity() {
            let mut bigger = Zeroizing::new(String::with_capacity(
                (self.0.capacity() * 2).max(self.0.len() + text.len()),
            ));
            bigger.push_str(&self.0);
            // The old buffer is wiped when it is replaced here.
            self.0 = bigger;
        }
        self.0.insert_str(at, text);
        text.chars().count()
    }

    fn delete_char_range(&mut self, char_range: Range<CharIndex>) {
        let start = self.byte_index_from_char_index(char_range.start).0;
        let end = self.byte_index_from_char_index(char_range.end).0;
        if start < end {
            self.0.drain(start..end);
        }
    }

    fn clear(&mut self) {
        Secret::clear(self);
    }

    fn replace_with(&mut self, text: &str) {
        Secret::clear(self);
        self.insert_text(text, CharIndex(0));
    }

    fn type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

/// A masked single-line field for `secret`. `id` must be stable and unique;
/// pass the same id to [`forget`] when the dialog closes.
pub fn field(ui: &mut Ui, id: Id, secret: &mut Secret, hint: &str) -> Response {
    let response = ui.add(
        TextEdit::singleline(secret)
            .id(id)
            .password(true)
            .hint_text(hint)
            .desired_width(f32::INFINITY),
    );
    scrub(ui.ctx(), id);
    response
}

/// Drops the undo history of the field, which holds the plain text.
fn scrub(ctx: &egui::Context, id: Id) {
    if let Some(mut state) = TextEditState::load(ctx, id) {
        state.clear_undoer();
        state.store(ctx, id);
    }
}

/// Removes everything `egui` remembers about the field.
pub fn forget(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|data| data.remove::<TextEditState>(id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_and_deleting_work_with_multibyte_characters() {
        let mut secret = Secret::default();
        secret.insert_text("äb", CharIndex(0));
        secret.insert_text("ö", CharIndex(1));
        assert_eq!(secret.as_str(), "äöb");
        secret.delete_char_range(CharIndex(0)..CharIndex(2));
        assert_eq!(secret.as_str(), "b");
        assert_eq!(secret.chars(), 1);
    }

    #[test]
    fn growing_keeps_the_content() {
        let mut secret = Secret::default();
        let long = "x".repeat(CAPACITY * 3);
        secret.insert_text(&long, CharIndex(0));
        assert_eq!(secret.as_str(), long);
    }

    #[test]
    fn clearing_and_comparing() {
        let mut a = Secret::default();
        let mut b = Secret::default();
        a.insert_text("geheim", CharIndex(0));
        b.insert_text("geheim", CharIndex(0));
        assert!(a.same_as(&b));
        assert_eq!(a.copy().as_str(), "geheim");
        b.clear();
        assert!(b.is_empty());
        assert!(!a.same_as(&b));
    }

    #[test]
    fn the_undo_history_is_cleared() {
        let ctx = egui::Context::default();
        let id = Id::unique("secret-test");
        let mut secret = Secret::default();
        let run = |secret: &mut Secret, time: f64, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let response = field(ui, id, secret, "");
                response.request_focus();
            });
            output.textures_delta.clear();
        };
        run(&mut secret, 0.0, vec![]);
        run(&mut secret, 0.1, vec![egui::Event::Text("abc".into())]);
        run(&mut secret, 5.0, vec![]);
        run(&mut secret, 5.1, vec![egui::Event::Text("def".into())]);
        run(&mut secret, 10.0, vec![]);
        assert_eq!(secret.as_str(), "abcdef");
        let state = TextEditState::load(&ctx, id).unwrap();
        let current = (egui::text::CCursorRange::default(), "other".to_owned());
        assert!(state.undoer().undo(&current).is_none());
        forget(&ctx, id);
        assert!(TextEditState::load(&ctx, id).is_none());
    }
}
