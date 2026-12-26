//! The records one below the other: the sleeve, the name, a line with every
//! song as long as it is, and the songs. The cursor walks from the last song of
//! one into the next. In their place stands what a search has found.

use std::ops::Range;

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::canvas::{Canvas, Cells, PAD, Stretch};
use super::table::{columns, fact};
use super::{Marks, blend, bold, called, counted, letters, typed};
use crate::app::{App, Hit};
use crate::config::{Field, PaneStyle};
use crate::layout::{Pane, Spot};
use crate::text::{self, clock, fit, width};

/// Rows of a sleeve from which a record has room around it.
const AIRY: u16 = 12;
/// Rows of a record below which it is not worth beginning.
const SCRAP: i32 = 5;
/// Rows to keep in sight around the cursor in a long list.
const AROUND: i32 = 3;

/// Cells from one fact about a record to the next without a column for them.
const FACT: u16 = 10;

/// The measures of a record, in rows and cells.
#[derive(Clone, Copy)]
struct Shape {
    sleeve: u16,
    name: u16,
    /// Free rows above and below, and cells at both sides.
    pad: u16,
    side: u16,
    /// Cells between the sleeve and the songs.
    gap: u16,
    /// Rows from the name to the first song.
    songs: u16,
}

impl Shape {
    fn of(app: &App, style: &PaneStyle) -> Self {
        // Plain names need no more than their row.
        let name = letters::largest("", style.name, u16::MAX, app.settings.pictures.cell());
        let is_airy = style.sleeve >= AIRY;
        Shape {
            sleeve: style.sleeve,
            name,
            pad: 1,
            side: PAD,
            gap: if is_airy { 4 } else { 3 },
            // Below the name are the artist, a free row, the line, and the
            // headings, which are not to look like a part of it.
            songs: name + 4 + u16::from(is_airy),
        }
    }

    /// Rows that stay in sight at the top while a long list goes by below them:
    /// none where they would leave too little of it.
    fn held(&self, room: i32) -> i32 {
        let head = i32::from(self.pad + self.songs);
        if room > head + 2 * AROUND { head } else { 0 }
    }

    /// Rows for a record with so many songs.
    fn height(&self, songs: usize) -> i32 {
        let list = i32::from(self.songs) + songs as i32;
        list.max(self.sleeve.into()) + 2 * i32::from(self.pad)
    }
}

/// The rows for the open record and those after it, up to `room` of them. It
/// ends with a record, unless there is a whole sleeve of the next.
pub fn rows(app: &App, style: &PaneStyle, room: u16) -> u16 {
    // What is found changes with every letter, and the edges of the list do not.
    if app.browser.search.is_some() || app.browser.records().is_empty() {
        return room;
    }
    let shape = Shape::of(app, style);
    let room = i32::from(room);
    let mut rows = 0;
    for songs in app.browser.records().iter().skip(app.browser.open_record()) {
        let top = if rows > 0 { rows + 1 } else { 0 };
        rows = match top + shape.height(songs.len()) {
            end if end <= room => end,
            _ if top == 0 || room - top >= shape.height(0) => return room as u16,
            _ => break,
        };
    }
    rows as u16
}

/// How far the page of records has been scrolled.
#[derive(Default)]
pub struct Page {
    top: i32,
    open: Option<usize>,
    height: u16,
}

impl Page {
    pub fn draw(&mut self, c: &mut Canvas, app: &App, style: &PaneStyle, spot: &Spot) {
        let place = app.browser.places().get(app.browser.open_place());
        let count = counted(app.browser.records().len(), "record");
        let name = place.map(|row| row.label.clone()).unwrap_or_default();
        let name = called(c, app, Pane::Records, name);
        let area = c.heading(spot.area, vec![name], vec![Span::styled(count, c.colors.quiet)]);
        c.clip = area;
        let shape = Shape::of(app, style);
        let records = app.browser.records();
        if records.is_empty() {
            return;
        }
        let open = app.browser.open_record();
        // Rows from the first record to each of them, with a line between them.
        let mut tops = vec![0];
        for songs in records {
            tops.push(tops[tops.len() - 1] + shape.height(songs.len()) + 1);
        }
        let row = app.browser.at() - records[open].start;
        let cursor = i32::from(shape.pad + shape.songs) + row as i32;
        // One that the cursor did not walk into begins at the top. So does every
        // one in a window of a new size, and where the page ends with a record.
        let is_far = self.open.replace(open).is_none_or(|before| before.abs_diff(open) > 1);
        let is_new = std::mem::replace(&mut self.height, area.height) != area.height;
        if is_far || is_new || spot.fits {
            self.top = tops[open];
        }
        let place = (tops[open], shape.height(records[open].len()));
        let room = i32::from(area.height);
        self.top = scroll(
            self.top,
            room,
            place,
            (cursor, shape.held(room)),
            tops[records.len()] - 1,
        );
        let (first, last) = (i32::from(area.y), i32::from(area.bottom()));
        let marks = Marks::of(app);
        for (i, songs) in records.iter().enumerate() {
            let y = first + tops[i] - self.top;
            let room = if i == open { 1 } else { SCRAP };
            if y + shape.height(songs.len()) >= first && y + room <= last {
                if i > 0 {
                    c.rule(area, y - 1, Vec::new(), Vec::new());
                }
                let record = Record {
                    app,
                    style,
                    shape,
                    songs: songs.clone(),
                    cursor: (i == open).then(|| app.browser.at()),
                    marks: &marks,
                };
                record.draw(c, Cells::of(area), y);
            }
        }
    }
}

/// The first row to show: as near to the one before as the open record and its
/// cursor allow. Some rows at the top are taken by what stays there.
fn scroll(before: i32, room: i32, (top, height): (i32, i32), (cursor, held): (i32, i32), end: i32) -> i32 {
    let scrolled = if height > room {
        // It does not fit: as much of it as possible, around the cursor.
        let around = AROUND.min((room - 1) / 2).max(0);
        let bottom = top + height - room;
        let lowest = (top + cursor + around + 1 - room).min(bottom);
        let highest = (top + cursor - around - held).max(top).max(lowest);
        before.clamp(top, bottom).clamp(lowest, highest)
    } else if height * 2 > room {
        // No other would show as a whole.
        top
    } else {
        before.clamp(top + height - room, top)
    };
    scrolled.min(end - room).max(0)
}

struct Record<'a> {
    app: &'a App,
    style: &'a PaneStyle,
    shape: Shape,
    songs: Range<usize>,
    /// The song under the cursor, in the record that is open.
    cursor: Option<usize>,
    marks: &'a Marks<'a>,
}

impl Record<'_> {
    fn draw(&self, c: &mut Canvas, at: Cells, y: i32) {
        let shape = &self.shape;
        let Some(first) = self.app.browser.song(self.songs.start) else {
            return;
        };
        let height = shape.height(self.songs.len());
        let all = height.try_into().unwrap_or(u16::MAX);
        let is_open = self.cursor.is_some();
        if is_open {
            c.fill(at, y, all, Style::new().bg(c.colors.sheet()));
        }
        let accent = c.accent(first);
        let top = y + i32::from(shape.pad);
        let edge = i32::from(c.clip.y);
        let held = shape.held(c.clip.height.into());
        let mut text = at.within(shape.side, shape.side);
        let wide = c.sleeve_width(shape.sleeve);
        // Beside a sleeve there has to be room for a title.
        if shape.sleeve > 0 && text.width > wide * 2 {
            // It stays in sight while a long list goes by.
            let lowest = y + height - i32::from(shape.pad + shape.sleeve);
            let stays = top.max(edge + i32::from(shape.pad)).min(lowest);
            c.sleeve(first, text.x, stays, shape.sleeve, !is_open);
            text = text.within(wide + shape.gap, 0);
        }
        let scrolled = if is_open && held > 0 { (edge - y).max(0) } else { 0 };
        let head = top + scrolled;
        let name = if is_open { c.colors.bright } else { c.colors.text };
        c.standing(text, head, first.album_name(), shape.name, bold(name));

        let columns = columns(&self.style.columns, text);
        let below = head + i32::from(shape.name);
        let free = self.facts(c, &columns, text, below, width(&first.album_artist));
        // Records that are not open lie a little further back.
        let artist = if is_open {
            accent
        } else {
            blend(accent, c.colors.ground(), 0.3)
        };
        c.text(free, below, &first.album_artist, artist);
        self.line(c, text, below + 2, accent);
        let rows = head + i32::from(shape.songs);
        if is_open {
            for (field, column) in &columns {
                c.told(*column, rows - 1, *field, field.heading(), c.colors.quiet);
            }
        }
        let songs = self.songs.clone().skip(scrolled as usize);
        for (y, song) in (rows..c.clip.bottom().into()).zip(songs) {
            self.song(c, &columns, song, text, y, accent);
        }
        // What is left of it leads to its first song.
        c.hit(at, y, all, Hit::Song(self.songs.start));
    }

    /// What there is to say of all songs: each fact where the numbers behind
    /// their titles end, and those that have no such column before them, while
    /// they leave the artist what is needed. Tells what is left of the row.
    fn facts(&self, c: &mut Canvas, columns: &[(Field, Cells)], text: Cells, y: i32, needs: usize) -> Cells {
        let songs = || self.songs.clone().filter_map(|i| self.app.browser.song(i));
        let years = songs().next().and_then(|song| song.year());
        let facts = [
            clock(songs().map(|song| song.secs).sum()),
            counted(self.songs.len(), "song"),
            years.map(|year| year.to_string()).unwrap_or_default(),
        ];
        let mut numbers = columns
            .iter()
            .rev()
            .take_while(|(field, _)| *field != Field::Title)
            .filter(|(field, _)| field.is_number());
        let (mut free, mut row) = (text, text);
        for fact in facts {
            let taken = width(&fact) as u16 + 2;
            match numbers.next() {
                // One that is wider than its column moves those before it.
                Some((_, column)) => row.width = (column.end() - text.x).min(free.width),
                None if usize::from(row.width.saturating_sub(taken)) < needs => break,
                None => {}
            }
            c.at_right(row, y, &fact, c.colors.quiet);
            free.width = row.width.saturating_sub(taken);
            row.width = row.width.saturating_sub(FACT.max(taken));
        }
        free
    }

    /// Every song as long as it is: lit as far as it has played, in colour when
    /// it was added, and brightest where the cursor is.
    fn line(&self, c: &mut Canvas, at: Cells, y: i32, accent: Color) {
        let app = self.app;
        let stretch = |i: usize| {
            let song = app.browser.song(i)?;
            let share = app.playback.position() / app.length().max(1.0);
            Some(Stretch {
                secs: song.secs,
                color: match () {
                    _ if self.cursor == Some(i) => c.colors.bright,
                    _ if self.marks.is_added(song) => blend(accent, c.colors.ground(), 0.15),
                    _ => c.colors.line,
                },
                lit: app.plays(song).then_some((share, accent)),
            })
        };
        let stretches: Vec<Stretch> = self.songs.clone().filter_map(stretch).collect();
        c.stretches(at, y, app.settings.symbols.line, &stretches);
    }

    fn song(&self, c: &mut Canvas, columns: &[(Field, Cells)], at: usize, text: Cells, y: i32, accent: Color) {
        let Some(song) = self.app.browser.song(at) else {
            return;
        };
        let ground = Cells {
            x: text.x.saturating_sub(1),
            width: text.width + 2,
        };
        let is_here = self.cursor == Some(at);
        // While searching, the cursor is on what was found.
        let is_chosen = is_here && self.app.focus == Pane::Records && self.app.browser.search.is_none();
        let plays = self.app.plays(song);
        let note = self.marks.beside(song);
        let is_added = self.marks.is_added(song);
        let cursor = c.colors.cursor();
        let name = columns.iter().find(|(field, _)| *field == Field::Title);
        match is_here {
            true if is_chosen => c.cursor(ground, y, 1, name.map_or(text.x, |(_, column)| column.x)),
            true => c.fill(ground, y, 1, c.colors.resting()),
            false => {}
        }
        let plain = match self.cursor.is_some() {
            true => c.colors.text,
            false => blend(c.colors.text, c.colors.ground(), 0.12),
        };
        for (field, column) in columns {
            let style = match field {
                _ if is_chosen => cursor,
                Field::Mark | Field::Title if plays => accent.into(),
                Field::Mark => c.colors.bright.into(),
                Field::Title if is_here || note.is_some() => c.colors.bright.into(),
                Field::Title => plain.into(),
                _ => c.colors.quiet,
            };
            // Bold is for what plays now or next.
            let is_loud = matches!(field, Field::Mark | Field::Title) && (plays || is_added);
            let style = if is_loud { bold(style) } else { style };
            let told = match field {
                // Marks are for what is done next, so they go before the rest.
                Field::Mark if plays && !self.marks.is_marked(song) => self.app.sign().to_string(),
                Field::Mark => note.clone().unwrap_or_default(),
                field => fact(*field, song),
            };
            match field {
                // Right at the title.
                Field::Mark => c.at_right(*column, y, &told, style),
                field => c.told(*column, y, *field, &told, style),
            }
        }
        c.hit(ground, y, 1, Hit::Song(at));
    }
}

/// What is looked for, how many songs have it, and those songs. Below them the
/// record of the one under the cursor, where there is room.
pub fn found(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let Some(search) = &app.browser.search else { return };
    // The edges are those of the records.
    let text = Cells::of(area).within(PAD, PAD);
    let ground = Cells {
        x: text.x.saturating_sub(1),
        width: text.width + 2,
    };
    let shown = typed(search.text(), usize::from(text.width).saturating_sub(14)).to_string();
    let after = text.x + 1 + width(&shown) as u16;
    let count = Span::styled(counted(search.found.len(), "song"), c.colors.quiet);
    // What is typed ends with a free cell for the cursor.
    let looked = vec![
        Span::styled("/", c.colors.quiet),
        Span::styled(shown, bold(c.colors.bright)),
        " ".into(),
    ];
    let list = c.heading(area, looked, vec![count]);
    if app.typing.is_some() {
        let y = if c.is_framed { area.y.saturating_sub(1) } else { area.y };
        c.f.set_cursor_position((after.min(area.right().saturating_sub(1)), y));
    }

    let room = usize::from(list.height);
    let first = (search.at + 1 + AROUND as usize).saturating_sub(room);
    let first = first.min(search.found.len().saturating_sub(room));
    let columns = columns(&style.found, text);
    let words = search.words();
    let rows = search.found.iter().enumerate().skip(first).take(room);
    let mut y = i32::from(list.y);
    for (row, song) in rows {
        let Some(song) = app.browser.song(*song) else { continue };
        let is_here = row == search.at;
        let cursor = c.colors.cursor();
        if is_here {
            c.cursor(ground, y, 1, text.x);
        }
        for (field, column) in &columns {
            let style = match field {
                _ if is_here => cursor,
                Field::Title => c.colors.text.into(),
                _ => c.colors.quiet,
            };
            let told = fact(*field, song);
            if field.is_number() {
                c.told(*column, y, *field, &told, style);
            } else {
                let mark = match is_here {
                    true => style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                    false => bold(style.fg(c.colors.accent(c.colors.now))),
                };
                let told = fit(&told, column.width.into());
                c.line(*column, y, marked(&told, &words, style, mark));
            }
        }
        c.hit(ground, y, 1, Hit::Found(row));
        y += 1;
    }

    // The record of the one under the cursor, and those of the next while there
    // is room.
    let (shape, marks) = (Shape::of(app, style), Marks::of(app));
    let mut shown = Vec::new();
    for song in search.found.iter().skip(search.at) {
        let at = app.browser.record_of(*song);
        let Some(songs) = app.browser.records().get(at).filter(|_| !shown.contains(&at)) else {
            continue;
        };
        let high = shape.height(songs.len());
        let least = if shown.is_empty() { high } else { SCRAP };
        if y + 1 + least > area.bottom().into() {
            break;
        }
        c.rule(area, y, Vec::new(), Vec::new());
        let record = Record {
            app,
            style,
            shape,
            songs: songs.clone(),
            cursor: shown.is_empty().then_some(*song),
            marks: &marks,
        };
        record.draw(c, Cells::of(area), y + 1);
        shown.push(at);
        y += 1 + high;
    }
}

/// Text with what a search finds of it picked out.
fn marked<'a>(text: &'a str, words: &[String], style: Style, mark: Style) -> Line<'a> {
    let letters = text::found(text, words).into_iter();
    letters
        .map(|(letter, is_hit)| Span::styled(letter, if is_hit { mark } else { style }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_moves_only_as_far_as_it_has_to() {
        // Records of 20 rows on a page of 60, the last of them ending at 200.
        let page = |before, top| scroll(before, 60, (top, 20), (7, 0), 200);
        assert_eq!([page(0, 0), page(0, 40), page(0, 60), page(80, 60)], [0, 0, 20, 60]);
        assert_eq!(page(0, 180), 140);
        // With less room the open one stands at the top.
        assert_eq!(scroll(0, 30, (60, 20), (7, 0), 200), 60);
        // One that is too long follows the cursor, up to its end.
        let long = |before, cursor| scroll(before, 30, (60, 80), (cursor, 0), 200);
        assert_eq!(
            [long(0, 7), long(60, 40), long(110, 40), long(0, 79)],
            [60, 74, 97, 110]
        );
        // What stays at the top covers no row around the cursor.
        let below = |before, cursor| scroll(before, 30, (60, 80), (cursor, 6), 200);
        assert_eq!([below(60, 6), below(110, 40), below(110, 7)], [60, 91, 60]);
        // However little room there is.
        assert_eq!(scroll(0, 1, (0, 80), (40, 0), 200), 40);
        assert_eq!(scroll(0, 0, (0, 80), (40, 0), 200), 41);
    }
}
