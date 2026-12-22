//! The lists: places, artists, albums, songs and the queue, and the facts of
//! the song under the cursor.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders};

use super::{Colors, at_right, bold, marked, row};
use crate::app::{App, Hit};
use crate::browser::Row;
use crate::config::{self, Field, Frame as Border};
use crate::layout::Pane;
use crate::library::Song;
use crate::text::{clock, fit, rough, width, wrap};

/// Between columns, in a list with room for it and in a narrow one.
const GAPS: (u16, u16) = (3, 2);
const ROOMY: u16 = 90;
/// Cells below which a cut text says nothing, and the same for a name.
const NARROW: u16 = 10;
const NARROW_NAME: u16 = 22;
/// Rows from which a panel leaves a line free below its heading.
const AIRY: u16 = 6;

/// What a line of a list stands for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Plain,
    Playing,
    /// Before the song that plays, in the queue.
    Past,
    /// An album among its songs.
    Album,
}

struct Cells {
    texts: Vec<String>,
    state: State,
    /// The row of the list it belongs to.
    row: usize,
}

/// A pane with its heading drawn.
pub struct Framed {
    pub heading: Rect,
    /// Lines for rows, as wide as their ground.
    pub rows: Rect,
    /// Cells between the edge of a row and its text.
    pad: u16,
}

impl Framed {
    pub fn inner(&self) -> Rect {
        self.rows.inner(Margin::new(self.pad, 0))
    }

    /// The free line between the heading and the rows, where there is one.
    pub fn between(&self) -> Option<Rect> {
        let y = self.rows.y.checked_sub(1).filter(|y| *y > self.heading.y)?;
        Some(Rect {
            y,
            height: 1,
            ..self.rows
        })
    }
}

pub fn draw(f: &mut Frame, app: &mut App, colors: &Colors, pane: Pane, area: Rect) {
    let framed = framed(f, app, colors, pane, area);
    let Some((_, len)) = app.list(pane) else { return };
    let table = Table::new(app, pane, framed.inner().width);
    if app.settings.pane(pane).title.is_empty() {
        let heading = framed.heading.inner(Margin::new(framed.pad, 0));
        let style = if app.focus == pane {
            colors.text.into()
        } else {
            colors.quiet
        };
        for (place, field) in table.places(heading) {
            let name = Line::styled(field.heading(), style);
            f.render_widget(if field.is_number() { name.right_aligned() } else { name }, place);
        }
    }
    if len == 0 {
        // Where the names would be.
        let mut places = table.places(row(framed.inner(), 0));
        let from = places.find(|(_, field)| *field == table.name).map_or(0, |(p, _)| p.x);
        let line = row(framed.inner(), 0);
        let place = Rect {
            x: from,
            width: line.right().saturating_sub(from),
            ..line
        };
        return empty(f, app, colors, pane, place);
    }

    let albums = Albums::of(app, pane);
    let height = usize::from(framed.rows.height);
    let Some((cursor, _)) = app.list(pane) else { return };
    let at = cursor.at.min(len - 1);
    let mut line = *cursor;
    line.at = albums.line_of(at);
    line.show(height, albums.lines(len));
    (cursor.at, cursor.top) = (at, line.top);

    let focused = app.focus == pane;
    if let Some(playing) = app.queue.at().filter(|_| pane == Pane::Queue && !focused) {
        // Left to itself the queue shows what comes next.
        line.top = playing.saturating_sub(1).min(len.saturating_sub(height));
    }
    let waits = matches!(pane, Pane::Places | Pane::Artists | Pane::Albums);
    let mark = match app.playback.paused {
        true => &app.settings.symbols.paused,
        false => &app.settings.symbols.playing,
    };
    let lines = line.top..(line.top + height).min(albums.lines(len));
    // The album whose songs go on from above keeps its name in sight.
    let held = framed.between().zip(albums.above(line.top));
    let cells: Vec<(Rect, Cells)> = (0..)
        .zip(lines)
        .filter_map(|(y, line)| Some((row(framed.rows, y), albums.at(line)?)))
        .chain(held)
        .map(|(ground, at)| (ground, table.cells(app, at)))
        .collect();
    for (ground, cells) in cells {
        app.hits.push((ground, Hit::Row(pane, cells.row)));
        let here = (focused || waits) && cells.row == at && cells.state != State::Album;
        let look = match here {
            true if focused => colors.cursor(),
            true => colors.waiting(),
            false => Style::new(),
        };
        f.buffer_mut().set_style(ground, look);
        let text = ground.inner(Margin::new(framed.pad, 0));
        let mut has_mark = false;
        for ((place, field), text) in table.places(text).zip(&cells.texts) {
            let is_name = field == table.name;
            let style = match cells.state {
                // Text and ground have changed places: one look for all of it.
                _ if look.add_modifier.contains(Modifier::REVERSED) => Style::new(),
                State::Playing if is_name || field == Field::No => colors.accent.into(),
                State::Album if !field.is_number() => colors.heading.into(),
                State::Past | State::Album => colors.quiet,
                _ if is_name && here && look.fg.is_none() => colors.bright.into(),
                _ if is_name || here => look.fg.unwrap_or(colors.text).into(),
                _ => colors.quiet,
            };
            let loud = is_name && (here || matches!(cells.state, State::Playing | State::Album));
            let style = if loud { bold(style) } else { style };
            let text = match field {
                Field::No if cells.state == State::Playing => {
                    has_mark = true;
                    mark
                }
                _ => text,
            };
            if field.is_number() {
                // Never cut: a long one reaches into the gap before it.
                let wide = (width(text) as u16).max(place.width).min(place.right() - ground.x);
                let place = Rect {
                    x: place.right() - wide,
                    width: wide,
                    ..place
                };
                f.render_widget(Line::styled(text.as_str(), style).right_aligned(), place);
            } else {
                let text = fit(text, place.width.into());
                let words = if look.fg.is_none() { &table.words[..] } else { &[] };
                f.render_widget(marked(colors, &text, words, style), place);
            }
        }
        if cells.state == State::Playing && !has_mark && framed.pad > 0 {
            f.render_widget(Span::styled(mark.as_str(), colors.accent), Rect { width: 1, ..ground });
        }
    }
}

/// The heading and border of a pane.
pub fn framed(f: &mut Frame, app: &App, colors: &Colors, pane: Pane, area: Rect) -> Framed {
    let style = app.settings.pane(pane);
    let named = !style.title.is_empty();
    let heading = if app.focus == pane { colors.bright } else { colors.text };
    let title = Span::styled(style.title.as_str(), bold(heading));
    let room = usize::from(area.width).saturating_sub(title.width() + 4);
    let mut count = if named { count(app, pane) } else { Vec::new() };
    while width(&count.join("   ")) > room {
        count.pop();
    }
    let count = count.join("   ");
    let below = |lines: u16| {
        let lines = lines.min(area.height);
        Rect {
            y: area.y + lines,
            height: area.height - lines,
            ..area
        }
    };
    let top = row(area, 0);
    let set = match style.frame.unwrap_or(app.settings.frame) {
        Border::Panel => {
            f.buffer_mut().set_style(area, Style::new().bg(colors.panel));
            f.buffer_mut().set_style(top, Style::new().bg(colors.band));
            let inner = top.inner(Margin::new(1, 0));
            f.render_widget(title, inner);
            at_right(f, Span::styled(count, colors.quiet), inner);
            return Framed {
                heading: top,
                rows: below(if area.height < AIRY { 1 } else { 2 }),
                pad: 1,
            };
        }
        Border::None | Border::Rule => {
            if named && style.frame.unwrap_or(app.settings.frame) == Border::Rule {
                f.render_widget(Span::styled("─".repeat(top.width.into()), colors.line), top);
                f.render_widget(Span::raw(" ".repeat(title.width() + 1)), top);
                let blank = Line::raw(" ".repeat(if count.is_empty() { 0 } else { width(&count) + 1 }));
                f.render_widget(blank.right_aligned(), top);
            }
            f.render_widget(title, top);
            at_right(f, Span::styled(count, colors.quiet), top);
            return Framed {
                heading: top,
                rows: below(1),
                pad: 0,
            };
        }
        Border::Line => border::PLAIN,
        Border::Rounded => border::ROUNDED,
        Border::Heavy => border::THICK,
        Border::Double => border::DOUBLE,
    };
    let edge = if app.focus == pane { colors.accent } else { colors.line };
    let mut block = Block::new().borders(Borders::ALL).border_set(set).border_style(edge);
    if named {
        block = block.title(Line::from_iter([Span::raw(" "), title, Span::raw(" ")]));
    }
    if !count.is_empty() {
        block = block.title(Line::styled(format!(" {count} "), colors.quiet).right_aligned());
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    // Names of columns take the first line inside.
    let taken = u16::from(!named).min(inner.height);
    Framed {
        heading: row(inner, 0),
        rows: Rect {
            y: inner.y + taken,
            height: inner.height - taken,
            ..inner
        },
        pad: 1,
    }
}

/// How many there are, and for the queue how long it goes on: the last of it is
/// the first to go where there is no room.
fn count(app: &App, pane: Pane) -> Vec<String> {
    let some = |count: usize| Vec::from_iter((count > 0).then(|| count.to_string()));
    match pane {
        Pane::Artists => some(app.browser.artist_count()),
        Pane::Albums => some(app.browser.album_count()),
        Pane::Songs => some(app.browser.song_rows()),
        Pane::Queue => match app.queue.at() {
            Some(at) if app.playback.is_playing() => {
                let after: f64 = app.queue.songs().skip(at + 1).map(|s| s.secs).sum();
                let left = after + app.playback.length - app.playback.position();
                vec![
                    format!("{} of {}", at + 1, app.queue.len()),
                    format!("{} left", rough(left)),
                ]
            }
            _ => some(app.queue.len()),
        },
        _ => Vec::new(),
    }
}

/// The albums that stand among the songs of a list. Each takes a line of its
/// own, and a free one before it.
struct Albums(Vec<(usize, Range<usize>)>);

#[derive(Clone)]
enum At {
    Row(usize),
    Album(Range<usize>),
}

impl Albums {
    fn of(app: &App, pane: Pane) -> Self {
        if !has_albums(app, pane) {
            return Albums(Vec::new());
        }
        let songs = app.browser.song_albums().enumerate();
        Albums(songs.map(|(i, songs)| (songs.start + 2 * i, songs)).collect())
    }

    /// Lines for a list of so many rows.
    fn lines(&self, len: usize) -> usize {
        len + (2 * self.0.len()).saturating_sub(1)
    }

    fn line_of(&self, row: usize) -> usize {
        let after = self.0.partition_point(|(_, songs)| songs.start <= row);
        match after.checked_sub(1).map(|i| &self.0[i]) {
            Some((line, songs)) => line + 1 + row - songs.start,
            None => row,
        }
    }

    /// The last album that begins on a line or before it.
    fn before(&self, line: usize) -> Option<&(usize, Range<usize>)> {
        let after = self.0.partition_point(|(start, _)| *start <= line);
        after.checked_sub(1).map(|i| &self.0[i])
    }

    /// The album that the song on a line belongs to, when that began above it.
    fn above(&self, line: usize) -> Option<At> {
        let (start, songs) = self.before(line)?;
        let goes_on = (1..=songs.len()).contains(&(line - start));
        goes_on.then(|| At::Album(songs.clone()))
    }

    /// What is on a line; `None` for the free one before an album.
    fn at(&self, line: usize) -> Option<At> {
        let Some((start, songs)) = self.before(line) else {
            return Some(At::Row(line));
        };
        match line - start {
            0 => Some(At::Album(songs.clone())),
            below if below <= songs.len() => Some(At::Row(songs.start + below - 1)),
            _ => None,
        }
    }
}

fn has_albums(app: &App, pane: Pane) -> bool {
    pane == Pane::Songs && app.settings.pane(pane).albums
}

/// The columns of a list. Their edges depend on the room there is and never on
/// what stands in them, so they keep still from one screen of rows to the next.
struct Table {
    pane: Pane,
    /// The column a list is read by.
    name: Field,
    columns: Vec<Column>,
    /// What is searched for, where the list is made of what was found.
    words: Vec<String>,
}

/// Cells from the start of a line, and how many.
struct Column {
    field: Field,
    from: u16,
    width: u16,
}

impl Table {
    fn new(app: &App, pane: Pane, room: u16) -> Self {
        // Two of the lists have a name and how many songs it stands for.
        let plain = [(Field::Title, Constraint::Fill(1)), (Field::No, Constraint::Length(4))];
        let mut columns = match pane {
            Pane::Places | Pane::Artists => plain.to_vec(),
            _ => app.settings.pane(pane).columns.clone(),
        };
        if has_albums(app, pane) {
            columns.retain(|(field, _)| *field != Field::Album);
        }
        let name = match pane {
            Pane::Albums => Field::Album,
            _ => Field::Title,
        };
        Table {
            pane,
            name,
            columns: fitting(columns, name, room),
            words: match pane {
                Pane::Places | Pane::Queue => Vec::new(),
                _ => app.browser.words(),
            },
        }
    }

    /// Where the columns are on a line.
    fn places(&self, line: Rect) -> impl Iterator<Item = (Rect, Field)> {
        self.columns.iter().map(move |column| {
            let place = Rect {
                x: line.x + column.from,
                width: column.width,
                ..line
            };
            (place.intersection(line), column.field)
        })
    }

    fn cells(&self, app: &App, at: At) -> Cells {
        let texts = |text: &dyn Fn(Field) -> String| self.columns.iter().map(|c| text(c.field)).collect();
        let named = |name: String, songs: usize| {
            texts(&|field| {
                if field == self.name {
                    name.clone()
                } else {
                    songs.to_string()
                }
            })
        };
        let row = match at {
            At::Album(songs) => {
                let row = songs.start;
                let all: Vec<&Song> = songs.filter_map(|i| Some(&**app.browser.song(i)?)).collect();
                return Cells {
                    texts: texts(&|field| album(field, &all)),
                    state: State::Album,
                    row,
                };
            }
            At::Row(row) => row,
        };
        let mut state = State::Plain;
        let texts = match self.pane {
            Pane::Places => app.browser.places().get(row).map(|p| named(p.label.clone(), p.songs)),
            Pane::Artists => Some(named(
                match app.browser.artist_row(row) {
                    Row::All => "All artists".to_string(),
                    Row::Of(song) => song.album_artist.clone(),
                },
                app.browser.artist_songs(row),
            )),
            Pane::Albums => Some(match app.browser.album_row(row) {
                Row::All => texts(&|field| match field == self.name {
                    true => "All albums".to_string(),
                    false => String::new(),
                }),
                Row::Of(song) => texts(&|field| match field {
                    Field::Artist => song.album_artist.clone(),
                    field => fact(field, song),
                }),
            }),
            Pane::Queue => {
                state = match app.queue.at() {
                    Some(at) if row < at => State::Past,
                    Some(at) if row == at => State::Playing,
                    _ => State::Plain,
                };
                app.queue.song(row).map(|song| {
                    texts(&|field| match field {
                        Field::No => (row + 1).to_string(),
                        field => fact(field, song),
                    })
                })
            }
            _ => app.browser.song(row).map(|song| {
                if app.queue.current().is_some_and(|c| c.path == song.path) {
                    state = State::Playing;
                }
                texts(&|field| fact(field, song))
            }),
        };
        Cells {
            texts: texts.unwrap_or_default(),
            state,
            row,
        }
    }
}

/// Columns side by side. While one is too narrow to be read, the least of them
/// goes; the name never does.
fn fitting(mut columns: Vec<(Field, Constraint)>, name: Field, room: u16) -> Vec<Column> {
    let gap = if room < ROOMY { GAPS.1 } else { GAPS.0 };
    loop {
        let sizes = columns.iter().map(|(_, size)| *size);
        let places = Layout::horizontal(sizes).spacing(gap).split(Rect::new(0, 0, room, 1));
        let column = |((field, _), place): (&(Field, Constraint), &Rect)| Column {
            field: *field,
            from: place.x,
            width: place.width,
        };
        let placed: Vec<Column> = columns.iter().zip(places.iter()).map(column).collect();
        let is_cramped = |column: &Column| match column.field {
            // With only its number and its length left, a name can be shorter.
            field if field == name && placed.len() > 3 => column.width < NARROW_NAME,
            field if field.is_number() => false,
            Field::Format => false,
            _ => column.width < NARROW,
        };
        let least = columns.iter().map(|(field, _)| *field).max_by_key(|f| dispensable(*f));
        match least.filter(|field| *field != name) {
            Some(field) if placed.iter().any(is_cramped) => columns.retain(|(f, _)| *f != field),
            _ => return placed,
        }
    }
}

/// What a narrow list does without, the highest first.
fn dispensable(field: Field) -> u8 {
    match field {
        Field::Title => 0,
        Field::Time => 1,
        Field::No => 2,
        Field::Artist => 3,
        Field::Album => 4,
        Field::Year => 5,
        Field::Date => 6,
        Field::Genre => 7,
        Field::Size => 8,
        Field::Format => 9,
        Field::Kbps => 10,
        Field::Khz => 11,
        Field::File => 12,
    }
}

/// One thing about a song, without its unit; empty when it is not known.
fn fact(field: Field, song: &Song) -> String {
    let number = |n: u32| if n > 0 { n.to_string() } else { String::new() };
    match field {
        Field::No => number(song.no.into()),
        Field::Title => song.title.clone(),
        Field::Artist => song.artist.clone(),
        Field::Album => song.album.clone(),
        Field::Year => super::year(song),
        Field::Date => song.date.map(|d| d.to_string()).unwrap_or_default(),
        Field::Genre => song.genre.clone(),
        Field::Format => song.format.clone(),
        Field::Kbps => number(song.kbps),
        Field::Khz if song.hertz > 0 => (f64::from(song.hertz) / 1000.0).to_string(),
        Field::Size if song.size > 0 => format!("{:.1}", megabytes(song.size)),
        Field::Time if song.secs > 0.0 => clock(song.secs),
        Field::Khz | Field::Size | Field::Time => String::new(),
        Field::File => {
            let name = song.path.file_name().unwrap_or_default();
            crate::text::clean(&name.to_string_lossy())
        }
    }
}

fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / 1e6
}

/// The line of an album among its songs, in the columns of the songs.
pub fn album(field: Field, songs: &[&Song]) -> String {
    let Some(first) = songs.first() else {
        return String::new();
    };
    match field {
        Field::Title if first.album.is_empty() => "No album".to_string(),
        Field::Title => first.album.clone(),
        Field::Artist => first.album_artist.clone(),
        // Songs that do not agree on a year leave it to each of them.
        Field::Year => {
            let mut years: Vec<u16> = songs.iter().filter_map(|s| s.year()).collect();
            years.dedup();
            if let [year] = years[..] {
                year.to_string()
            } else {
                String::new()
            }
        }
        // One song says all of this by itself.
        Field::Size | Field::Time if songs.len() == 1 => String::new(),
        Field::Size => match songs.iter().map(|s| s.size).sum() {
            0 => String::new(),
            size => format!("{:.1}", megabytes(size)),
        },
        Field::Time => match songs.iter().map(|s| s.secs).sum() {
            0.0 => String::new(),
            secs => clock(secs),
        },
        _ => String::new(),
    }
}

/// The facts of the song under the cursor, one below the other. Long ones go on
/// below while there is room for all.
pub fn info(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
    let framed = framed(f, app, colors, Pane::Info, area);
    let song = match app.focus {
        Pane::Queue => app.queue.song(app.queue_cursor.at),
        _ => None,
    };
    let Some(song) = song.or(app.browser.selected()) else {
        return;
    };
    let facts = &app.settings.pane(Pane::Info).facts;
    let name = |field: Field| match field {
        Field::No => "Track",
        Field::Kbps => "Bitrate",
        Field::Khz => "Sample",
        Field::Size => "Size",
        field => field.heading(),
    };
    let names = facts.iter().map(|field| width(name(*field)) as u16).max().unwrap_or(0);
    let mut spare = usize::from(framed.rows.height).saturating_sub(facts.len());
    let mut y = 0;
    for field in facts {
        let line = row(framed.inner(), y);
        let [left, right] = [(0, names), (names + 2, line.width)].map(|(from, width)| {
            let x = line.x + from;
            Rect { x, width, ..line }.intersection(line)
        });
        let unit = match field {
            Field::Kbps => " kbps",
            Field::Khz => " kHz",
            Field::Size => " MB",
            _ => "",
        };
        let text = fact(*field, song);
        let text = if text.is_empty() {
            "–".to_string()
        } else {
            text + unit
        };
        f.render_widget(Span::styled(name(*field), colors.quiet), left);
        let mut lines = wrap(&text, " ", right.width.into());
        if lines.len() > spare + 1 {
            let rest = lines.split_off(spare).join(" ");
            lines.push(fit(&rest, right.width.into()));
        }
        spare -= lines.len() - 1;
        for text in lines {
            let place = Rect {
                y: framed.rows.y + y,
                ..right
            };
            f.render_widget(Span::styled(text, colors.text), place.intersection(framed.rows));
            y += 1;
        }
    }
}

/// What an empty list says.
pub fn empty(f: &mut Frame, app: &App, colors: &Colors, pane: Pane, area: Rect) {
    let search = app.browser.search();
    let text = match pane {
        Pane::Songs | Pane::Lanes if !search.is_empty() => format!("Nothing matches {search}"),
        Pane::Songs | Pane::Lanes if app.reading.is_empty() => no_songs(app),
        Pane::Queue => "Empty".to_string(),
        _ => return,
    };
    f.render_widget(Line::styled(text, colors.text), row(area, 0));
}

/// What stands in place of the lists while there is no song at all.
pub fn nothing(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
    let area = area.inner(Margin::new(1.min(area.width / 4), 1.min(area.height / 8)));
    let settings = config::short(&config::path());
    let lines = [
        Line::styled(no_songs(app), bold(colors.text)),
        Line::default(),
        Line::styled(format!("Name your music folder in {settings}:"), colors.quiet),
        Line::styled("folders = [\"~/Songs\"]", colors.text),
        Line::default(),
        Line::styled("Or open one from the shell:", colors.quiet),
        Line::styled("mutty FOLDER", colors.text),
    ];
    for (y, line) in (0..).zip(lines) {
        f.render_widget(line, row(area, y));
    }
}

fn no_songs(app: &App) -> String {
    let folders: Vec<String> = app.browser.open_folders().map(config::short).collect();
    format!("No songs in {}", folders.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn albums_stand_between_their_songs() {
        // Two songs, then one, then three.
        let albums = Albums(vec![(0, 0..2), (4, 2..3), (7, 3..6)]);
        assert_eq!(albums.lines(6), 11);
        let shown = |line| match albums.at(line) {
            None => "-".to_string(),
            Some(At::Album(songs)) => format!("a{}", songs.start),
            Some(At::Row(row)) => row.to_string(),
        };
        let lines: Vec<String> = (0..11).map(shown).collect();
        assert_eq!(lines, ["a0", "0", "1", "-", "a2", "2", "-", "a3", "3", "4", "5"]);
        for row in 0..6 {
            assert_eq!(shown(albums.line_of(row)), row.to_string());
        }
        // Only a song that goes on from above needs the name of its album.
        let held = |line| matches!(albums.above(line), Some(At::Album(_)));
        let held: Vec<usize> = (0..11).filter(|line| held(*line)).collect();
        assert_eq!(held, [1, 2, 5, 8, 9, 10]);
        // Without albums a line is a row.
        let none = Albums(Vec::new());
        assert_eq!((none.lines(6), none.line_of(4)), (6, 4));
    }

    #[test]
    fn a_narrow_list_keeps_what_matters() {
        let columns = [
            (Field::No, Constraint::Length(3)),
            (Field::Title, Constraint::Fill(3)),
            (Field::Artist, Constraint::Fill(2)),
            (Field::Kbps, Constraint::Length(4)),
            (Field::Time, Constraint::Length(7)),
        ];
        let kept = |room| {
            let kept = fitting(columns.to_vec(), Field::Title, room).into_iter();
            kept.map(|c| c.field.heading()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(kept(120), " Title Artist kbps Length");
        assert_eq!(kept(56), " Title Artist Length");
        assert_eq!(kept(40), " Title Length");
        assert_eq!(kept(34), " Title Length");
        assert_eq!(kept(20), "Title Length");
        assert_eq!(kept(2), "Title");
    }

    #[test]
    fn an_album_tells_what_its_songs_share() {
        let song = |date: &str, secs: f64, size: u64| Song {
            album: "Ten".into(),
            date: crate::library::Date::parse(date),
            secs,
            size,
            ..crate::library::by_place("/a/b/c".as_ref(), "/".as_ref())
        };
        let (one, two) = (song("1991-08-27", 60.0, 4_000_000), song("", 90.0, 2_500_000));
        let other = song("2009", 0.0, 0);
        assert_eq!(album(Field::Title, &[&one, &two]), "Ten");
        assert_eq!(album(Field::Year, &[&one, &two]), "1991");
        assert_eq!(album(Field::Year, &[&one, &two, &other]), "");
        assert_eq!(album(Field::Time, &[&one, &two]), "2:30");
        assert_eq!(album(Field::Size, &[&one, &two]), "6.5");
        // One song says it by itself.
        assert_eq!(album(Field::Time, &[&one]), "");
        assert_eq!(album(Field::Size, &[&other, &other]), "");
    }
}
