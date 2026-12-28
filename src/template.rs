//! Lines of text with fields: `*{title}*  ~{album}~ | {left}`.

use anyhow::{Result, bail};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Slot {
    Title,
    Artist,
    Album,
    Year,
    Format,
    State,
    Elapsed,
    Length,
    Left,
    Volume,
    Shuffle,
    Repeat,
    Favorite,
    Number,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub bold: bool,
    pub quiet: bool,
    pub accent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Text(String),
    Field(Slot),
}

type Side = Vec<(Look, Piece)>;

/// Text ready to show, piece by piece.
pub type Filled = Vec<(Look, String)>;

/// One line; what follows `|` is set against the right edge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Template {
    left: Side,
    right: Side,
}

impl Template {
    pub fn parse(line: &str) -> Result<Self> {
        let (left, right) = line
            .split_once('|')
            .map_or((line, ""), |(l, r)| (l.trim_end(), r.trim_start()));
        Ok(Template {
            left: side(left)?,
            right: side(right)?,
        })
    }

    /// Both sides filled in. Text between two fields shows only while there is
    /// something on both sides of it.
    pub fn fill(&self, value: impl Fn(Slot) -> String) -> (Filled, Filled) {
        let fill = |side: &Side| {
            let mut out = Filled::new();
            let mut between = Filled::new();
            let mut after_empty = false;
            for (look, piece) in side {
                match piece {
                    Piece::Text(_) if after_empty => {}
                    Piece::Text(text) => between.push((*look, text.clone())),
                    Piece::Field(slot) => {
                        let text = value(*slot);
                        after_empty = text.is_empty();
                        if !after_empty {
                            out.append(&mut between);
                            out.push((*look, text));
                        } else if out.is_empty() {
                            between.clear();
                        }
                    }
                }
            }
            if !after_empty {
                out.append(&mut between);
            }
            out
        };
        (fill(&self.left), fill(&self.right))
    }
}

fn side(text: &str) -> Result<Side> {
    let mut out = Side::new();
    let mut look = Look::default();
    let mut plain = String::new();
    let mut letters = text.chars();
    while let Some(c) = letters.next() {
        if !matches!(c, '*' | '~' | '^' | '{') {
            plain.push(c);
            continue;
        }
        if !plain.is_empty() {
            out.push((look, Piece::Text(std::mem::take(&mut plain))));
        }
        match c {
            '*' => look.bold = !look.bold,
            '~' => look.quiet = !look.quiet,
            '^' => look.accent = !look.accent,
            _ => {
                let name: String = letters.by_ref().take_while(|c| *c != '}').collect();
                match Slot::deserialize(toml::Value::String(name.clone())) {
                    Ok(slot) => out.push((look, Piece::Field(slot))),
                    Err(_) => bail!("{{{name}}} is not a field"),
                }
            }
        }
    }
    if !plain.is_empty() {
        out.push((look, Piece::Text(plain)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_fields_take_the_text_beside_them_along() {
        let filled = |line: &str, album: &str, year: &str| {
            let (left, right) = Template::parse(line).unwrap().fill(|slot| match slot {
                Slot::Album => album.into(),
                Slot::Year => year.into(),
                _ => "80".into(),
            });
            left.into_iter().chain(right).map(|(_, s)| s).collect::<String>()
        };
        let line = "~{album}, {year}~";
        assert_eq!(filled(line, "Ten", "1991"), "Ten, 1991");
        assert_eq!(filled(line, "", "1991"), "1991");
        assert_eq!(filled(line, "Ten", ""), "Ten");
        assert_eq!(filled(line, "", ""), "");
        assert_eq!(filled("{album}, {year}; {volume}", "Ten", ""), "Ten, 80");
        assert_eq!(filled("at {volume}% | from {year}", "", ""), "at 80%");
        assert_eq!(filled("by itself", "", ""), "by itself");
    }

    #[test]
    fn marks_switch_a_look_on_and_off() {
        let (left, _) = Template::parse("*a*b").unwrap().fill(|_| String::new());
        assert!(left[0].0.bold && !left[1].0.bold);
    }
}
