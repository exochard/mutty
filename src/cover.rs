//! Covers: where a record keeps its own, the colour it is remembered by, and
//! the pictures the screen is made of.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use image::imageops::FilterType;
use image::{Rgb, Rgb32FImage, RgbImage, Rgba, RgbaImage, imageops};
use lofty::prelude::*;
use ratatui::style::Color;

use crate::dots;
use crate::gallery::Cut;
use crate::library::tags;
use crate::term::contain;

/// A sleeve that is not in hand keeps this much of its light.
const FAR: f32 = 0.55;
/// How much sharper a cover gets that has been made small.
const CRISP: f32 = 0.9;
/// One part in so many of a cover is cut off all around: scans often end with a
/// line of the paper below.
const RIM: u32 = 100;

/// The colour a cover is remembered by, without its lightness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tint {
    chroma: f32,
    hue: f32,
    /// How much of the colour the dark grounds take.
    depth: f32,
}

/// What a colour from a cover is used for.
#[derive(Clone, Copy, Debug)]
pub enum Ink {
    Text,
    Bright,
    Quiet,
    /// The part of a song that is still to come.
    Line,
    /// The lines between the panes.
    Frame,
    /// Below the row that the keys act on.
    Cursor,
}

impl Tint {
    /// Lamp light, for covers without a colour of their own.
    pub const LAMP: Tint = Tint {
        chroma: 0.07,
        hue: 1.15,
        depth: 0.2,
    };

    /// Of all colours in a cover the one that stands out, kept soft.
    fn of(cover: &RgbImage) -> Self {
        let small = imageops::thumbnail(cover, 80, 80);
        let weight = |shade: &([u8; 3], usize)| {
            let (lightness, a, b) = to_oklab(shade.0);
            let is_seen = (0.3..0.92).contains(&lightness);
            let much = (shade.1 as f32).powf(0.45) * (a.hypot(b) - 0.025).max(0.0);
            (much * if is_seen { 1.0 } else { 0.35 }, a, b)
        };
        let shades = shades(small.pixels().map(|p| p.0).collect());
        let best = shades.iter().map(weight).max_by(|x, y| x.0.total_cmp(&y.0));
        match best {
            Some((much, a, b)) if much > 0.0 => Tint {
                chroma: (a.hypot(b) * 0.8).clamp(0.045, 0.085),
                hue: b.atan2(a),
                depth: 1.0,
            },
            _ => Tint::LAMP,
        }
    }

    /// For its name, its mark and its line, to be read on a dark or a light
    /// ground.
    pub fn accent(self, on_light: bool) -> Color {
        self.shade(if on_light { 0.5 } else { 0.76 }, 1.0)
    }

    /// For words and lines, to be read on a dark or a light ground.
    pub fn ink(self, ink: Ink, on_light: bool) -> Color {
        // Lightness, and how much of the colour is in it.
        let (dark, light) = match ink {
            Ink::Text => ((0.80, 0.4), (0.36, 0.4)),
            Ink::Bright => ((0.965, 0.15), (0.20, 0.3)),
            Ink::Quiet => ((0.63, 0.45), (0.52, 0.4)),
            Ink::Line => ((0.47, 0.5), (0.70, 0.4)),
            Ink::Frame => ((0.36, 0.55), (0.76, 0.35)),
            Ink::Cursor => ((0.82, 0.75), (0.32, 0.7)),
        };
        let (lightness, share) = if on_light { light } else { dark };
        // Of a cover without a colour only the warmth of a lamp.
        self.shade(lightness, share * (1.0 + self.depth) / 2.0)
    }

    /// Below the whole window while the song plays.
    pub fn ground(self) -> Color {
        self.shade(0.165, 0.42 * self.depth)
    }

    /// Below the record that is open.
    pub fn sheet(self) -> Color {
        self.shade(0.243, 0.5 * self.depth)
    }

    /// Below a row that a list stays on.
    pub fn raised(self) -> Color {
        self.shade(0.3, 0.6 * self.depth)
    }

    /// The one of a colour that is given.
    pub fn like(color: Color) -> Self {
        let Color::Rgb(r, g, b) = color else {
            // The terminal's own are not known, and grey goes with all of them.
            return Tint {
                chroma: 0.0,
                ..Tint::LAMP
            };
        };
        let (_, a, b) = to_oklab([r, g, b]);
        Tint {
            chroma: a.hypot(b),
            hue: b.atan2(a),
            depth: 1.0,
        }
    }

    /// For a pitch between the lowest, 0, and the highest, 1: the hue turns a
    /// little around that of the record, and what is high is pale.
    pub fn pitch(self, place: f32, on_light: bool) -> Color {
        // Lightness, how much colour, and how far the hue is turned.
        const STEPS: [[f32; 3]; 5] = [
            [0.50, 1.0, -0.7],
            [0.60, 1.15, -0.35],
            [0.72, 1.15, 0.0],
            [0.82, 0.8, 0.2],
            [0.89, 0.4, 0.4],
        ];
        let at = place.clamp(0.0, 1.0) * (STEPS.len() - 1) as f32;
        let below = (at as usize).min(STEPS.len() - 2);
        let mix = |i: usize| STEPS[below][i] + (STEPS[below + 1][i] - STEPS[below][i]) * (at - below as f32);
        let lightness = if on_light { 0.2 + mix(0) * 0.45 } else { mix(0) };
        let hue = self.hue + mix(2);
        Tint { hue, ..self }.shade(lightness, mix(1))
    }

    fn shade(self, lightness: f32, share: f32) -> Color {
        let chroma = self.chroma * share;
        let rgb = from_oklab(lightness, chroma * self.hue.cos(), chroma * self.hue.sin());
        let [r, g, b] = rgb.map(|c| (gamma(c.clamp(0.0, 1.0)) * 255.0).round() as u8);
        Color::Rgb(r, g, b)
    }
}

/// The cover of a record, decoded.
pub struct Cover {
    /// `None` for a record without a cover, or with one that cannot be read.
    image: Option<RgbImage>,
    pub tint: Tint,
}

impl Cover {
    pub fn is_bare(&self) -> bool {
        self.image.is_none()
    }

    pub fn of(songs: &[PathBuf]) -> Self {
        let image = of_record(songs).and_then(|bytes| contain(|| image::load_from_memory(&bytes).ok()).flatten());
        let image = image.map(|image| {
            let side = image.width().min(image.height());
            let left = side - side / RIM * 2;
            let (x, y) = ((image.width() - left) / 2, (image.height() - left) / 2);
            image.crop_imm(x, y, left, left).into_rgb8()
        });
        Cover {
            tint: image.as_ref().map_or(Tint::LAMP, Tint::of),
            image,
        }
    }

    /// The cover as it is painted.
    pub fn sleeve(&self, cut: &Cut) -> RgbaImage {
        let [wide, high] = cut.size;
        let mut sleeve = match &self.image {
            Some(image) => crisp(&small(image, wide, high)),
            None => self.plain(wide, high),
        };
        if cut.cell == [dots::ACROSS, dots::DOWN] {
            dots::settle(&mut sleeve);
        }
        if cut.is_far {
            for pixel in sleeve.pixels_mut() {
                let [r, g, b, a] = pixel.0;
                let [r, g, b] = [r, g, b].map(|c| (f32::from(c) * FAR) as u8);
                pixel.0 = [r, g, b, a];
            }
        }
        sleeve
    }

    /// A sleeve nobody has printed on, a little lighter towards the top.
    fn plain(&self, wide: u32, high: u32) -> RgbaImage {
        let [top, bottom] = [self.tint.raised(), self.tint.ground()].map(channels);
        RgbaImage::from_fn(wide, high, |_, y| {
            let place = y as f32 / high as f32;
            let mix = |i: usize| (top[i] + (bottom[i] - top[i]) * place).round() as u8;
            Rgba([mix(0), mix(1), mix(2), 255])
        })
    }
}

/// A cover with fewer pixels, each with the mean light of those it stands for.
fn small(image: &RgbImage, wide: u32, high: u32) -> Rgb32FImage {
    // Blocks of pixels first, three or more to every dot: the light of all of
    // them would take four times the room of the cover.
    let block = (image.width() / (wide * 3)).min(image.height() / (high * 3)).max(1);
    let (across, down) = (image.width().div_ceil(block), image.height().div_ceil(block));
    let light = Rgb32FImage::from_fn(across, down, |x, y| {
        let (left, top) = (x * block, y * block);
        let (mut sum, mut count) = ([0.0; 3], 0.0);
        for y in top..(top + block).min(image.height()) {
            for x in left..(left + block).min(image.width()) {
                let one = image.get_pixel(x, y).0.map(linear);
                sum = std::array::from_fn(|c| sum[c] + one[c]);
                count += 1.0;
            }
        }
        Rgb(sum.map(|c| c / count))
    });
    imageops::resize(&light, wide, high, FilterType::Triangle)
}

/// Bring back the edges that got lost on the way. Nothing gets lighter or darker
/// than what is around it, or every edge would have a halo.
fn crisp(light: &Rgb32FImage) -> RgbaImage {
    let (wide, high) = light.dimensions();
    let seen: Vec<f32> = light
        .pixels()
        .map(|p| gamma(p.0[0] * 0.21 + p.0[1] * 0.72 + p.0[2] * 0.07))
        .collect();
    RgbaImage::from_fn(wide, high, |x, y| {
        let at = |x: u32, y: u32| seen[(y * wide + x) as usize];
        let (mut low, mut top, mut sum, mut count) = (f32::MAX, 0.0f32, 0.0, 0.0);
        for y in y.saturating_sub(1)..(y + 2).min(high) {
            for x in x.saturating_sub(1)..(x + 2).min(wide) {
                let one = at(x, y);
                (low, top) = (low.min(one), top.max(one));
                (sum, count) = (sum + one, count + 1.0);
            }
        }
        let here = at(x, y);
        let sharp = (here + (here - sum / count) * CRISP).clamp(low, top);
        let share = sharp / here.max(0.001);
        let [r, g, b] = light
            .get_pixel(x, y)
            .0
            .map(|c| (gamma(c) * share * 255.0).round() as u8);
        Rgba([r, g, b, u8::MAX])
    })
}

fn channels(color: Color) -> [f32; 3] {
    match color {
        Color::Rgb(r, g, b) => [r, g, b].map(f32::from),
        _ => [0.0; 3],
    }
}

/// The picture that most of these songs have, and among several the first. Now
/// and then a song comes with one of its own, such as a still of its video.
pub fn of_record(songs: &[PathBuf]) -> Option<Vec<u8>> {
    let mut found: Vec<(Vec<u8>, usize)> = Vec::new();
    let most = |found: &[(Vec<u8>, usize)]| (0..found.len()).rev().max_by_key(|i| found[*i].1);
    for (i, song) in songs.iter().enumerate() {
        let Some(own) = picture(song) else { continue };
        match found.iter_mut().find(|(known, _)| *known == own) {
            Some((_, count)) => *count += 1,
            None => found.push((own, 1)),
        }
        // Whether those that are left can still change it. Reading them can mean
        // to wait for a disk.
        let left = songs.len() - 1 - i;
        let Some(best) = most(&found) else { continue };
        let others = found.iter().enumerate().filter(|(other, _)| *other != best);
        let highest = others.map(|(_, (_, count))| count + left).max().unwrap_or(left);
        if found[best].1 > highest {
            break;
        }
    }
    let best = most(&found)?;
    Some(found.swap_remove(best).0)
}

/// The cover of a song as it is kept, in the song or beside it.
fn picture(song: &Path) -> Option<Vec<u8>> {
    embedded(song).or_else(|| beside(song))
}

fn embedded(song: &Path) -> Option<Vec<u8>> {
    let file = tags(song, true)?;
    let tag = file.primary_tag().or_else(|| file.first_tag())?;
    Some(tag.pictures().first()?.data().to_vec())
}

/// `cover.jpg` and its usual relatives in the song's folder.
fn beside(song: &Path) -> Option<Vec<u8>> {
    const NAMES: [&str; 4] = ["cover", "folder", "front", "album"];
    let rank = |path: &Path| {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
        matches!(extension.as_str(), "jpg" | "jpeg" | "png" | "webp").then(|| NAMES.iter().position(|n| *n == stem))?
    };
    let files = fs::read_dir(song.parent()?).ok()?.flatten().map(|e| e.path());
    let (_, best) = files.filter_map(|p| Some((rank(&p)?, p))).min()?;
    fs::read(best).ok()
}

/// The few colours a picture is made of and how many pixels have each: it is
/// cut in two where it varies most, over and over.
fn shades(pixels: Vec<[u8; 3]>) -> Vec<([u8; 3], usize)> {
    const SHADES: usize = 14;
    let spread = |part: &[[u8; 3]]| {
        let of = |i: usize| {
            let values = part.iter().map(|p| p[i]);
            values.clone().max().unwrap_or(0) - values.min().unwrap_or(0)
        };
        let widest = (0..3).max_by_key(|i| of(*i)).unwrap_or(0);
        (usize::from(of(widest)) * part.len(), widest)
    };
    let mut parts = vec![pixels];
    while parts.len() < SHADES {
        let most = (0..parts.len()).max_by_key(|i| spread(&parts[*i]).0);
        let Some(most) = most.filter(|i| spread(&parts[*i]).0 > 0) else {
            break;
        };
        let widest = spread(&parts[most]).1;
        let mut part = parts.swap_remove(most);
        part.sort_unstable_by_key(|p| p[widest]);
        let half = part.split_off(part.len() / 2);
        parts.extend([part, half]);
    }
    let mean = |part: Vec<[u8; 3]>| {
        let count = part.len();
        let sum = |i: usize| part.iter().map(|p| usize::from(p[i])).sum::<usize>();
        ([0, 1, 2].map(|i| (sum(i) / count.max(1)) as u8), count)
    };
    parts.into_iter().map(mean).collect()
}

/// How much light a number of a picture stands for, from 0 to 1.
pub fn linear(c: u8) -> f32 {
    static LIGHT: LazyLock<[f32; 256]> = LazyLock::new(|| {
        std::array::from_fn(|c| match c as f32 / 255.0 {
            c if c <= 0.040_45 => c / 12.92,
            c => ((c + 0.055) / 1.055).powf(2.4),
        })
    });
    LIGHT[usize::from(c)]
}

/// The number for so much light.
pub fn coded(light: f32) -> u8 {
    (gamma(light) * 255.0).round() as u8
}

fn gamma(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Oklab, by Björn Ottosson: distances in it match what the eye sees.
pub fn to_oklab(rgb: [u8; 3]) -> (f32, f32, f32) {
    let [r, g, b] = rgb.map(linear);
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    (
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    )
}

fn from_oklab(l: f32, a: f32, b: f32) -> [f32; 3] {
    let x = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let y = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let z = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        4.076_741_7 * x - 3.307_711_6 * y + 0.230_969_94 * z,
        -1.268_438 * x + 2.609_757_4 * y - 0.341_319_4 * z,
        -0.004_196_086 * x - 0.703_418_6 * y + 1.707_614_7 * z,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cover(pixel: impl Fn(u32, u32) -> [u8; 3]) -> Cover {
        let image = RgbImage::from_fn(64, 64, |x, y| Rgb(pixel(x, y)));
        Cover {
            tint: Tint::of(&image),
            image: Some(image),
        }
    }

    #[test]
    fn a_cover_gives_its_own_colour() {
        // A black sleeve with a red corner is a red record.
        let red = cover(|x, y| if x < 20 && y < 20 { [200, 20, 30] } else { [8, 8, 8] });
        let [r, g, b] = channels(red.tint.accent(false));
        assert!(r > g + 40.0 && r > b + 30.0, "{r} {g} {b}");
        let dark = channels(red.tint.accent(true));
        assert!(dark[0] > dark[1] + 40.0 && dark[0] < r - 50.0, "{dark:?}");
        // One without a colour is lit by a lamp.
        assert_eq!(cover(|x, _| [x as u8 * 3; 3]).tint, Tint::LAMP);
    }

    fn cut(size: [u32; 2], is_far: bool) -> Cut {
        let cell = [dots::ACROSS, dots::DOWN];
        Cut { size, cell, is_far }
    }

    #[test]
    fn a_small_cover_keeps_its_edges_and_its_light() {
        // Half black and half white, with the edge in the middle of a cell.
        let half = cover(|x, _| if x < 32 { [0; 3] } else { [255; 3] });
        let row = |is_far| {
            let sleeve = half.sleeve(&cut([10, 8], is_far));
            (0..10).map(|x| sleeve.get_pixel(x, 3).0[0]).collect::<Vec<_>>()
        };
        let near = row(false);
        assert!(
            near[..4].iter().all(|c| *c < 20) && near[6..].iter().all(|c| *c > 235),
            "{near:?}"
        );
        // Further back there is less light.
        assert!(row(true)[9] < near[9] - 80);
        // Stripes too fine to be seen have the light of both, which is more than
        // the mean of their numbers.
        let stripes = cover(|x, _| [(x % 2) as u8 * 255; 3]).sleeve(&cut([4, 4], false));
        let grey = stripes.get_pixel(1, 1).0[0];
        assert!((180..=195).contains(&grey), "{grey}");
    }

    #[test]
    fn a_record_has_the_cover_that_most_of_its_songs_have() {
        let folder = std::env::temp_dir().join(format!("mutty-covers-{}", std::process::id()));
        let songs: Vec<PathBuf> = (0..5).map(|i| folder.join(format!("{i}/1.mp3"))).collect();
        let give = |covers: [&str; 5]| {
            for (song, cover) in songs.iter().zip(covers) {
                fs::create_dir_all(song.parent().unwrap()).unwrap();
                fs::write(song.with_file_name("cover.jpg"), cover).unwrap();
            }
            String::from_utf8(of_record(&songs).unwrap()).unwrap()
        };
        assert_eq!(give(["still", "sleeve", "sleeve", "sleeve", "other"]), "sleeve");
        assert_eq!(give(["a", "b", "a", "b", "c"]), "a");
        assert_eq!(give(["a", "b", "b", "a", "c"]), "a");
        assert_eq!(give(["a", "b", "b", "c", "a"]), "a");
        assert_eq!(give(["a", "b", "c", "d", "e"]), "a");
        assert_eq!(give(["a", "b", "c", "d", "b"]), "b");
        fs::remove_dir_all(&folder).unwrap();
        assert!(of_record(&songs).is_none() && of_record(&[]).is_none());
    }

    #[test]
    fn a_picture_that_cannot_be_read_is_no_picture() {
        let folder = std::env::temp_dir().join(format!("mutty-cover-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("cover.png"), "this is no picture").unwrap();
        let cover = Cover::of(&[folder.join("1.mp3")]);
        assert_eq!((cover.tint, cover.sleeve(&cut([9, 8], true)).width()), (Tint::LAMP, 9));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn oklab_reads_back() {
        let (l, a, b) = to_oklab([120, 200, 40]);
        let back = from_oklab(l, a, b).map(|c| (gamma(c) * 255.0).round() as i32);
        assert!(
            back.iter().zip([120, 200, 40]).all(|(x, y)| (x - y).abs() <= 1),
            "{back:?}"
        );
    }
}
