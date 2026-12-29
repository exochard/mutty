//! The lines between the panes. Where two of them meet they are joined.

use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier};

const UP: u8 = 1;
const DOWN: u8 = 2;
const LEFT: u8 = 4;
const RIGHT: u8 = 8;

/// By the ways that lead away from a cell.
const JOINTS: [char; 16] = [
    ' ', '│', '│', '│', '─', '┘', '┐', '┤', '─', '└', '┌', '├', '─', '┴', '┬', '┼',
];

/// Which ways the lines lead from every cell of the window.
pub struct Lines {
    window: Rect,
    ways: Vec<u8>,
}

impl Lines {
    pub fn new(window: Rect) -> Self {
        Lines {
            window,
            ways: vec![0; usize::from(window.width) * usize::from(window.height)],
        }
    }

    fn at(&mut self, x: u16, y: u16) -> Option<&mut u8> {
        let is_there = self.window.contains((x, y).into());
        let place = usize::from(y.saturating_sub(self.window.y)) * usize::from(self.window.width);
        let place = place + usize::from(x.saturating_sub(self.window.x));
        is_there.then(|| &mut self.ways[place])
    }

    fn join(&mut self, (x, y): (u16, u16), ways: u8) {
        if let Some(at) = self.at(x, y) {
            *at |= ways;
        }
    }

    /// Around an area, in the cells next to it.
    pub fn around(&mut self, area: Rect) {
        let (left, right) = (area.x.saturating_sub(1), area.right());
        let (top, bottom) = (area.y.saturating_sub(1), area.bottom());
        for x in area.x..area.right() {
            self.join((x, top), LEFT | RIGHT);
            self.join((x, bottom), LEFT | RIGHT);
        }
        for y in area.y..area.bottom() {
            self.join((left, y), UP | DOWN);
            self.join((right, y), UP | DOWN);
        }
        for (corner, ways) in [
            ((left, top), DOWN | RIGHT),
            ((right, top), DOWN | LEFT),
            ((left, bottom), UP | RIGHT),
            ((right, bottom), UP | LEFT),
        ] {
            self.join(corner, ways);
        }
    }

    /// Through an area from side to side, and into the lines around it.
    pub fn across(&mut self, area: Rect, y: u16, is_framed: bool) {
        for x in area.x..area.right() {
            self.join((x, y), LEFT | RIGHT);
        }
        if is_framed {
            self.join((area.x.saturating_sub(1), y), RIGHT);
            self.join((area.right(), y), LEFT);
        }
    }

    /// Through an area from top to bottom, and into the lines around it.
    pub fn down(&mut self, area: Rect, x: u16, is_framed: bool) {
        for y in area.y..area.bottom() {
            self.join((x, y), UP | DOWN);
        }
        if is_framed {
            self.join((x, area.y.saturating_sub(1)), DOWN);
            self.join((x, area.bottom()), UP);
        }
    }

    /// Take away all that is inside an area, and what leads into it.
    pub fn clear(&mut self, area: Rect) {
        for place in area.positions() {
            if let Some(at) = self.at(place.x, place.y) {
                *at = 0;
            }
        }
        for y in area.y..area.bottom() {
            for (x, way) in [(area.x.wrapping_sub(1), RIGHT), (area.right(), LEFT)] {
                if let Some(at) = self.at(x, y) {
                    *at &= !way;
                }
            }
        }
        for x in area.x..area.right() {
            for (y, way) in [(area.y.wrapping_sub(1), DOWN), (area.bottom(), UP)] {
                if let Some(at) = self.at(x, y) {
                    *at &= !way;
                }
            }
        }
    }

    /// Draw all of them, or those around one area.
    pub fn draw(&mut self, buffer: &mut Buffer, around: Option<Rect>, color: Color) {
        let window = self.window.intersection(buffer.area);
        for place in window.positions() {
            let is_wanted =
                around.is_none_or(|area| area.outer(Margin::new(1, 1)).contains(place) && !area.contains(place));
            let ways = self.at(place.x, place.y).map_or(0, |ways| *ways);
            if ways != 0 && is_wanted {
                let cell = &mut buffer[place];
                cell.set_char(JOINTS[usize::from(ways)]).set_fg(color);
                cell.modifier = Modifier::empty();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_joined_where_they_meet() {
        let window = Rect::new(0, 0, 7, 5);
        let mut lines = Lines::new(window);
        for area in [Rect::new(1, 1, 2, 3), Rect::new(4, 1, 2, 1), Rect::new(4, 3, 2, 1)] {
            lines.around(area);
        }
        let mut buffer = Buffer::empty(window);
        lines.draw(&mut buffer, None, Color::White);
        assert_eq!(
            buffer,
            Buffer::with_lines(["┌──┬──┐", "│  │  │", "│  ├──┤", "│  │  │", "└──┴──┘"])
                .content
                .iter()
                .enumerate()
                .fold(Buffer::empty(window), |mut all, (i, cell)| {
                    let color = if cell.symbol() == " " {
                        Color::Reset
                    } else {
                        Color::White
                    };
                    all.content[i].set_symbol(cell.symbol()).set_fg(color);
                    all
                })
        );
        // Through one of them, up to both of its sides.
        lines.across(Rect::new(1, 1, 2, 3), 2, true);
        lines.draw(&mut buffer, None, Color::White);
        let row: String = (0..7).map(|x| buffer[(x, 2)].symbol()).collect();
        assert_eq!(row, "├──┼──┤");
    }
}
