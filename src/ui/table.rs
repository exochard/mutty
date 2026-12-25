//! Songs in columns. Their edges depend on the room there is and never on what
//! stands in them, so they keep still from one screen of rows to the next.

use ratatui::layout::{Layout, Rect};

use super::canvas::Cells;
use crate::config::{Columns, Field};
use crate::library::Song;
use crate::text::{clean, clock};

/// Cells below which a title makes others step aside, and below which it makes
/// even those go that a list is read with.
const ROOMY: u16 = 38;
const NARROW: u16 = 10;

/// The columns of a row, side by side with a cell between them. The least of
/// them goes while the title or another text is too narrow to be read.
pub fn columns(columns: &Columns, room: Cells) -> Vec<(Field, Cells)> {
    let mut columns = columns.clone();
    loop {
        let sizes = columns.iter().map(|(_, size)| *size);
        let row = Rect::new(room.x, 0, room.width, 1);
        let places = Layout::horizontal(sizes).spacing(1).split(row);
        let placed: Vec<(Field, Cells)> = columns
            .iter()
            .zip(places.iter())
            .map(|((field, _), place)| (*field, Cells::of(*place)))
            .collect();
        let least = columns.iter().map(|(field, _)| *field).max_by_key(|f| rank(*f));
        let Some(least) = least.filter(|field| *field != Field::Title) else {
            return placed;
        };
        let needs = if is_basic(least) { NARROW } else { ROOMY };
        let is_cramped = |(field, at): &(Field, Cells)| match field {
            Field::Title => at.width < needs,
            field => !field.is_number() && *field != Field::Mark && at.width < NARROW,
        };
        if !placed.iter().any(is_cramped) {
            return placed;
        }
        columns.retain(|(field, _)| *field != least);
    }
}

fn is_basic(field: Field) -> bool {
    matches!(field, Field::Title | Field::Mark | Field::Time | Field::No)
}

/// What a narrow list does without, the highest first.
fn rank(field: Field) -> u8 {
    match field {
        Field::Title => 0,
        Field::Mark => 1,
        Field::Time => 2,
        Field::No => 3,
        Field::Artist => 4,
        Field::Album => 5,
        Field::Year => 6,
        Field::Date => 7,
        Field::Genre => 8,
        Field::Kbps => 9,
        Field::Size => 10,
        Field::Format => 11,
        Field::Khz => 12,
        Field::File => 13,
    }
}

/// One thing about a song, without its unit; empty when it is not known.
pub fn fact(field: Field, song: &Song) -> String {
    let number = |n: u32| if n > 0 { n.to_string() } else { String::new() };
    match field {
        Field::No => number(song.no.into()),
        // It depends on what plays.
        Field::Mark => String::new(),
        Field::Title => song.title.clone(),
        Field::Artist => song.artist.clone(),
        Field::Album => song.album.clone(),
        Field::Year => song.year().map(|y| y.to_string()).unwrap_or_default(),
        Field::Date => song.date.map(|d| d.to_string()).unwrap_or_default(),
        Field::Genre => song.genre.clone(),
        Field::Format => song.format.clone(),
        Field::Kbps => number(song.kbps),
        Field::Khz if song.hertz > 0 => (f64::from(song.hertz) / 1000.0).to_string(),
        Field::Size if song.size > 0 => format!("{:.1}", song.size as f64 / 1e6),
        Field::Time if song.secs > 0.0 => clock(song.secs),
        Field::Khz | Field::Size | Field::Time => String::new(),
        Field::File => {
            let name = song.path.file_name().unwrap_or_default();
            clean(&name.to_string_lossy())
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Constraint;

    use super::*;

    #[test]
    fn a_narrow_list_keeps_what_matters() {
        let all = [
            (Field::No, Constraint::Length(2)),
            (Field::Mark, Constraint::Length(3)),
            (Field::Title, Constraint::Fill(1)),
            (Field::Size, Constraint::Length(6)),
            (Field::Kbps, Constraint::Length(9)),
            (Field::Time, Constraint::Length(11)),
        ];
        let kept = |width| {
            let kept = columns(&all.to_vec(), Cells { x: 5, width });
            kept.iter().map(|(field, _)| *field).collect::<Vec<_>>()
        };
        use Field::*;
        assert_eq!(kept(100), [No, Mark, Title, Size, Kbps, Time]);
        assert_eq!(kept(70), [No, Mark, Title, Kbps, Time]);
        assert_eq!(kept(50), [No, Mark, Title, Time]);
        assert_eq!(kept(20), [Mark, Title]);
        assert_eq!(kept(0), [Title]);
        let placed = columns(&all.to_vec(), Cells { x: 5, width: 100 });
        assert_eq!((placed[2].1.x, placed[5].1.end()), (12, 105));
    }
}
