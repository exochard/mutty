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

    /// Both sides filled in. Text after an empty field goes with it.
    pub fn fill(&self, value: impl Fn(Slot) -> String) -> (Filled, Filled) {
        let fill = |side: &Side| {
            let mut out = Filled::new();
            let mut dropped = false;
            for (look, piece) in side {
                let text = match piece {
                    Piece::Text(_) if dropped => String::new(),
                    Piece::Text(text) => text.clone(),
                    Piece::Field(slot) => value(*slot),
                };
                dropped = text.is_empty();
                out.push((*look, text));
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
    fn empty_fields_take_their_blanks_along() {
        let t = Template::parse("*{title}*  ~{album}  {year}~ | {volume}").unwrap();
        let text = |album: &'static str| {
            let (left, right) = t.fill(|slot| match slot {
                Slot::Title => "Time".into(),
                Slot::Album => album.into(),
                Slot::Year => "1973".into(),
                _ => "80%".into(),
            });
            let join = |side: Filled| side.into_iter().map(|(_, s)| s).collect::<String>();
            (join(left), join(right))
        };
        assert_eq!(text("Dark Side"), ("Time  Dark Side  1973".into(), "80%".into()));
        assert_eq!(text(""), ("Time  1973".into(), "80%".into()));
    }

    #[test]
    fn marks_switch_a_look_on_and_off() {
        let (left, _) = Template::parse("*a*b").unwrap().fill(|_| String::new());
        assert!(left[0].0.bold && !left[1].0.bold);
    }
}
