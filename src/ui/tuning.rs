//! What the tuning does to the tone of a song: a bar for every pitch, up for what
//! it is given back and down for what is taken away.

use ratatui::layout::{Margin, Rect};
use ratatui::text::Span;

use super::blend;
use super::canvas::{Canvas, Cells, PAD};
use crate::app::App;
use crate::config::PaneStyle;
use crate::dots;
use crate::text::width;
use crate::tuning::tone_at;

/// Decibels from the middle to either edge. Few songs need more.
const REACH: f64 = 6.0;
/// The pitches at both ends, in Hertz, and labelled ticks across the log axis.
const LOWEST: f64 = 30.0;
const HIGHEST: f64 = 16_000.0;
const TICKS_WIDE: [(f64, &str); 6] = [
    (40.0, "40"),
    (120.0, "120"),
    (350.0, "350"),
    (1000.0, "1k"),
    (3500.0, "3.5k"),
    (10_000.0, "10k"),
];
const TICKS_NARROW: [(f64, &str); 3] = [(60.0, "60"), (1000.0, "1k"), (10_000.0, "10k")];

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let recipe = app.recipe();
    let mut notes = Vec::new();
    if app.tuning.is_raw {
        notes.push("raw".to_string());
    }
    if let Some(hp) = app.settings.tuning.headphone_name() {
        notes.push(format!("EQ + {hp}"));
    }
    match recipe {
        Some(recipe) => notes.push(format!(
            "{:+.1} dB",
            if app.tuning.is_raw {
                recipe.bare_level
            } else {
                recipe.level
            }
        )),
        None if app.is_listening() => notes.push("listening".into()),
        None => {}
    }
    let title = super::called(c, app, crate::layout::Pane::Tuning, style.title.clone());
    let told = notes.join("  ");
    let room = usize::from(area.width).saturating_sub(title.width() + 7);
    let note = if width(&told) <= room {
        told.as_str()
    } else if app.tuning.is_raw {
        "raw"
    } else {
        notes.last().map(String::as_str).unwrap_or("")
    };
    let tone = if app.tuning.is_raw {
        super::bold(c.colors.bright)
    } else {
        c.colors.quiet
    };
    let area = c.heading(
        area,
        vec![title],
        vec![Span::styled(crate::text::fit(note, room), tone)],
    );
    let place = area.inner(Margin::new(PAD, 1));
    // The frequency ticks have the last row, and an empty one above them.
    let rows = place.height.saturating_sub(2);
    if rows == 0 || place.width == 0 {
        return;
    }
    let axis = if place.width >= 32 && rows >= 3 { 5u16 } else { 0u16 };
    let chart = Rect {
        x: place.x + axis,
        width: place.width.saturating_sub(axis),
        height: rows,
        ..place
    };
    if chart.width == 0 {
        return;
    }
    let octaves = (HIGHEST / LOWEST).log2();
    let high = u32::from(rows) * c.dots[1];
    let middle = high / 2;
    let lit = match app.tuning.is_raw {
        true => blend(c.colors.line, c.colors.text, 0.35),
        false => c.colors.accent(c.colors.now),
    };
    let gains: Vec<f64> = (0..chart.width)
        .map(|x| {
            let at = LOWEST * 2f64.powf(octaves * f64::from(x) / f64::from(chart.width));
            recipe.map_or(0.0, |recipe| tone_at(&recipe, at))
        })
        .collect();
    let peak = gains.iter().map(|g| g.abs()).fold(0.0f64, f64::max);
    let reach = if peak > REACH { 12.0 } else { REACH };
    if axis > 0 {
        let top_lbl = format!("+{:.0}", reach);
        let bot_lbl = format!("-{:.0}", reach);
        let col = Cells {
            x: place.x,
            width: axis.saturating_sub(1),
        };
        c.at_right(col, i32::from(chart.y), &top_lbl, c.colors.quiet);
        c.at_right(col, i32::from(chart.y + rows / 2), "0", c.colors.quiet);
        c.at_right(col, i32::from(chart.y + rows - 1), &bot_lbl, c.colors.quiet);
        c.at_right(col, i32::from(place.bottom()) - 1, "Hz", c.colors.quiet);
    }
    let below = blend(lit, c.colors.line, 0.32);
    for (x, gain) in (0..chart.width).zip(gains) {
        let long = (gain.abs().min(reach) / reach * f64::from(middle)).round() as u32;
        let bar = match gain > 0.0 {
            true => middle.saturating_sub(long)..middle + 1,
            false => middle..(middle + 1 + long),
        };
        for y in 0..rows {
            let is_on = |right: u32, down: u32| right == 0 && bar.contains(&(u32::from(y) * c.dots[1] + down));
            let on = dots::which(c.dots, is_on);
            let cell = c.f.buffer_mut().cell_mut((chart.x + x, chart.y + y));
            if let Some(cell) = cell.filter(|_| on != 0) {
                let color = if long == 0 {
                    c.colors.line
                } else if gain < 0.0 {
                    below
                } else {
                    lit
                };
                cell.set_char(dots::character(on)).set_fg(color);
            }
        }
    }
    let row = i32::from(place.bottom()) - 1;
    let ticks: &[(f64, &str)] = match chart.width {
        38.. => &TICKS_WIDE,
        14.. => &TICKS_NARROW,
        _ => &[],
    };
    for &(at, name) in ticks {
        let x = ((at / LOWEST).log2() / octaves * f64::from(chart.width)) as u16;
        let half = width(name) as u16 / 2;
        let left = x
            .saturating_sub(half)
            .min(chart.width.saturating_sub(width(name) as u16));
        c.text(Cells::of(chart).within(left, 0), row, name, c.colors.quiet);
    }
}
