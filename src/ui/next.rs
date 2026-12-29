//! What comes next, in the order it will be heard: one line for all of it, the
//! rest of the record that plays song by song, then record by record.

use ratatui::layout::Rect;
use ratatui::text::Span;

use super::canvas::{Canvas, Cells, PAD, Stretch};
use super::table::{columns, fact};
use super::{Marks, bold, called, counted, which_added};
use crate::app::{App, Hit};
use crate::config::{Field, PaneStyle};
use crate::layout::Pane;
use crate::queue::{Coming, Queue};
use crate::text::{clock, width};

/// Rows for the line, with a free one above and below.
const HEAD: u16 = 3;
/// Rows of a record, which is as high as its sleeve, and those it has text in.
const RECORD: u16 = 4;
const TEXT: u16 = 3;
/// Cells between a sleeve and the names.
const GAP: u16 = 2;
/// Cells at the end for how long something is.
const TIME: u16 = 9;
/// Cells of the line for each piece with a colour of its own. What is left over
/// is one more piece, so no cover is read that nobody would see.
const PIECE: usize = 3;

/// Where each part stands, in rows from the first.
struct Places {
    parts: Vec<i32>,
    /// The name of the record that plays, above what is left of it.
    name: Option<i32>,
    rows: i32,
}

impl Places {
    fn of(parts: &[Coming], song_step: u16) -> Self {
        let mut places = Places {
            parts: Vec::with_capacity(parts.len()),
            name: None,
            rows: 0,
        };
        for (i, part) in parts.iter().enumerate() {
            let is_left = !part.is_added && !part.is_record;
            let begins = is_left && places.name.is_none();
            let is_apart = part.is_record || begins || parts[i.saturating_sub(1)].is_record;
            if !is_left && let Some(name) = places.name {
                // Beside its sleeve there are at least as many rows as that is high.
                places.rows = places.rows.max(name + i32::from(RECORD));
            }
            places.rows += i32::from(i > 0 && is_apart);
            if begins {
                places.name = Some(places.rows);
                places.rows += 1;
            }
            places.parts.push(places.rows);
            places.rows += i32::from(if part.is_record { RECORD } else { song_step });
        }
        if let Some(name) = places.name {
            places.rows = places.rows.max(name + i32::from(RECORD));
        }
        places
    }
}

/// How many rows the whole of it takes.
pub fn rows(queue: &Queue) -> u16 {
    if queue.len() == 0 {
        return 0;
    }
    let rows = i32::from(HEAD) + Places::of(queue.coming(), 1).rows;
    rows.try_into().unwrap_or(u16::MAX)
}

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect, scroll: i32, free: bool) -> i32 {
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
    let left = if left >= 1.0 { clock(left) } else { String::new() };
    let total = parts.iter().map(|part| part.songs.len()).sum::<usize>();
    let left = if total > 0 && area.width >= 40 {
        let count = counted(total, "song");
        if left.is_empty() {
            count
        } else {
            format!("{count}  ·  {left}")
        }
    } else {
        left
    };
    let heading = if app.is_phone_view() {
        Vec::new()
    } else {
        vec![called(c, app, Pane::Queue, style.title.clone())]
    };
    let area = c.heading(area, heading, vec![Span::styled(left, c.colors.quiet)]);
    let ground = Cells::of(area);
    let at = ground.within(PAD, PAD);
    let y = i32::from(area.y);
    let names = c.sleeve_width(RECORD) + GAP;
    let Some(last) = parts.len().checked_sub(1) else {
        let label = if app.queue.current().is_some() {
            "Nothing queued next"
        } else {
            "Queue empty"
        };
        c.text(at, y + i32::from(area.height > 2), label, c.colors.quiet);
        return 0;
    };

    let focused = app.focus == Pane::Queue;
    let at_part = app.coming_at();
    let here = parts
        .iter()
        .position(|part| Some(part) == at_part.as_ref())
        .unwrap_or(0);
    // What is left of the record that plays is one piece of the line.
    let mut line: Vec<Stretch> = Vec::new();
    let most = usize::from(at.width) / PIECE;
    let is_left = |part: &Coming| !part.is_added && !part.is_record;
    for (i, part) in parts.iter().enumerate() {
        let Some(first) = app.queue.song(part.songs.start) else {
            continue;
        };
        let is_rest = line.len() > most;
        let goes_on = is_rest || is_left(part) && i.checked_sub(1).is_some_and(|before| is_left(&parts[before]));
        let is_here = focused && i == here;
        match line.last_mut().filter(|_| goes_on) {
            Some(piece) => {
                piece.secs += secs(part);
                if is_here {
                    piece.color = c.colors.bright;
                }
            }
            None => {
                let accent = c.accent(first);
                let color = if is_here { c.colors.bright } else { accent };
                let secs = secs(part);
                line.push(Stretch { secs, color, lit: None });
            }
        }
    }
    let touch = app.settings.touch.is_on();
    let song_step = if touch { 2u16 } else { 1 };
    let places = Places::of(parts, song_step);
    // Keep room for the rows themselves in a short queue. Drop the padding
    // around its timeline before scrolling a neighbouring song out of view.
    let head = (i32::from(area.height) - places.rows.min(i32::from(RECORD)))
        .clamp(1, i32::from(HEAD))
        .min(i32::from(area.height.saturating_sub(1)));
    if head > 0 {
        c.stretches(at, y + head / 2, app.settings.symbols.line, &line);
    }
    let first = y + head;
    let room = i32::from(area.bottom()) - first;
    if room < 1 {
        return 0;
    }
    let here = here.min(last);
    let max_top = (places.rows - room).max(0);
    let top = if free {
        scroll.clamp(0, max_top)
    } else {
        let bottom = places.parts[here] + i32::from(if parts[here].is_record { RECORD } else { song_step });
        // With room for no more than a part of its row, that begins with its name.
        (bottom + 1 - room)
            .min(places.rows - room)
            .min(places.parts[here])
            .max(0)
    };
    c.clip = Rect {
        y: first as u16,
        height: room as u16,
        ..area
    };
    let indent = names;
    let right_pad = if touch && at.width > indent + TIME + 4 { 3 } else { 0 };
    let entry_at = at.within(0, right_pad);
    let names = entry_at.within(indent, TIME);
    let plays_on = parts.iter().find(|part| !part.is_added && !part.is_record);
    let song = plays_on.and_then(|part| app.queue.song(part.songs.start));
    if let (Some(song), Some(name)) = (song, places.name) {
        let y = first + name - top;
        c.sleeve(song, at.x, y, RECORD, false);
        c.text(names, y, song.album_name(), bold(c.colors.text));
    }
    let marks = Marks::of(app);
    let mut which = 1;
    for (i, (part, row)) in parts.iter().zip(places.parts).enumerate() {
        let y = first + row - top;
        let added = part.is_added.then_some(which);
        which += part.songs.len();
        if y >= c.clip.bottom().into() {
            break;
        }
        let height = if part.is_record { RECORD } else { song_step };
        let fill_height = if part.is_record { RECORD } else { 1 };
        // Half a record would be a name without its artist. Only its sleeve is cut.
        let is_here = focused && i == here;
        let least = i32::from(if part.is_record { TEXT } else { 1 });
        if !is_here && !free && (y + least > c.clip.bottom().into() || y < c.clip.y.into()) {
            continue;
        }
        if y + i32::from(height) <= c.clip.y.into() {
            continue;
        }
        let cursor_area = match part.is_record || part.is_added {
            true => ground,
            false => ground.within(indent, 0),
        };
        let hit_area = if touch { ground } else { cursor_area };
        if is_here {
            c.cursor(cursor_area, y, fill_height, names.x);
        }
        let entry = Entry {
            app,
            style,
            part,
            which: added,
            marks: &marks,
            is_here,
        };
        entry.draw(c, entry_at, names, y);
        if let Some(id) = app.queue.id(part.songs.start) {
            if touch && right_pad > 0 {
                let menu_style = if is_here { c.colors.cursor() } else { c.colors.quiet };
                c.at_right(at, y, "⋮", menu_style);
                let btn = ground.within(ground.width.saturating_sub(4), 0);
                c.hit(btn, y, height, Hit::QueuedMenu(id));
            }
            c.hit(hit_area, y, height, Hit::Queued(id));
        }
    }
    top
}

struct Entry<'a> {
    app: &'a App,
    style: &'a PaneStyle,
    part: &'a Coming,
    /// Which of the added songs its first one is.
    which: Option<usize>,
    marks: &'a Marks<'a>,
    is_here: bool,
}

impl Entry<'_> {
    fn draw(&self, c: &mut Canvas, at: Cells, names: Cells, y: i32) {
        let Entry { app, part, .. } = self;
        let Some(song) = app.queue.song(part.songs.start) else {
            return;
        };
        let cursor = c.colors.cursor();
        let (name, quiet) = match self.which {
            _ if self.is_here => (bold(cursor), cursor),
            Some(_) => (bold(c.colors.bright), c.colors.quiet),
            None => (c.colors.text.into(), c.colors.quiet),
        };
        let sign = self.which.map(|which| format!("{}  ", which_added(which)));
        let sign = sign.as_deref().unwrap_or_default();
        if part.is_record {
            c.sleeve(song, at.x, y, RECORD, false);
            c.text(names, y, song.album_name(), bold(name));
            c.text(names, y + 1, &song.album_artist, quiet);
            // One song of a record is told by its name.
            let (told, look) = match part.songs.len() {
                1 => (song.title.clone(), name),
                count => (counted(count, "song"), quiet),
            };
            c.text(names, y + 2, sign, name);
            c.text(names.within(width(sign) as u16, 0), y + 2, &told, look);
        } else {
            c.text(at, y, sign, name);
            if self.which.is_some() {
                for (field, column) in columns(&self.style.columns, names) {
                    let look = if field == Field::Title { name } else { quiet };
                    c.told(column, y, field, &fact(field, song), look);
                }
            } else {
                c.text(names, y, &song.title, name);
            }
        }
        let songs = || part.songs.clone().filter_map(|i| app.queue.song(i));
        if songs().all(|song| self.marks.is_marked(song)) {
            let place = Cells {
                x: names.x.saturating_sub(2),
                width: 1,
            };
            let look = if self.is_here { name } else { c.colors.bright.into() };
            c.text(place, y, self.marks.sign, look);
        }
        let long: f64 = songs().map(|song| song.secs).sum();
        if long > 0.0 {
            c.at_right(at, y, &clock(long), quiet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_stand_apart_from_the_songs_before_them() {
        // `a` is a song that was added, `A` a record, `s` a song that is left of
        // the record that plays, `R` a record of the list.
        let of = |kinds: &str| {
            let part = |(i, kind): (usize, char)| Coming {
                songs: i..i + 1,
                is_added: kind.eq_ignore_ascii_case(&'a'),
                is_record: kind.is_uppercase(),
            };
            let places = Places::of(&kinds.chars().enumerate().map(part).collect::<Vec<_>>(), 1);
            (places.name, places.parts, places.rows)
        };
        assert_eq!(of("sssRR"), (Some(0), vec![1, 2, 3, 5, 10], 14));
        // A single song still has a whole sleeve beside it.
        assert_eq!(of("sR"), (Some(0), vec![1, 5], 9));
        assert_eq!(of("RR"), (None, vec![0, 5], 9));
        assert_eq!(of("aaAass"), (Some(10), vec![0, 1, 3, 8, 11, 12], 14));
        assert_eq!(of("aR"), (None, vec![0, 2], 6));
        assert_eq!(of(""), (None, vec![], 0));
    }
}
