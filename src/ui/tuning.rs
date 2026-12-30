//! What the tuning does to a song: a bar for every pitch, up for what it is given
//! back and down for what is taken away, and beside them all of it in words.

use ratatui::layout::{Margin, Rect};
use ratatui::text::Span;

use super::blend;
use super::canvas::{Canvas, Cells, PAD};
use crate::app::App;
use crate::config::PaneStyle;
use crate::dots;
use crate::text::width;
use crate::tuning::{Recipe, tone_at};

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

/// Cells of the gap before the words, and those the bars need.
const GAP: u16 = 3;
const BARS: u16 = 14;
/// Cells from the start of a label to its value.
const LABEL: u16 = 12;

/// What is done to the song as it is heard now, each with whether there is
/// anything to it. A value has decibels only where these are what is heard.
fn in_words(recipe: &Recipe, is_raw: bool) -> [(&'static str, String, bool); 6] {
    const UNTOUCHED: &str = "as it is";
    let mean = |low: f64, high: f64| {
        const POINTS: u32 = 8;
        let at = |i| low * (high / low).powf(f64::from(i) / f64::from(POINTS - 1));
        (0..POINTS).map(|i| tone_at(recipe, at(i))).sum::<f64>() / f64::from(POINTS)
    };
    let gain = |name, db: f64| match db.abs() >= 0.05 {
        true => (name, format!("{db:+.1} dB"), true),
        false => (name, UNTOUCHED.to_string(), false),
    };
    let much = |name, share: f32, word: &str| match share {
        _ if share < 0.01 => (name, UNTOUCHED.to_string(), false),
        _ if share < 0.4 => (name, format!("a bit {word}"), true),
        _ => (name, word.to_string(), true),
    };
    let space = match recipe.room {
        // Some of each side crosses over to the other.
        room if room < -0.1 => much("space", -room / 0.55, "closer"),
        room => much("space", (room.max(0.0) + recipe.stage) / 0.6, "wider"),
    };
    let mut words = [
        // The song as it is gets the same.
        gain("loudness", recipe.bare_level.into()),
        gain("bass", mean(40.0, 120.0)),
        gain("treble", mean(4000.0, 12_000.0)),
        // Hits are lifted, or in a dense record what is between them dips.
        much("drums", (recipe.strike / 0.65).max(recipe.contrast / 0.9), "sharper"),
        much("detail", (recipe.unmask + recipe.detail) / 0.97, "clearer"),
        space,
    ];
    if is_raw {
        for (_, value, is_any) in &mut words[1..] {
            (*value, *is_any) = (UNTOUCHED.to_string(), false);
        }
    }
    words
}

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let recipe = app.recipe();
    // The equalizer does no more than the first three.
    let count = if app.tuning.is_equalizer() { 3 } else { 6 };
    let mut told = recipe
        .as_ref()
        .map_or(Vec::new(), |recipe| in_words(recipe, app.tuning.is_raw).into());
    told.truncate(count);
    let longest = told.iter().map(|(_, value, _)| width(value) as u16).max();
    // They stand below the facts of the song, which take a third as well.
    let words = (area.width.saturating_sub(2 * PAD) / 3).max(LABEL + longest.unwrap_or(0));
    // The rows of the bars and their ticks are enough for the words.
    let has_words = area.width >= BARS + GAP + words + 2 * PAD && area.height >= if c.is_framed { 9 } else { 11 };
    let mut notes = Vec::new();
    if app.tuning.is_raw {
        notes.push("raw".to_string());
    }
    let headphones = app.settings.tuning.headphone_name();
    // Beside the bars there may be too little room for their name.
    let is_named =
        has_words && recipe.is_some() && headphones.is_some_and(|hp| usize::from(words - LABEL) >= width(hp));
    if let Some(hp) = headphones.filter(|_| !is_named) {
        notes.push(format!("EQ + {hp}"));
    }
    match recipe {
        Some(_) if has_words => {}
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
    let noted = notes.join("  ");
    let room = usize::from(area.width).saturating_sub(title.width() + 7);
    let note = if width(&noted) <= room {
        noted.as_str()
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
    let mut place = area.inner(Margin::new(PAD, 1));
    // The frequency ticks have the last row, and an empty one above them.
    let rows = place.height.saturating_sub(2);
    if rows == 0 || place.width == 0 {
        return;
    }
    if recipe.is_some() && has_words {
        let bars = place.width - words - GAP;
        let column = Cells::of(place).within(bars + GAP, 0);
        let named = headphones.filter(|_| is_named);
        let named = named.map(|hp| ("headphones", hp.to_string(), !app.tuning.is_raw));
        for ((name, value, is_any), y) in told
            .into_iter()
            .chain(named)
            .zip(i32::from(place.y)..place.bottom().into())
        {
            c.text(column, y, name, c.colors.quiet);
            let look = if is_any { c.colors.text.into() } else { c.colors.quiet };
            c.text(column.within(LABEL, 0), y, &value, look);
        }
        place.width = bars;
    }
    let axis = if place.width >= 28 && rows >= 3 { 5u16 } else { 0u16 };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_say_what_was_touched_and_what_was_not() {
        let words =
            |recipe: &Recipe, is_raw| in_words(recipe, is_raw).map(|(name, value, _)| format!("{name} {value}"));
        let plain = in_words(&Recipe::PLAIN, false);
        assert!(plain.iter().all(|(_, value, is_any)| value == "as it is" && !is_any));
        let mut recipe = Recipe {
            strike: 0.6,
            unmask: 0.2,
            stage: 0.4,
            bare_level: 3.04,
            ..Recipe::PLAIN
        };
        recipe.tone[..3].fill(2.0);
        let [loudness, bass, treble, drums, detail, space] = words(&recipe, false);
        assert_eq!([&*loudness, &*treble], ["loudness +3.0 dB", "treble as it is"]);
        assert!(bass.starts_with("bass +"), "{bass}");
        assert_eq!(
            [&*drums, &*detail, &*space],
            ["drums sharper", "detail a bit clearer", "space wider"]
        );
        let [loudness, bass, .., space] = words(&recipe, true);
        assert_eq!(
            [&*loudness, &*bass, &*space],
            ["loudness +3.0 dB", "bass as it is", "space as it is"]
        );
        let dense = Recipe {
            strike: 0.0,
            contrast: 0.8,
            room: -0.5,
            ..recipe
        };
        assert_eq!(words(&dense, false)[3], "drums sharper");
        assert_eq!(words(&dense, false)[5], "space closer");
    }
}
