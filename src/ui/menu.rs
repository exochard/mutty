//! What can be done with the row under the cursor: the song, its record and its
//! artist, each with its own rows. What lies behind steps back.

use ratatui::layout::Rect;
use ratatui::text::Span;

use super::canvas::{Canvas, Cells, PAD};
use super::{bold, stands_in};
use crate::app::{App, Hit, Menu, MenuItem};
use crate::text::{fit_counted, width};

const WIDTH: u16 = 36;
/// Cells of a row from which its parts stand side by side.
const WIDE: u16 = 72;
/// Cells from the edge of the menu to its text, past the line around it.
const SIDE: u16 = PAD + 1;

pub fn draw(c: &mut Canvas, app: &App, window: Rect) {
    let Some(menu) = &app.menu else { return };
    if app.settings.touch.is_on() && window.width < 76 {
        draw_sheet(c, app, menu, window);
        return;
    }
    let mut first = 0;
    let mut sections = Vec::new();
    for section in &menu.sections {
        sections.push((first, section));
        first += section.items.len();
    }

    // Side by side in the list that the row is in.
    let tallest = menu
        .sections
        .iter()
        .map(|section| section.items.len())
        .max()
        .unwrap_or(0) as u16;
    let anchor = Anchor::of(c, app, window);
    let band = anchor
        .band(c, tallest + 4, sections.len() as u16)
        .map(|parts| (parts, 1i32))
        .or_else(|| {
            anchor
                .band(c, tallest + 2, sections.len() as u16)
                .map(|parts| (parts, 0i32))
        });
    if let Some((parts, top_pad)) = band {
        for (part, (first, section)) in parts.into_iter().zip(sections) {
            title(c, part, &section.name, section.kind);
            let labels = section.items.iter().map(|item| width(item.label));
            let keys = labels.max().unwrap_or(0) as u16 + 3;
            for (i, item) in section.items.iter().enumerate() {
                let text = Cells::of(part).within(PAD, PAD);
                let y = i32::from(part.y) + top_pad + i as i32;
                self::item(c, menu, (first + i, item), Cells::of(part), y, 1);
                let look = if first + i == menu.at {
                    c.colors.cursor()
                } else {
                    c.colors.quiet
                };
                c.text(text.within(keys, 0), y, item.key.as_deref().unwrap_or_default(), look);
            }
        }
        return;
    }

    // One below the other.
    let mut rows = Vec::new();
    for (first, section) in sections {
        rows.push(Row::Name(&section.name));
        rows.extend(
            section
                .items
                .iter()
                .enumerate()
                .map(|(i, item)| Row::Item(first + i, item)),
        );
        rows.push(Row::Free);
    }
    // The last of them ends with the box.
    rows.pop();
    let area = anchor.open(c, rows.len() as u16 + 2, menu.pointer);
    let is_at = |row: &Row| matches!(row, Row::Item(i, _) if *i == menu.at);
    let at = rows.iter().position(is_at).unwrap_or(0);
    let top = first_seen(at, rows.len(), area.height);
    let whole = Cells::of(area);
    let text = whole.within(PAD, PAD);
    for (y, row) in (i32::from(area.y)..area.bottom().into()).zip(&rows[top..]) {
        match row {
            Row::Free => {}
            Row::Name(name) => c.text(text, y, name, c.colors.quiet),
            Row::Item(i, item) => {
                self::item(c, menu, (*i, item), whole, y, 1);
                let look = if *i == menu.at {
                    c.colors.cursor()
                } else {
                    c.colors.quiet
                };
                c.at_right(text, y, item.key.as_deref().unwrap_or_default(), look);
            }
        }
    }
}

/// Full-width bottom sheet for touch screens: spacious 2-row action targets
/// anchored cleanly at the bottom edge with tap-outside dismissal above.
fn draw_sheet(c: &mut Canvas, app: &App, menu: &Menu, window: Rect) {
    c.step_back(&app.placed, None, None);
    let mut first = 0;
    let mut rows = Vec::new();
    for section in &menu.sections {
        if !section.name.is_empty() {
            rows.push(Row::Name(&section.name));
        }
        for (i, item) in section.items.iter().enumerate() {
            rows.push(Row::Item(first + i, item));
            rows.push(Row::Free);
        }
        first += section.items.len();
    }
    while matches!(rows.last(), Some(Row::Free)) {
        rows.pop();
    }
    if rows.is_empty() || window.height < 4 {
        return;
    }
    let max_height = ((u32::from(window.height) * 3) / 4)
        .max(8)
        .min(u32::from(window.height.saturating_sub(2))) as u16;
    let box_height = (rows.len() as u16 + 2).min(max_height);
    let y = window.bottom().saturating_sub(box_height + 1).max(window.y);
    let box_area = Rect {
        x: window.x,
        y,
        width: window.width,
        height: box_height,
    };
    let area = c.open_box(box_area, "");
    let is_at = |row: &Row| matches!(row, Row::Item(i, _) if *i == menu.at);
    let at = rows.iter().position(is_at).unwrap_or(0);
    let top = first_seen(at, rows.len(), area.height);
    let whole = Cells::of(area);
    let text = whole.within(PAD, PAD);
    for (y, row) in (i32::from(area.y)..area.bottom().into()).zip(&rows[top..]) {
        match row {
            Row::Free => {}
            Row::Name(name) => c.text(text, y, name, c.colors.quiet),
            Row::Item(i, item) => {
                self::item(c, menu, (*i, item), whole, y, 2);
            }
        }
    }
}

/// Where something opens that belongs to the row under the cursor.
pub struct Anchor {
    window: Rect,
    row: Rect,
    /// Where the name in the row begins.
    name: u16,
    /// The list that the row is in, if there are lines around it.
    pane: Option<Rect>,
    /// Another one with some room.
    other: Option<Rect>,
}

impl Anchor {
    /// The row under the cursor. All the rest steps back behind it.
    pub fn of(c: &mut Canvas, app: &App, window: Rect) -> Self {
        let (row, name) = app
            .row
            .unwrap_or((Rect::new(window.x, window.y, 0, 0), window.x + SIDE));
        c.step_back(&app.placed, None, Some(row));
        let pane = app.placed.lists().find(|spot| spot.pane == app.focus);
        let pane = pane.filter(|spot| spot.is_framed).map(|spot| spot.area);
        Anchor {
            window,
            row,
            name,
            pane,
            other: stands_in(app).filter(|other| pane.is_some_and(|pane| pane != *other)),
        }
    }

    /// Open a band next to it, from line to line of the list, in several parts,
    /// or where that is too low, in the place of another list. None where both
    /// have too little room.
    pub fn band(&self, c: &mut Canvas, high: u16, parts: u16) -> Option<Vec<Rect>> {
        let pane = self.pane.filter(|_| self.row.width >= WIDE)?;
        if let Some(y) = beside(high, self.row, pane) {
            return Some(c.open_band(pane, self.row.x, (y, high), parts));
        }
        let has_room = |other: &Rect| other.width >= WIDE && other.height + 2 >= high;
        let other = self.other.filter(has_room)?;
        Some(c.open_band(other, other.x, (other.y - 1, high), parts))
    }

    /// Open a narrow box below or above it, or where the mouse points.
    pub fn open(&self, c: &mut Canvas, high: u16, pointer: Option<u16>) -> Rect {
        let area = place(high, self.row, pointer.unwrap_or(self.name), self.window);
        // In a narrow list nothing would be left beside it but the ends of names.
        match self.pane.filter(|pane| pane.width < WIDTH * 2) {
            Some(pane) => { c.open_band(pane, pane.x, (area.y, area.height), 1).pop() }.unwrap_or_default(),
            None => c.open_box(area, ""),
        }
    }
}

/// The first row to show of so many. In a low window the one under the cursor
/// stays in sight, with one more below it.
pub fn first_seen(at: usize, rows: usize, height: u16) -> usize {
    let height = usize::from(height);
    (at + 2).saturating_sub(height.max(2)).min(rows.saturating_sub(height))
}

/// What a part is about, in the line above it.
pub fn title(c: &mut Canvas, part: Rect, name: &str, kind: &str) {
    let text = Cells::of(part).within(PAD - 1, PAD - 1);
    let taken = if kind.is_empty() { 2 } else { width(kind) + 4 };
    let name = fit_counted(name, usize::from(text.width).saturating_sub(taken));
    let mut told = vec![Span::raw(" "), Span::styled(name, bold(c.colors.text)), Span::raw(" ")];
    if !kind.is_empty() {
        told.push(Span::styled(format!(" {kind} "), c.colors.quiet));
    }
    c.line(text, i32::from(part.y) - 1, told.into());
}

enum Row<'a> {
    Name(&'a str),
    Item(usize, &'a MenuItem),
    Free,
}

fn item(c: &mut Canvas, menu: &Menu, (i, item): (usize, &MenuItem), at: Cells, y: i32, hit_height: u16) {
    let cursor = c.colors.cursor();
    let label = match i == menu.at {
        true => {
            c.fill(at, y, 1, cursor);
            bold(cursor)
        }
        false => c.colors.text.into(),
    };
    c.text(at.within(PAD, PAD), y, item.label, label);
    c.hit(at, y, hit_height, Hit::Item(i));
}

/// The first row of what stands right below a row of a list or right above it.
fn beside(high: u16, row: Rect, pane: Rect) -> Option<u16> {
    if row.bottom() + high <= pane.bottom() + 1 {
        return Some(row.bottom());
    }
    row.y.checked_sub(high).filter(|y| *y + 1 >= pane.y)
}

/// Below its row or above it, with a free row between, and where neither has
/// room, wherever it fits. Its text begins where the name in the row does.
fn place(high: u16, row: Rect, name: u16, window: Rect) -> Rect {
    let width = WIDTH.min(window.width);
    let height = high.min(window.height);
    let last = |end: u16, long: u16| end.saturating_sub(long);
    let y = if row.bottom() + height + 2 <= window.bottom() {
        row.bottom() + 1
    } else if row.y >= window.y + height + 2 {
        row.y - height - 1
    } else {
        last(window.bottom(), height + 1).max(window.y)
    };
    let right = last(window.right(), width + PAD + 1).max(window.x);
    Rect {
        x: name.saturating_sub(SIDE).clamp(window.x, right),
        y: y.min(last(window.bottom(), height)),
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_keeps_to_its_list() {
        let pane = Rect::new(1, 10, 90, 20);
        let at = |y| beside(7, Rect::new(3, y, 80, 1), pane);
        // Its lines may be those of the list.
        assert_eq!(
            [at(10), at(23), at(24), at(29)],
            [Some(11), Some(24), Some(17), Some(22)]
        );
        assert_eq!(beside(7, Rect::new(3, 4, 80, 1), Rect::new(1, 1, 90, 6)), None);
    }

    #[test]
    fn the_menu_stands_beside_its_row() {
        let window = Rect::new(0, 0, 100, 40);
        let at = |y| place(10, Rect::new(20, y, 60, 1), 30, window);
        assert_eq!((at(5), at(35)), (Rect::new(27, 7, 36, 10), Rect::new(27, 24, 36, 10)));
        // At the right edge it moves to the left.
        assert_eq!(place(10, Rect::new(20, 5, 60, 1), 95, window).right(), 97);
        // However small the window is.
        for (width, height) in [(1, 1), (20, 8), (100, 11), (40, 3)] {
            let window = Rect::new(0, 0, width, height);
            for y in 0..height {
                let menu = place(18, Rect::new(0, y, width, 1), width, window);
                assert_eq!(menu.intersection(window), menu, "{width}x{height} {y}");
            }
        }
    }
}
