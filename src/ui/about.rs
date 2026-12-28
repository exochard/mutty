//! What there is to tell of the song that plays, a line for each fact.

use ratatui::layout::Rect;

use super::canvas::{Canvas, Cells, PAD};
use super::table::fact;
use super::{bold, called};
use crate::app::{App, Hit};
use crate::config::{Field, PaneStyle, short};
use crate::layout::Pane;
use crate::library::Song;
use crate::text::{clean, fit_path, width};

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let Some(song) = app.queue.current() else { return };
    c.hit(Cells::of(area), area.y.into(), area.height, Hit::About);
    let above = area.y.saturating_sub(1);
    let area = c.heading(area, vec![called(c, app, Pane::About, style.title.clone())], Vec::new());
    let at = Cells::of(area).within(PAD, PAD);
    if app.focus == Pane::About {
        // The keys act on the song itself, so a menu takes the place of the line.
        let row = Rect::new(area.x + 1, above, area.width.saturating_sub(2), 0);
        *c.row = Some((row, at.x));
    }
    let facts = style.facts.iter().map(|field| (Some(*field), named(*field, song)));
    let mut facts: Vec<_> = facts.filter(|(_, (_, told))| !told.is_empty()).collect();
    if let Some(verdict) = app.verdict(song) {
        facts.push((None, ("official", verdict.summary(song.secs))));
    }
    // Keep album details together and technical values aligned opposite
    // them. A path or verdict needs the width of both columns.
    let audio = |field: Option<Field>| {
        matches!(
            field,
            Some(Field::Format | Field::Kbps | Field::Khz | Field::Size | Field::Time)
        )
    };
    let full = |field: Option<Field>| matches!(field, Some(Field::File) | None);
    let technical = facts.iter().filter(|(field, _)| audio(*field)).count();
    let wide = facts.iter().filter(|(field, _)| full(*field)).count();
    let details = facts.len() - technical - wide;
    let split = at.width >= 48 && technical > 0 && details > 0;
    let height = if split {
        details.max(technical) + wide
    } else {
        facts.len()
    };
    let names = facts.iter().map(|(_, (name, _))| width(name)).max().unwrap_or(0) as u16 + 2;
    let first = i32::from(area.y) + i32::from(usize::from(area.height) > height + 1);
    let mut row = [first, first, first + details.max(technical) as i32];
    let accent = c.accent(song);
    let right = (at.width / 3).max(21);
    for (field, (name, told)) in facts {
        let (col, cells) = match field {
            _ if !split => (0, at),
            _ if full(field) => (2, at),
            _ if audio(field) => (1, at.within(at.width - right, 0)),
            _ => (0, at.within(0, right + PAD)),
        };
        let y = row[col];
        row[col] += 1;
        if y >= area.bottom().into() {
            continue;
        }
        let room = cells.within(names, 0);
        c.text(cells, y, name, c.colors.quiet);
        match field {
            Some(Field::File) => c.text(room, y, &fit_path(&told, room.width.into()), c.colors.text),
            Some(Field::Title) => c.text(room, y, &told, bold(c.colors.text)),
            Some(Field::Artist) => c.text(room, y, &told, bold(accent)),
            Some(Field::Album | Field::Format) => c.text(room, y, &told, bold(c.colors.bright)),
            None if app.verdict(song).is_some_and(|v| v.is_suspect()) => c.text(room, y, &told, c.colors.error),
            _ => c.text(room, y, &told, c.colors.text),
        }
    }
}

/// A fact with its name and unit, which a column leaves to its heading.
fn named(field: Field, song: &Song) -> (&'static str, String) {
    let told = match field {
        Field::File => clean(&short(&song.path)),
        _ => fact(field, song),
    };
    let (name, unit) = match field {
        Field::No => ("number", ""),
        Field::Title => ("title", ""),
        Field::Kbps => ("rate", " kbps"),
        Field::Khz => ("samples", " kHz"),
        Field::Size => ("size", " MB"),
        _ => (field.heading(), ""),
    };
    match told.is_empty() {
        true => (name, told),
        false => (name, told + unit),
    }
}
