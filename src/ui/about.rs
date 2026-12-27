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
    let names = facts.iter().map(|(_, (name, _))| width(name)).max().unwrap_or(0) as u16 + 2;
    let room = at.within(names, 0);
    let first = i32::from(area.y) + i32::from(area.height > facts.len() as u16 + 1);
    for (y, (field, (name, told))) in (first..area.bottom().into()).zip(facts) {
        c.text(at, y, name, c.colors.quiet);
        match field {
            Some(Field::File) => c.text(room, y, &fit_path(&told, room.width.into()), c.colors.text),
            Some(Field::Title) => c.text(room, y, &told, bold(c.colors.text)),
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
