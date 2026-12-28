//! The commands that go with what is typed behind a colon, in place of a list.

use ratatui::layout::{Margin, Rect};
use ratatui::text::Span;

use super::canvas::{Canvas, Cells, PAD};
use super::{asked, bold};
use crate::app::{App, Hit};
use crate::prompt::{Choice, choices};
use crate::text::{fold, found, width};
use crate::typed::Typed;

/// Cells for the command as it is typed, and for its key.
const LINE: u16 = 18;
const KEY: u16 = 12;
/// Cells that all of it takes at the most.
const MOST: u16 = 104;

enum Row {
    Name(&'static str),
    Choice(usize, Choice),
    Free,
}

/// When the available rows are split between short lists, use their combined
/// height. The playing song stays above them where there is room.
pub fn overlay(app: &App) -> Option<Rect> {
    let window = app.screen;
    if window.width < 36 || window.height < 6 {
        return None;
    }
    let lists = app.placed.lists().map(|spot| spot.with_lines().y).min().unwrap_or(0);
    let top = if window.height.saturating_sub(lists) >= 12 {
        lists
    } else {
        0
    };
    let width = window.width.min(MOST + 2 * PAD + 2);
    Some(Rect::new((window.width - width) / 2, top, width, window.height - top))
}

pub fn draw_over(c: &mut Canvas, app: &App, area: Rect, text: &Typed) {
    c.step_back(&app.placed, None, None);
    let inner = c.open_box(area, "");
    c.is_framed = true;
    draw(c, app, inner, text);
    c.draw_headings();
}

pub fn draw(c: &mut Canvas, app: &App, area: Rect, typed: &Typed) {
    let mut rows = Vec::new();
    let mut count = 0;
    for (name, choices) in choices(app, typed.text()) {
        if !name.is_empty() {
            rows.extend([Row::Free, Row::Name(name)]);
        }
        for choice in choices {
            rows.push(Row::Choice(count, choice));
            count += 1;
        }
    }
    // Free rows only stand between the groups.
    let first = usize::from(matches!(rows.first(), Some(Row::Free)));
    let rows = &rows[first..];
    let summary = format!("{} · {}", app.context().label(), super::counted(count, "command"));
    let area = asked(c, area, ":", typed, summary);
    let area = if area.height >= 4 {
        area.inner(Margin::new(0, 1))
    } else {
        area
    };
    if count == 0 {
        c.text(
            Cells::of(area).within(PAD, PAD),
            area.y.into(),
            "No matching commands",
            c.colors.quiet,
        );
        return;
    }

    let at = rows
        .iter()
        .position(|row| matches!(row, Row::Choice(i, _) if *i == app.choice));
    let room = usize::from(area.height);
    let last = rows.len().saturating_sub(room);
    // Some rows of what follows stay in sight.
    let top = (at.unwrap_or(0) + 3).saturating_sub(room).min(last);
    let whole = Cells::of(area).within(1, 1);
    let mut text = whole.within(PAD - 1, PAD - 1);
    text.width = text.width.min(MOST);
    let widest = rows
        .iter()
        .filter_map(|row| match row {
            Row::Choice(_, choice) => Some(width(&choice.line) + choice.example.as_deref().map_or(0, width)),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let column = LINE.max(widest.saturating_add(2).min(usize::from(text.width / 2)) as u16);
    let words: Vec<String> = fold(typed.text()).split_whitespace().map(String::from).collect();
    let bottom = i32::from(area.bottom());
    for (y, row) in (i32::from(area.y)..bottom).zip(&rows[top..]) {
        let (i, choice) = match row {
            Row::Free => continue,
            Row::Name(name) => {
                // Never leave an orphan group heading on the last visible row.
                if y + 1 < bottom {
                    c.text(text, y, name, bold(c.colors.accent(c.colors.now)));
                }
                continue;
            }
            Row::Choice(i, choice) => (*i, choice),
        };
        let is_here = i == app.choice;
        let cursor = c.colors.cursor();
        if is_here {
            c.fill(whole, y, 1, cursor);
        }
        let (name, quiet) = match is_here {
            true => (bold(cursor), cursor),
            false => (c.colors.text.into(), c.colors.quiet),
        };
        let hit = bold(if is_here {
            cursor
        } else {
            name.fg(c.colors.accent(c.colors.now))
        });
        let line = found(&choice.line, &words)
            .into_iter()
            .map(|(part, is_hit)| Span::styled(part, if is_hit { hit } else { name }))
            .chain(choice.example.as_deref().map(|word| Span::styled(word, quiet)));
        c.line(
            Cells {
                width: column.saturating_sub(2).min(text.width),
                ..text
            },
            y,
            line.collect(),
        );
        let key = choice.key.as_deref().unwrap_or_default();
        c.at_right(text, y, key, quiet);
        let told = text.within(column, if text.width < 70 { width(key) as u16 + 1 } else { KEY });
        c.text(told, y, &choice.told, quiet);
        c.hit(whole, y, 1, Hit::Choice(i));
    }
}
