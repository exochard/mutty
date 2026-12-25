//! What the panes draw with: text that keeps to its room, large letters,
//! sleeves, and the line that shows songs by their length.

use std::num::NonZeroU16;
use std::sync::Arc;

use image::RgbaImage;
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::{Colors, blend};
use crate::app::Hit;
use crate::config::Field;
use crate::cover::Tint;
use crate::gallery::{Cut, Gallery, Want};
use crate::library::Song;
use crate::pictures::{Layer, Part, Pictures};
use crate::text::{fit, letters, width};

/// How kitty is told to write large.
const LARGE: &str = "\x1b]66;s=";

/// Rows are counted from the top of the window and can lie above or below what
/// shows, so a list can be drawn as if there were room for all of it.
pub struct Canvas<'a, 'f> {
    pub f: &'a mut Frame<'f>,
    pub pictures: &'a mut Pictures,
    pub gallery: &'a Gallery,
    /// What is on screen of the records, the most important first.
    pub wants: &'a mut Vec<Want>,
    pub hits: &'a mut Vec<(Rect, Hit)>,
    /// The row under the cursor, and where the name in it begins.
    pub row: &'a mut Option<(Rect, u16)>,
    pub colors: Colors,
    pub large_text: bool,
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

    /// Letters as large as they fit, and how large that is. In the smallest of
    /// the large sizes they are cut.
    pub fn large(&mut self, at: Cells, y: i32, text: &str, size: u16, style: impl Into<Style>) -> u16 {
        let style = style.into();
        let size = self.size_of(text, size, at.width);
        if size == 1 {
            self.text(at, y, text, style);
            return 1;
        }
        let mut x = at.x;
        for letter in letters(&fit(text, (at.width / size).into())) {
            let Some(wide) = NonZeroU16::new(width(letter) as u16 * size) else {
                continue;
            };
            let place = Cells { x, width: wide.get() };
            x += wide.get();
            let covered = self.seen(place, y, size);
            // Half a letter cannot be drawn.
            if (covered.width, covered.height) != (wide.get(), size) {
                continue;
            }
            let buffer = self.f.buffer_mut();
            // One order writes all of these cells, so none is written itself.
            for place in covered.positions() {
                buffer[place].set_diff_option(CellDiffOption::Skip);
            }
            buffer[covered.as_position()]
                .set_symbol(&format!("{LARGE}{size};{letter}\x1b\\"))
                .set_style(style)
                .set_diff_option(CellDiffOption::ForcedWidth(wide));
        }
        size
    }

    /// The largest size up to `size` in which a text fits, or the smallest.
    pub fn size_of(&self, text: &str, size: u16, room: u16) -> u16 {
        let size = if self.large_text { size } else { 1 };
        let least = size.min(2);
        let fits = |size: &u16| width(text) * usize::from(*size) <= room.into();
        (least..=size).rev().find(fits).unwrap_or(least)
    }

    /// Everything in these areas stands back by half, except for one row. Without
    /// that, the cursor only rests where it is.
    pub fn step_back(&mut self, areas: impl Iterator<Item = Rect>, but: Option<Rect>) {
        self.pictures.dim_sleeves(self.f.buffer_mut());
        let ground = self.colors.ground();
        let (cursor, resting) = (self.colors.cursor(), self.colors.resting());
        let window = self.f.area();
        let buffer = self.f.buffer_mut();
        for place in areas.flat_map(|area| area.intersection(window).positions()) {
            let is_kept = but.is_some_and(|row| row.contains(place));
            let cell = &mut buffer[place];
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

    /// Make room for something that lies over the rest. A large letter is there
    /// as a whole or not at all.
    pub fn clear(&mut self, area: Rect, style: Style) {
        let window = self.f.area();
        let area = area.intersection(window);
        if style.bg.is_none_or(|ground| ground == Color::Reset) {
            self.pictures.uncover(area);
        }
        let buffer = self.f.buffer_mut();
        for place in window.positions() {
            let cell = &buffer[place];
            let (Some(rest), CellDiffOption::ForcedWidth(wide)) = (cell.symbol().strip_prefix(LARGE), cell.diff_option)
            else {
                continue;
            };
            let size = rest.split(';').next().and_then(|size| size.parse().ok()).unwrap_or(1);
            let letter = Rect::new(place.x, place.y, wide.get(), size).intersection(window);
            if letter.intersects(area) {
                let ground = cell.bg;
                for place in letter.positions() {
                    buffer[place].reset();
                    buffer[place].set_bg(ground);
                }
            }
        }
        for place in area.positions() {
            buffer[place].reset();
        }
        buffer.set_style(area, style);
        self.hits.retain(|(place, _)| !place.intersects(area));
    }

    /// The colour of a song's record. Until its cover has been read it is lamp
    /// light.
    pub fn accent(&mut self, song: &Song) -> Color {
        let record = song.record();
        let tint = self.gallery.tint(&record);
        if tint.is_none() {
            self.wants.push(Want {
                record,
                song: song.path.clone(),
                cut: None,
            });
        }
        self.colors.accent(tint.unwrap_or(Tint::LAMP))
    }

    /// Pixels of so many rows.
    fn side(&self, rows: u16) -> u32 {
        u32::from(rows) * u32::from(self.pictures.cell().height)
    }

    /// How many cells a sleeve of so many rows is wide.
    pub fn sleeve_width(&self, rows: u16) -> u16 {
        self.side(rows).div_ceil(u32::from(self.pictures.cell().width.max(1))) as u16
    }

    /// The sleeve of a song's record, cut where the area it stands in ends.
    pub fn sleeve(&mut self, song: &Song, x: u16, y: i32, rows: u16, far: bool) {
        let width = self.sleeve_width(rows);
        let seen = self.seen(Cells { x, width }, y, rows);
        if seen.is_empty() {
            return;
        }
        // As wide as its cells, or what lies below would show beside it. Its rows
        // are not quite as high, and a small one would lose too much there.
        let (high, wide) = (
            self.side(rows),
            u32::from(width) * u32::from(self.pictures.cell().width),
        );
        let side = if (wide - high) * 20 <= high { wide } else { high };
        let cut = Cut::Sleeve(side, far);
        let record = song.record();
        let picture = self.gallery.picture(&record, &cut);
        self.wants.push(Want {
            record,
            song: song.path.clone(),
            cut: Some(cut),
        });
        let Some(picture) = picture else {
            // An empty place for it, no brighter than what comes.
            let ground = Style::new().bg(self.colors.sheet());
            return self.f.buffer_mut().set_style(seen, ground);
        };
        let part = Part {
            y: (side - high) / 2 + self.side((i32::from(seen.y) - y) as u16),
            width: side,
            height: self.side(seen.height),
            ..Part::default()
        };
        self.lay(&picture, (seen.x, seen.y), part, Layer::Sleeve);
    }

    pub fn lay(&mut self, picture: &Arc<RgbaImage>, at: (u16, u16), part: Part, layer: Layer) {
        self.pictures.lay(self.f.buffer_mut(), picture, at, part, layer);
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
