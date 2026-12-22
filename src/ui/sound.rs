//! Pictures of the sound: the wave of the whole song, a plain bar for small
//! windows, and the spectrum of this moment.

use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{Colors, row, slot, styled};
use crate::analysis::{BANDS, MOMENTS, RANGE};
use crate::app::{App, Hit};
use crate::config::Bars;
use crate::layout::Pane;

/// Between frames of the moving spectrum.
const FRAME: Duration = Duration::from_millis(33);
/// How fast a bar falls, in full heights per second.
const FALL: f32 = 1.6;
/// Decibels below the loudest band that the spectrum shows.
const SHOWN: f32 = 45.0;

/// Height of the tallest bar of the wave, which leaves the line above it alone.
const TALLEST: f32 = 0.96;

/// How many bars fit, and where each one starts.
fn starts(bars: Bars, area: Rect) -> impl ExactSizeIterator<Item = u16> {
    let step = bars.bar.saturating_add(bars.gap);
    let count = (area.width.saturating_add(bars.gap) / step).max(1);
    (0..count).map(move |i| area.x + i * step)
}

/// One bar from the bottom up, always high enough to be seen.
fn bar(f: &mut Frame, area: Rect, x: u16, width: u16, height: f32, symbols: &[char; 8], style: Style) {
    let eighths = ((height * f32::from(area.height) * 8.0) as u16).max(2);
    for up in 0..area.height.min(eighths.div_ceil(8)) {
        let fill = (eighths - up * 8).min(8);
        for x in x..x.saturating_add(width).min(area.right()) {
            let place = (x, area.bottom() - 1 - up);
            f.buffer_mut()[place]
                .set_char(symbols[usize::from(fill) - 1])
                .set_style(style);
        }
    }
}

/// How far the song has come, 0 to 1.
fn share(app: &App) -> f64 {
    let p = &app.playback;
    if p.length > 0.0 {
        (p.position() / p.length).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// How loud the whole song is, and how far along it is.
pub fn wave(f: &mut Frame, app: &mut App, colors: &Colors, area: Rect) {
    app.hits.push((area, Hit::Timeline));
    let Some(analysis) = &app.analysis else { return };
    let shape = analysis.shape();
    let moments = (app.playback.length * MOMENTS as f64) as usize;
    if moments == 0 {
        return;
    }
    let bars = app.settings.pane(Pane::Wave).bars;
    let starts = starts(bars, area);
    let count = starts.len();
    let mean = |i: usize| {
        let from = i * moments / count;
        let to = ((i + 1) * moments / count).max(from + 1).min(shape.peaks.len());
        // What has not been measured yet is a flat line that can be clicked.
        let part = shape.peaks.get(from..to).unwrap_or(&[]);
        part.iter().map(|p| f32::from(*p)).sum::<f32>() / part.len().max(1) as f32
    };
    let means: Vec<f32> = (0..count).map(mean).collect();
    let loudest = means.iter().copied().fold(1.0, f32::max);
    let now = (count as f64 * share(app)) as usize;
    for (i, (x, mean)) in starts.zip(means).enumerate() {
        // Mastered music is loud throughout; the curve brings its form out.
        let form = (mean / loudest).powf(1.7);
        let (height, style) = match i.cmp(&now) {
            std::cmp::Ordering::Less => (form, colors.accent),
            std::cmp::Ordering::Equal => (1.0, colors.text),
            std::cmp::Ordering::Greater => (form, colors.line),
        };
        bar(
            f,
            area,
            x,
            bars.bar,
            height * TALLEST,
            &app.settings.symbols.bars,
            style,
        );
    }
}

pub fn progress(f: &mut Frame, app: &mut App, colors: &Colors, area: Rect) {
    let texts = app
        .settings
        .pane(Pane::Progress)
        .text
        .first()
        .map(|t| t.fill(|s| slot(app, s)));
    let (left, right) = texts
        .map(|(l, r)| (styled(colors, l), styled(colors, r)))
        .unwrap_or_default();
    let beside = |w: usize| if w > 0 { w as u16 + 2 } else { 0 };
    let (before, after) = (beside(left.width()), beside(right.width()));
    let line = row(area, 0);
    let bar = Rect {
        x: line.x + before,
        width: line.width.saturating_sub(before + after),
        ..line
    }
    .intersection(line);
    f.render_widget(left, line);
    f.render_widget(right.right_aligned(), line);
    app.hits.push((bar, Hit::Timeline));
    let [done, head, rest] = app.settings.symbols.progress;
    let now = (f64::from(bar.width) * share(app)) as u16;
    for x in 0..bar.width {
        let (symbol, style) = match x.cmp(&now) {
            std::cmp::Ordering::Less => (done, colors.accent),
            std::cmp::Ordering::Equal if app.playback.is_playing() => (head, colors.accent),
            _ => (rest, colors.line),
        };
        f.buffer_mut()[(bar.x + x, bar.y)].set_char(symbol).set_style(style);
    }
}

/// Bars that jump up with the music and fall back at their own pace.
#[derive(Default)]
pub struct Spectrum {
    /// Whether the last drawing had it on screen.
    pub shows: bool,
    /// Height of each bar, 0 to 1.
    heights: Vec<f32>,
    drawn_at: Option<Instant>,
}

impl Spectrum {
    pub fn next_change(&self, running: bool) -> Option<Duration> {
        let moving = running || self.heights.iter().any(|h| *h > 0.0);
        (self.shows && moving).then_some(FRAME)
    }

    pub fn draw(&mut self, f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
        self.shows = true;
        let since = self
            .drawn_at
            .replace(Instant::now())
            .map_or(0.0, |at| at.elapsed().as_secs_f32());
        let bars = app.settings.pane(Pane::Spectrum).bars;
        let starts = starts(bars, area);
        let count = starts.len();
        self.heights.resize(count, 0.0);
        if !app.playback.is_playing() {
            self.heights.fill(0.0);
            return;
        }
        let shape = app
            .analysis
            .as_ref()
            .filter(|_| app.playback.is_running())
            .map(|a| a.shape());
        let moment = (app.playback.position() * MOMENTS as f64) as usize;
        let now = shape
            .as_ref()
            .and_then(|s| Some((s.bands.get(moment)?, f32::from(s.loudest))))
            .filter(|(_, loudest)| *loudest > 0.0);
        for (i, (x, height)) in starts.zip(&mut self.heights).enumerate() {
            let level = now.map_or(0.0, |(bands, loudest)| {
                // Bars rarely match the bands one to one: take a point between two.
                let place = (i as f32 + 0.5) / count as f32 * (BANDS - 1) as f32;
                let (low, part) = (place as usize, place.fract());
                let level = f32::from(bands[low]) * (1.0 - part) + f32::from(bands[(low + 1).min(BANDS - 1)]) * part;
                1.0 - (loudest - level) / 255.0 * RANGE / SHOWN
            });
            *height = level.max(*height - FALL * since).clamp(0.0, 1.0);
            // Dimmed: the full accent is for the cursor and the song that plays.
            let style = colors.accent.add_modifier(Modifier::DIM);
            bar(f, area, x, bars.bar, *height, &app.settings.symbols.bars, style);
        }
    }
}
