//! Pictures made of characters: eight dots to a cell, in the two colours that a
//! cell can have.

use std::env;

use image::RgbaImage;
use serde::Deserialize;

use crate::cover::{coded, linear, to_oklab};

/// Dots of a cell, across and down.
pub const ACROSS: u32 = 2;
pub const DOWN: u32 = 4;

/// What pictures and large letters are made of.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Way {
    /// Dots where the terminal is known to draw them.
    Auto,
    Dots,
    /// Two blocks to a cell, which any terminal can show.
    Blocks,
}

impl Way {
    /// How many dots or blocks there are in a cell, across and down.
    pub fn cell(self) -> [u32; 2] {
        // The characters are of 2024, and few fonts have them. kitty draws them
        // itself.
        let is_kitty = || env::var("TERM").is_ok_and(|term| term.contains("kitty"));
        match self {
            Way::Auto if is_kitty() => [ACROSS, DOWN],
            Way::Dots => [ACROSS, DOWN],
            Way::Auto | Way::Blocks => [1, 2],
        }
    }
}

/// The dots of one cell for which something holds, by their place in it. Blocks
/// are dots that go together.
pub fn which([across, down]: [u32; 2], holds: impl Fn(u32, u32) -> bool) -> u8 {
    let is_on = |i: &u32| holds(i % ACROSS * across / ACROSS, i / ACROSS * down / DOWN);
    (0..ACROSS * DOWN).filter(is_on).fold(0, |dots, i| dots | 1 << i)
}

/// The first of the characters for dots, which stand in the order of the dots.
/// Those that there had been before have been left out of it.
const FIRST: u32 = 0x1CD00;
const BEFORE: [(u8, char); 26] = [
    (0, ' '),
    (1, '\u{1CEA8}'),
    (2, '\u{1CEAB}'),
    (3, '\u{1FB82}'),
    (5, '▘'),
    (10, '▝'),
    (15, '▀'),
    (20, '\u{1FBE6}'),
    (40, '\u{1FBE7}'),
    (63, '\u{1FB85}'),
    (64, '\u{1CEA3}'),
    (80, '▖'),
    (85, '▌'),
    (90, '▞'),
    (95, '▛'),
    (128, '\u{1CEA0}'),
    (160, '▗'),
    (165, '▚'),
    (170, '▐'),
    (175, '▜'),
    (192, '▂'),
    (240, '▄'),
    (245, '▙'),
    (250, '▟'),
    (252, '▆'),
    (255, '█'),
];

/// The character with these dots: the first bit is the one at the top left, the
/// second the one beside it.
pub fn character(dots: u8) -> char {
    match BEFORE.binary_search_by_key(&dots, |(dots, _)| *dots) {
        Ok(at) => BEFORE[at].1,
        Err(before) => char::from_u32(FIRST + u32::from(dots) - before as u32).unwrap_or(' '),
    }
}

/// Two colours closer than this, in Oklab, are one in a cell. The grain of a
/// scanned sleeve would be specks otherwise.
const APART: f32 = 0.035;
/// What a ragged edge between the two has to be worth, for every step in it.
const STEP: f32 = 0.000_12;

/// Leave every cell of a picture the two colours that come closest to it.
pub fn settle(image: &mut RgbaImage) {
    for top in (0..image.height() / DOWN).map(|row| row * DOWN) {
        for left in (0..image.width() / ACROSS).map(|column| column * ACROSS) {
            let place = |i: usize| (left + i as u32 % ACROSS, top + i as u32 / ACROSS);
            let cell: Cell = std::array::from_fn(|i| {
                let [r, g, b, _] = image.get_pixel(place(i).0, place(i).1).0;
                [r, g, b]
            });
            let one = one_side(&cell);
            // Light adds up, the numbers that stand for it do not.
            let mean = |dots: u8| {
                let of = |i: &usize| dots >> i & 1 == 1;
                let light = |c: usize| (0..8).filter(of).map(|i| linear(cell[i][c])).sum::<f32>();
                std::array::from_fn(|c| coded(light(c) / dots.count_ones().max(1) as f32))
            };
            let colors: [[u8; 3]; 2] = [mean(!one), mean(one)];
            for i in 0..8 {
                let color = colors[usize::from(one >> i & 1)];
                image.get_pixel_mut(place(i).0, place(i).1).0[..3].copy_from_slice(&color);
            }
        }
    }
}

type Cell = [[u8; 3]; 8];

/// The dots of a cell that have one of its two colours; none, when one colour
/// does for all of it.
fn one_side(cell: &Cell) -> u8 {
    let seen = cell.map(|dot| <[f32; 3]>::from(to_oklab(dot)));
    // What the dots of every half of them add up to. The last dot is always on
    // the other side, or each way to part them would come twice.
    let mut sums = [[0.0f32; 3]; 128];
    for dots in 1..128usize {
        let (rest, dot) = (sums[dots & (dots - 1)], seen[dots.trailing_zeros() as usize]);
        sums[dots] = std::array::from_fn(|c| rest[c] + dot[c]);
    }
    let all: [f32; 3] = std::array::from_fn(|c| sums[127][c] + seen[7][c]);
    let mut best = (0, 0.0, 0.0);
    for dots in 1..128u8 {
        let (one, other) = (dots.count_ones() as f32, 8.0 - dots.count_ones() as f32);
        let sum = sums[usize::from(dots)];
        let apart: f32 = (0..3).map(|c| (sum[c] / one - (all[c] - sum[c]) / other).powi(2)).sum();
        let steps = ((dots ^ dots >> 1) & 0b0101_0101).count_ones() + ((dots ^ dots >> 2) & 0b0011_1111).count_ones();
        // The more of the difference lies between the two, the less within them.
        let worth = apart * one * other / 8.0 - STEP * steps as f32;
        if worth > best.1 {
            best = (dots, worth, apart);
        }
    }
    if best.2.sqrt() < APART { 0 } else { best.0 }
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    #[test]
    fn every_pattern_of_dots_has_a_character() {
        let all: std::collections::HashSet<char> = (0..=u8::MAX).map(character).collect();
        assert_eq!(all.len(), 256);
        assert!(all.iter().all(|c| crate::text::width(&c.to_string()) == 1));
        // The first dot, one of the new characters, and the last of those.
        assert_eq!([1, 4, 254].map(character), ['\u{1CEA8}', '\u{1CD00}', '\u{1CDE5}']);
        assert_eq!([0, 15, 240, 255].map(character), [' ', '▀', '▄', '█']);
        // A quadrant is four dots.
        let quadrants = " ▘▝▀▖▌▞▛▗▚▐▜▄▙▟█";
        for (which, wanted) in quadrants.chars().enumerate() {
            let dots = [0b0000_0101, 0b0000_1010, 0b0101_0000, 0b1010_0000];
            let on = (0..4).filter(|i| which >> i & 1 == 1);
            assert_eq!(character(on.map(|i| dots[i]).sum()), wanted);
        }
        // Right before and behind characters that had been there before.
        for (dots, code) in [(6, 0x1CD01), (9, 0x1CD04), (62, 0x1CD35), (65, 0x1CD36), (254, 0x1CDE5)] {
            assert_eq!(u32::from(character(dots)), code, "{dots}");
        }
    }

    #[test]
    fn a_cell_keeps_its_two_main_colours() {
        let cell = |pixel: &dyn Fn(u32, u32) -> [u8; 3]| {
            let mut image = RgbaImage::from_fn(2, 4, |x, y| {
                let [r, g, b] = pixel(x, y);
                Rgba([r, g, b, 255])
            });
            settle(&mut image);
            image.pixels().map(|p| [p.0[0], p.0[1], p.0[2]]).collect::<Vec<_>>()
        };
        // An edge stays where it is, and each side takes its mean.
        let edge = cell(&|x, y| if y == 0 { [250, 240, 230] } else { [20, 0, 10 + x as u8] });
        assert_eq!((edge[0], edge[1]), ([250, 240, 230], [250, 240, 230]));
        assert!(edge[2..].iter().all(|dot| *dot == edge[2] && dot[0] == 20));
        // Grain is no edge.
        let grain = cell(&|x, y| [120 + ((x + y) % 2) as u8 * 6; 3]);
        assert!(grain.iter().all(|dot| *dot == grain[0]), "{grain:?}");
    }
}
