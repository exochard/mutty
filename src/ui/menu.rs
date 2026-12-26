//! What can be done with the row under the cursor: the song, its record and its
//! artist, each with its own rows. What lies behind steps back.

use ratatui::layout::Rect;

use super::bold;
use super::canvas::{Canvas, Cells, PAD};
use crate::app::{App, Hit, MenuItem};
use crate::text::width;

const WIDTH: u16 = 36;
/// Cells from the edge of the menu to its text, past the line around it.
const SIDE: u16 = PAD + 1;

enum Row<'a> {
    Name(&'a str),
    Item(usize, &'a MenuItem),
    Free,
}

pub fn draw(c: &mut Canvas, app: &App, window: Rect) {
    let Some(menu) = &app.menu else { return };
    let (row, name) = app
        .row
        .unwrap_or((Rect::new(window.x, window.y, 0, 0), window.x + SIDE));
    let mut rows = Vec::new();
    let mut items = 0..;
    for section in &menu.sections {
        rows.push(Row::Name(&section.name));
        rows.extend(section.items.iter().zip(&mut items).map(|(item, i)| Row::Item(i, item)));
        rows.push(Row::Free);
    }
    // The last of them ends with the box.
    rows.pop();
    let area = place(rows.len() as u16 + 2, row, menu.pointer.unwrap_or(name), window);
    c.step_back(&app.placed, Some(row));
    // In a narrow list nothing would be left beside it but the ends of names.
    let pane = app.placed.lists().find(|spot| spot.area.intersects(row));
    let area = match pane.filter(|spot| spot.is_framed && spot.area.width < WIDTH * 2) {
        Some(spot) => c.open_band(spot.area, area.y, area.height),
        None => c.open_box(area, ""),
    };

    let is_at = |row: &Row| matches!(row, Row::Item(i, _) if *i == menu.at);
    let at = rows.iter().position(is_at).unwrap_or(0);
    // In a low window the row under the cursor stays in sight.
    let hidden = rows.len().saturating_sub(area.height.into());
    let top = (at + 2).saturating_sub(area.height.into()).min(hidden);
    let whole = Cells::of(area);
    let text = whole.within(PAD, PAD);
    for (y, row) in (i32::from(area.y)..area.bottom().into()).zip(&rows[top..]) {
        match row {
            Row::Free => {}
            Row::Name(name) => c.text(text, y, name, c.colors.quiet),
            Row::Item(i, item) => {
                let is_here = *i == menu.at;
                let cursor = c.colors.cursor();
                if is_here {
                    c.fill(whole, y, 1, cursor);
                }
                let key = item.key.as_deref().unwrap_or_default();
                let (label, quiet) = match is_here {
                    true => (bold(cursor), cursor),
                    false => (c.colors.text.into(), c.colors.quiet),
                };
                c.text(text.within(0, width(key) as u16 + 1), y, item.label, label);
                c.at_right(text, y, key, quiet);
                c.hit(whole, y, 1, Hit::Item(*i));
            }
        }
    }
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
