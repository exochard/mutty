//! The names, dates and numbers of songs while they are edited, a line for each.

use ratatui::layout::Rect;

use super::bold;
use super::canvas::{Canvas, Cells, PAD};
use super::menu::{Anchor, first_seen, title};
use crate::app::{App, Hit};
use crate::text::width;

/// The rows below the facts: a free one and what ends the typing, with keys that
/// no setting changes, since the others are letters here.
const ENDS: [(&str, &str); 2] = [("Save", "enter"), ("Cancel", "esc")];

pub fn draw(c: &mut Canvas, app: &App, window: Rect) {
    let Some(form) = &app.form else { return };
    let rows = form.rows.len() + 1 + ENDS.len();
    let high = rows as u16 + 2;
    let anchor = Anchor::of(c, app, window);
    let band = anchor.band(c, high, 1).and_then(|mut parts| parts.pop());
    let area = band.unwrap_or_else(|| anchor.open(c, high, None));
    title(c, area, &form.name, "");
    let whole = Cells::of(area);
    let labels = form
        .rows
        .iter()
        .map(|row| row.label)
        .chain(ENDS.map(|(label, _)| label));
    let labels = labels.map(width).max().unwrap_or(0) as u16 + 2;
    let text = whole.within(PAD + labels, PAD);
    let top = first_seen(form.at, rows, area.height);
    for (y, at) in (i32::from(area.y)..area.bottom().into()).zip(top..rows) {
        if let Some(row) = form.rows.get(at) {
            let is_here = at == form.at;
            let label = if is_here { c.colors.text.into() } else { c.colors.quiet };
            c.text(whole.within(PAD, PAD), y, row.label, label);
            // One cell is for the cursor at the end.
            let (shown, before) = row.typed.seen(usize::from(text.width).saturating_sub(1));
            if row.is_mixed() {
                c.text(text, y, "several", c.colors.quiet);
            } else if is_here {
                c.text(text, y, shown, bold(c.colors.bright));
            } else {
                c.text(text, y, row.typed.text(), c.colors.text);
            }
            if is_here {
                c.f.set_cursor_position((text.x + before as u16, y as u16));
            }
            c.hit(whole, y, 1, Hit::Item(at));
        } else if let Some(end) = at.checked_sub(form.rows.len() + 1) {
            let (label, key) = ENDS[end];
            c.text(whole.within(PAD, PAD), y, label, c.colors.text);
            c.text(text, y, key, c.colors.quiet);
            c.hit(whole, y, 1, Hit::Item(at - 1));
        }
    }
}
