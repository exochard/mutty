//! Covers: where a record keeps its own, the colour it is remembered by, and
//! the pictures the screen is made of.

use std::fs;
use std::path::Path;

use image::imageops::FilterType;
use image::{DynamicImage, Rgba, RgbaImage};
use lofty::prelude::*;
use ratatui::style::Color;

use crate::library::tags;
use crate::term::contain;

/// A sleeve that is not in hand keeps this much of its light.
const FAR: f32 = 0.55;
/// The dark end of a scene, with room for the grain below it.
const NIGHT: f32 = 1.0;

/// The colour a cover is remembered by, without its lightness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tint {
    chroma: f32,
    hue: f32,
    /// How much of the colour the dark grounds take.
    depth: f32,
}

impl Tint {
    /// Lamp light, for covers without a colour of their own.
    pub const LAMP: Tint = Tint {
        chroma: 0.07,
        hue: 1.15,
        depth: 0.2,
    };

    /// Of all colours in a cover the one that stands out, kept soft.
    fn of(cover: &DynamicImage) -> Self {
        let small = cover.thumbnail(80, 80).to_rgb8();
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

    /// Below the whole window while the record plays.
    pub fn ground(self) -> Color {
        self.shade(0.215, 0.46 * self.depth)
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

/// A window with one record in it. All sizes are in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Scene {
    pub width: u32,
    pub height: u32,
    /// Whether the shade of the record reaches over all of it, or there is
    /// nothing but the sleeve.
    pub shaded: bool,
    pub sleeve: Option<Corner>,
    /// Whether to break up the bands that such a slow change of colour shows.
    pub grain: bool,
}

/// Where the sleeve is: its left and upper edge, and its side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Corner {
    pub x: u32,
    pub y: u32,
    pub side: u32,
}

/// The cover of a record, decoded.
pub struct Cover {
    /// `None` for a record without a cover, or with one that cannot be read.
    image: Option<DynamicImage>,
    pub tint: Tint,
}

impl Cover {
    pub fn of(song: &Path) -> Self {
        let image = picture(song).and_then(|bytes| contain(|| image::load_from_memory(&bytes).ok()).flatten());
        let image = image.map(|image| {
            let side = image.width().min(image.height());
            image.crop_imm((image.width() - side) / 2, (image.height() - side) / 2, side, side)
        });
        Cover {
            tint: image.as_ref().map_or(Tint::LAMP, Tint::of),
            image,
        }
    }

    /// A square of so many pixels, or one that lies further back.
    pub fn sleeve(&self, side: u32, far: bool) -> RgbaImage {
        let mut sleeve = match &self.image {
            Some(image) => image.resize_exact(side, side, FilterType::Lanczos3).to_rgba8(),
            None => self.plain(side),
        };
        if far {
            for pixel in sleeve.pixels_mut() {
                let [r, g, b, a] = pixel.0;
                let [r, g, b] = [r, g, b].map(|c| (f32::from(c) * FAR) as u8);
                pixel.0 = [r, g, b, a];
            }
        }
        sleeve
    }

    /// A sleeve nobody has printed on, a little lighter towards the top.
    fn plain(&self, side: u32) -> RgbaImage {
        let [top, bottom] = [self.tint.raised(), self.tint.ground()].map(channels);
        RgbaImage::from_fn(side, side, |_, y| {
            let place = y as f32 / side as f32;
            let mix = |i: usize| (top[i] + (bottom[i] - top[i]) * place).round() as u8;
            Rgba([mix(0), mix(1), mix(2), 255])
        })
    }

    /// The whole sleeve in its corner, sinking into a ground that reaches over
    /// the window.
    pub fn scene(&self, scene: &Scene) -> RgbaImage {
        let Scene { width, height, .. } = *scene;
        let mut image = RgbaImage::new(width, height);
        if scene.shaded {
            self.shade(&mut image, scene.grain);
        }
        if let Some(corner) = scene.sleeve {
            self.lay(&mut image, corner);
        }
        image
    }

    /// Out of the dark at the left, warmer to the right.
    fn shade(&self, image: &mut RgbaImage, grain: bool) {
        let (width, height) = image.dimensions();
        let shade = channels(self.tint.ground());
        let across: Vec<f32> = (0..width).map(|x| 0.1 + 0.9 * ease(x as f32 / width as f32)).collect();
        let mut noise = 0x9e37_79b9u32;
        for (y, row) in (0..).zip(image.chunks_exact_mut(width.max(1) as usize * 4)) {
            let down = 1.0 - 0.35 * ease(y as f32 / height as f32);
            for (across, pixel) in across.iter().zip(row.as_chunks_mut::<4>().0) {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                let grain = if grain {
                    (noise as f32 / u32::MAX as f32 - 0.5) * 1.4
                } else {
                    0.0
                };
                for i in 0..3 {
                    pixel[i] = (NIGHT + (shade[i] - NIGHT) * across * down + grain).round() as u8;
                }
                pixel[3] = u8::MAX;
            }
        }
    }

    fn lay(&self, image: &mut RgbaImage, corner: Corner) {
        let side = corner.side as f32;
        let sleeve = self.sleeve(corner.side, false);
        let sum: u64 = sleeve
            .pixels()
            .map(|p| p.0[..3].iter().map(|c| u64::from(*c)).sum::<u64>())
            .sum();
        let mean = sum as f32 / (3.0 * side * side).max(1.0);
        // A bright cover would outshine the title.
        let light = 0.94 * (135.0 / mean.max(1.0)).min(1.0);
        // How much of it is left at an edge that sinks into the ground. Names
        // are often printed right there.
        let sunk = |place: f32| 0.5 + 0.5 * ease(place);
        for (x, y, pixel) in sleeve.enumerate_pixels() {
            let (to_x, to_y) = (corner.x + x, corner.y + y);
            if to_x >= image.width() || to_y >= image.height() {
                continue;
            }
            let fade = sunk(x as f32 / (side * 0.12)) * sunk((side - y as f32) / (side * 0.16)) * light;
            let below = image.get_pixel_mut(to_x, to_y);
            let covers = f32::from(below.0[3]) / 255.0;
            // Where there is no ground the sleeve itself becomes clear.
            let whole = fade + covers * (1.0 - fade);
            for i in 0..3 {
                let mixed = f32::from(pixel.0[i]) * fade + f32::from(below.0[i]) * covers * (1.0 - fade);
                below.0[i] = (mixed / whole.max(0.001)).round() as u8;
            }
            below.0[3] = (whole * 255.0).round() as u8;
        }
    }
}

/// From 0 to 1 with a soft start and end.
fn ease(place: f32) -> f32 {
    let place = place.clamp(0.0, 1.0);
    place * place * (3.0 - 2.0 * place)
}

fn channels(color: Color) -> [f32; 3] {
    match color {
        Color::Rgb(r, g, b) => [r, g, b].map(f32::from),
        _ => [0.0; 3],
    }
}

/// The cover of a song as it is kept, in the song or beside it.
pub fn picture(song: &Path) -> Option<Vec<u8>> {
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

fn gamma(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Oklab, by Björn Ottosson: distances in it match what the eye sees.
fn to_oklab(rgb: [u8; 3]) -> (f32, f32, f32) {
    let [r, g, b] = rgb.map(|c| {
        let c = f32::from(c) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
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
    use image::{Rgb, RgbImage};

    use super::*;

    fn cover(pixel: impl Fn(u32, u32) -> [u8; 3]) -> Cover {
        let image = DynamicImage::ImageRgb8(RgbImage::from_fn(64, 64, |x, y| Rgb(pixel(x, y))));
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

    #[test]
    fn a_sleeve_sinks_into_the_colour_of_its_record() {
        let red = cover(|_, _| [200, 20, 30]);
        let corner = Corner {
            x: 200,
            y: 0,
            side: 100,
        };
        let scene = |shaded| {
            red.scene(&Scene {
                width: 300,
                height: 200,
                shaded,
                sleeve: Some(corner),
                grain: true,
            })
        };
        let lit = scene(true);
        let sum = |x, y| lit.get_pixel(x, y).0[..3].iter().map(|c| u32::from(*c)).sum::<u32>();
        // Dark at the left, warmer to the right, bright only where the sleeve is.
        assert!(sum(0, 100) < 20 && sum(199, 100) > sum(0, 100) + 20);
        assert!(sum(280, 10) > 230 && sum(200, 10) < 190 && sum(280, 99) < 190);
        // It is all there, up to its edges.
        assert!(sum(201, 98) > sum(199, 98) + 10);
        // Without the shade there is nothing but the sleeve.
        let open = scene(false);
        assert_eq!((open.get_pixel(10, 10).0[3], open.get_pixel(280, 101).0[3]), (0, 0));
        assert!(open.get_pixel(280, 10).0[3] > 200);
        assert_eq!(open.get_pixel(280, 10).0[0], 200);
    }

    #[test]
    fn a_picture_that_cannot_be_read_is_no_picture() {
        let folder = std::env::temp_dir().join(format!("mutty-cover-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("cover.png"), "this is no picture").unwrap();
        let cover = Cover::of(&folder.join("1.mp3"));
        assert_eq!((cover.tint, cover.sleeve(9, true).width()), (Tint::LAMP, 9));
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
