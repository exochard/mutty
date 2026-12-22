//! The lists: places, artists, albums, songs and the queue.

use ratatui::Frame;
use ratatui::layout::{Constraint, Margin, Rect};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders};

use super::{Colors, bold, row, year};
use crate::app::{App, Hit};
use crate::browser::Row;
use crate::config::{self, Field, Frame as Border};
use crate::layout::Pane;
use crate::library::Song;
use crate::text::{clock, fit, rough, width};

/// Between columns.
const GAP: u16 = 2;
/// How much wider than its longest text a column may get.
const LOOSE: u16 = 8;
/// Cells below which a cut text says nothing.
const NARROW: u16 = 10;
/// Songs that are measured to share out the width of a list.
const MEASURED: usize = 500;

struct Column {
    width: u16,
    right: bool,
    quiet: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Plain,
    Playing,
    /// Before the song that plays, in the queue.
    Past,
}

struct Cells {
    texts: Vec<String>,
    state: State,
}

pub fn draw(f: &mut Frame, app: &mut App, colors: &Colors, pane: Pane, area: Rect) {
    let Some((_, len)) = app.list(pane) else { return };
    let inner = framed(f, app, colors, pane, area);
    let height = usize::from(inner.height);
    let Some((cursor, _)) = app.list(pane) else { return };
    cursor.show(height, len);
    let (top, at) = (cursor.top, cursor.at);
    if len == 0 {
        return empty(f, app, colors, pane, inner);
    }

    // Songs leave room for the mark beside the one that plays.
    let gutter = if matches!(pane, Pane::Songs | Pane::Queue) {
        2
    } else {
        0
    };
    let body = Rect {
        x: inner.x + gutter,
        width: inner.width.saturating_sub(gutter),
        ..inner
    }
    .intersection(inner);
    let (columns, rows) = content(app, pane, body.width, top, height);

    let focused = app.focus == pane;
    // In a list that waits, only a choice that narrows the songs is marked.
    let chosen = matches!(pane, Pane::Places | Pane::Artists | Pane::Albums) && at > 0;
    let mark = match app.playback.paused {
        true => &app.settings.symbols.paused,
        false => &app.settings.symbols.playing,
    };
    for (y, cells) in rows.iter().enumerate() {
        let line = row(inner, y as u16);
        app.hits.push((line, Hit::Row(pane, top + y)));
        let band = match top + y == at {
            true if focused => Some(colors.cursor),
            true if chosen => Some(colors.chosen),
            _ => None,
        };
        if let Some(style) = band {
            f.buffer_mut().set_style(line, style);
        }
        let style = |column: &Column| match (band, cells.state) {
            (Some(style), State::Playing) => bold(style),
            (Some(style), _) => style,
            (None, State::Playing) => bold(colors.accent),
            (None, State::Past) => colors.quiet,
            (None, State::Plain) if column.quiet => colors.quiet,
            (None, State::Plain) => colors.text,
        };
        if cells.state == State::Playing && gutter > 0 {
            let place = Rect { width: gutter, ..line }.intersection(line);
            f.render_widget(Span::styled(mark.as_str(), band.unwrap_or(colors.accent)), place);
        }
        let mut x = body.x;
        for (column, text) in columns.iter().zip(&cells.texts) {
            let place = Rect {
                x,
                width: column.width,
                ..line
            }
            .intersection(line);
            let text = Line::styled(fit(text, place.width.into()), style(column));
            f.render_widget(if column.right { text.right_aligned() } else { text }, place);
            x = x.saturating_add(column.width + GAP);
        }
    }
}

/// The heading and border of a list; returns what is left inside.
fn framed(f: &mut Frame, app: &App, colors: &Colors, pane: Pane, area: Rect) -> Rect {
    let style = app.settings.pane(pane);
    let heading = if app.focus == pane { colors.accent } else { colors.text };
    let (count, left) = counts(app, pane);
    let mut label = vec![Span::styled(style.title.clone(), bold(heading))];
    if !count.is_empty() {
        label.push(Span::styled(format!(" {count}"), colors.quiet));
    }
    let below = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    }
    .intersection(area);
    let set = match style.frame.unwrap_or(app.settings.frame) {
        Border::None => {
            f.render_widget(Line::from(label), row(area, 0));
            f.render_widget(Line::styled(left, colors.quiet).right_aligned(), row(area, 0));
            return below;
        }
        Border::Rule => {
            label.push(Span::raw(" "));
            let left = if left.is_empty() { left } else { format!(" {left}") };
            let used: usize = label.iter().map(Span::width).sum::<usize>() + width(&left);
            let rest = usize::from(area.width).saturating_sub(used);
            label.push(Span::styled("─".repeat(rest), colors.line));
            label.push(Span::styled(left, colors.quiet));
            f.render_widget(Line::from(label), row(area, 0));
            return below;
        }
        Border::Line => border::PLAIN,
        Border::Rounded => border::ROUNDED,
        Border::Heavy => border::THICK,
        Border::Double => border::DOUBLE,
    };
    label.insert(0, Span::raw(" "));
    label.push(Span::raw(" "));
    let edge = if app.focus == pane { colors.accent } else { colors.line };
    let left = if left.is_empty() { left } else { format!(" {left} ") };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_set(set)
        .border_style(edge)
        .title(Line::from(label))
        .title(Line::styled(left, colors.quiet).right_aligned());
    let inner = block.inner(area).inner(Margin::new(1, 0));
    f.render_widget(block, area);
    inner
}

/// How many there are, and for the queue how long it goes on.
fn counts(app: &App, pane: Pane) -> (String, String) {
    let some = |count: usize| if count > 0 { count.to_string() } else { String::new() };
    let count = match pane {
        Pane::Artists => some(app.browser.artist_count()),
        Pane::Albums => some(app.browser.album_count()),
        Pane::Songs if !app.browser.search().is_empty() => {
            format!("{} of {}", app.browser.song_rows(), app.browser.songs_here())
        }
        Pane::Songs => some(app.browser.song_rows()),
        Pane::Queue => match app.queue.at() {
            Some(at) if app.playback.is_playing() => {
                let after: f64 = app.queue.songs().skip(at + 1).map(|s| s.secs).sum();
                let left = after + app.playback.length - app.playback.position();
                return (
                    format!("{} of {}", at + 1, app.queue.len()),
                    format!("{} left", rough(left)),
                );
            }
            _ => some(app.queue.len()),
        },
        _ => String::new(),
    };
    (count, String::new())
}

/// The columns of a list and the rows that show.
fn content(app: &App, pane: Pane, room: u16, top: usize, height: usize) -> (Vec<Column>, Vec<Cells>) {
    let plain = |texts: Vec<String>| Cells {
        texts,
        state: State::Plain,
    };
    match pane {
        Pane::Places => {
            let places = app.browser.places();
            let count = places.iter().map(|p| width(&p.songs.to_string())).max().unwrap_or(0) as u16;
            let name = room.saturating_sub(count + GAP);
            let columns = [(name, false), (count, true)].map(|(width, right)| Column {
                width,
                right,
                quiet: right,
            });
            let rows = places.iter().skip(top).take(height);
            (
                columns.into(),
                rows.map(|p| plain(vec![p.label.clone(), p.songs.to_string()]))
                    .collect(),
            )
        }
        Pane::Artists => {
            let name = |i: usize| match app.browser.artist_row(i) {
                Row::All => "All artists".to_string(),
                Row::Of(song) => song.album_artist.clone(),
            };
            let column = Column {
                width: room,
                right: false,
                quiet: false,
            };
            let shown = top..(top + height).min(app.browser.artist_rows());
            (vec![column], shown.map(|i| plain(vec![name(i)])).collect())
        }
        Pane::Albums => {
            let of = |i: usize| match app.browser.album_row(i) {
                Row::All => None,
                Row::Of(song) => Some(song),
            };
            let len = app.browser.album_rows();
            let table = Table::new(app, pane, (0..len).filter_map(of), room);
            let cells = |i: usize| match of(i) {
                Some(song) => table.cells(pane, song),
                None => table.first_words("All albums"),
            };
            let shown = top..(top + height).min(len);
            let rows = shown.map(|i| plain(cells(i))).collect();
            (table.columns(pane), rows)
        }
        Pane::Songs => {
            let table = Table::new(app, pane, app.browser.songs().map(|s| &**s), room);
            let current = app.queue.current();
            let rows = app.browser.songs().skip(top).take(height).map(|song| Cells {
                texts: table.cells(pane, song),
                state: match current {
                    Some(c) if c.path == song.path => State::Playing,
                    _ => State::Plain,
                },
            });
            (table.columns(pane), rows.collect())
        }
        Pane::Queue => {
            let table = Table::new(app, pane, app.queue.songs().map(|s| &**s), room);
            let rows = app.queue.songs().enumerate().skip(top).take(height);
            let rows = rows.map(|(i, song)| Cells {
                texts: table.cells(pane, song),
                state: match app.queue.at() {
                    Some(at) if i < at => State::Past,
                    Some(at) if i == at => State::Playing,
                    _ => State::Plain,
                },
            });
            (table.columns(pane), rows.collect())
        }
        _ => (Vec::new(), Vec::new()),
    }
}

/// The columns of a list of songs, or of albums by one song of each.
struct Table(Vec<(Field, u16)>);

impl Table {
    fn new<'a>(app: &App, pane: Pane, songs: impl Iterator<Item = &'a Song> + Clone, room: u16) -> Self {
        let mut columns = useful(&app.settings.pane(pane).columns, pane, songs.clone());
        if pane == Pane::Songs && !app.browser.search().is_empty() {
            // Every column can be what the search has found.
            columns.clone_from(&app.settings.pane(pane).columns);
            columns.retain(|(field, _)| *field != Field::No);
        }
        let widest = |field: Field| {
            let texts = songs.clone().take(MEASURED).map(|s| width(&cell(field, pane, s)));
            match field {
                // Cutting a number would change what it says, so these count in full.
                Field::Time => width(&clock(songs.clone().map(|s| s.secs).fold(0.0, f64::max))),
                Field::No => width(&songs.clone().map(|s| s.no).max().unwrap_or(0).to_string()),
                _ => texts.max().unwrap_or(0),
            }
        };
        let (mut fields, mut sizes): (Vec<Field>, Vec<Constraint>) = columns.into_iter().unzip();
        let mut needs: Vec<u16> = fields.iter().map(|field| widest(*field) as u16).collect();
        loop {
            let widths = share_out(&sizes, &needs, room);
            // A column too narrow to read makes room for the others, and the
            // year goes before it: it says little without the artist.
            let year = || fields.iter().position(|f| *f == Field::Year);
            let useless = |i: &usize| fields[*i] != name(pane) && widths[*i] < needs[*i].min(NARROW);
            match (0..fields.len()).rev().find(useless).map(|i| year().unwrap_or(i)) {
                Some(i) => {
                    fields.remove(i);
                    sizes.remove(i);
                    needs.remove(i);
                }
                None => return Table(fields.into_iter().zip(widths).collect()),
            }
        }
    }

    fn cells(&self, pane: Pane, song: &Song) -> Vec<String> {
        self.0.iter().map(|(field, _)| cell(*field, pane, song)).collect()
    }

    /// A row with words in the first column that holds any.
    fn first_words(&self, words: &str) -> Vec<String> {
        let first = self.0.iter().position(|(field, _)| !field.is_number()).unwrap_or(0);
        let text = |i| if i == first { words.to_string() } else { String::new() };
        (0..self.0.len()).map(text).collect()
    }

    fn columns(&self, pane: Pane) -> Vec<Column> {
        let column = |(field, width): &(Field, u16)| Column {
            width: *width,
            right: field.is_number(),
            quiet: *field != name(pane),
        };
        self.0.iter().map(column).collect()
    }
}

/// The column a list is read by.
fn name(pane: Pane) -> Field {
    match pane {
        Pane::Albums => Field::Album,
        _ => Field::Title,
    }
}

fn cell(field: Field, pane: Pane, song: &Song) -> String {
    match field {
        Field::No if song.no == 0 => String::new(),
        Field::No => song.no.to_string(),
        Field::Title => song.title.clone(),
        Field::Artist if pane == Pane::Albums => song.album_artist.clone(),
        Field::Artist => song.artist.clone(),
        Field::Album => song.album.clone(),
        Field::Year => year(song),
        Field::Time if song.secs > 0.0 => clock(song.secs),
        Field::Time => String::new(),
    }
}

/// Columns that would say the same on every row step aside, and numbers that
/// start over with every album show only inside one.
fn useful<'a>(
    columns: &[(Field, Constraint)],
    pane: Pane,
    songs: impl Iterator<Item = &'a Song> + Clone,
) -> Vec<(Field, Constraint)> {
    let same = |field: Field| {
        let mut rest = songs.clone();
        let first = rest.next().map(|s| cell(field, pane, s));
        rest.all(|s| Some(cell(field, pane, s)) == first)
    };
    let several = songs.clone().nth(1).is_some();
    let shows = |field: Field| match field {
        Field::No => same(Field::Album),
        Field::Artist | Field::Year => !several || !same(field),
        Field::Album => pane == Pane::Albums || !several || !same(field),
        Field::Title | Field::Time => true,
    };
    columns.iter().copied().filter(|(field, _)| shows(*field)).collect()
}

/// Widths for columns that ask for `sizes` and need `needs` to show everything.
/// A column that needs less than its share leaves the rest to the others.
fn share_out(sizes: &[Constraint], needs: &[u16], room: u16) -> Vec<u16> {
    let gaps = GAP * (sizes.len().max(1) - 1) as u16;
    let mut left = room.saturating_sub(gaps);
    let mut widths = vec![0; sizes.len()];
    let mut open = Vec::new();
    for (i, size) in sizes.iter().enumerate() {
        match size {
            Constraint::Fill(share) => open.push((i, u32::from(*share))),
            Constraint::Percentage(percent) => widths[i] = (u32::from(room) * u32::from(*percent) / 100) as u16,
            Constraint::Length(length) => widths[i] = needs[i].max(*length),
            _ => {}
        }
        left = left.saturating_sub(widths[i]);
    }
    loop {
        let shared = left;
        let total: u32 = open.iter().map(|(_, share)| share).sum();
        let of = |share: u32| (u32::from(shared) * share / total.max(1)) as u16;
        let (modest, wanting): (Vec<_>, Vec<_>) = open.iter().partition(|(i, share)| needs[*i] <= of(*share));
        if modest.is_empty() || wanting.is_empty() {
            // Texts stay close, so the eye can follow a row. What is left over
            // goes behind the last, so the numbers reach the edge.
            for (i, share) in &open {
                widths[*i] = of(*share).min(needs[*i].saturating_add(LOOSE));
                left -= widths[*i];
            }
            if let Some((last, _)) = open.last() {
                widths[*last] += left;
            }
            return widths;
        }
        for (i, _) in modest {
            widths[i] = needs[i];
            left -= needs[i];
        }
        open = wanting;
    }
}

/// What an empty list says.
fn empty(f: &mut Frame, app: &App, colors: &Colors, pane: Pane, area: Rect) {
    let search = app.browser.search();
    let text = match pane {
        Pane::Songs if !search.is_empty() => format!("Nothing matches {search}"),
        Pane::Songs if app.reading.is_empty() => no_songs(app),
        Pane::Queue => "Empty".to_string(),
        _ => return,
    };
    f.render_widget(Line::styled(text, colors.text), row(area, 0));
}

/// What stands in place of the lists while there is no song at all.
pub fn nothing(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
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
    fn spare_width_goes_where_text_is_cut() {
        let sizes = [
            Constraint::Length(3),
            Constraint::Fill(3),
            Constraint::Fill(2),
            Constraint::Fill(2),
        ];
        // Room for all: by share. A long title: what the others leave over.
        assert_eq!(share_out(&sizes, &[2, 25, 15, 15], 79), [3, 30, 20, 20]);
        // More than anybody needs: the texts stay together.
        assert_eq!(share_out(&sizes, &[2, 25, 15, 15], 300), [3, 33, 23, 235]);
        assert_eq!(share_out(&sizes, &[2, 60, 10, 12], 79), [3, 48, 10, 12]);
        // Nothing fits: by share again, and never more than there is.
        assert_eq!(share_out(&sizes, &[2, 90, 90, 90], 79), [3, 30, 20, 20]);
        assert_eq!(share_out(&sizes, &[7, 90, 90, 90], 5), [7, 0, 0, 0]);
    }
}
