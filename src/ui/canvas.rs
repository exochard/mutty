//! What the panes draw with: text that keeps to its room, headings, large
//! letters, sleeves, and the line that shows songs by their length.

use image::RgbaImage;
use ratatui::Frame;
use ratatui::layout::{Margin, Position, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::lines::Lines;
use super::{Colors, blend, letters};
use crate::app::Hit;
use crate::config::Field;
use crate::cover::Tint;
use crate::dots;
use crate::gallery::{Cut, Gallery, Want};
use crate::layout::{Placed, Spot};
use crate::library::Song;
use crate::text::{fit, width};

/// Cells from a line between panes to the text beside it.
pub const PAD: u16 = 2;

/// What a line between panes says, from both of its ends.
pub struct Heading {
    pub at: Cells,
    pub y: u16,
    pub left: Line<'static>,
    pub right: Line<'static>,
}

/// Rows are counted from the top of the window and can lie above or below what
/// shows, so a list can be drawn as if there were room for all of it.
pub struct Canvas<'a, 'f> {
    pub f: &'a mut Frame<'f>,
    pub gallery: &'a Gallery,
    /// How many dots a cell is made of, and how many pixels wide and high it is.
    pub dots: [u32; 2],
    pub shape: Size,
    /// What is on screen of the records, the most important first.
    pub wants: &'a mut Vec<Want>,
    /// Where sleeves are.
    pub sleeves: &'a mut Vec<Rect>,
    pub hits: &'a mut Vec<(Rect, Hit)>,
    /// The row under the cursor, and where the name in it begins.
    pub row: &'a mut Option<(Rect, u16)>,
    pub lines: &'a mut Lines,
    pub headings: &'a mut Vec<Heading>,
    /// There are lines around the pane that is drawn.
    pub is_framed: bool,
    pub colors: Colors,
    /// Nothing is drawn outside of it.
    pub clip: Rect,
}

/// Some cells of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cells {
    pub x: u16,
    pub width: u16,
}

impl Cells {
    pub fn of(area: Rect) -> Self {
        Cells {
            x: area.x,
            width: area.width,
        }
    }

    pub fn end(self) -> u16 {
        self.x + self.width
    }

    /// Where large letters begin for their first dot to stand at the edge.
    pub fn flush(self, text: &str, size: u16) -> Self {
        let free = letters::bearings(text, size)[0];
        Cells {
            x: self.x.saturating_sub(free),
            ..self
        }
    }

    /// What is left without some at the start and at the end.
    pub fn within(self, left: u16, right: u16) -> Self {
        let left = left.min(self.width);
        Cells {
            x: self.x + left,
            width: (self.width - left).saturating_sub(right),
        }
    }
}

/// A song on a line, or a part of one.
pub struct Stretch {
    pub secs: f64,
    pub color: Color,
    /// How much of it is lit, and in which colour.
    pub lit: Option<(f64, Color)>,
}

impl Canvas<'_, '_> {
    /// Say what a pane is in the line above it, or without one in its first row.
    /// Tells what is left of its area.
    pub fn heading(&mut self, area: Rect, left: Vec<Span<'static>>, right: Vec<Span<'static>>) -> Rect {
        let (y, left_over) = match self.is_framed {
            true => (area.y.saturating_sub(1), area),
            false => (area.y, below(area, 2)),
        };
        self.head(area, y, left, right);
        left_over
    }

    /// Draw the lines between the panes, brighter around one of them, and what
    /// they say.
    pub fn frame(&mut self, around: Option<Rect>) {
        let buffer = self.f.buffer_mut();
        self.lines.draw(buffer, None, self.colors.frame());
        if let Some(area) = around {
            let color = blend(self.colors.ground(), self.colors.accent(self.colors.now), 0.55);
            self.lines.draw(buffer, Some(area), color);
        }
        for heading in std::mem::take(self.headings) {
            let ending = heading.right.width() as u16;
            let y = heading.y.into();
            self.line(heading.at.within(0, ending), y, heading.left);
            self.line(
                heading.at.within(heading.at.width.saturating_sub(ending), 0),
                y,
                heading.right,
            );
        }
    }

    fn head(&mut self, area: Rect, y: u16, left: Vec<Span<'static>>, right: Vec<Span<'static>>) {
        // Both ends keep a free cell between them and the line.
        let spaced = |spans: Vec<Span<'static>>| {
            let line = Line::from(spans);
            match line.width() {
                0 => line,
                _ => Line::from_iter([" ".into()].into_iter().chain(line).chain([" ".into()])),
            }
        };
        let (left, right) = (spaced(left), spaced(right));
        self.headings.push(Heading {
            at: Cells::of(area).within(PAD - 1, PAD - 1),
            y,
            left,
            right,
        });
    }

    /// A line through a pane that says what comes below it.
    pub fn rule(&mut self, area: Rect, y: i32, left: Vec<Span<'static>>, right: Vec<Span<'static>>) {
        // In the last row there would be nothing below it.
        if (i32::from(self.clip.y)..i32::from(self.clip.bottom()) - 1).contains(&y) {
            self.lines.across(area, y as u16, self.is_framed);
            self.head(area, y as u16, left, right);
        }
    }

    /// The part of an area that shows.
    fn seen(&self, at: Cells, y: i32, height: u16) -> Rect {
        let (first, last) = (i32::from(self.clip.y), i32::from(self.clip.bottom()));
        let top = y.clamp(first, last);
        let bottom = (y + i32::from(height)).clamp(first, last);
        let area = Rect::new(at.x, top as u16, at.width, (bottom - top) as u16);
        area.intersection(self.clip).intersection(self.f.area())
    }

    pub fn text(&mut self, at: Cells, y: i32, text: &str, style: impl Into<Style>) {
        self.line(at, y, Line::from(Span::styled(fit(text, at.width.into()), style)));
    }

    /// Styled word by word: the style of a line would reach over its whole row,
    /// and over what is painted there.
    pub fn line(&mut self, at: Cells, y: i32, line: Line) {
        let place = self.seen(at, y, 1);
        self.f.render_widget(line, place);
    }

    /// Against the right edge. Numbers are never cut, so one that is too long
    /// reaches out to the left.
    pub fn at_right(&mut self, at: Cells, y: i32, text: &str, style: impl Into<Style>) {
        let wide = (width(text) as u16).min(at.end() - self.clip.x.min(at.x));
        let place = Cells {
            x: at.end() - wide,
            width: wide,
        };
        self.text(place, y, text, style);
    }

    /// A fact about a song in its column: numbers end together, names begin so.
    pub fn told(&mut self, at: Cells, y: i32, field: Field, text: &str, style: impl Into<Style>) {
        match field.is_number() {
            true => self.at_right(at, y, text, style),
            false => self.text(at, y, text, style),
        }
    }

    /// A ground for what is drawn after it.
    pub fn fill(&mut self, at: Cells, y: i32, height: u16, style: impl Into<Style>) {
        let place = self.seen(at, y, height);
        let buffer = self.f.buffer_mut();
        for place in place.positions() {
            buffer[place].set_char(' ');
        }
        buffer.set_style(place, style);
    }

    /// A click there means this.
    pub fn hit(&mut self, at: Cells, y: i32, height: u16, hit: Hit) {
        let place = self.seen(at, y, height);
        if !place.is_empty() {
            self.hits.push((place, hit));
        }
    }

    /// The row that the keys act on, with a name that begins there.
    pub fn cursor(&mut self, at: Cells, y: i32, height: u16, name: u16) {
        let cursor = self.colors.cursor();
        self.fill(at, y, height, cursor);
        *self.row = Some((self.seen(at, y, height), name));
    }

    /// Letters in one of the sizes there are.
    pub fn large(&mut self, at: Cells, y: i32, text: &str, size: u16, style: impl Into<Style>) {
        let style = style.into();
        if size == 1 {
            return self.text(at, y, text, style);
        }
        // They are as bold as they are drawn.
        let style = style.remove_modifier(Modifier::BOLD);
        let mut x = at.x;
        for letter in text.chars() {
            let place = Cells { x, width: size };
            x += size;
            let Some(letter) = letters::letter(letter) else {
                continue;
            };
            for seen in self.seen(place, y, size).positions() {
                let on = letters::dots(&letter, size, seen.x - place.x, (i32::from(seen.y) - y) as u16);
                if on != 0 {
                    let cell = &mut self.f.buffer_mut()[seen];
                    cell.set_char(dots::character(on)).set_style(style);
                }
            }
        }
    }

    /// The same as large as they fit, but in any size they stand on the line of the
    /// largest. They begin with their first dot.
    pub fn standing(&mut self, at: Cells, y: i32, text: &str, size: u16, style: impl Into<Style>) {
        let own = self.size_of(text, size, at.width);
        let y = y + i32::from(size - letters::below(size)) - i32::from(own - letters::below(own));
        self.large(at.flush(text, own), y, text, own, style);
    }

    /// The largest size up to `size` in which there is room for a text.
    pub fn size_of(&self, text: &str, size: u16, room: u16) -> u16 {
        letters::largest(text, size, room, self.dots)
    }

    /// The lists stand back by half with the lines around them, except for what
    /// took the place of one, and for one row. There the cursor only rests.
    pub fn step_back(&mut self, placed: &Placed, page: Option<Rect>, but: Option<Rect>) {
        let half = |color| blend(color, Color::Rgb(0, 0, 0), 0.5);
        let lists: Vec<Rect> = placed.lists().map(Spot::with_lines).collect();
        let is_theirs = |place: &Position| {
            !page.is_some_and(|page| page.contains(*place)) && lists.iter().any(|area| area.contains(*place))
        };
        let sleeves = std::mem::take(self.sleeves);
        let ground = self.colors.ground();
        let (cursor, resting) = (self.colors.cursor(), self.colors.resting());
        let window = self.f.area();
        let buffer = self.f.buffer_mut();
        for place in window.positions().filter(is_theirs) {
            let is_kept = but.is_some_and(|row| row.contains(place));
            let cell = &mut buffer[place];
            if sleeves.iter().any(|sleeve| sleeve.contains(place)) {
                if !is_kept {
                    (cell.fg, cell.bg) = (half(cell.fg), half(cell.bg));
                }
                continue;
            }
            if cursor.bg == Some(cell.bg) || cell.modifier.contains(Modifier::REVERSED) {
                let text = if is_kept { self.colors.bright } else { self.colors.text };
                cell.set_style(resting.fg(text).remove_modifier(Modifier::REVERSED));
            }
            if is_kept {
                continue;
            }
            let below = if cell.bg == Color::Reset { ground } else { cell.bg };
            match (cell.fg, below) {
                (Color::Rgb(..), Color::Rgb(..)) => cell.fg = blend(cell.fg, below, 0.5),
                _ => cell.modifier.insert(Modifier::DIM),
            }
        }
    }

    /// A box over the rest, with a line around it.
    /// Tells what is inside of it.
    pub fn open_box(&mut self, area: Rect, title: &str) -> Rect {
        let window = self.f.area();
        let area = area.intersection(window);
        let line = self.colors.frame();
        let look = Style::new().fg(self.colors.text).bg(self.colors.panel());
        let buffer = self.f.buffer_mut();
        for place in area.positions() {
            buffer[place].reset();
        }
        buffer.set_style(area, look);
        let inner = area.inner(Margin::new(1, 1));
        if !inner.is_empty() {
            let mut lines = Lines::new(window);
            lines.around(inner);
            lines.draw(buffer, None, line);
        }
        if !title.is_empty() {
            let place = Cells::of(inner).within(PAD - 1, PAD - 1);
            self.text(place, area.y.into(), &format!(" {title} "), self.colors.quiet);
        }
        self.hits.retain(|(place, _)| !place.intersects(area));
        inner
    }

    /// The same in a pane with lines around it, which it shares, from a column to
    /// the right end. Tells what is inside of each of its parts, side by side.
    pub fn open_band(&mut self, pane: Rect, x: u16, (y, height): (u16, u16), parts: u16) -> Vec<Rect> {
        let room = pane.outer(Margin::new(1, 1));
        // At the left edge its line is that of the pane.
        let x = if x <= pane.x + 1 { room.x } else { x };
        let area = Rect::new(x, y, room.right() - x, height).intersection(room);
        let inner = area.inner(Margin::new(1, 1));
        let line = self.colors.frame();
        let buffer = self.f.buffer_mut();
        for place in inner.positions() {
            buffer[place].reset();
        }
        buffer.set_style(inner, Style::new().fg(self.colors.text).bg(self.colors.panel()));
        self.lines.clear(inner);
        let parts = parts.max(1);
        let each = (inner.width + 1) / parts;
        let part = |i: u16| {
            let x = inner.x + i * each;
            let width = if i + 1 == parts { inner.right() - x } else { each - 1 };
            Rect { x, width, ..inner }
        };
        let parts: Vec<Rect> = (0..parts).map(part).filter(|part| !part.is_empty()).collect();
        for part in &parts {
            self.lines.around(*part);
        }
        for part in &parts {
            self.lines.draw(buffer, Some(*part), line);
        }
        self.hits.retain(|(place, _)| !place.intersects(area));
        parts
    }

    /// The colour of a song's record. Until its cover has been read it is lamp
    /// light.
    pub fn accent(&mut self, song: &Song) -> Color {
        let want = Want::tint(song);
        let tint = self.gallery.tint(&want.record);
        self.wants.push(want);
        self.colors.accent(tint.unwrap_or(Tint::LAMP))
    }

    /// How many cells a sleeve of so many rows is wide.
    pub fn sleeve_width(&self, rows: u16) -> u16 {
        let [width, height] = [self.shape.width.max(1), self.shape.height].map(u32::from);
        ((u32::from(rows) * height + width / 2) / width) as u16
    }

    /// The sleeve of a song's record, cut where the area it stands in ends.
    pub fn sleeve(&mut self, song: &Song, x: u16, y: i32, rows: u16, is_far: bool) {
        let width = self.sleeve_width(rows);
        self.cover(song, (Cells { x, width }, y, rows), is_far);
    }

    fn cover(&mut self, song: &Song, place: (Cells, i32, u16), is_far: bool) {
        let Some(cut) = self.cut(place, is_far) else { return };
        let want = Want {
            cut: Some(cut),
            ..Want::tint(song)
        };
        let picture = self.gallery.picture(&want.record, &cut);
        self.wants.push(want);
        self.paint(picture.as_deref(), place);
    }

    /// The cover that a song carries itself, in as many cells as there are. That
    /// of its record stands in for it while it is read and where it has none.
    pub fn own_cover(&mut self, song: &Song, place: (Cells, i32, u16)) -> Option<Cut> {
        let cut = self.cut(place, false)?;
        let own = Want {
            cut: Some(cut),
            ..Want::own(song)
        };
        let is_bare = self.gallery.is_bare(song);
        let picture = self.gallery.picture(&own.record, &cut).filter(|_| !is_bare);
        match picture {
            None if is_bare => self.cover(song, place, false),
            None => {
                self.wants.push(own);
                self.cover(song, place, false);
            }
            Some(picture) => {
                self.wants.push(own);
                self.paint(Some(&picture), place);
            }
        }
        Some(cut)
    }

    /// How a cover is painted for some cells, if any of them shows.
    fn cut(&self, (at, y, rows): (Cells, i32, u16), is_far: bool) -> Option<Cut> {
        let [across, down] = self.dots;
        (!self.seen(at, y, rows).is_empty()).then_some(Cut {
            size: [u32::from(at.width) * across, u32::from(rows) * down],
            cell: self.dots,
            is_far,
        })
    }

    fn paint(&mut self, picture: Option<&RgbaImage>, (at, y, rows): (Cells, i32, u16)) {
        let seen = self.seen(at, y, rows);
        if seen.is_empty() {
            return;
        }
        let [across, down] = self.dots;
        let Some(picture) = picture else {
            // An empty place for it, no brighter than what comes.
            let ground = Style::new().bg(self.colors.sheet());
            return self.f.buffer_mut().set_style(seen, ground);
        };
        for place in seen.positions() {
            let left = u32::from(place.x - at.x) * across;
            let top = (i32::from(place.y) - y) as u32 * down;
            let cell = &mut self.f.buffer_mut()[place];
            let dot = |x: u32, y: u32| color(picture, left + x, top + y);
            // The last dot lies in the ground, so an even cell is all ground.
            let ground = dot(across - 1, down - 1);
            let on = dots::which(self.dots, |x, y| dot(x, y) != ground);
            cell.set_char(dots::character(on)).set_bg(ground);
            if on != 0 {
                let first = on.trailing_zeros();
                let [x, y] = [
                    first % dots::ACROSS * across / dots::ACROSS,
                    first / dots::ACROSS * down / dots::DOWN,
                ];
                cell.set_fg(dot(x, y));
            }
        }
        self.sleeves.push(seen);
    }

    /// Songs side by side, each as long as it lasts, with a cell between them
    /// where there is room.
    pub fn stretches(&mut self, at: Cells, y: i32, stroke: char, songs: &[Stretch]) {
        let place = self.seen(at, y, 1);
        if place.is_empty() || songs.is_empty() {
            return;
        }
        let (ends, gap) = ends(songs.iter().map(|s| s.secs), at.width);
        let mut from = 0;
        for (song, to) in songs.iter().zip(ends) {
            let shown = if to < at.width { to.saturating_sub(gap) } else { to };
            for i in from..shown {
                let share = f64::from(i - from) / f64::from(to - from);
                let color = match song.lit {
                    Some((lit, color)) if share < lit => color,
                    _ => song.color,
                };
                if let Some(cell) = self.f.buffer_mut().cell_mut((at.x + i, place.y)) {
                    cell.set_char(stroke).set_fg(color);
                }
            }
            from = to;
        }
    }
}

/// What is left of an area without so many rows at its top.
pub fn below(area: Rect, rows: u16) -> Rect {
    let rows = rows.min(area.height);
    Rect {
        y: area.y + rows,
        height: area.height - rows,
        ..area
    }
}

fn color(picture: &RgbaImage, x: u32, y: u32) -> Color {
    match picture.get_pixel_checked(x, y) {
        Some(pixel) => Color::Rgb(pixel.0[0], pixel.0[1], pixel.0[2]),
        None => Color::Reset,
    }
}

/// Where each of some lengths ends on a line of `room` cells, and the cells
/// between them. Each has at least a cell to itself, as long as there are enough.
fn ends(secs: impl ExactSizeIterator<Item = f64> + Clone, room: u16) -> (Vec<u16>, u16) {
    let count = secs.len();
    let all: f64 = secs.clone().sum();
    let gap = u16::from(usize::from(room) * 2 >= count * 5);
    let least = if count <= room.into() { 1 + gap } else { 0 };
    let (mut time, mut end) = (0.0, 0u16);
    let ends = secs.enumerate().map(|(i, secs)| {
        time += if all > 0.0 { secs / all } else { 1.0 / count as f64 };
        let to = (time * f64::from(room)).round() as u16;
        // Those that follow need their cells too.
        let left = (count - 1 - i).min(room.into()) as u16 * least;
        end = to.max(end + least).min(room.saturating_sub(left)).max(end);
        end
    });
    (ends.collect(), gap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn songs_on_a_line_are_as_long_as_they_last() {
        let ends = |secs: &[f64], room| ends(secs.iter().copied(), room);
        assert_eq!(ends(&[60.0, 180.0], 40), (vec![10, 40], 1));
        // One that is hardly there still shows, wherever it stands.
        assert_eq!(ends(&[1.0, 999.0, 1.0], 40), (vec![2, 38, 40], 1));
        // More songs than cells share them.
        let (many, gap) = ends(&[1.0; 100], 10);
        assert_eq!((many.len(), many[99], gap), (100, 10, 0));
        // Nothing has been read of them yet.
        assert_eq!(ends(&[0.0; 4], 40), (vec![10, 20, 30, 40], 1));
        assert_eq!(ends(&[5.0; 3], 0), (vec![0; 3], 0));
    }
}
