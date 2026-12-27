//! What the tuning does to the tone of a song: a bar for every pitch, up for what
//! it is given back and down for what is taken away.

use ratatui::layout::{Margin, Rect};
use ratatui::text::Span;

use super::canvas::{Canvas, Cells, PAD};
use super::{blend, bold};
use crate::app::App;
use crate::config::PaneStyle;
use crate::dots;
use crate::text::width;
use crate::tuning::tone_at;

/// Decibels from the middle to either edge. Few songs need more.
const REACH: f64 = 6.0;
/// The pitches at both ends, in Hertz, and those with a name.
const LOWEST: f64 = 30.0;
const HIGHEST: f64 = 16_000.0;
const NAMED: [(f64, &str); 3] = [(70.0, "bass"), (700.0, "middle"), (6500.0, "treble")];

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let recipe = app.recipe();
    let told = match recipe {
        Some(recipe) => format!("{:+.1} dB", recipe.level),
        None if app.is_listening() => "listening".into(),
        None => String::new(),
    };
    let title = Span::styled(style.title.clone(), bold(c.colors.text));
    let area = c.heading(area, vec![title], vec![Span::styled(told, c.colors.quiet)]);
    let place = area.inner(Margin::new(PAD, 1));
    // The names of the pitches have the last row, and an empty one above them.
    let rows = place.height.saturating_sub(2);
    if rows == 0 || place.width == 0 {
        return;
    }
    let octaves = (HIGHEST / LOWEST).log2();
    let high = u32::from(rows) * c.dots[1];
    let middle = high / 2;
    let lit = match app.tuning.is_raw {
        true => blend(c.colors.line, c.colors.text, 0.35),
        false => c.colors.accent(c.colors.now),
    };
    let gains: Vec<f64> = (0..place.width)
        .map(|x| {
            let at = LOWEST * 2f64.powf(octaves * f64::from(x) / f64::from(place.width));
            recipe.map_or(0.0, |recipe| tone_at(&recipe, at))
        })
        .collect();
    let peak = gains.iter().map(|g| g.abs()).fold(0.0f64, f64::max);
    let reach = if peak > REACH { 12.0 } else { REACH };
    for (x, gain) in (0..place.width).zip(gains) {
        let long = (gain.abs().min(reach) / reach * f64::from(middle)).round() as u32;
        let bar = match gain > 0.0 {
            true => middle.saturating_sub(long)..middle + 1,
            false => middle..(middle + 1 + long),
        };
        for y in 0..rows {
            let is_on = |right: u32, down: u32| right == 0 && bar.contains(&(u32::from(y) * c.dots[1] + down));
            let on = dots::which(c.dots, is_on);
            let cell = c.f.buffer_mut().cell_mut((place.x + x, place.y + y));
            if let Some(cell) = cell.filter(|_| on != 0) {
                let color = if long == 0 { c.colors.line } else { lit };
                cell.set_char(dots::character(on)).set_fg(color);
            }
        }
    }
    let row = i32::from(place.bottom()) - 1;
    for (at, name) in NAMED {
        let x = ((at / LOWEST).log2() / octaves * f64::from(place.width)) as u16;
        let half = width(name) as u16 / 2;
        c.text(
            Cells::of(place).within(x.saturating_sub(half), 0),
            row,
            name,
            c.colors.quiet,
        );
    }
}
