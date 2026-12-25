//! The places songs come from, and every record under whose it is, each with a
//! mark in its own colour.

use std::ops::Range;

use ratatui::layout::Rect;
use ratatui::text::Span;

use super::bold;
use super::canvas::{Canvas, Cells, PAD};
use crate::app::{App, Hit};
use crate::config::PaneStyle;
use crate::layout::Pane;
use crate::text::width;

/// Cells before the mark of a record and before its name.
const MARK: u16 = PAD + 1;
const MARKED: u16 = MARK + 2;
/// Cells at the end for what is counted or playing.
const COUNT: u16 = 8;

enum Row {
    Owner(usize),
    Record(usize),
    Blank,
}

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let area = c.heading(
        area,
        vec![Span::styled(style.places.clone(), bold(c.colors.bright))],
        Vec::new(),
    );
    let at = Cells::of(area);
    let focused = app.focus == Pane::Index;
    let mut y = i32::from(area.y);
    for (i, place) in app.browser.places().iter().enumerate() {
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
        match is_one_of_many {
            _ if is_here => c.cursor(at, y, 1, at.x + PAD),
            true => c.fill(at, y, 1, c.colors.resting()),
            false => {}
        }
        c.text(at.within(PAD, COUNT), y, &place.label, look);
        c.at_right(at.within(0, PAD), y, &place.songs.to_string(), count);
        c.hit(at, y, 1, Hit::Place(i));
        y += 1;
    }
    let records = app.browser.records();
    // During a search the one that what is under the cursor belongs to.
    let found = app.browser.search.as_ref().and_then(|search| search.hit());
    let open = found.map_or(app.browser.open_record(), |song| app.browser.record_of(song));
    let count = match records.len() {
        0 => String::new(),
        all => format!("{} / {all}", open + 1),
    };
    let title = Span::styled(style.title.clone(), bold(c.colors.bright));
    // A free row, or the last place would run into the line.
    y += 1;
    c.rule(area, y, vec![title], vec![Span::styled(count, c.colors.quiet)]);
    let height = usize::try_from(i32::from(area.bottom()) - y - 1).unwrap_or(0);
    let rows = rows(app, height);
    let shown = window(&rows, open, height);
    for row in &rows[shown] {
        y += 1;
        match row {
            Row::Blank => {}
            Row::Owner(i) => {
                if let Some(song) = app.browser.song(records[*i].start) {
                    c.text(at.within(PAD, PAD), y, &song.album_artist, c.colors.quiet);
                }
            }
            Row::Record(i) => {
                record(c, app, *i, *i == open, at, y);
            }
        }
    }
}

fn record(c: &mut Canvas, app: &App, i: usize, is_open: bool, at: Cells, y: i32) {
    let focused = app.focus == Pane::Index && !app.at_places;
    let Some(song) = app.browser.song(app.browser.records()[i].start) else {
        return;
    };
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
    c.text(at.within(MARK, 0), y, &symbols.record.to_string(), mark);
    let name = if is_open || plays { bold(name) } else { name };
    // How many of its songs were added.
    let sign = match app.queue.added_on(&song.record()) {
        _ if plays => app.sign().to_string(),
        0 => String::new(),
        next => format!("{next} next"),
    };
    let taken = width(&sign) as u16 + 1;
    c.text(at.within(MARKED, taken + PAD), y, song.album_name(), name);
    let look = match plays || is_open && focused {
        true => mark,
        false => bold(c.colors.bright),
    };
    c.at_right(at.within(0, PAD), y, &sign, look);
    c.hit(at, y, 1, Hit::Record(i));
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
