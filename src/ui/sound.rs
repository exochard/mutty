//! Pictures of the sound: the wave of the whole song and its notes over time,
//! and for this moment how loud it is on both sides and which notes sound.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::{Colors, at_right, blend, list, row, slot, styled};
use crate::analysis::{BANDS, HIGHEST, LOWEST, MOMENTS, RANGE, Shape};
use crate::app::{App, Hit};
use crate::config::Bars;
use crate::layout::Pane;

/// Between frames of what moves with the music.
const FRAME: Duration = Duration::from_millis(33);
/// Between looks at a wave that is still being measured.
pub const GROWTH: Duration = Duration::from_millis(66);
/// How fast a bar falls, in full heights per second.
const FALL: f32 = 1.6;
/// Decibels below the loudest band that show.
const SHOWN: f32 = 45.0;
/// Shares of a picture that lie below its darkest and its brightest colour.
const FAINT: f32 = 0.25;
const LOUD: f32 = 0.996;
/// Cells before the meters, where the line from the wave parts into both.
const FORK: u16 = 3;
/// Decibels a meter covers.
const METER: f32 = 42.0;
/// Tones named beside the notes, and the cells their names take.
const TONES: [(f32, &str); 5] = [
    (40.0, "40"),
    (100.0, "100"),
    (300.0, "300"),
    (1000.0, "1k"),
    (3000.0, "3k"),
];
const SCALE: u16 = 4;
/// From an eighth of a cell to all of it, from the left.
const LYING: [&str; 8] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];

/// How many bars fit, and where each one starts.
fn starts(bars: Bars, area: Rect) -> impl ExactSizeIterator<Item = u16> {
    let step = bars.bar.saturating_add(bars.gap);
    let count = (area.width.saturating_add(bars.gap) / step).max(1);
    (0..count).map(move |i| area.x + i * step)
}

/// How far the song has come, 0 to 1.
pub fn share(app: &App) -> f64 {
    if app.length() > 0.0 {
        (app.playback.position() / app.length()).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// How many moments the song has.
fn moments(app: &App) -> usize {
    (app.length() * MOMENTS as f64) as usize
}

/// The moments that one of `count` equal parts of the song covers.
fn part(app: &App, i: usize, count: usize) -> std::ops::Range<usize> {
    let moments = moments(app);
    let from = i * moments / count;
    from..((i + 1) * moments / count).max(from + 1)
}

/// The height of a wave where it is so loud, both 0 to 1. Mastered music is loud
/// throughout; the curve brings its form out.
pub fn form(loudness: f32) -> f32 {
    loudness.powf(1.4)
}

/// The row a wave swings around.
pub fn middle(area: Rect) -> u16 {
    area.y + area.height.saturating_sub(1) / 2
}

/// A wave less high than this is a strip, with no line to it or away from it.
const WIRED: u16 = 5;

/// The cells of a wave that stand for time, between those for a line on both
/// sides.
pub fn timeline(app: &App, area: Rect) -> Rect {
    let lead = app.settings.pane(Pane::Wave).lead;
    let lead = if area.height < WIRED { lead.min(1) } else { lead };
    area.inner(Margin::new(lead.min(area.width / 4), 0))
}

/// How loud the whole song is and how far along it is, around a line that runs
/// through it and is broken where nothing has been measured yet. In a single row
/// only the line is left.
pub fn wave(f: &mut Frame, app: &mut App, colors: &Colors, area: Rect) {
    let inner = timeline(app, area);
    app.hits.push((inner, Hit::Timeline));
    let settings = app.settings.pane(Pane::Wave);
    let [lies, stands, ..] = app.settings.symbols.lines;
    let line = middle(area);
    let half = (area.height - 1) / 2;
    let playing = app.playback.is_playing();
    let head = inner.x + (f64::from(inner.width) * share(app)) as u16;
    let mut put = |x: u16, y: u16, symbol: char, style: Style| {
        if area.contains((x, y).into()) {
            f.buffer_mut()[(x, y)].set_char(symbol).set_style(style);
        }
    };
    let measuring = app.analysis.as_ref().is_some_and(|a| !a.is_done());
    let shape = app.analysis.as_ref().map(|a| a.shape());
    let peaks = shape.as_ref().map_or(&[][..], |s| &s.peaks);
    let measured = match measuring {
        true => usize::from(inner.width) * peaks.len() / moments(app).max(1),
        false => usize::MAX,
    };
    for (i, x) in (inner.left()..inner.right()).enumerate() {
        let known = i < measured;
        let symbol = if known || i % 2 == 0 { lies } else { ' ' };
        let lit = known && playing && x <= head;
        put(x, line, symbol, if lit { colors.accent } else { colors.line }.into());
    }

    let starts = starts(settings.bars, inner);
    let count = starts.len();
    if app.length() <= 0.0 {
        return;
    }
    let mean = |i: usize| {
        // What has not been measured yet stays a line that can be clicked.
        let part = part(app, i, count);
        let part = peaks.get(part.start..part.end.min(peaks.len())).unwrap_or(&[]);
        let sum: f32 = part.iter().map(|[l, r]| f32::from(*l) + f32::from(*r)).sum();
        sum / (2 * part.len().max(1)) as f32
    };
    let means: Vec<f32> = (0..count).map(mean).collect();
    let loudest = means.iter().copied().fold(1.0, f32::max);
    let symbols = &app.settings.symbols.bars;
    for (x, mean) in starts.zip(means) {
        let form = form(mean / loudest);
        // Eighths of a cell, of which the line itself takes the first four.
        let eighths = (form * f32::from(half * 8 + 4)).round() as u16;
        let Some(beyond) = eighths.checked_sub(4).filter(|e| *e > 0 && half > 0) else {
            continue;
        };
        for x in (x..x.saturating_add(settings.bars.bar)).take_while(|x| *x < inner.right()) {
            let color = |away: f32| match playing && x <= head {
                true => blend(colors.accent, colors.glow, away),
                false => colors.line,
            };
            put(x, line, symbols[7], color(0.0).into());
            for up in 0..half.min(beyond.div_ceil(8)) {
                let fill = usize::from((beyond - up * 8).min(8));
                let style = Style::from(color((f32::from(up) + 0.5) / f32::from(half)));
                put(x, line - 1 - up, symbols[fill - 1], style);
                // There are no blocks that hang from above: what stays free of
                // the cell is drawn instead, with the colours changed over.
                match fill {
                    8 => put(x, line + 1 + up, symbols[7], style),
                    _ => put(
                        x,
                        line + 1 + up,
                        symbols[7 - fill],
                        style.add_modifier(Modifier::REVERSED),
                    ),
                }
            }
        }
    }
    if playing && head < inner.right() {
        for y in line - half..=line + half {
            put(
                head,
                y,
                stands,
                Style::from(colors.bright).remove_modifier(Modifier::REVERSED),
            );
        }
    }
}

/// Bars that jump up with the music and fall back at their own pace.
#[derive(Default)]
pub struct Falling {
    /// Whether the last drawing had it on screen.
    pub shows: bool,
    /// Height of each bar, 0 to 1.
    heights: Vec<f32>,
    drawn_at: Option<Instant>,
}

impl Falling {
    pub fn next_change(&self, running: bool) -> Option<Duration> {
        let moving = running || self.heights.iter().any(|h| *h > 0.0);
        (self.shows && moving).then_some(FRAME)
    }

    fn follow(&mut self, levels: impl ExactSizeIterator<Item = f32>) -> &[f32] {
        self.shows = true;
        let last = self.drawn_at.replace(Instant::now());
        let since = last.map_or(0.0, |at| at.elapsed().as_secs_f32());
        self.heights.resize(levels.len(), 0.0);
        for (height, level) in self.heights.iter_mut().zip(levels) {
            *height = level.max(*height - FALL * since).clamp(0.0, 1.0);
        }
        &self.heights
    }
}

/// Something of the moment that sounds, while there is sound.
fn now<T>(app: &App, take: impl FnOnce(&Shape, usize) -> Option<T>) -> Option<T> {
    let analysis = app.analysis.as_ref().filter(|_| app.playback.is_running())?;
    take(&analysis.shape(), (app.playback.position() * MOMENTS as f64) as usize)
}

/// The volume, how loud the left and the right are, where the line from the wave
/// ends, and how the queue goes on.
pub fn output(f: &mut Frame, app: &App, meters: &mut Falling, colors: &Colors, area: Rect) {
    let peaks = now(app, |shape, moment| shape.peaks.get(moment).copied()).filter(|_| !app.muted);
    let level = |peak: u8| 1.0 + 20.0 * (f32::from(peak) / 255.0).max(1e-6).log10() / METER;
    let levels = meters.follow(peaks.unwrap_or_default().map(level).into_iter());
    let has_meters = area.height >= 3;
    let [_, inner] = Layout::horizontal([
        Constraint::Length(if has_meters { FORK } else { 1 }),
        Constraint::Fill(1),
    ])
    .areas(area);
    let line = Rect {
        y: middle(area),
        ..row(inner, 0)
    };
    let name = match app.muted {
        true => "Muted",
        false => &app.settings.pane(Pane::Output).title,
    };
    let volume = Rect {
        y: line.y.checked_sub(3).filter(|y| *y >= area.y).unwrap_or(line.y),
        ..line
    };
    f.render_widget(Span::styled(name, colors.text), volume);
    at_right(f, Span::styled(format!("{:.0}", app.volume), colors.text), volume);
    if !has_meters || inner.is_empty() {
        return;
    }
    for (y, text) in (line.y + 3..area.bottom()).zip(&app.settings.pane(Pane::Output).text) {
        let (left, _) = text.text.fill(|s| slot(app, s));
        f.render_widget(styled(colors, left), Rect { y, ..line });
    }
    let lies = app.settings.symbols.lines[0];
    for (y, side, level) in [(line.y - 1, "L", levels[0]), (line.y + 1, "R", levels[1])] {
        f.render_widget(Span::styled(side, colors.quiet), Rect { y, ..line });
        let bar = inner.left() + 2..inner.right();
        let cells = bar.len() as f32;
        for (i, x) in bar.enumerate() {
            let along = (i as f32 + 0.5) / cells;
            let color = match along <= level {
                true => blend(colors.glow, colors.accent, along),
                false => colors.line,
            };
            f.buffer_mut()[(x, y)].set_char(lies).set_style(color);
        }
    }
}

/// How loud a place between bass (0) and treble (1) is, 0 to 255.
fn level(bands: &[u8; BANDS], place: f32) -> f32 {
    // Places rarely match the bands one to one: take a point between two.
    let place = place * (BANDS - 1) as f32;
    let (low, part) = (place as usize, place.fract());
    f32::from(bands[low]) * (1.0 - part) + f32::from(bands[(low + 1).min(BANDS - 1)]) * part
}

/// How loud a number of places between bass and treble are now, 0 to 1.
fn heard(app: &App, count: usize) -> impl ExactSizeIterator<Item = f32> {
    let bands = now(app, |shape, moment| Some((*shape.bands.get(moment)?, shape.loudest)));
    let bands = bands.filter(|(_, loudest)| *loudest > 0);
    (0..count).map(move |i| {
        bands.map_or(0.0, |(bands, loudest)| {
            let below = f32::from(loudest) - level(&bands, (i as f32 + 0.5) / count as f32);
            1.0 - below / 255.0 * RANGE / SHOWN
        })
    })
}

/// Which notes sound now, from bass to treble.
pub fn spectrum(f: &mut Frame, app: &App, falling: &mut Falling, colors: &Colors, area: Rect) {
    let settings = app.settings.pane(Pane::Spectrum);
    let starts = starts(settings.bars, area);
    let heights = falling.follow(heard(app, starts.len()));
    if !app.playback.is_playing() {
        return;
    }
    let symbols = &app.settings.symbols.bars;
    for (x, height) in starts.zip(heights) {
        // A silent one keeps its place as a line.
        let eighths = (height * f32::from(area.height) * 8.0) as u16;
        let (eighths, accent, glow) = match eighths {
            0 => (1, colors.line, colors.line),
            _ => (eighths, colors.accent, colors.glow),
        };
        for up in 0..area.height.min(eighths.div_ceil(8)) {
            let fill = usize::from((eighths - up * 8).min(8));
            let color = blend(accent, glow, f32::from(up) / f32::from(area.height));
            for x in (x..x.saturating_add(settings.bars.bar)).take_while(|x| *x < area.right()) {
                let place = (x, area.bottom() - 1 - up);
                f.buffer_mut()[place].set_char(symbols[fill - 1]).set_style(color);
            }
        }
    }
}

/// The notes of the whole song: bass at the bottom, treble at the top.
#[derive(Default)]
pub struct Notes {
    /// The notes of this moment, beside them.
    pub now: Falling,
    /// The song, the size, how many moments it is a picture of and out of how
    /// many.
    of: Option<(PathBuf, Size, usize, usize)>,
    /// Two dots to a cell, one above the other, row after row from the top.
    dots: Vec<f32>,
}

impl Notes {
    pub fn draw(&mut self, f: &mut Frame, app: &mut App, colors: &Colors, area: Rect) {
        let framed = list::framed(f, app, colors, Pane::Notes, area);
        let mut inner = framed.inner();
        // As much air below as above.
        inner.height -= u16::from(framed.between().is_some());
        // Below the wave a moment stands where it does there.
        let wave = app.placed.panes.iter().find(|(pane, _)| *pane == Pane::Wave);
        let wave = wave.map(|(_, area)| timeline(app, *area));
        let (from, to) = wave
            .filter(|wave| wave.x >= inner.x && wave.right() <= inner.right())
            .map_or((inner.x + SCALE, inner.right()), |w| (w.x, w.right()));
        let area = Rect {
            x: from,
            width: to.saturating_sub(from),
            ..inner
        };
        app.hits.push((area, Hit::Timeline));
        if area.is_empty() || app.length() <= 0.0 {
            return;
        }
        if area.x >= inner.x + SCALE {
            let mut name = |y: u16, name: &'static str| {
                let place = Rect::new(area.x - SCALE, y, SCALE - 1, 1);
                f.render_widget(Line::styled(name, colors.quiet).right_aligned(), place);
            };
            for (hertz, tone) in TONES {
                let up = (hertz / LOWEST).ln() / (HIGHEST / LOWEST).ln();
                name(area.bottom() - 1 - (up * f32::from(area.height)) as u16, tone);
            }
            name(area.y, "Hz");
        }
        let beside = Rect {
            x: area.right() + 2,
            width: inner.right().saturating_sub(area.right() + 2),
            ..area
        };
        if beside.width > SCALE {
            if framed.heading.y < inner.y {
                let heading = Rect {
                    height: 1,
                    y: framed.heading.y,
                    ..beside
                };
                f.render_widget(Span::styled("Now", colors.text), heading);
            }
            self.moment(f, app, colors, beside);
        }
        if !self.is_ready(app, area.as_size()) {
            return;
        }
        let ground = colors.panel;
        let (stands, bright) = (app.settings.symbols.lines[1], colors.bright);
        let played = visible([
            ground,
            blend(ground, colors.glow, 0.3),
            blend(ground, colors.glow, 0.8),
            colors.accent,
            colors.bright,
        ]);
        let to_come = visible([
            ground,
            blend(ground, colors.line, 0.4),
            colors.line,
            blend(colors.line, colors.text, 0.3),
            blend(colors.line, colors.text, 0.6),
        ]);
        let playing = app.playback.is_playing();
        let head = match playing {
            true => (f64::from(area.width) * share(app)) as u16,
            false => 0,
        };
        let width = usize::from(area.width);
        for place in area.positions() {
            let (x, y) = (place.x - area.x, usize::from(place.y - area.y));
            let colors = if x < head { &played } else { &to_come };
            let dot = |y: usize| ramp(colors, self.dots[y * width + usize::from(x)]);
            // The terminal's own ground cannot be drawn with, only left alone.
            let (symbol, style) = match (dot(y * 2), dot(y * 2 + 1)) {
                (Color::Reset, Color::Reset) => (" ", Style::new()),
                (Color::Reset, below) => ("▄", Style::new().fg(below)),
                (above, below) => ("▀", Style::new().fg(above).bg(below)),
            };
            f.buffer_mut()[place].set_symbol(symbol).set_style(style);
            if playing && x == head {
                f.buffer_mut()[place].set_char(stands).set_style(bright);
            }
        }
    }

    /// What sounds now, each note in the row it has in the picture.
    fn moment(&mut self, f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
        let lengths = self.now.follow(heard(app, area.height.into()));
        for (up, length) in (0..).zip(lengths) {
            // A silent one keeps its place as a line.
            let eighths = (length * f32::from(area.width) * 8.0) as u16;
            for right in 0..eighths.max(1).div_ceil(8) {
                let fill = usize::from((eighths.max(1) - right * 8).min(8));
                let color = match eighths {
                    0 => colors.line,
                    _ => blend(colors.glow, colors.accent, f32::from(right) / f32::from(area.width)),
                };
                let place = (area.x + right, area.bottom() - 1 - up);
                f.buffer_mut()[place].set_symbol(LYING[fill - 1]).set_style(color);
            }
        }
    }

    /// Work the dots out again when what they show has changed.
    fn is_ready(&mut self, app: &App, size: Size) -> bool {
        let Some(analysis) = &app.analysis else { return false };
        let shape = analysis.shape();
        let of = Some((analysis.file.clone(), size, shape.bands.len(), moments(app)));
        if self.of == of {
            return true;
        }
        self.of = of;
        let (width, height) = (usize::from(size.width), usize::from(size.height) * 2);
        self.dots.clear();
        self.dots.resize(width * height, 0.0);
        let mut measured = Vec::with_capacity(self.dots.len());
        for x in 0..width {
            // Two moments show the grain that a mean over all of them would blur.
            let part = part(app, x, width);
            let quarter = part.len() / 4;
            let moments = [part.start + quarter, part.end - 1 - quarter].map(|at| shape.bands.get(at));
            let [Some(one), Some(two)] = moments else { break };
            for y in 0..height {
                let place = 1.0 - (y as f32 + 0.5) / height as f32;
                let dot = (level(one, place) + level(two, place)) / 2.0;
                self.dots[y * width + x] = dot;
                measured.push(dot);
            }
        }
        // From what is faint in this song to its loudest notes.
        let mut among = |share: f32| {
            let place = (measured.len() as f32 * share) as usize;
            let (.., value, _) = measured.select_nth_unstable_by(place, f32::total_cmp);
            *value
        };
        if self.dots.iter().all(|dot| *dot == 0.0) {
            return true;
        }
        let (faint, loud) = (among(FAINT), among(LOUD));
        for dot in &mut self.dots {
            *dot = ((*dot - faint) / (loud - faint).max(1.0)).clamp(0.0, 1.0);
        }
        true
    }
}

/// The terminal's own colour stands for bare ground. Louder than that, the step
/// below takes its place, so no note goes missing.
fn visible(mut steps: [Color; 5]) -> [Color; 5] {
    for i in 1..steps.len() {
        if steps[i] == Color::Reset {
            steps[i] = steps[i - 1];
        }
    }
    steps
}

/// A colour between those of a list, 0 to 1 from its first to its last.
fn ramp(colors: &[Color; 5], place: f32) -> Color {
    let place = place * (colors.len() - 1) as f32;
    let low = (place as usize).min(colors.len() - 2);
    blend(colors[low], colors[low + 1], place - low as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loud_notes_show_in_the_terminals_own_colours() {
        let (none, blue) = (Color::Reset, Color::Blue);
        assert_eq!(visible([none, none, blue, blue, none]), [none, none, blue, blue, blue]);
        assert_eq!(ramp(&visible([none, none, blue, blue, none]), 1.0), blue);
    }
}
