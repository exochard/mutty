//! A line of text while it is typed.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::text::{clean, width};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Typed {
    text: String,
    /// The bytes before the cursor.
    at: usize,
}

/// With the cursor behind it.
impl From<String> for Typed {
    fn from(text: String) -> Self {
        let at = text.len();
        Typed { text, at }
    }
}

impl Typed {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Put text in where the cursor is.
    pub fn put(&mut self, text: &str) {
        let text = clean(text);
        self.text.insert_str(self.at, &text);
        self.at += text.len();
    }

    /// What a key does to a line. Tells whether it is one of those.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let (before, after) = self.text.split_at(self.at);
        let left = before.chars().next_back().map_or(0, char::len_utf8);
        let right = after.chars().next().map_or(0, char::len_utf8);
        let held = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT);
        match (key.code, held) {
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => self.cut(self.at),
            (KeyCode::Char('w'), KeyModifiers::CONTROL) => {
                let word = before.trim_end().rfind(' ').map_or(0, |space| space + 1);
                self.cut(self.at - word);
            }
            (KeyCode::Char('a'), KeyModifiers::CONTROL) | (KeyCode::Home, _) => self.at = 0,
            (KeyCode::Char('e'), KeyModifiers::CONTROL) | (KeyCode::End, _) => self.at = self.text.len(),
            (KeyCode::Char(c), KeyModifiers::NONE) => {
                self.text.insert(self.at, c);
                self.at += c.len_utf8();
            }
            (KeyCode::Backspace, _) => self.cut(left),
            (KeyCode::Delete, _) => drop(self.text.drain(self.at..self.at + right)),
            (KeyCode::Left, _) => self.at -= left,
            (KeyCode::Right, _) => self.at += right,
            _ => return false,
        }
        true
    }

    /// Take out so many bytes before the cursor.
    fn cut(&mut self, bytes: usize) {
        self.text.drain(self.at - bytes..self.at);
        self.at -= bytes;
    }

    /// The part to show in so many cells, which always has the cursor in it, and
    /// how many of them are before the cursor.
    pub fn seen(&self, room: usize) -> (&str, usize) {
        let (mut before, mut after) = self.text.split_at(self.at);
        while width(before) > room {
            before = before.split_at(before.chars().next().map_or(0, char::len_utf8)).1;
        }
        while width(before) + width(after) > room {
            after = &after[..after.len() - after.chars().next_back().map_or(0, char::len_utf8)];
        }
        (&self.text[self.at - before.len()..self.at + after.len()], width(before))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(keys: &[KeyCode]) -> Typed {
        let mut line = Typed::from("Señor Blues".to_string());
        for key in keys {
            assert!(line.key((*key).into()));
        }
        line
    }

    #[test]
    fn letters_change_where_the_cursor_is() {
        use KeyCode::{Backspace, Char, Delete, End, Home, Left, Right};
        assert_eq!(typed(&[Backspace, Char('!')]).text(), "Señor Blue!");
        let to_n = [Home, Right, Right, Right];
        assert_eq!(
            typed(&[&to_n[..], &[Backspace, Char('n')]].concat()).text(),
            "Senor Blues"
        );
        assert_eq!(
            typed(&[&to_n[..], &[Left, Delete, Delete]].concat()).text(),
            "Ser Blues"
        );
        assert_eq!(
            typed(&[Home, Left, Backspace, End, Right, Delete]).text(),
            "Señor Blues"
        );
    }

    #[test]
    fn words_and_lines_go_as_in_a_shell() {
        let mut line = typed(&[KeyCode::Left]);
        let held = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        line.key(held('w'));
        assert_eq!(line.text(), "Señor s");
        line.put("Wind\x1b[");
        assert_eq!(line.text(), "Señor Wind[s");
        line.key(held('u'));
        assert_eq!(line.text(), "s");
        assert!(!line.key(held('x')) && !line.key(KeyCode::Tab.into()));
    }

    #[test]
    fn the_cursor_stays_in_sight() {
        let line = Typed::from("デスロウ".to_string());
        assert_eq!(line.seen(8), ("デスロウ", 8));
        assert_eq!(line.seen(5), ("ロウ", 4));
        assert_eq!(typed(&[KeyCode::Home]).seen(4), ("Seño", 0));
        assert_eq!(typed(&[KeyCode::Left; 4]).seen(9), ("Señor Blu", 7));
        assert_eq!(line.seen(0), ("", 0));
    }
}
