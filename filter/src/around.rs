//! A room around the song. Over earphones a recording sits inside the head: each
//! ear hears its own channel and nothing else. In a room both ears hear both
//! sides again off the walls, a little later and each in its own way, and that is
//! what puts the sound outside. Here a few early reflections and a soft tail do
//! the same. They are one long filter for each ear, applied a block at a time.

use std::collections::HashMap;
use std::f64::consts::{FRAC_1_SQRT_2, TAU};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::chain::{Filter, Memory, Pair};

/// Seconds of the tail, and those in which it falls by 60 dB.
const LONG: f64 = 1.1;
const FALL: f64 = 0.75;
/// Seconds after which the tail sets in, and those it takes to be there in full.
const TAIL: [f64; 2] = [0.018, 0.030];
/// Milliseconds at which the walls answer in each ear.
const WALLS: [[f64; 6]; 2] = [
    [13.7, 19.3, 26.9, 33.1, 41.9, 51.7],
    [11.3, 17.9, 23.1, 29.7, 37.3, 46.1],
];
/// Walls give back neither the deep bass nor the edge of a sound.
/// Between these frequencies: the walls, and the tail.
const BANDS: [[f64; 2]; 2] = [[250.0, 6500.0], [220.0, 5500.0]];
/// How much an ear hears of the channel on its own side, beside the far one.
const NEAR: f64 = 0.6;

/// Numbers and their imaginary parts, apart so that they are worked on together.
#[derive(Clone)]
struct Bins {
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Bins {
    fn new(length: usize) -> Self {
        Bins {
            re: vec![0.0; length],
            im: vec![0.0; length],
        }
    }

    /// Add the product of two others.
    fn add(&mut self, a: &Bins, b: &Bins) {
        let sums = self.re.iter_mut().zip(&mut self.im);
        let a = a.re.iter().zip(&a.im);
        let b = b.re.iter().zip(&b.im);
        for (((re, im), (ar, ai)), (br, bi)) in sums.zip(a).zip(b) {
            *re += ar * br - ai * bi;
            *im += ar * bi + ai * br;
        }
    }
}

/// The transform of a block and the one before it.
struct Transform {
    size: usize,
    turns: Vec<[f64; 2]>,
}

impl Transform {
    fn new(size: usize) -> Self {
        let turn = |i| {
            let (sin, cos) = (i as f64 * TAU / size as f64).sin_cos();
            [cos, -sin]
        };
        Transform {
            size,
            turns: (0..size / 2).map(turn).collect(),
        }
    }

    fn run(&self, work: &mut [Pair]) {
        let shift = usize::BITS - self.size.trailing_zeros();
        for i in 0..self.size {
            let other = i.reverse_bits() >> shift;
            if i < other {
                work.swap(i, other);
            }
        }
        let mut half = 1;
        while half < self.size {
            for block in work.chunks_exact_mut(2 * half) {
                let (left, right) = block.split_at_mut(half);
                for (i, (a, b)) in left.iter_mut().zip(right).enumerate() {
                    let [cos, sin] = self.turns[i * (self.size / 2 / half)];
                    let turned = [b[0] * cos - b[1] * sin, b[0] * sin + b[1] * cos];
                    *b = [a[0] - turned[0], a[1] - turned[1]];
                    *a = [a[0] + turned[0], a[1] + turned[1]];
                }
            }
            half *= 2;
        }
    }

    /// Two real signals at once, as the two parts of one, and their halves of the
    /// spectrum taken apart again.
    fn both(&self, work: &mut [Pair], bins: &mut [Bins; 2]) {
        self.run(work);
        for i in 0..=self.size / 2 {
            let ([a, b], [c, d]) = (work[i], work[(self.size - i) % self.size]);
            let parts = [[a + c, b - d], [b + d, c - a]];
            for (bins, [re, im]) in bins.iter_mut().zip(parts) {
                (bins.re[i], bins.im[i]) = ((re / 2.0) as f32, (im / 2.0) as f32);
            }
        }
    }

    /// The two signals of two such halves.
    fn back(&self, [a, b]: &[Bins; 2], work: &mut [Pair]) {
        // Turned over, the way there is also the way back.
        for (i, value) in work.iter_mut().enumerate() {
            let (at, sign) = if i <= self.size / 2 {
                (i, 1.0)
            } else {
                (self.size - i, -1.0)
            };
            let [ar, ai, br, bi] = [a.re[at], a.im[at], b.re[at], b.im[at]].map(f64::from);
            *value = [ar - sign * bi, -(sign * ai + br)];
        }
        self.run(work);
        for value in work {
            *value = [value[0] / self.size as f64, -value[1] / self.size as f64];
        }
    }
}

/// The filters of both ears, in blocks.
struct Walls {
    block: usize,
    transform: Transform,
    parts: Vec<[Bins; 2]>,
}

impl Walls {
    fn of(rate: f64) -> Arc<Self> {
        static ALL: OnceLock<Mutex<HashMap<u64, Arc<Walls>>>> = OnceLock::new();
        let mut all = ALL
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.entry(rate.to_bits())
            .or_insert_with(|| Arc::new(Self::new(rate)))
            .clone()
    }

    fn new(rate: f64) -> Self {
        // A block is heard one block late, which has to have passed before the
        // first wall answers.
        let most = (WALLS[1][0] / 1000.0 * rate) as usize;
        let block = 1 << most.max(16).ilog2();
        let ears = [0, 1].map(|ear| Self::ear(rate, ear));
        let transform = Transform::new(2 * block);
        let parts = (block..ears[0].len()).step_by(block);
        let parts = parts.map(|from| {
            let mut work = vec![[0.0; 2]; 2 * block];
            for (i, value) in work[..block].iter_mut().enumerate() {
                *value = [0, 1].map(|ear| ears[ear].get(from + i).copied().unwrap_or_default());
            }
            let mut bins = [0, 1].map(|_| Bins::new(block + 1));
            transform.both(&mut work, &mut bins);
            bins
        });
        let parts = parts.collect();
        Walls {
            block,
            transform,
            parts,
        }
    }

    /// What one ear hears of a click.
    fn ear(rate: f64, ear: usize) -> Vec<f64> {
        let length = (LONG * rate) as usize;
        let mut walls = vec![0.0; length];
        for (i, at) in WALLS[ear].into_iter().enumerate() {
            let sign = if i / 2 % 2 == 0 { 1.0 } else { -1.0 };
            if let Some(value) = walls.get_mut((at / 1000.0 * rate) as usize) {
                *value += sign * 10f64.powf(-at / 60.0);
            }
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(ear as u64 + 1);
        let mut chance = || {
            // splitmix64
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut v = (seed ^ (seed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            v = (v ^ (v >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((v ^ (v >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        };
        let tail = (0..length).map(|i| {
            let noise = (-2.0 * chance().max(1e-300).ln()).sqrt() * (TAU * chance()).cos();
            let secs = i as f64 / rate;
            noise * 10f64.powf(-3.0 * secs / FALL) * ((secs - TAIL[0]) / TAIL[1]).clamp(0.0, 1.0)
        });
        let mut heard = vec![0.0; length];
        for (sound, [from, to]) in [walls, tail.collect()].into_iter().zip(BANDS) {
            let above = Filter::high_pass(rate, from, FRAC_1_SQRT_2);
            let [below, _] = Filter::gentle(rate, to.min(rate * 0.45));
            let [mut first, mut second] = [Memory::default(); 2];
            let sound: Vec<f64> = sound
                .into_iter()
                .map(|v| second.pass(&below, first.pass(&above, [v; 2]))[0])
                .collect();
            // Both are as strong, and at any rate as strong as at 48 kHz.
            let power: f64 = sound.iter().map(|v| v * v).sum();
            let gain = (48_000.0 / rate / power.max(1e-12)).sqrt() * 0.7;
            for (heard, v) in heard.iter_mut().zip(sound) {
                *heard += v * gain;
            }
        }
        heard
    }
}

/// What comes back from the walls, without the song itself.
#[derive(Clone)]
pub struct Around {
    walls: Arc<Walls>,
    /// This block and the one before, what is heard of the last one, and the place
    /// in both.
    sound: Vec<Pair>,
    heard: Vec<Pair>,
    at: usize,
    /// The blocks before, the newest at `newest`.
    blocks: Vec<[Bins; 2]>,
    newest: usize,
    /// Room to work in: while sound plays no memory is asked for.
    work: Vec<Pair>,
    sums: [Bins; 2],
}

impl Around {
    pub fn new(rate: f64) -> Self {
        let walls = Walls::of(rate);
        let empty = [0, 1].map(|_| Bins::new(walls.block + 1));
        Around {
            sound: vec![[0.0; 2]; 2 * walls.block],
            heard: vec![[0.0; 2]; walls.block],
            at: 0,
            blocks: vec![empty.clone(); walls.parts.len()],
            newest: 0,
            work: vec![[0.0; 2]; 2 * walls.block],
            sums: empty.clone(),
            walls,
        }
    }

    #[inline(always)]
    pub fn pass(&mut self, [left, right]: Pair) -> Pair {
        let block = self.walls.block;
        let heard = self.heard[self.at];
        self.sound[block + self.at] = [NEAR * left + right, left + NEAR * right];
        self.at += 1;
        if self.at == block {
            self.at = 0;
            self.answer();
        }
        heard
    }

    fn answer(&mut self) {
        let Walls {
            block,
            transform,
            parts,
        } = &*self.walls;
        self.work.copy_from_slice(&self.sound);
        self.sound.copy_within(*block.., 0);
        self.newest = self.newest.checked_sub(1).unwrap_or(parts.len() - 1);
        transform.both(&mut self.work, &mut self.blocks[self.newest]);
        for sum in &mut self.sums {
            sum.re.fill(0.0);
            sum.im.fill(0.0);
        }
        let (older, newer) = self.blocks.split_at(self.newest);
        for (part, sound) in parts.iter().zip(newer.iter().chain(older)) {
            for ((sum, part), sound) in self.sums.iter_mut().zip(part).zip(sound) {
                sum.add(part, sound);
            }
        }
        transform.back(&self.sums, &mut self.work);
        self.heard.copy_from_slice(&self.work[*block..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a click on the left gives at a rate.
    fn click(rate: f64) -> Vec<Pair> {
        let mut around = Around::new(rate);
        let length = (LONG * rate) as usize;
        (0..length).map(|i| around.pass([f64::from(i == 0), 0.0])).collect()
    }

    #[test]
    fn blocks_give_what_the_whole_filter_gives() {
        for rate in [8000.0, 44_100.0, 48_000.0, 96_000.0] {
            let ears = [0, 1].map(|ear| Walls::ear(rate, ear));
            for (i, heard) in click(rate).into_iter().enumerate() {
                for (ear, near) in [NEAR, 1.0].into_iter().enumerate() {
                    let error = heard[ear] - near * ears[ear][i];
                    assert!(error.abs() < 1e-5, "{rate} Hz, ear {ear}, {i}: {error}");
                }
            }
        }
    }

    #[test]
    fn nothing_comes_before_the_first_wall_and_little_stays() {
        let heard = click(48_000.0);
        let power = |from: f64, to: f64| {
            let of = &heard[(from * 48_000.0) as usize..(to * 48_000.0) as usize];
            of.iter().map(|v| v[0] * v[0] + v[1] * v[1]).sum::<f64>()
        };
        assert!(power(0.0, 0.011) < 1e-9);
        assert!(power(0.75, 1.0) < 1e-4 * power(0.0, 0.25));
    }

    #[test]
    fn each_ear_has_a_room_of_its_own_also_for_a_song_in_mono() {
        let mut around = Around::new(48_000.0);
        let mut seed = 1u32;
        let (mut both, mut each) = (0.0, [0.0; 2]);
        for _ in 0..96_000 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [a, b] = around.pass([f64::from(seed as i32) / 2f64.powi(31); 2]);
            both += a * b;
            each = [each[0] + a * a, each[1] + b * b];
        }
        assert!((both / (each[0] * each[1]).sqrt()).abs() < 0.2);
        assert!((each[0] / each[1]).log10().abs() < 0.1, "{each:?}");
    }
}
