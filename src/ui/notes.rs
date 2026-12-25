//! The notes of the song as they come: a stroke for each, as long as it is held,
//! as high as its pitch and as thick as it is loud. They move to the left edge,
//! where what sounds lights up, and come out of the ground at the right.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use image::{Rgba, RgbaImage};
use ratatui::layout::{Rect, Size};
use ratatui::style::Color;

use super::canvas::Canvas;
use crate::app::App;
use crate::config::{Paint, PaneStyle};
use crate::notes::{Found, MOMENTS, Note};
use crate::pictures::{Layer, Part};

/// Pixels of a piece of the picture, which is drawn when it comes into sight.
const PIECE: u32 = 1024;
/// Pixels they move at a time.
const STEP: f64 = 2.0;
/// Rows of pixels in a cell for which the sizes below are meant.
const CELL: f32 = 15.0;
/// Half as thick as the quietest note, and what the loudest has more.
const THIN: f32 = 0.92;
const THICK: f32 = 1.93;
/// How far the light of a note spills over, and how much of it.
const SPILL: f32 = 6.0;
const SPILLED: f32 = 0.13;
/// Of the brightest that a pixel can be, so that the lights stand out.
const BRIGHTEST: f32 = 0.92;
/// How far a light reaches around a note that sounds, and in how many steps it
/// can be brighter.
const LIGHT: f32 = 30.0;
const LIGHTS: usize = 6;
/// Notes nearer to each other than this share one light.
const APART: f32 = 16.0;
/// Cells over which they come out of the ground.
const VEIL: u16 = 40;

/// What a piece looks like.
#[derive(Clone, PartialEq)]
struct Look {
    file: PathBuf,
    height: u32,
    cell: Size,
    speed: u16,
    /// Of the lowest and the highest pitch, which tell all between them.
    colors: [Color; 2],
}

/// Where the veil lies, and on what.
#[derive(Clone, PartialEq)]
struct Behind {
    area: Rect,
    cell: Size,
    color: Color,
    scene: Option<*const RgbaImage>,
}

/// The lights from the faintest to the brightest.
struct Lights {
    color: Color,
    cell: Size,
    images: Vec<Arc<RgbaImage>>,
}

/// What stays between drawings.
#[derive(Default)]
pub struct Roll {
    look: Option<Look>,
    pieces: HashMap<u32, Arc<RgbaImage>>,
    veil: Option<(Behind, Arc<RgbaImage>)>,
    lights: Option<Lights>,
    /// Pixels a second while they move.
    pace: f64,
}

impl Roll {
    pub fn next_change(&self, app: &App) -> Option<Duration> {
        let moves = app.playback.is_running() && self.pace > 0.0;
        moves.then(|| Duration::from_secs_f64(STEP / self.pace))
    }

    /// Nothing moves until it is drawn again.
    pub fn rest(&mut self) {
        self.pace = 0.0;
    }

    pub fn draw(&mut self, c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect, scene: Option<&Arc<RgbaImage>>) {
        let song = app.queue.current().filter(|_| app.playback.is_playing());
        let notes = song.and_then(|song| app.notes.iter().find(|notes| notes.file == song.path));
        let Some((notes, found)) = notes.and_then(|notes| Some((notes, notes.found()?))) else {
            return;
        };
        let cell = c.pictures.cell();
        let [wide, high] = [cell.width.max(1), cell.height.max(1)].map(u32::from);
        let (width, height) = (u32::from(area.width) * wide, u32::from(area.height) * high);
        let look = Look {
            file: notes.file.clone(),
            height,
            cell,
            speed: style.speed,
            colors: [c.colors.pitch(0.0), c.colors.pitch(1.0)],
        };
        if self.look.as_ref() != Some(&look) {
            self.pieces.clear();
            self.look = Some(look);
        }
        self.pace = f64::from(style.speed) * f64::from(wide);
        let paper = Paper {
            found,
            size: (PIECE, height),
            pace: self.pace as f32 / MOMENTS as f32,
            scale: high as f32 / CELL,
        };

        let at = app.playback.position() * self.pace;
        let gone = (at / STEP).round() as u32 * STEP as u32;
        let shown = gone / PIECE..(gone + width).div_ceil(PIECE);
        self.pieces.retain(|piece, _| shown.contains(piece));
        for piece in shown {
            let drawn = self.pieces.entry(piece);
            let image = drawn.or_insert_with(|| Arc::new(paper.piece(piece, |place| c.colors.pitch(place))));
            let from = piece * PIECE;
            let (x, to) = (gone.saturating_sub(from), from.saturating_sub(gone));
            let part = Part {
                x,
                width: (PIECE - x).min(width - to),
                height,
                right: (to % wide) as u16,
                ..Part::default()
            };
            c.lay(image, (area.x + (to / wide) as u16, area.y), part, Layer::Line);
        }
        self.veil(c, area, scene);
        if app.playback.is_running() {
            let moment = (app.playback.position() * MOMENTS as f64) as usize;
            self.light(c, area, &paper.sounding(moment));
        }
    }

    /// At the right they come out of what lies behind them, as far as that is
    /// known.
    fn veil(&mut self, c: &mut Canvas, area: Rect, scene: Option<&Arc<RgbaImage>>) {
        let cell = c.pictures.cell();
        let color = c.colors.ground();
        let scene = scene.filter(|_| c.colors.background == Paint::Cover);
        if !matches!(color, Color::Rgb(..)) {
            return;
        }
        let area = Rect {
            x: area.right() - VEIL.min(area.width / 2),
            width: VEIL.min(area.width / 2),
            ..area
        };
        let behind = Behind {
            area,
            cell,
            color,
            scene: scene.map(Arc::as_ptr),
        };
        if self.veil.as_ref().is_none_or(|(known, _)| *known != behind) {
            let [left, top] = [area.x * cell.width, area.y * cell.height].map(u32::from);
            let [width, height] = [area.width * cell.width, area.height * cell.height].map(u32::from);
            let flat = super::stage::pixel(color);
            let image = RgbaImage::from_fn(width, height, |x, y| {
                let behind = scene.and_then(|scene| scene.get_pixel_checked(left + x, top + y));
                let Rgba([r, g, b, _]) = *behind.unwrap_or(&flat);
                let place = (x + 1) as f32 / width as f32;
                Rgba([r, g, b, (place * place * (3.0 - 2.0 * place) * 255.0).round() as u8])
            });
            self.veil = Some((behind, Arc::new(image)));
        }
        if let Some((_, image)) = &self.veil {
            let part = Part {
                width: image.width(),
                height: image.height(),
                ..Part::default()
            };
            c.lay(image, (area.x, area.y), part, Layer::Veil);
        }
    }

    /// A light at the edge for what sounds.
    fn light(&mut self, c: &mut Canvas, area: Rect, sounding: &[(f32, f32)]) {
        let cell = c.pictures.cell();
        let color = super::blend(c.colors.bright, c.colors.pitch(1.0), 0.85);
        let is_same = |lights: &Lights| (lights.color, lights.cell) == (color, cell);
        if !self.lights.as_ref().is_some_and(is_same) {
            let scale = f32::from(cell.height) / CELL;
            let images = (1..=LIGHTS).map(|step| Arc::new(light(step as f32 / LIGHTS as f32, scale, color)));
            let images = images.collect();
            self.lights = Some(Lights { color, cell, images });
        }
        let Some(Lights { images, .. }) = &self.lights else {
            return;
        };
        for (y, bright) in sounding {
            let image = &images[((bright * LIGHTS as f32) as usize).min(LIGHTS - 1)];
            let half = (image.width() / 2) as i32;
            // Where the window ends the light is cut.
            let place = |edge: u16, of: u16, middle: i32| {
                let from = i32::from(edge) * i32::from(of) + middle - half;
                let cut = (-from).max(0) as u32;
                let from = from.max(0) as u16;
                (from / of.max(1), from % of.max(1), cut)
            };
            let (x, right, cut_x) = place(area.x, cell.width, 0);
            let (y, down, cut_y) = place(area.y, cell.height, y.round() as i32);
            let part = Part {
                x: cut_x,
                y: cut_y,
                width: image.width() - cut_x.min(image.width()),
                height: image.height() - cut_y.min(image.height()),
                right,
                down,
            };
            c.lay(image, (x, y), part, Layer::Mark);
        }
    }
}

/// What the notes are drawn on.
struct Paper<'a> {
    found: &'a Found,
    /// Pixels of a piece.
    size: (u32, u32),
    /// Pixels a moment.
    pace: f32,
    /// How large everything is.
    scale: f32,
}

impl Paper<'_> {
    /// How far from the top a pitch is, in pixels.
    fn row(&self, pitch: f32) -> f32 {
        let (low, high) = self.found.reach;
        let height = self.size.1 as f32;
        let free = height * 0.12;
        (height - free * 2.0) * (1.0 - (pitch - low) / (high - low).max(1.0)) + free
    }

    /// The notes that sound in a moment, loudest first: the row and the light of
    /// each.
    fn sounding(&self, moment: usize) -> Vec<(f32, f32)> {
        let begun = self.found.notes.partition_point(|note| note.start <= moment);
        let mut all: Vec<(f32, f32)> = self.found.notes[..begun]
            .iter()
            .filter(|note| note.end() > moment)
            .map(|note| {
                let at = moment - note.start;
                let edges = ((at + 1) as f32 / 4.0).min((note.pitch.len() - at) as f32 / 6.0);
                (self.row(note.pitch[at]), edges.min(1.0) * (0.35 + 0.65 * note.loud[at]))
            })
            .collect();
        all.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut lights: Vec<(f32, f32)> = Vec::new();
        for note in all {
            if lights.iter().all(|(row, _)| (row - note.0).abs() >= APART * self.scale) {
                lights.push(note);
            }
        }
        lights
    }

    /// One piece of the picture. Its colour goes by the height, so all there is
    /// to work out is how much of it each pixel has.
    fn piece(&self, piece: u32, color: impl Fn(f32) -> Color) -> RgbaImage {
        let (width, height) = self.size;
        // What is beside the piece spills into it.
        let around = (SPILL * self.scale * 3.0).ceil() as usize;
        let wide = width as usize + around * 2;
        let from = (piece * width) as f32 - around as f32;
        let mut ink = vec![0.0f32; wide * height as usize];
        for note in &self.found.notes {
            self.stroke(note, from, wide, &mut ink);
        }
        ink.iter_mut().for_each(|ink| *ink *= BRIGHTEST);
        let spilled = blurred(&ink, wide, SPILL * self.scale);
        let place = |y: u32| 1.0 - y as f32 / height as f32;
        let shades: Vec<Rgba<u8>> = (0..height).map(|y| super::stage::pixel(color(place(y)))).collect();
        let mut noise = 0x9e37_79b9u32;
        RgbaImage::from_fn(width, height, |x, y| {
            let i = y as usize * wide + around + x as usize;
            // Without the grain a soft light has rings.
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let ink = (ink[i] + SPILLED * spilled[i]).min(1.0) * 255.0;
            let grain = noise as f32 / u32::MAX as f32;
            let Rgba([r, g, b, _]) = shades[y as usize];
            Rgba([r, g, b, if ink > 0.05 { (ink + grain) as u8 } else { 0 }])
        })
    }

    /// One note, its ends round and its light as it is loud.
    fn stroke(&self, note: &Note, from: f32, wide: usize, ink: &mut [f32]) {
        let peak = note.loud.iter().copied().fold(0.0, f32::max);
        let thick = ((THIN + THICK * peak.powf(1.3)) * self.scale).max(0.5);
        let start = note.start as f32 * self.pace - from;
        let long = (note.pitch.len() as f32 * self.pace).max(thick * 2.0 + 1.0) as usize;
        if start >= wide as f32 || start + long as f32 <= 0.0 {
            return;
        }
        let last = note.pitch.len() - 1;
        let between = |values: &[f32], i: usize| {
            let at = i as f32 * last as f32 / (long - 1).max(1) as f32;
            let (a, b) = (values[at as usize], values[(at as usize + 1).min(last)]);
            a + (b - a) * at.fract()
        };
        let row = |i: usize| self.row(between(&note.pitch, i));
        let first = start.floor() as isize;
        let seen: Range<usize> = (-first).max(0) as usize..long.min((wide as isize - first).max(0) as usize);
        for i in seen {
            let edge = (i as f32 + 0.5).min(long as f32 - i as f32 - 0.5);
            let half = (thick * thick - (thick - edge).max(0.0).powi(2)).max(0.0).sqrt();
            let middle = row(i);
            // Where it climbs it is measured across, not straight down.
            let climb = (row((i + 1).min(long - 1)) - row(i.saturating_sub(1))) / 2.0;
            let lean = 1.0 / (1.0 + climb * climb).sqrt();
            let reach = thick / lean + 1.0;
            let light = 0.6 + 0.4 * between(&note.loud, i);
            let x = (first + i as isize) as usize;
            let rows = (middle - reach).max(0.0) as usize..=(middle + reach).max(0.0) as usize;
            for y in rows.take_while(|y| *y < self.size.1 as usize) {
                let covers = (half + 0.5 - (y as f32 - middle).abs() * lean).clamp(0.0, 1.0) * light;
                let ink = &mut ink[y * wide + x];
                *ink = covers + *ink * (1.0 - covers);
            }
        }
    }
}

/// The same out of focus.
fn blurred(ink: &[f32], wide: usize, soft: f32) -> Vec<f32> {
    if soft < 1.0 {
        return vec![0.0; ink.len()];
    }
    let reach = (soft * 3.0).ceil() as usize;
    let share = |i: usize| (-0.5 * (i as f32 / soft).powi(2)).exp();
    let whole = share(0) + 2.0 * (1..=reach).map(share).sum::<f32>();
    let shares: Vec<f32> = (0..=reach).map(|i| share(i) / whole).collect();
    let mut across = vec![0.0; ink.len()];
    for (from, to) in ink.chunks_exact(wide).zip(across.chunks_exact_mut(wide)) {
        for (i, share) in shares.iter().enumerate() {
            for x in 0..wide - i {
                to[x] += from[x + i] * share;
                if i > 0 {
                    to[x + i] += from[x] * share;
                }
            }
        }
    }
    let mut down = vec![0.0; ink.len()];
    let rows = ink.len() / wide;
    for y in 0..rows {
        let near = y.saturating_sub(reach)..(y + reach + 1).min(rows);
        for from in near {
            let share = shares[from.abs_diff(y)];
            let row = &across[from * wide..(from + 1) * wide];
            for (to, ink) in down[y * wide..(y + 1) * wide].iter_mut().zip(row) {
                *to += ink * share;
            }
        }
    }
    down
}

/// A point of light with a glow around it.
fn light(bright: f32, scale: f32, color: Color) -> RgbaImage {
    let reach = LIGHT * scale;
    let side = (reach * 2.0).ceil() as u32 | 1;
    let Rgba([r, g, b, _]) = super::stage::pixel(color);
    RgbaImage::from_fn(side, side, |x, y| {
        let middle = (side / 2) as f32;
        let away = (x as f32 - middle).hypot(y as f32 - middle);
        let core = ((1.2 + 2.4 * bright) * scale.max(0.5) - away).clamp(0.0, 1.0);
        let soft = (4.0 + 7.0 * bright) * scale;
        let glow = 0.42 * bright * (-(away / soft).powi(2)).exp() * (1.0 - away / reach).clamp(0.0, 1.0);
        Rgba([r, g, b, (core.max(glow) * 255.0) as u8])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found() -> Found {
        let note = |start: usize, long: usize, pitch: f32, loud: f32| Note {
            start,
            pitch: vec![pitch; long],
            loud: vec![loud; long],
        };
        Found {
            notes: vec![
                note(0, 60, 100.0, 1.0),
                note(30, 60, 200.0, 0.4),
                note(30, 60, 205.0, 0.8),
            ],
            reach: (50.0, 250.0),
        }
    }

    fn paper(found: &Found) -> Paper<'_> {
        Paper {
            found,
            size: (100, 75),
            pace: 2.0,
            scale: 1.0,
        }
    }

    #[test]
    fn a_note_is_a_stroke_at_its_height() {
        let found = found();
        let paper = paper(&found);
        let ink = |piece: u32, x: u32, pitch: f32| {
            let image = paper.piece(piece, |_| Color::Rgb(9, 9, 9));
            image.get_pixel(x, paper.row(pitch).round() as u32).0[3]
        };
        // It goes on in the next piece, and ends there.
        assert!(ink(0, 50, 100.0) > 200 && ink(1, 10, 100.0) > 200 && ink(1, 60, 100.0) < 60);
        assert!(ink(0, 30, 205.0) < 60 && ink(0, 80, 205.0) > 120);
        assert!(paper.row(200.0) < paper.row(100.0));
    }

    #[test]
    fn neighbours_share_one_light() {
        let found = found();
        let paper = paper(&found);
        assert_eq!(paper.sounding(10).len(), 1);
        let both = paper.sounding(40);
        assert_eq!(both.len(), 2, "{both:?}");
        assert_eq!(both[1].0, paper.row(205.0));
        assert!(paper.sounding(95).is_empty());
    }

    #[test]
    fn a_blur_keeps_the_light_there_is() {
        let mut ink = vec![0.0; 100 * 60];
        ink[30 * 100 + 50] = 1.0;
        let soft = blurred(&ink, 100, 3.0);
        assert!((soft.iter().sum::<f32>() - 1.0).abs() < 0.001);
        assert!(soft[30 * 100 + 50] > soft[30 * 100 + 53] && soft[33 * 100 + 50] == soft[30 * 100 + 53]);
    }
}
