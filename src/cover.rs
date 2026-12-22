//! Album covers: found, decoded and scaled away from the main thread, which
//! only ever draws a finished picture.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use anyhow::Result;
use image::DynamicImage;
use image::imageops::FilterType;
use lofty::prelude::*;
use ratatui::layout::Size;
use ratatui::style::Color;
use ratatui_image::Resize;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;

use crate::library::tags;
use crate::term::contain;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Want {
    pub song: PathBuf,
    /// Nothing, when only the colour is needed.
    pub cells: Size,
    /// Rises when the terminal has dropped its pictures.
    pub turn: u32,
}

/// What to show from now on. Every answer counts, late ones too: `Same` leans
/// on the one before it.
pub enum Picture {
    /// The picture that is already showing belongs to this song too.
    Same,
    None,
    New(Option<Box<Protocol>>, Tint),
}

/// The colour a cover is remembered by, without its lightness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tint {
    chroma: f32,
    hue: f32,
}

/// Ask for covers here, or for none; answers arrive as messages.
pub fn start<T: From<Picture> + Send + 'static>(picker: Picker, tx: Sender<T>) -> Result<Sender<Option<Want>>> {
    let (ask, wants) = channel();
    std::thread::Builder::new()
        .name("covers".into())
        .spawn(move || serve(&picker, &wants, &tx))?;
    Ok(ask)
}

fn serve<T: From<Picture>>(picker: &Picker, wants: &Receiver<Option<Want>>, tx: &Sender<T>) {
    let mut last: Option<(Vec<u8>, (Size, u32), DynamicImage)> = None;
    while let Ok(first) = wants.recv() {
        // Skipping through songs leaves a trail of wants; only the last counts.
        let want = wants.try_iter().last().unwrap_or(first);
        let shape = want.as_ref().map_or((Size::ZERO, 0), |w| (w.cells, w.turn));
        let bytes = want.and_then(|w| embedded(&w.song).or_else(|| beside(&w.song)));
        let picture = match (bytes, last.take()) {
            (None, _) => Picture::None,
            (Some(bytes), Some((old, before, image))) if old == bytes && before == shape => {
                last = Some((old, before, image));
                Picture::Same
            }
            (Some(bytes), old) => {
                let image = match old {
                    Some((old, _, image)) if old == bytes => Some(image),
                    // A picture that cannot be read is no picture.
                    _ => contain(|| image::load_from_memory(&bytes).ok()).flatten(),
                };
                let picture = image.as_ref().and_then(|image| show(picker, image, shape.0));
                last = image.map(|image| (bytes, shape, image));
                picture.unwrap_or(Picture::None)
            }
        };
        if tx.send(picture.into()).is_err() {
            return;
        }
    }
}

fn show(picker: &Picker, image: &DynamicImage, cells: Size) -> Option<Picture> {
    let picture = if cells.width > 0 && cells.height > 0 {
        let scale = Resize::Scale(Some(FilterType::Triangle));
        Some(Box::new(picker.new_protocol(image.clone(), cells, scale).ok()?))
    } else {
        None
    };
    Some(Picture::New(picture, Tint::of(image)))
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

impl Tint {
    /// The hue that the most, and the most colourful, pixels share.
    fn of(image: &DynamicImage) -> Self {
        const HUES: usize = 24;
        let small = image.thumbnail(64, 64).to_rgb8();
        let mut sums = [(0.0f32, 0.0f32, 0.0f32); HUES];
        for pixel in small.pixels() {
            let (_, a, b) = to_oklab(pixel.0);
            let chroma = a.hypot(b);
            let hue = b.atan2(a).rem_euclid(std::f32::consts::TAU);
            let slot = &mut sums[(hue / std::f32::consts::TAU * HUES as f32) as usize % HUES];
            *slot = (slot.0 + chroma, slot.1 + a * chroma, slot.2 + b * chroma);
        }
        // A colour rarely keeps to one slot, so neighbours count together.
        let around = |i: usize| {
            [HUES - 1, 0, 1]
                .map(|d| sums[(i + d) % HUES])
                .iter()
                .fold((0.0, 0.0, 0.0), |t, s| (t.0 + s.0, t.1 + s.1, t.2 + s.2))
        };
        let best = (0..HUES).map(around).max_by(|x, y| x.0.total_cmp(&y.0));
        let (weight, a, b) = best.unwrap_or_default();
        if weight / (small.width() * small.height()) as f32 <= 0.004 {
            return Tint { chroma: 0.0, hue: 0.0 };
        }
        let (a, b) = (a / weight, b / weight);
        Tint {
            chroma: a.hypot(b).clamp(0.09, 0.16),
            hue: b.atan2(a),
        }
    }

    /// Light enough to read on a dark ground, or the other way round.
    pub fn color(self, on_light: bool) -> Color {
        let lightness = if on_light { 0.48 } else { 0.8 };
        // Not every lightness has every colour: fade until the screen has it.
        let mut chroma = self.chroma;
        loop {
            let rgb = from_oklab(lightness, chroma * self.hue.cos(), chroma * self.hue.sin());
            if chroma <= 0.0 || rgb.iter().all(|c| (0.0..=1.0).contains(c)) {
                let [r, g, b] = rgb.map(|c| (gamma(c.clamp(0.0, 1.0)) * 255.0).round() as u8);
                return Color::Rgb(r, g, b);
            }
            chroma -= 0.01;
        }
    }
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
    use super::*;

    #[test]
    fn a_cover_that_was_taken_away_comes_back() {
        let folder = std::env::temp_dir().join(format!("mutty-cover-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        image::RgbImage::new(4, 4).save(folder.join("cover.png")).unwrap();
        let (tx, answers) = channel::<Picture>();
        let ask = start(Picker::halfblocks(), tx).unwrap();
        let answer = |no: u32, wanted: bool| {
            let want = Want {
                song: folder.join(format!("{no}.mp3")),
                cells: Size::new(2, 1),
                turn: 0,
            };
            ask.send(wanted.then_some(want)).unwrap();
            answers.recv().unwrap()
        };
        assert!(matches!(answer(1, true), Picture::New(Some(_), _)));
        assert!(matches!(answer(2, true), Picture::Same));
        assert!(matches!(answer(0, false), Picture::None));
        assert!(matches!(answer(1, true), Picture::New(Some(_), _)));
        fs::remove_dir_all(folder).unwrap();
    }
    use image::{Rgb, RgbImage};

    fn tint(pixel: impl Fn(u32, u32) -> [u8; 3]) -> Color {
        let image = RgbImage::from_fn(64, 64, |x, y| Rgb(pixel(x, y)));
        Tint::of(&DynamicImage::ImageRgb8(image)).color(false)
    }

    #[test]
    fn a_cover_gives_its_own_colour() {
        // A black sleeve with a red corner is a red record.
        let Color::Rgb(r, g, b) = tint(|x, y| if x < 20 && y < 20 { [200, 20, 30] } else { [8, 8, 8] }) else {
            panic!("not an rgb colour")
        };
        assert!(r > 200 && r > g + 40 && r > b + 40, "{r} {g} {b}");
    }

    #[test]
    fn a_grey_cover_stays_grey() {
        let Color::Rgb(r, g, b) = tint(|x, _| [x as u8 * 3; 3]) else {
            panic!("not an rgb colour")
        };
        assert!(r.abs_diff(g) < 4 && g.abs_diff(b) < 4, "{r} {g} {b}");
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
