//! What comes next, in the order it will be heard: what was added and every
//! record beside its sleeve, and the rest of the record that plays song by song.
//! Where two sleeves have no room below each other, everything takes one row.

use ratatui::layout::Rect;
use ratatui::text::Span;

use super::canvas::{Canvas, Cells, PAD};
use super::{Marks, bold, called, counted, joined, which_added};
use crate::app::{App, Hit};
use crate::config::PaneStyle;
use crate::layout::Pane;
use crate::queue::{Coming, Queue};
use crate::text::{clock, width};

/// Free rows above the first part.
const HEAD: u16 = 1;
/// Rows of a record, which is as high as its sleeve, and those it has text in.
const RECORD: u16 = 3;
const TEXT: u16 = 2;
/// Cells between a sleeve and the names.
const GAP: u16 = 2;
/// Cells at the end for how long something is, and the least for a name.
const TIME: u16 = 9;
const NAME: u16 = 8;

/// Whether a part stands beside a sleeve of its own. What is left of the record
/// that plays shares one.
fn is_whole(part: &Coming) -> bool {
    part.is_record || part.is_added
}

/// Where each part stands, in rows from the first.
struct Places {
    parts: Vec<i32>,
    /// The sleeve beside what is left of the record that plays.
    rest: Option<i32>,
    rows: i32,
}

impl Places {
    /// `whole` is how many rows a record takes, or a song that was added.
    fn of(parts: &[Coming], song_step: u16, whole: u16) -> Self {
        let has_sleeves = whole == RECORD;
        let mut places = Places {
            parts: Vec::with_capacity(parts.len()),
            rest: None,
            rows: 0,
        };
        for (i, part) in parts.iter().enumerate() {
            let begins = !is_whole(part) && places.rest.is_none();
            if is_whole(part)
                && let Some(rest) = places.rest
            {
                // Beside its sleeve there are at least as many rows as that is high.
                places.rows = places.rows.max(rest + i32::from(whole));
            }
            places.rows += i32::from(has_sleeves && i > 0 && (is_whole(part) || begins));
            if begins {
                places.rest = Some(places.rows);
            }
            places.parts.push(places.rows);
            places.rows += i32::from(if is_whole(part) { whole } else { song_step });
        }
        if let Some(rest) = places.rest {
            places.rows = places.rows.max(rest + i32::from(whole));
        }
        places
    }
}

/// Rows of a song that is left of the record that plays, two for a finger.
fn song_step(touch: bool) -> u16 {
    if touch { 2 } else { 1 }
}

/// How many rows the whole of it takes.
pub fn rows(queue: &Queue, touch: bool) -> u16 {
    if queue.len() == 0 {
        return 0;
    }
    if queue.coming().is_empty() {
        // What is said instead, with a free row above and below.
        return 3;
    }
    let rows = i32::from(HEAD) + Places::of(queue.coming(), song_step(touch), RECORD).rows;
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
        joined(&[&counted(total, "song"), &left])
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
    let touch = app.settings.touch.is_on();
    let song_step = song_step(touch);
    let mut places = Places::of(parts, song_step, RECORD);
    let is_low = !touch && area.height < HEAD + 2 * RECORD + 1 && places.rows > i32::from(area.height);
    let whole = if is_low { 1 } else { RECORD };
    if is_low {
        places = Places::of(parts, song_step, whole);
    }
    // A short queue needs the free row above it for itself.
    let head = (i32::from(area.height) - places.rows.min(i32::from(RECORD))).clamp(0, i32::from(HEAD));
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
        let bottom = places.parts[here] + i32::from(if is_whole(&parts[here]) { whole } else { song_step });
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
    let indent = if is_low { 0 } else { c.sleeve_width(RECORD) + GAP };
    let right_pad = if touch && at.width > indent + TIME + 4 { 3 } else { 0 };
    let entry_at = at.within(0, right_pad);
    // A name comes before the time.
    let time = if entry_at.width >= indent + TIME + NAME {
        TIME
    } else {
        0
    };
    let names = entry_at.within(indent, time);
    let plays_on = parts.iter().find(|part| !is_whole(part));
    let song = plays_on.and_then(|part| app.queue.song(part.songs.start));
    if let (Some(song), Some(rest), false) = (song, places.rest, is_low) {
        c.sleeve(song, at.x, first + rest - top, RECORD, false);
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
        let height = if is_whole(part) { whole } else { song_step };
        let fill_height = if is_whole(part) { whole } else { 1 };
        // Half a record would be a name without its artist. Only its sleeve is cut.
        let is_here = focused && i == here;
        let least = i32::from(if is_whole(part) {
            TEXT.min(whole).min(c.clip.height)
        } else {
            1
        });
        if !is_here && !free && (y + least > c.clip.bottom().into() || y < c.clip.y.into()) {
            continue;
        }
        if y + i32::from(height) <= c.clip.y.into() {
            continue;
        }
        let cursor_area = match is_whole(part) {
            true => ground,
            false => ground.within(indent, 0),
        };
        let hit_area = if touch { ground } else { cursor_area };
        if is_here {
            c.cursor(cursor_area, y, fill_height, names.x);
        }
        let entry = Entry {
            app,
            part,
            which: added,
            marks: &marks,
            is_here,
            is_low,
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
    part: &'a Coming,
    /// Which of the added songs its first one is.
    which: Option<usize>,
    marks: &'a Marks<'a>,
    is_here: bool,
    /// Without a sleeve, all of it in one row.
    is_low: bool,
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
        if is_whole(part) {
            if !self.is_low {
                c.sleeve(song, at.x, y, RECORD, false);
            }
            // One song of a record is told by its name.
            let (told, below) = match part.songs.len() {
                1 => (song.title.as_str(), joined(&[&song.artist, &song.album])),
                count => {
                    let count = counted(count, "song");
                    (song.album_name(), joined(&[&song.album_artist, &count]))
                }
            };
            c.text(names, y, sign, name);
            let after = names.within(width(sign) as u16, 0);
            c.text(after, y, told, bold(name));
            if self.is_low {
                let rest = after.within(width(told) as u16 + GAP, 0);
                // A few letters of it would tell nothing.
                if usize::from(rest.width) >= width(&below).min(NAME.into()) {
                    c.text(rest, y, &below, quiet);
                }
            } else {
                c.text(names, y + 1, &below, quiet);
            }
        } else {
            c.text(names, y, &song.title, name);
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
        if long > 0.0 && names.end() < at.end() {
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
        let of_rows = |kinds: &str, whole: u16| {
            let part = |(i, kind): (usize, char)| Coming {
                songs: i..i + 1,
                is_added: kind.eq_ignore_ascii_case(&'a'),
                is_record: kind.is_uppercase(),
            };
            let places = Places::of(&kinds.chars().enumerate().map(part).collect::<Vec<_>>(), 1, whole);
            (places.rest, places.parts, places.rows)
        };
        let of = |kinds: &str| of_rows(kinds, RECORD);
        assert_eq!(of("sssRR"), (Some(0), vec![0, 1, 2, 4, 8], 11));
        // A single song still has a whole sleeve beside it.
        assert_eq!(of("sR"), (Some(0), vec![0, 4], 7));
        assert_eq!(of("RR"), (None, vec![0, 4], 7));
        assert_eq!(of("aaAass"), (Some(16), vec![0, 4, 8, 12, 16, 17], 19));
        assert_eq!(of("aR"), (None, vec![0, 4], 7));
        assert_eq!(of(""), (None, vec![], 0));
        // Without sleeves nothing stands apart.
        assert_eq!(of_rows("aasR", 1), (Some(2), vec![0, 1, 2, 3], 4));
    }
}
