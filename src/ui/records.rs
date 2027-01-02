//! The records one below the other: the sleeve, the name, a line with every
//! song as long as it is, and the songs. The cursor walks from the last song of
//! one into the next. In their place stands what a search has found.

use std::collections::HashSet;
use std::ops::Range;

use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::canvas::{Canvas, Cells, PAD, Stretch};
use super::table::{columns, fact};
use super::{Marks, asked, blend, bold, called, counted, joined, letters, looked_for};
use crate::app::{App, Hit, Typing};
use crate::config::{Columns, Field, PaneStyle};
use crate::layout::{Pane, Spot};
use crate::text::{self, clock, fit, width};

/// Rows of a sleeve from which a record has room around it.
const AIRY: u16 = 12;
/// Rows of a record below which it is not worth beginning.
const SCRAP: i32 = 5;
/// Rows to keep in sight around the cursor in a long list.
const AROUND: i32 = 3;

/// Songs beside a sleeve below which a longer record takes the rows it needs.
const LEAST: u16 = 8;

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
    /// Rows per song row (2 in touch mode for thumb targets, 1 on desktop).
    step: u16,
    /// Songs that show at once. A longer record scrolls beside its sleeve, so
    /// that it takes no more room than any other.
    most: usize,
    /// Compact top-header card for narrow screens: sleeve sits beside album
    /// metadata and songs span the full width below.
    stacked: bool,
}

impl Shape {
    /// The shape of a record with so many songs. One whose songs all fit beside
    /// the short sleeve has that.
    fn of(app: &App, style: &PaneStyle, is_phone: bool, songs: usize) -> Self {
        let step = if app.settings.touch.is_on() { 2 } else { 1 };
        let stacked = is_phone && style.sleeve > 0;
        if stacked {
            return Shape {
                sleeve: style.sleeve,
                name: 1,
                pad: 1,
                side: PAD,
                gap: 2,
                songs: style.sleeve.max(4) + 1,
                step,
                most: usize::MAX,
                stacked: true,
            };
        }
        // Plain names need no more than their row.
        let name = letters::largest("", style.name, u16::MAX, app.settings.pictures.cell());
        let beside = |sleeve: u16| {
            let is_airy = sleeve >= AIRY;
            Shape {
                sleeve,
                name,
                pad: 1,
                side: PAD,
                gap: if is_airy { 4 } else { 3 },
                // Below the name are the artist, a free row, the line, and the
                // headings, which are not to look like a part of it.
                songs: name + 4 + u16::from(is_airy),
                step,
                most: usize::MAX,
                stacked: false,
            }
        };
        let short = beside(style.sleeve_short);
        let is_short = (1..style.sleeve).contains(&style.sleeve_short) && short.height(songs) == short.height(0);
        if is_short {
            return short;
        }
        let mut shape = beside(style.sleeve);
        // A list in an order of its own is no record, and under a finger the page
        // moves without the cursor.
        let is_record = app.browser.list_name().is_none() || app.browser.search.is_some();
        let beside = shape.sleeve.saturating_sub(shape.songs);
        if is_record && step == 1 && beside >= LEAST {
            shape.most = beside.into();
        }
        shape
    }

    /// Rows that stay in sight at the top while a long list goes by below them:
    /// none where they would leave too little of it.
    fn held(&self, room: i32) -> i32 {
        let head = i32::from(self.pad + self.songs);
        if room > head + 2 * AROUND * i32::from(self.step) {
            head
        } else {
            0
        }
    }

    /// Rows for a record with so many songs.
    fn height(&self, songs: usize) -> i32 {
        let songs = songs.min(self.most);
        let trailing = if songs > 0 { i32::from(self.step - 1) } else { 0 };
        let list = i32::from(self.songs) + songs as i32 * i32::from(self.step) - trailing;
        if self.stacked {
            list + 2 * i32::from(self.pad)
        } else {
            list.max(self.sleeve.into()) + 2 * i32::from(self.pad)
        }
    }
}

/// The rows for the open record and those after it, up to `room` of them. It
/// ends with a record, unless there is a whole sleeve of the next.
pub fn rows(app: &App, style: &PaneStyle, room: u16, is_phone: bool) -> u16 {
    // What is found changes with every letter, and the edges of the list do not.
    if app.browser.search.is_some() || app.browser.records().is_empty() {
        return room;
    }
    let height = |songs| Shape::of(app, style, is_phone, songs).height(songs);
    let whole_sleeve = |songs| Shape::of(app, style, is_phone, songs).height(0);
    if app.browser.list_name().is_some() {
        return height(app.browser.songs().len()).min(i32::from(room)) as u16;
    }
    let room = i32::from(room);
    let mut rows = 0;
    for songs in app.browser.records().iter().skip(app.browser.open_record()) {
        let top = if rows > 0 { rows + 1 } else { 0 };
        rows = match top + height(songs.len()) {
            end if end <= room => end,
            _ if top == 0 || room - top >= whole_sleeve(songs.len()) => return room as u16,
            _ => break,
        };
    }
    rows as u16
}

impl crate::browser::Scroll {
    pub(super) fn draw(&mut self, c: &mut Canvas, app: &App, style: &PaneStyle, spot: &Spot) {
        let place = app.browser.places().get(app.browser.open_place());
        let playlist = app.browser.open_playlist();
        let count = if app.browser.list_name().is_some() {
            counted(app.browser.songs().len(), "song")
        } else {
            counted(app.browser.records().len(), "record")
        };
        let name = place.map(|row| row.label.clone()).unwrap_or_default();
        let title = if playlist.is_some() { "Playlist" } else { &style.title };
        let heading = if app.is_phone_view() {
            let label = if name.is_empty() { title.to_string() } else { name };
            vec![Span::styled(label, bold(c.colors.text))]
        } else {
            vec![
                called(c, app, Pane::Records, title.into()),
                Span::styled(format!("  {name}"), c.colors.text),
            ]
        };
        let area = c.heading(spot.area, heading, vec![Span::styled(count, c.colors.quiet)]);
        c.clip = area;
        let shape_of = |songs: &Range<usize>| Shape::of(app, style, app.is_phone_view(), songs.len());
        let whole = 0..app.browser.songs().len();
        let ordered = !whole.is_empty() && app.browser.list_name().is_some();
        let records = if ordered {
            std::slice::from_ref(&whole)
        } else {
            app.browser.records()
        };
        if records.is_empty() {
            let state = match playlist {
                _ if place.is_some_and(|p| p.place == crate::browser::Place::Phone) => {
                    if app.phone.indexing {
                        "Reading phone music…"
                    } else {
                        app.phone.music_error.as_deref().unwrap_or("No music on the phone")
                    }
                }
                _ if !app.reading.is_empty() => "Reading songs…",
                _ if app.browser.collection().is_some() => app.browser.collection().unwrap().empty(),
                Some(list) if list.tracks.is_empty() => "Empty playlist",
                Some(_) => "No playlist tracks found in this library",
                None => "No songs in this folder",
            };
            c.text(
                Cells::of(area).within(PAD, PAD),
                i32::from(area.y) + i32::from(area.height > 2),
                state,
                c.colors.quiet,
            );
            return;
        }
        let open = if ordered { 0 } else { app.browser.open_record() };
        // Rows from the first record to each of them, with a line between them.
        let mut tops = vec![0];
        for songs in records {
            tops.push(tops[tops.len() - 1] + shape_of(songs).height(songs.len()) + 1);
        }
        let shape = shape_of(&records[open]);
        let row = app.browser.at() - records[open].start;
        if let Some(before) = self.open.filter(|before| *before != open) {
            let back = self.left.replace((before, self.list));
            self.list = back.filter(|(at, _)| *at == open).map_or(0, |(_, first)| first);
        }
        self.list = window(self.list, row, records[open].len(), shape.most);
        let cursor = i32::from(shape.pad + shape.songs) + (row - self.list) as i32 * i32::from(shape.step);
        let room = i32::from(area.height);
        let max_top = (tops[records.len()] - 1 - room).max(0);
        if self.free {
            self.open = Some(open);
            self.height = area.height;
            self.top = self.top.clamp(0, max_top);
        } else {
            // One that the cursor did not walk into begins at the top. So does every
            // one in a window of a new size, and where the page ends with a record.
            let is_far = self.open.replace(open).is_none_or(|before| before.abs_diff(open) > 1);
            let is_new = std::mem::replace(&mut self.height, area.height) != area.height;
            if is_far || is_new || spot.fits {
                self.top = tops[open];
            }
            let place = (tops[open], shape.height(records[open].len()));
            self.top = scroll(
                self.top,
                room,
                place,
                (cursor, shape.held(room)),
                tops[records.len()] - 1,
            );
        }
        let (first, last) = (i32::from(area.y), i32::from(area.bottom()));
        let marks = Marks::of(app);
        for (i, songs) in records.iter().enumerate() {
            let y = first + tops[i] - self.top;
            let shape = shape_of(songs);
            let min_room = if i == open || self.free { 1 } else { SCRAP };
            if y + shape.height(songs.len()) >= first && y + min_room <= last {
                if i > 0 {
                    c.rule(area, y - 1, Vec::new(), Vec::new());
                }
                let record = Record {
                    app,
                    style,
                    shape,
                    songs: songs.clone(),
                    first: match self.left {
                        _ if i == open => self.list,
                        Some((at, first)) if at == i => first.min(songs.len().saturating_sub(shape.most)),
                        _ => 0,
                    },
                    cursor: (i == open).then(|| app.browser.at()),
                    marks: &marks,
                    playlist: app.browser.list_name(),
                    free: self.free,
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

/// Cells for the number of a disc and the dash behind it.
const DISC: u16 = 2;

/// Columns with room for the disc before the number of a song. It comes from the
/// column behind that, where its times leave as much free, so that no edge moves.
fn with_discs(mut columns: Columns, has_hours: bool) -> Columns {
    let Some(at) = columns.iter().position(|(field, _)| *field == Field::No) else {
        return columns;
    };
    let behind = match columns.get(at + 1) {
        Some((Field::Time, Constraint::Length(wide))) if *wide >= 5 + DISC && !has_hours => Some(*wide),
        _ => None,
    };
    if let Constraint::Length(wide) = columns[at].1 {
        columns[at].1 = Constraint::Length(wide.saturating_add(DISC));
        if let Some(wide) = behind {
            columns[at + 1].1 = Constraint::Length(wide - DISC);
        }
    }
    columns
}

/// The first of `most` songs to show of a record: as near to the one before as
/// the cursor allows, with some in sight around it.
fn window(before: usize, cursor: usize, songs: usize, most: usize) -> usize {
    let end = songs.saturating_sub(most);
    if end == 0 {
        return 0;
    }
    let around = (AROUND as usize).min((most - 1) / 2);
    let lowest = (cursor + around + 1).saturating_sub(most).min(end);
    let highest = cursor.saturating_sub(around).min(end);
    before.clamp(lowest, highest)
}

struct Record<'a> {
    app: &'a App,
    style: &'a PaneStyle,
    shape: Shape,
    songs: Range<usize>,
    /// Which of them is the first to show.
    first: usize,
    /// The song under the cursor, in the record that is open.
    cursor: Option<usize>,
    marks: &'a Marks<'a>,
    playlist: Option<&'a str>,
    free: bool,
}

impl Record<'_> {
    fn playlist_columns(&self) -> Columns {
        let mut cols = self.style.columns.clone();
        if self.songs.len() >= 100 {
            for (field, size) in &mut cols {
                if *field == Field::No {
                    *size = Constraint::Length(self.songs.len().ilog10() as u16 + 1);
                }
            }
        }
        if !cols.iter().any(|(field, _)| *field == Field::Artist)
            && let Some(pos) = cols.iter().position(|(field, _)| *field == Field::Title)
        {
            cols[pos].1 = Constraint::Fill(2);
            cols.insert(pos + 1, (Field::Artist, Constraint::Fill(1)));
        }
        cols
    }

    /// Whether its songs lie on several discs, each counted from 1. They are in the
    /// order of the discs.
    fn has_discs(&self) -> bool {
        let disc = |at: usize| self.app.browser.song(at).map(|song| song.disc);
        self.playlist.is_none() && !self.songs.is_empty() && disc(self.songs.start) != disc(self.songs.end - 1)
    }

    fn draw(&self, c: &mut Canvas, at: Cells, y: i32) {
        let shape = &self.shape;
        let Some(first) = self.app.browser.song(self.songs.start) else {
            return;
        };
        let cover_song = if self.playlist.is_some() {
            self.cursor.and_then(|at| self.app.browser.song(at)).unwrap_or(first)
        } else {
            first
        };
        let height = shape.height(self.songs.len());
        let all = height.try_into().unwrap_or(u16::MAX);
        let is_open = self.cursor.is_some();
        if is_open {
            c.fill(at, y, all, Style::new().bg(c.colors.sheet()));
        }
        let accent = c.accent(cover_song);
        let top = y + i32::from(shape.pad);
        let edge = i32::from(c.clip.y);
        let held = if self.free { 0 } else { shape.held(c.clip.height.into()) };
        let scrolled = if is_open && held > 0 { (edge - y).max(0) } else { 0 };
        let head = top + scrolled;
        let touch = self.app.settings.touch.is_on();
        let name_ink = if is_open { c.colors.bright } else { c.colors.text };
        let heading = if self.app.browser.collection().is_some() {
            cover_song.album_name()
        } else {
            self.playlist.unwrap_or_else(|| first.album_name())
        };
        let subtitle: String = if self.app.browser.collection().is_some() {
            cover_song.album_artist.clone()
        } else if self.playlist.is_some() {
            let artists: HashSet<&str> = self
                .songs
                .clone()
                .filter_map(|i| self.app.browser.song(i))
                .map(|s| s.artist.as_str())
                .filter(|a| !a.is_empty())
                .collect();
            if artists.is_empty() {
                "Playlist".into()
            } else {
                counted(artists.len(), "artist")
            }
        } else {
            first.album_artist.clone()
        };
        // Records that are not open lie a little further back.
        let artist = if is_open {
            accent
        } else {
            blend(accent, c.colors.ground(), 0.3)
        };
        let cols = match self.playlist {
            Some(_) => self.playlist_columns(),
            None if self.has_discs() => {
                let mut songs = self.songs.clone().filter_map(|i| self.app.browser.song(i));
                with_discs(self.style.columns.clone(), songs.any(|song| song.secs >= 3600.0))
            }
            None => self.style.columns.clone(),
        };
        let mut text = at.within(shape.side, shape.side);
        let wide = c.sleeve_width(shape.sleeve);
        let columns = if shape.stacked {
            // Compact top album card: sleeve sits left of the album metadata,
            // and the song rows span the full pane width underneath.
            let meta = if shape.sleeve > 0 && text.width > wide + shape.gap + 10 {
                c.sleeve(cover_song, text.x, head, shape.sleeve, !is_open && !self.free);
                text.within(wide + shape.gap, 0)
            } else {
                text
            };
            c.text(meta, head, heading, bold(name_ink));
            c.text(meta, head + 1, &subtitle, artist);
            let songs_iter = || self.songs.clone().filter_map(|i| self.app.browser.song(i));
            let total_secs: f64 = songs_iter().map(|s| s.secs).sum();
            let year = if self.playlist.is_some() {
                None
            } else {
                songs_iter().next().and_then(|song| song.year())
            };
            let mut meta_parts = Vec::new();
            if let Some(year) = year {
                meta_parts.push(year.to_string());
            }
            meta_parts.push(counted(self.songs.len(), "song"));
            if total_secs >= 1.0 {
                meta_parts.push(clock(total_secs));
            }
            c.text(meta, head + 2, &meta_parts.join("  "), c.colors.quiet);
            self.line(c, meta, head + 3, accent);
            let song_area = if touch && text.width > 12 {
                text.within(0, 3)
            } else {
                text
            };
            columns(&cols, song_area)
        } else {
            // Beside a sleeve there has to be room for a title.
            if shape.sleeve > 0 && text.width > wide * 2 {
                // It stays in sight while a long list goes by.
                let lowest = y + height - i32::from(shape.pad + shape.sleeve);
                let stays = top.max(edge + i32::from(shape.pad)).min(lowest);
                c.sleeve(cover_song, text.x, stays, shape.sleeve, !is_open);
                text = text.within(wide + shape.gap, 0);
            }
            c.standing(text, head, heading, shape.name, bold(name_ink));
            let song_area = if touch && text.width > 12 {
                text.within(0, 3)
            } else {
                text
            };
            let columns = columns(&cols, song_area);
            let below = head + i32::from(shape.name);
            let free = self.facts(c, &columns, text, below, width(&subtitle));
            c.text(free, below, &subtitle, artist);
            self.line(c, text, below + 2, accent);
            let rows = head + i32::from(shape.songs);
            if is_open {
                for (field, column) in &columns {
                    c.told(*column, rows - 1, *field, field.heading(), c.colors.quiet);
                }
            }
            columns
        };
        let rows = head + i32::from(shape.songs);
        let list_top = y + i32::from(shape.pad + shape.songs);
        let saved_clip = c.clip;
        if scrolled > 0 {
            let clip_y = rows.clamp(edge, i32::from(saved_clip.bottom())) as u16;
            c.clip = Rect {
                y: clip_y,
                height: saved_clip.bottom().saturating_sub(clip_y),
                ..saved_clip
            };
        }
        let shown = self.songs.clone().skip(self.first).take(shape.most);
        for (idx, song) in shown.enumerate() {
            let song_y = list_top + idx as i32 * i32::from(shape.step);
            if song_y + i32::from(shape.step) <= rows {
                continue;
            }
            if song_y >= i32::from(saved_clip.bottom()) {
                break;
            }
            self.song(c, &columns, song, text, at, song_y, accent);
        }
        c.clip = saved_clip;
        // What is left of it leads to its first song.
        c.hit(at, y, all, Hit::Song(self.songs.start));
    }

    /// What there is to say of all songs: each fact where the numbers behind
    /// their titles end, and those that have no such column before them, while
    /// they leave the artist what is needed. Tells what is left of the row.
    fn facts(&self, c: &mut Canvas, columns: &[(Field, Cells)], text: Cells, y: i32, needs: usize) -> Cells {
        let songs = || self.songs.clone().filter_map(|i| self.app.browser.song(i));
        let years = if self.playlist.is_some() {
            None
        } else {
            songs().next().and_then(|song| song.year())
        };
        let facts = [
            clock(songs().map(|song| song.secs).sum()),
            self.count(),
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

    /// How many songs there are, and which of them the cursor is on where not all
    /// of them show.
    fn count(&self) -> String {
        let all = self.songs.len();
        let count = counted(all, "song");
        match self.cursor.filter(|_| all > self.shape.most) {
            // As wide for the first as for the last, or the year would move.
            Some(at) => format!("{:>1$} / {count}", at - self.songs.start + 1, all.to_string().len()),
            None => count,
        }
    }

    /// Every song as long as it is: lit as far as it has played, in colour when
    /// it was added, and brightest where the cursor is.
    fn line(&self, c: &mut Canvas, at: Cells, y: i32, accent: Color) {
        let app = self.app;
        // Of one song it would tell nothing.
        if self.songs.len() < 2 {
            return;
        }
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

    #[allow(clippy::too_many_arguments)]
    fn song(
        &self,
        c: &mut Canvas,
        columns: &[(Field, Cells)],
        at: usize,
        text: Cells,
        row_area: Cells,
        y: i32,
        accent: Color,
    ) {
        let Some(song) = self.app.browser.song(at) else {
            return;
        };
        let touch = self.app.settings.touch.is_on();
        let step = self.shape.step;
        // A finger may land anywhere in the row, but the cover beside the songs
        // is not to be painted over.
        let ground = if touch && self.shape.stacked {
            row_area
        } else {
            Cells {
                x: text.x.saturating_sub(1),
                width: text.width + 2,
            }
        };
        let is_here = self.cursor == Some(at);
        // While searching, the cursor is on what was found.
        let is_chosen = is_here && self.app.focus == Pane::Records && self.app.browser.search.is_none();
        let plays = self.app.plays(song);
        let note = self.marks.beside(song);
        let is_added = self.marks.is_added(song);
        let is_suspect = self.app.verdict(song).is_some_and(|v| v.is_suspect());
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
            let show_suspect = *field == Field::Mark && !plays && note.is_none() && is_suspect;
            let style = match field {
                _ if is_chosen => cursor,
                Field::Mark | Field::Title if plays => accent.into(),
                Field::Mark if show_suspect => c.colors.error.into(),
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
                // The heart stays beside what else there is to say.
                Field::Mark => {
                    let next = match plays && !self.marks.is_marked(song) {
                        _ if show_suspect => "!".to_string(),
                        true => self.app.sign().to_string(),
                        false => note.clone().unwrap_or_default(),
                    };
                    if self.app.browser.listening.favorite(&song.path) {
                        let heart = &self.app.settings.symbols.favorite;
                        let status = width(&next);
                        // Custom layouts can give the mark fewer cells than
                        // the default. Keep the two symbols a cell apart.
                        let room = usize::from(column.width);
                        if status == 0 {
                            format!("{heart}{:space$}", "", space = room.saturating_sub(width(heart)))
                        } else if width(heart) + status < room {
                            format!("{heart}{:space$}{next}", "", space = room - width(heart) - status)
                        } else if width(heart) + 1 < room && next.starts_with('+') {
                            format!("{heart} +")
                        } else {
                            next
                        }
                    } else {
                        next
                    }
                }
                Field::No if self.playlist.is_some() => (at - self.songs.start + 1).to_string(),
                Field::No if song.no > 0 && self.has_discs() => format!("{}-{}", song.disc, song.no),
                field => fact(*field, song),
            };
            match field {
                // Right at the title.
                Field::Mark => c.at_right(*column, y, &told, style),
                field => c.told(*column, y, *field, &told, style),
            }
        }
        if touch {
            if text.width > 12 {
                let menu_style = if is_chosen { cursor } else { c.colors.quiet };
                c.at_right(text, y, "⋮", menu_style);
                let btn = row_area.within(row_area.width.saturating_sub(4), 0);
                c.hit(btn, y, step, Hit::SongMenu(at));
            }
            c.hit(row_area, y, step, Hit::Song(at));
        } else {
            c.hit(ground, y, 1, Hit::Song(at));
        }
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
    let starting = search.text().trim().is_empty();
    let songs = counted(search.found.len() - search.artists.len(), "song");
    let count = match search.artists.len() {
        _ if starting => String::new(),
        0 => songs,
        // The artists stand in the list anyway, and what is typed needs room.
        _ if area.width < 60 => songs,
        artists => joined(&[&counted(artists, "artist"), &songs]),
    };
    let list = match &app.typing {
        Some((Typing::Search, typed)) => asked(c, area, "/", typed, count),
        _ => looked_for(c, area, "/", search.text(), count),
    };

    let touch = app.settings.touch.is_on();
    let step = if touch { 2u16 } else { 1 };
    let whole = Cells::of(area);
    let room = usize::from(list.height);
    if search.found.is_empty() {
        let label = app
            .browser
            .places()
            .get(app.browser.open_place())
            .map(|row| row.label.as_str())
            .unwrap_or("library");
        let message = if starting {
            let artists = counted(app.browser.artists(), "artist");
            let songs = counted(app.browser.songs().len(), "song");
            joined(&[&format!("Search {label}"), &artists, &songs])
        } else if app.reading.is_empty() {
            format!("No matches in {label}")
        } else {
            format!("Searching {label}…")
        };
        c.text(text, i32::from(list.y) + i32::from(room > 2), &message, c.colors.quiet);
        return;
    }
    let visible = (room / usize::from(step)).max(1);
    let first = (search.at + 1 + AROUND as usize).saturating_sub(visible);
    let first = first.min(search.found.len().saturating_sub(visible)).min(search.at);
    let song_text = if touch && text.width > 12 {
        text.within(0, 3)
    } else {
        text
    };
    let mut columns = columns(&style.found, song_text);
    // On narrow phone widths `table::columns` drops Artist once Title is under
    // 38 cells; keep a compact Title + Artist split so search hits stay clear.
    if touch && song_text.width >= 24 && !columns.iter().any(|(f, _)| *f == Field::Artist) {
        let artist_w = (song_text.width / 3).clamp(8, 16);
        let title_w = song_text.width.saturating_sub(artist_w + 1);
        columns = vec![
            (
                Field::Title,
                Cells {
                    x: song_text.x,
                    width: title_w,
                },
            ),
            (
                Field::Artist,
                Cells {
                    x: song_text.x + title_w + 1,
                    width: artist_w,
                },
            ),
        ];
    }
    let words = search.words();
    let rows = search.found.iter().enumerate().skip(first).take(visible);
    let mut y = i32::from(list.y);
    for (row, song) in rows {
        let Some(song) = app.browser.song(*song) else { continue };
        let is_here = row == search.at;
        let cursor = c.colors.cursor();
        let row_ground = if touch { whole } else { ground };
        if is_here {
            c.cursor(row_ground, y, 1, text.x);
        }
        let accent = c.colors.accent(c.colors.now);
        let mark = |style: Style| match is_here {
            true => style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            false => bold(style.fg(accent)),
        };
        if let Some(&(records, songs)) = search.artists.get(row) {
            let size = joined(&[&counted(records, "record"), &counted(songs, "song")]);
            let taken = width(&song.album_artist) + width(&size) + usize::from(PAD);
            let size = if taken > usize::from(text.width) {
                String::new()
            } else {
                size
            };
            let style = match is_here {
                true => cursor,
                false => bold(c.colors.bright),
            };
            let name = fit(
                &song.album_artist,
                text.width.saturating_sub(width(&size) as u16 + PAD).into(),
            );
            c.line(text, y, marked(&name, &words, style, mark(style)));
            c.at_right(text, y, &size, if is_here { cursor } else { c.colors.quiet });
            c.hit(row_ground, y, step, Hit::Found(row));
            y += i32::from(step);
            continue;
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
                let mark = mark(style);
                let told = fit(&told, column.width.into());
                c.line(*column, y, marked(&told, &words, style, mark));
            }
        }
        if touch {
            if text.width > 12 {
                c.at_right(text, y, "⋮", if is_here { cursor } else { c.colors.quiet });
                let btn = whole.within(whole.width.saturating_sub(4), 0);
                c.hit(btn, y, step, Hit::FoundMenu(row));
            }
            c.hit(whole, y, step, Hit::Found(row));
        } else {
            c.hit(ground, y, 1, Hit::Found(row));
        }
        y += i32::from(step);
    }

    // The record of the one under the cursor, and those of the next while there
    // is room.
    let marks = Marks::of(app);
    let mut shown = Vec::new();
    for song in search.found.iter().skip(search.at) {
        let at = app.browser.record_of(*song);
        let Some(songs) = app.browser.records().get(at).filter(|_| !shown.contains(&at)) else {
            continue;
        };
        let shape = Shape::of(app, style, app.is_phone_view(), songs.len());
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
            first: match shown.is_empty() {
                true => window(0, *song - songs.start, songs.len(), shape.most),
                false => 0,
            },
            cursor: shown.is_empty().then_some(*song),
            marks: &marks,
            playlist: None,
            free: false,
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
    fn a_disc_moves_no_other_column() {
        let columns = |time| {
            vec![
                (Field::No, Constraint::Length(2)),
                (Field::Time, Constraint::Length(time)),
                (Field::Title, Constraint::Fill(1)),
            ]
        };
        let sizes = |time, has_hours| {
            let columns = with_discs(columns(time), has_hours);
            columns.into_iter().map(|(_, size)| size).collect::<Vec<_>>()
        };
        let wide = |time| sizes(time, false);
        assert_eq!(wide(7)[..2], [Constraint::Length(4), Constraint::Length(5)]);
        // Where there is nothing to spare, the rest gives way.
        assert_eq!(sizes(7, true)[..2], [Constraint::Length(4), Constraint::Length(7)]);
        assert_eq!(wide(5)[..2], [Constraint::Length(4), Constraint::Length(5)]);
    }

    #[test]
    fn a_long_record_scrolls_beside_its_sleeve() {
        let of = |before, cursor| window(before, cursor, 92, 14);
        // The cursor moves the songs only when it comes near to either end.
        assert_eq!([of(0, 0), of(0, 10), of(0, 11), of(1, 5)], [0, 0, 1, 1]);
        assert_eq!([of(40, 43), of(40, 42), of(78, 91), of(0, 91)], [40, 39, 78, 78]);
        // One that fits stays, and so does a page of everything.
        assert_eq!([window(5, 9, 14, 14), window(5, 9, 92, usize::MAX)], [0, 0]);
    }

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
