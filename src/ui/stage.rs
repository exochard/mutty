//! What plays: its name in large letters, and its line. The line is as high as
//! the song is loud, lit as far as it has come.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use image::{Rgba, RgbaImage};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::canvas::{Canvas, Cells};
use super::{blend, bold};
use crate::analysis::MOMENTS;
use crate::app::{App, Hit};
use crate::config::PaneStyle;
use crate::pictures::{Layer, Part};
use crate::queue::Repeat;
use crate::template::{Filled, Look, Slot};
use crate::text::{clock, width};

/// Between looks at a song that is still being heard.
const GROWTH: Duration = Duration::from_millis(66);
/// The mark for now is drawn anew no more often than this.
const LEAST: f64 = 0.04;
/// Pixels: how wide the mark for now is, and the gap after each bar.
const NOW: u32 = 3;
const GAP: u32 = 2;
/// How much of the line's height the loudest bar takes, and the least half of
/// a bar in pixels.
const TALLEST: f32 = 0.6;
const FLATTEST: f32 = 1.5;

fn slot(app: &App, slot: Slot) -> String {
    let song = app.subject();
    let p = &app.playback;
    match slot {
        Slot::Title => song.map(|s| s.title.clone()),
        Slot::Artist => song.map(|s| s.artist.clone()),
        Slot::Album => song.map(|s| s.album.clone()),
        Slot::Year => song.and_then(|s| s.year()).map(|y| y.to_string()),
        // As mpv decodes it, which a file's name does not always tell.
        Slot::Format if p.is_playing() && p.sample_rate > 0.0 => {
            let codec = p.codec.split('_').next().unwrap_or_default().to_uppercase();
            Some(format!("{codec} {} kHz", p.sample_rate / 1000.0))
        }
        Slot::Format => song.map(|s| s.format.clone()),
        Slot::State => {
            let states = [(p.is_playing() && p.paused, "paused"), (app.muted, "muted")];
            let on: Vec<&str> = states.into_iter().filter(|(on, _)| *on).map(|(_, name)| name).collect();
            Some(on.join("  "))
        }
        // Before it plays there is no moment to tell.
        Slot::Elapsed => p.is_playing().then(|| clock(p.position())),
        Slot::Length => song.map(|_| clock(app.length())),
        Slot::Left => song.map(|_| clock(app.length() - p.position())),
        Slot::Volume => Some(format!("{:.0}%", app.volume)),
        Slot::Shuffle => app.queue.shuffled.then(|| app.settings.symbols.shuffle.clone()),
        Slot::Repeat => match app.queue.repeat {
            Repeat::Off => None,
            Repeat::All => Some(app.settings.symbols.repeat.clone()),
            Repeat::One => Some(app.settings.symbols.repeat_one.clone()),
        },
        Slot::Number => app.queue.at().map(|at| format!("{}/{}", at + 1, app.queue.len())),
    }
    .unwrap_or_default()
}

/// Lines of text, each as large as it is meant to be.
pub fn title(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let mut y = area.y;
    for line in &style.text {
        let sizes = if c.large_text { line.sizes } else { [1; 2] };
        let high = sizes[0].max(sizes[1]);
        if y + high > area.bottom() {
            return;
        }
        words(
            c,
            app,
            Cells::of(area),
            y.into(),
            sizes,
            line.text.fill(|s| slot(app, s)),
        );
        y += high;
    }
}

/// How many cells the widest line of a title takes.
pub fn columns(app: &App, style: &PaneStyle) -> u16 {
    let lines = style.text.iter().map(|line| {
        let sizes = if app.large_text { line.sizes } else { [1; 2] };
        let (left, right) = line.text.fill(|s| slot(app, s));
        let long = |side: Filled, size| {
            let cells = side.iter().map(|(_, text)| cells(text, size));
            cells.fold(0, u16::saturating_add)
        };
        let (left, right) = (long(left, sizes[0]), long(right, sizes[1]));
        left.saturating_add(if right > 0 {
            right.saturating_add(2 * sizes[0])
        } else {
            0
        })
    });
    lines.max().unwrap_or(0)
}

/// Text from both sides, standing on one line. The left gives way when they do
/// not fit.
fn words(c: &mut Canvas, app: &App, at: Cells, y: i32, sizes: [u16; 2], (left, right): (Filled, Filled)) {
    let all = |side: &Filled| side.iter().map(|(_, text)| text.as_str()).collect::<String>();
    let of_right = c.size_of(&all(&right), sizes[1], at.width);
    let taken = cells(&all(&right), of_right);
    let mut place = Cells {
        x: at.end().saturating_sub(taken).max(at.x),
        width: taken.min(at.width),
    };
    let gap = if taken > 0 { 2 * sizes[0] } else { 0 };
    let mut rest = at.within(0, taken + gap);
    let of_left = c.size_of(&all(&left), sizes[0], rest.width);
    let ground = y + i32::from(of_left.max(of_right));
    for (look, text) in left {
        let style = styled(c, app, look);
        c.large(rest, ground - i32::from(of_left), &text, of_left, style);
        rest = rest.within(cells(&text, of_left), 0);
    }
    for (look, text) in right {
        let style = styled(c, app, look);
        c.large(place, ground - i32::from(of_right), &text, of_right, style);
        place = place.within(cells(&text, of_right), 0);
    }
}

/// How many cells a text takes in some size.
fn cells(text: &str, size: u16) -> u16 {
    (width(text) * usize::from(size)).min(u16::MAX.into()) as u16
}

fn styled(c: &Canvas, app: &App, look: Look) -> Style {
    let base = match look {
        Look { accent: true, .. } => c.colors.accent(c.colors.now).into(),
        Look { quiet: true, .. } => c.colors.quiet,
        // What waits stands back.
        Look { bold: true, .. } if app.playback.is_running() => c.colors.bright.into(),
        _ => c.colors.text.into(),
    };
    if look.bold { bold(base) } else { base }
}

/// The line of the song, kept while it does not change.
#[derive(Default)]
pub struct Wave {
    drawn: Option<Drawn>,
    now: Option<(Color, Arc<RgbaImage>)>,
    /// Steps it is drawn in from start to end.
    steps: u32,
}

/// One picture has the line lit above and unlit below.
struct Drawn {
    file: PathBuf,
    heard: usize,
    cells: (u16, u16),
    colors: [Color; 2],
    image: Arc<RgbaImage>,
}

impl Wave {
    pub fn next_change(&self, app: &App) -> Option<Duration> {
        let growing = app.analysis.as_ref().is_some_and(|a| !a.is_done());
        let step = app.length() / f64::from(self.steps.max(1));
        let moving = (app.playback.is_running() && step > 0.0).then(|| {
            let left = step - app.playback.position() % step;
            Duration::from_secs_f64(left.max(LEAST))
        });
        growing.then_some(GROWTH).into_iter().chain(moving).min()
    }

    /// The times above the line, or at both of its ends where there is one row
    /// for all of it.
    pub fn draw(&mut self, c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
        if app.subject().is_none() {
            return;
        }
        let mut place = area;
        if let Some(line) = style.text.first() {
            let (left, right) = line.text.fill(|s| slot(app, s));
            if area.height == 1 {
                let longest = [&left, &right].map(|side| side.iter().map(|(_, text)| width(text)).sum::<usize>());
                let ends = longest.into_iter().max().unwrap_or(0) as u16 + 2;
                place.x += ends.min(area.width / 3);
                place.width -= ends.min(area.width / 3) * 2;
            } else {
                place.height = 2.min(area.height - 1);
                place.y = area.bottom() - place.height;
            }
            let sizes = line
                .sizes
                .map(|size| size.min(area.height.saturating_sub(place.height).max(1)));
            words(c, app, Cells::of(area), area.y.into(), sizes, (left, right));
        }
        let length = Some(app.length()).filter(|length| *length > 0.0 && app.playback.is_playing());
        let share = length.map(|length| (app.playback.position() / length).clamp(0.0, 1.0));
        let levels = match &app.analysis {
            Some(analysis) => levels(&analysis.powers(), app.length(), place.width.into()),
            None => levels(&[], app.length(), place.width.into()),
        };
        // Stopped or paused, all of it is unlit.
        let lit = match app.playback.is_running() {
            true => c.colors.accent(c.colors.now),
            false => blend(c.colors.line, c.colors.text, 0.35),
        };
        c.hit(Cells::of(place), place.y.into(), place.height, Hit::Timeline);
        if c.pictures.are_placed() {
            self.lay(c, app, place, &levels, share, lit);
        } else {
            self.steps = place.width.into();
            letters(c, app, place, &levels, share, lit);
        }
    }

    fn lay(&mut self, c: &mut Canvas, app: &App, area: Rect, levels: &[f32], share: Option<f64>, lit: Color) {
        let Some(song) = app.subject() else { return };
        let cell = c.pictures.cell();
        let heard = app.analysis.as_ref().map_or(0, |a| a.powers().len());
        let colors = [lit, c.colors.line];
        let cells = (area.width, area.height);
        let is_same = |d: &Drawn| d.file == song.path && (d.heard, d.cells, d.colors) == (heard, cells, colors);
        if !self.drawn.as_ref().is_some_and(is_same) {
            let size = [cell.width, cell.height * area.height].map(u32::from);
            self.drawn = Some(Drawn {
                file: song.path.clone(),
                heard,
                cells,
                colors,
                image: Arc::new(bars(levels, size, colors)),
            });
        }
        let Some(drawn) = &self.drawn else { return };
        let (width, height) = (drawn.image.width(), drawn.image.height() / 2);
        self.steps = width;
        let past = (share.unwrap_or(0.0) * f64::from(width)) as u32;
        // Both parts meet at the edge of a cell, which the mark covers.
        let met = past / u32::from(cell.width) * u32::from(cell.width);
        let part = |x, y, width| Part {
            x,
            y,
            width,
            height,
            ..Part::default()
        };
        let at = |x: u32| (area.x + (x / u32::from(cell.width)) as u16, area.y);
        c.lay(&drawn.image, (area.x, area.y), part(0, 0, met), Layer::Line);
        c.lay(&drawn.image, at(met), part(met, height, width - met), Layer::Line);
        if share.is_none() {
            return;
        }
        let now = match &self.now {
            Some((color, image)) if *color == c.colors.bright && image.height() == height => image.clone(),
            _ => Arc::new(RgbaImage::from_pixel(NOW, height, pixel(c.colors.bright))),
        };
        self.now = Some((c.colors.bright, now.clone()));
        let past = past.min(width.saturating_sub(NOW));
        let right = (past % u32::from(cell.width)) as u16;
        c.lay(
            &now,
            at(past),
            Part {
                right,
                ..part(0, 0, NOW)
            },
            Layer::Mark,
        );
    }
}

/// A colour as pictures have it.
pub fn pixel(color: Color) -> Rgba<u8> {
    match color {
        Color::Rgb(r, g, b) => Rgba([r, g, b, 255]),
        // The terminal's own colours are not known; this is between them.
        _ => Rgba([150, 150, 150, 255]),
    }
}

/// How loud each of so many parts of a song is, from 0 for its quietest to 1.
/// What has not been heard yet is as flat as silence.
fn levels(powers: &[f32], length: f64, count: usize) -> Vec<f32> {
    let mut levels = vec![0.0; count];
    if powers.is_empty() {
        return levels;
    }
    let all = ((length * MOMENTS as f64) as usize).max(powers.len()).max(1);
    let mean = |i: usize| {
        let from = i * all / count;
        let part = powers.get(from..((i + 1) * all / count).max(from + 1).min(powers.len()))?;
        // The last one heard can end just where another begins.
        let part = Some(part).filter(|part| !part.is_empty())?;
        Some((part.iter().sum::<f32>() / part.len() as f32).sqrt())
    };
    let heard: Vec<f32> = (0..count).map_while(mean).collect();
    let near = |i: usize| {
        let at = |i: usize| heard[i.min(heard.len() - 1)];
        at(i.saturating_sub(1)) * 0.2 + at(i) * 0.6 + at(i + 1) * 0.2
    };
    let smooth: Vec<f32> = (0..heard.len()).map(near).collect();
    let mut sorted = smooth.clone();
    sorted.sort_unstable_by(f32::total_cmp);
    let share = |share: f32| {
        sorted
            .get((sorted.len() as f32 * share) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    let (low, high) = (share(0.03), share(0.99));
    for (level, power) in levels.iter_mut().zip(smooth) {
        *level = ((power - low) / (high - low).max(1e-6)).clamp(0.0, 1.0).powf(1.3);
    }
    levels
}

/// A bar for every cell, once in each of two colours, one above the other.
fn bars(levels: &[f32], [cell, height]: [u32; 2], colors: [Color; 2]) -> RgbaImage {
    let colors = colors.map(pixel);
    let middle = (height as f32 - 1.0) / 2.0;
    RgbaImage::from_fn(cell * levels.len() as u32, height * 2, |x, y| {
        let level = levels[(x / cell) as usize];
        let half = ((0.08 + 0.92 * level) * height as f32 * TALLEST / 2.0).round() + 0.5;
        let is_on = ((y % height) as f32 - middle).abs() <= half.max(FLATTEST);
        match is_on && x % cell < cell.saturating_sub(GAP).max(1) {
            true => colors[(y / height) as usize],
            false => Rgba([0; 4]),
        }
    })
}

/// The same with the terminal's own letters.
fn letters(c: &mut Canvas, app: &App, area: Rect, levels: &[f32], share: Option<f64>, lit: Color) {
    let past = share.map(|share| (share * f64::from(area.width)) as u16);
    let bars = app.settings.symbols.bars;
    for (x, level) in (0..area.width).zip(levels) {
        let color = match x {
            _ if Some(x) == past => c.colors.bright,
            _ if past.is_some_and(|past| x < past) => lit,
            _ => c.colors.line,
        };
        let filled = 1 + (level * (f32::from(area.height) * 8.0 - 1.0)).round() as u16;
        for y in 0..area.height {
            let here = filled.saturating_sub(y * 8).min(8);
            let place = (area.x + x, area.bottom() - 1 - y);
            if let Some(cell) = c.f.buffer_mut().cell_mut(place).filter(|_| here > 0) {
                cell.set_char(bars[usize::from(here) - 1]).set_fg(color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_are_as_high_as_it_is_loud() {
        let [lit, unlit] = [Color::Rgb(9, 0, 0), Color::Rgb(0, 9, 0)];
        let image = bars(&[0.0, 1.0], [7, 30], [lit, unlit]);
        let high = |x: u32, rows: std::ops::Range<u32>| rows.filter(|y| image.get_pixel(x, *y).0[3] > 0).count();
        assert_eq!((image.width(), image.height()), (14, 60));
        assert_eq!((high(0, 0..30), high(7, 0..30), high(7, 30..60)), (4, 20, 20));
        assert_eq!(high(6, 0..60), 0);
        assert_eq!((image.get_pixel(8, 15).0[0], image.get_pixel(8, 45).0[1]), (9, 9));
    }

    #[test]
    fn a_song_that_is_half_heard_is_flat_where_it_goes_on() {
        // It has been heard up to just where one of the parts begins.
        for heard in 1..=20usize {
            let powers: Vec<f32> = (0..heard).map(|i| (i % 3) as f32).collect();
            let levels = levels(&powers, 20.0 / MOMENTS as f64, 10);
            assert!(levels.iter().all(|level| (0.0..=1.0).contains(level)), "{levels:?}");
            assert!(
                levels[heard.div_ceil(2)..].iter().all(|level| *level == 0.0),
                "{levels:?}"
            );
        }
    }

    #[test]
    fn a_song_nobody_has_heard_is_flat() {
        assert_eq!(levels(&[], 60.0, 3), [0.0; 3]);
        assert!(levels(&[], 0.0, 0).is_empty());
    }
}
