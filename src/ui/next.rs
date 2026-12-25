//! What comes next, in the order it will be heard: one line for all of it, the
//! rest of the record that plays song by song, then record by record.

use ratatui::layout::Rect;

use super::bold;
use super::canvas::{Canvas, Cells, Stretch};
use super::counted;
use super::index::title;
use crate::app::{App, Hit};
use crate::config::PaneStyle;
use crate::layout::Pane;
use crate::queue::{Coming, Queue};
use crate::text::clock;

/// Rows for the heading, the line and a free one.
const HEAD: u16 = 3;
/// Rows of a record, which is as high as its sleeve.
const RECORD: u16 = 3;
/// Cells from the edge to the names, past the sleeves.
const NAMES: u16 = 9;
/// Cells at the end for how long something is.
const TIME: u16 = 9;
/// Cells from which there is a column for artists.
const WIDE: u16 = 60;

/// Where each part stands, in rows from the first, and how many rows there are.
/// The songs of the record that plays stand below its name, which is row 0.
fn places(parts: &[Coming]) -> (Vec<u16>, u16) {
    let songs = parts.iter().take_while(|part| !part.is_record).count();
    let mut places: Vec<u16> = (1..).take(songs).collect();
    // Beside its sleeve there are at least as many rows as that is high.
    let mut end = if songs > 0 { (songs as u16 + 1).max(RECORD) } else { 0 };
    for _ in songs..parts.len() {
        let top = end + u16::from(end > 0);
        places.push(top);
        end = top.saturating_add(RECORD);
    }
    (places, end)
}

/// How many rows the whole of it takes.
pub fn rows(queue: &Queue) -> u16 {
    if queue.len() == 0 {
        return 0;
    }
    HEAD.saturating_add(places(&queue.coming()).1)
}

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    if app.queue.len() == 0 {
        return;
    }
    let ground = Cells::of(area);
    let at = ground.within(1, 1);
    let y = i32::from(area.y);
    c.text(at, y, &style.title, bold(c.colors.bright));
    let parts = app.queue.coming();
    let secs = |part: &Coming| {
        part.songs
            .clone()
            .filter_map(|i| Some(app.queue.song(i)?.secs))
            .sum::<f64>()
    };
    let now = match app.queue.current() {
        Some(_) => app.length() - app.playback.position(),
        None => 0.0,
    };
    let left = now + parts.iter().map(secs).sum::<f64>();
    if left >= 1.0 {
        c.at_right(at, y, &clock(left), c.colors.quiet);
    }
    let Some(last) = parts.len().checked_sub(1) else { return };

    let focused = app.focus == Pane::Queue;
    let here = parts
        .iter()
        .position(|part| part.songs.contains(&app.queue_at))
        .unwrap_or(0);
    let mut line = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let mut songs = part.songs.clone().filter_map(|i| app.queue.song(i)).peekable();
        let Some(first) = songs.peek() else { continue };
        let color = match focused && i == here {
            true => c.colors.bright,
            false => c.accent(first),
        };
        line.extend(songs.map(|song| Stretch {
            secs: song.secs,
            color,
            lit: None,
        }));
    }
    c.stretches(at, y + 1, app.settings.symbols.line, &line);

    let (places, end) = places(&parts);
    let first = y + i32::from(HEAD);
    let room = i32::from(area.bottom()) - first;
    if room < 1 {
        return;
    }
    // Left to itself it shows what is heard first.
    let here = if focused { here.min(last) } else { 0 };
    let bottom = i32::from(places[here]) + i32::from(if parts[here].is_record { RECORD } else { 1 });
    let top = (bottom + 1 - room).min(i32::from(end) - room).max(0);
    c.clip = Rect {
        y: first as u16,
        height: room as u16,
        ..area
    };
    let wide = if at.width < WIDE { 0 } else { at.width * 28 / 100 };
    let names = at.within(NAMES, TIME + wide);
    let artists = at.within(at.width - TIME - wide, TIME);
    if let Some(song) = parts
        .first()
        .filter(|part| !part.is_record)
        .and_then(|part| app.queue.song(part.songs.start))
    {
        c.sleeve(song, at.x, first - top, RECORD, false);
        c.text(names, first - top, title(&song.album), bold(c.colors.text));
        c.text(artists, first - top, &song.album_artist, c.colors.quiet);
    }
    for (i, (part, row)) in parts.iter().zip(places).enumerate() {
        let y = first + i32::from(row) - top;
        if y >= c.clip.bottom().into() {
            break;
        }
        let is_here = focused && i == here;
        let height = if part.is_record { RECORD } else { 1 };
        // Half a record would be a name without its artist.
        if y + i32::from(height) > c.clip.bottom().into() || y < c.clip.y.into() {
            continue;
        }
        let Some(song) = app.queue.song(part.songs.start) else {
            continue;
        };
        let row = if part.is_record {
            ground
        } else {
            ground.within(NAMES, 0)
        };
        let cursor = c.colors.cursor();
        if is_here {
            c.fill(row, y, height, cursor);
        }
        let (name, quiet) = match is_here {
            true => (cursor, cursor),
            false => (c.colors.text.into(), c.colors.quiet),
        };
        if part.is_record {
            c.sleeve(song, at.x, y, RECORD, false);
            // One song of a record goes by its own name.
            let lines = match part.songs.len() {
                1 => [&song.title, &song.artist, title(&song.album)].map(str::to_string),
                count => [
                    title(&song.album).to_string(),
                    song.album_artist.clone(),
                    counted(count, "song"),
                ],
            };
            c.text(names, y, &lines[0], bold(name));
            c.text(names, y + 1, &lines[1], quiet);
            c.text(names, y + 2, &lines[2], quiet);
        } else {
            c.text(names, y, &song.title, if is_here { bold(name) } else { name });
        }
        let long = secs(part);
        if long > 0.0 {
            c.at_right(at, y, &clock(long), quiet);
        }
        c.hit(row, y, height, Hit::Queued(part.songs.start));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_stand_apart_from_the_songs_before_them() {
        let part = |start: usize, is_record| Coming {
            songs: start..start + 1,
            is_record,
        };
        let of = |songs: usize, records: usize| {
            let parts: Vec<Coming> = (0..songs + records).map(|i| part(i, i >= songs)).collect();
            places(&parts)
        };
        assert_eq!(of(3, 2), (vec![1, 2, 3, 5, 9], 12));
        // A single song still has a whole sleeve beside it.
        assert_eq!(of(1, 1), (vec![1, 4], 7));
        assert_eq!(of(0, 2), (vec![0, 4], 7));
        assert_eq!(of(0, 0), (vec![], 0));
    }
}
