//! The places songs come from, and every record under whose it is, each with a
//! mark in its own colour.

use std::collections::HashMap;
use std::ops::Range;

use ratatui::layout::Rect;

use super::canvas::{Canvas, Cells};
use super::{bold, which_added};
use crate::app::{App, Hit};
use crate::config::PaneStyle;
use crate::layout::Pane;

/// Cells before a name, and before the name of a record, which has its mark
/// there.
const INDENT: u16 = 2;
const MARKED: u16 = 4;
/// Cells at the end for what is counted or playing.
const COUNT: u16 = 8;

enum Row {
    Owner(usize),
    Record(usize),
    Blank,
}

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let at = Cells::of(area);
    let focused = app.focus == Pane::Index;
    let mut y = i32::from(area.y);
    c.text(at, y, &style.places, bold(c.colors.bright));
    for (i, place) in app.browser.places().iter().enumerate() {
        y += 1;
        let is_open = i == app.browser.open_place();
        let is_here = focused && app.at_places && is_open;
        // With one place there is nothing to tell apart.
        let is_one_of_many = is_open && app.browser.places().len() > 1;
        let look = match is_open {
            true if is_here => bold(c.colors.cursor()),
            true if is_one_of_many => bold(c.colors.bright),
            _ => c.colors.text.into(),
        };
        let count = if is_here { look } else { c.colors.quiet };
        if is_here {
            c.cursor(at, y, 1, at.x + INDENT);
        }
        c.text(at.within(INDENT, COUNT), y, &place.label, look);
        c.at_right(at.within(0, 1), y, &place.songs.to_string(), count);
        c.hit(at, y, 1, Hit::Place(i));
    }

    y += 2;
    let records = app.browser.records();
    let open = app.browser.open_record();
    c.text(at, y, &style.title, bold(c.colors.bright));
    if !records.is_empty() {
        let count = format!("{} / {}", open + 1, records.len());
        c.at_right(at.within(0, 1), y, &count, c.colors.quiet);
    }
    let height = usize::try_from(i32::from(area.bottom()) - y - 1).unwrap_or(0);
    // Which of the added songs is the first of its record.
    let mut added = HashMap::new();
    for (which, song) in (1..).zip(app.queue.added()) {
        added.entry(song.record()).or_insert(which);
    }
    let rows = rows(app, height);
    let shown = window(&rows, open, height);
    for row in &rows[shown] {
        y += 1;
        match row {
            Row::Blank => {}
            Row::Owner(i) => {
                if let Some(song) = app.browser.song(records[*i].start) {
                    c.text(at, y, &song.album_artist, c.colors.quiet);
                }
            }
            Row::Record(i) => {
                let song = app.browser.song(records[*i].start);
                let which = song.and_then(|song| added.get(&song.record()).copied());
                record(c, app, *i, at, y, which);
            }
        }
    }
}

fn record(c: &mut Canvas, app: &App, i: usize, at: Cells, y: i32, which: Option<usize>) {
    let focused = app.focus == Pane::Index && !app.at_places;
    let Some(song) = app.browser.song(app.browser.records()[i].start) else {
        return;
    };
    let is_open = i == app.browser.open_record();
    let plays = app.queue.current().is_some_and(|now| now.shares_record(song));
    let accent = c.accent(song);
    let cursor = c.colors.cursor();
    let (mark, name) = match is_open {
        true if focused => (cursor, cursor),
        _ if plays => (accent.into(), accent.into()),
        true => (accent.into(), c.colors.bright.into()),
        false => (accent.into(), c.colors.text.into()),
    };
    match is_open {
        true if focused => c.cursor(at, y, 1, at.x + MARKED),
        true => c.fill(at, y, 1, c.colors.resting()),
        false => {}
    }
    let symbols = &app.settings.symbols;
    c.text(at.within(INDENT, 0), y, &symbols.record.to_string(), mark);
    let name = if is_open || plays { bold(name) } else { name };
    c.text(at.within(MARKED, COUNT - 2), y, title(&song.album), name);
    if plays {
        c.at_right(at.within(0, 1), y, app.sign(), mark);
    } else if let Some(which) = which {
        let look = if is_open && focused {
            cursor
        } else {
            bold(c.colors.bright)
        };
        c.at_right(at.within(0, 1), y, &which_added(which), look);
    }
    c.hit(at, y, 1, Hit::Record(i));
}

/// The name of a record, which its songs may not tell.
pub fn title(album: &str) -> &str {
    if album.is_empty() { "No album" } else { album }
}

/// Every record under its artist, with free rows between them if there is room.
fn rows(app: &App, height: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    let songs = app.browser.records().iter().map(|songs| app.browser.song(songs.start));
    let mut before = None;
    for (i, song) in songs.enumerate() {
        let owner = song.map(|song| song.owner());
        if owner != before {
            rows.extend((i > 0).then_some(Row::Blank));
            rows.push(Row::Owner(i));
            before = owner;
        }
        rows.push(Row::Record(i));
    }
    if rows.len() > height {
        rows.retain(|row| !matches!(row, Row::Blank));
    }
    rows
}

/// The rows that show, with the open record in the middle where that is
/// possible. They begin with an artist, unless the open one has more records
/// than fit, and end with a record.
fn window(rows: &[Row], open: usize, height: usize) -> Range<usize> {
    let is_owner = |i: &usize| matches!(rows[*i], Row::Owner(_));
    let at = rows
        .iter()
        .position(|row| matches!(row, Row::Record(i) if *i == open))
        .unwrap_or(0);
    let middle = at.saturating_sub(height / 2).min(rows.len().saturating_sub(height));
    let top = (middle..at).find(is_owner).unwrap_or(middle);
    let mut end = (top + height).min(rows.len());
    while end > top && !matches!(rows[end - 1], Row::Record(_)) {
        end -= 1;
    }
    top..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_artist_keeps_its_records() {
        // Three artists with three records each.
        let rows: Vec<Row> = (0..9)
            .flat_map(|i| {
                (i % 3 == 0)
                    .then_some(Row::Owner(i))
                    .into_iter()
                    .chain([Row::Record(i)])
            })
            .collect();
        assert_eq!(window(&rows, 0, 20), 0..12);
        assert_eq!(window(&rows, 4, 6), 4..10);
        assert_eq!(window(&rows, 8, 6), 8..12);
        // One row more would be an artist without a record.
        assert_eq!(window(&rows, 0, 5), 0..4);
        assert_eq!(window(&rows, 5, 2), 6..8);
        assert!(window(&rows, 0, 0).is_empty());
        assert_eq!(window(&[], 0, 5), 0..0);
    }
}
