//! What a song measures, and what mutty makes of it.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};
use serde::{Deserialize, Serialize};

use mutty_filter::chain::{CENTRES, Chain, Filter, Memory, Pair, Recipe, decibels};

use super::headphones::Headphones;

/// Songs are measured at this many samples a second, whatever they have.
pub const RATE: usize = 48_000;
const WINDOW: usize = 8192;
const HOP: usize = WINDOW / 2;
/// Frames quieter than -50 dBFS are ignored in spectral balance so long silent
/// intros and outros do not skew the curve.
const GATE: f64 = 1e-5;

/// How loud a quiet song becomes, after ITU-R BS.1770, as streaming has it. One
/// that is louder stays so: made quieter, it would seem to have lost its bass and
/// its drums.
const LOUDNESS: f64 = -14.0;
/// Decibels the limiter may take from the highest peaks to get there.
const PRESSED: f64 = 3.0;
/// Decibels between the loudness of a song and its highest peak. At the first a
/// record is pressed so hard that a drum has no room to stand out further: the
/// limiter would only take it back. At the second there is room enough.
const CREST: [f64; 2] = [7.5, 13.5];

/// Decibels of bass that every song is given when no headphone curve is active.
const WARMTH: f64 = 2.0;

/// The balance is looked at in steps of a sixth of an octave.
pub const STEPS: usize = 54;
const LOWEST: f64 = 30.0;

pub fn frequency(step: usize) -> f64 {
    LOWEST * 2f64.powf(step as f64 / 6.0)
}

/// The mean spectrum of 12,345 popular recordings, in decibels: A. Elowsson and
/// A. Friberg, "Long-term Average Spectrum in Popular Music and its Relation to
/// the Level of the Percussion", AES 142 (2017), equations 5 and 6.
fn usual(at: f64) -> f64 {
    // Their steps are a sixtieth of an octave, and the first is 30 Hz.
    let x = 1.0 + 60.0 * (at / 30.0).log2();
    if x < 100.0 {
        // Printed without the first minus. Only with it do both halves meet at
        // step 100, and look like the curve in their figure 5.
        -0.000907 * x * x + 0.256 * x - 32.942
    } else {
        -0.000183 * x * x + 0.0213 * x - 16.735
    }
}

/// What recordings with the most drums in them have on top of the others, read
/// from figure 7 of the same paper: frequency and decibels.
const DRUMS: [(f64, f64); 10] = [
    (30.0, 5.0),
    (45.0, 6.7),
    (70.0, 4.0),
    (110.0, 0.5),
    (170.0, 0.0),
    (400.0, -0.8),
    (1000.0, 0.0),
    (3000.0, 1.0),
    (10_000.0, 2.4),
    (16_000.0, 5.0),
];

/// The balance that songs are brought towards.
fn goal(at: f64) -> f64 {
    let next = DRUMS.partition_point(|(from, _)| *from < at).clamp(1, DRUMS.len() - 1);
    let [(from, low), (to, high)] = [DRUMS[next - 1], DRUMS[next]];
    let way = ((at / from).log2() / (to / from).log2()).clamp(0.0, 1.0);
    usual(at) + low + (high - low) * way
}

/// How loud something is by the standard: weighed as the ear does, with the
/// quiet parts left out.
pub struct Loudness {
    filters: [Filter; 2],
    memories: [Memory; 2],
    sum: f64,
    count: usize,
    /// The power of every tenth of a second.
    tenths: Vec<f64>,
}

impl Loudness {
    pub fn new() -> Self {
        Loudness {
            // The two filters of BS.1770-4, given for 48 kHz.
            filters: [
                Filter::new(
                    [1.53512485958697, -2.69169618940638, 1.19839281085285],
                    [1.0, -1.69065929318241, 0.73248077421585],
                ),
                Filter::new([1.0, -2.0, 1.0], [1.0, -1.99004745483398, 0.99007225036621]),
            ],
            memories: Default::default(),
            sum: 0.0,
            count: 0,
            tenths: Vec::new(),
        }
    }

    pub fn hear(&mut self, sound: Pair) {
        let [first, second] = &mut self.memories;
        let weighed = second.pass(&self.filters[1], first.pass(&self.filters[0], sound));
        self.sum += weighed[0] * weighed[0] + weighed[1] * weighed[1];
        self.count += 1;
        if self.count == RATE / 10 {
            self.tenths.push(self.sum / self.count as f64);
            (self.sum, self.count) = (0.0, 0);
        }
    }

    /// `None` for silence.
    pub fn total(&self) -> Option<f64> {
        let blocks: Vec<f64> = self
            .tenths
            .windows(4)
            .map(|four| four.iter().sum::<f64>() / 4.0)
            .collect();
        let level = |power: f64| -0.691 + decibels(power);
        let mean = |least: f64| {
            let loud = blocks.iter().filter(|power| level(**power) > least);
            let (sum, count) = loud.fold((0.0, 0), |(sum, count), power| (sum + power, count + 1));
            (count > 0).then(|| level(sum / f64::from(count)))
        };
        mean(mean(-70.0)? - 10.0)
    }
}

/// Parts of a song on which a recipe is tried: every third stretch of a few
/// seconds, and of a long song fewer, so that they take no more than 40 MB.
struct Parts {
    kept: Vec<Vec<[f32; 2]>>,
    /// How many stretches lie from the start of one part to that of the next.
    every: usize,
    heard: usize,
}

impl Parts {
    const STRETCH: usize = 4 * RATE;
    const MOST: usize = 25;

    fn new() -> Self {
        Parts {
            kept: Vec::new(),
            every: 3,
            heard: 0,
        }
    }

    fn hear(&mut self, sound: Pair) {
        let (stretch, at) = (self.heard / Self::STRETCH, self.heard % Self::STRETCH);
        self.heard += 1;
        if stretch % self.every != 0 {
            return;
        }
        if at == 0 {
            if self.kept.len() == Self::MOST {
                let mut place = 0..;
                self.kept.retain(|_| place.next().is_some_and(|place| place % 2 == 0));
                self.every *= 2;
                if stretch % self.every != 0 {
                    return;
                }
            }
            self.kept.push(Vec::with_capacity(Self::STRETCH));
        }
        if let Some(part) = self.kept.last_mut() {
            part.push(sound.map(|v| v as f32));
        }
    }

    fn iter(&self) -> impl Iterator<Item = Pair> {
        self.kept.iter().flatten().map(|pair| pair.map(f64::from))
    }
}

/// Hears a song once and keeps what a recipe is made from.
pub struct Measure {
    loudness: Loudness,
    peak: f64,
    parts: Parts,
    fft: Arc<dyn RealToComplex<f64>>,
    shape: Vec<f64>,
    held: Vec<Pair>,
    /// The power of left, right, middle and sides at every frequency, for
    /// non-silent frames and for all frames (fallback for ultra-quiet tracks).
    powers: Vec<[f64; 4]>,
    gated_frames: usize,
    all_powers: Vec<[f64; 4]>,
}

impl Measure {
    pub fn new() -> Self {
        let turn = std::f64::consts::TAU / WINDOW as f64;
        Measure {
            loudness: Loudness::new(),
            peak: 0.0,
            parts: Parts::new(),
            fft: RealFftPlanner::new().plan_fft_forward(WINDOW),
            shape: (0..WINDOW).map(|i| 0.5 - 0.5 * (i as f64 * turn).cos()).collect(),
            held: Vec::with_capacity(WINDOW),
            powers: vec![[0.0; 4]; WINDOW / 2 + 1],
            gated_frames: 0,
            all_powers: vec![[0.0; 4]; WINDOW / 2 + 1],
        }
    }

    pub fn hear(&mut self, sound: Pair) {
        self.loudness.hear(sound);
        self.peak = self.peak.max(sound[0].abs()).max(sound[1].abs());
        self.parts.hear(sound);
        self.held.push(sound);
        if self.held.len() == WINDOW {
            self.weigh();
            // 50% overlap Hann windowing gives uniform weighting across the song.
            self.held.drain(..HOP);
        }
    }

    fn weigh(&mut self) {
        let energy: f64 = self.held.iter().map(|[l, r]| l * l + r * r).sum::<f64>() / (2 * WINDOW) as f64;
        let is_music = energy >= GATE;
        let spectrum = |side: usize| {
            let mut wave: Vec<f64> = self
                .held
                .iter()
                .zip(&self.shape)
                .map(|(s, shape)| s[side] * shape)
                .collect();
            let mut spectrum = self.fft.make_output_vec();
            // The lengths are those the plan was made for.
            let _ = self.fft.process(&mut wave, &mut spectrum);
            spectrum
        };
        let (left, right): (Vec<Complex<f64>>, _) = (spectrum(0), spectrum(1));
        if is_music {
            self.gated_frames += 1;
        }
        for (((sum, all), l), r) in self.powers.iter_mut().zip(&mut self.all_powers).zip(left).zip(right) {
            let found = [
                l.norm_sqr(),
                r.norm_sqr(),
                (l + r).norm_sqr() / 2.0,
                (l - r).norm_sqr() / 2.0,
            ];
            for (all_p, power) in all.iter_mut().zip(found) {
                *all_p += power;
            }
            if is_music {
                for (sum_p, power) in sum.iter_mut().zip(found) {
                    *sum_p += power;
                }
            }
        }
    }

    /// The bins between two frequencies.
    fn between(&self, low: f64, high: f64) -> &[[f64; 4]] {
        let powers = if self.gated_frames > 0 {
            &self.powers
        } else {
            &self.all_powers
        };
        let bin = |at: f64| (at * WINDOW as f64 / RATE as f64).round() as usize;
        let from = bin(low).min(powers.len() - 1);
        &powers[from..bin(high).clamp(from + 1, powers.len())]
    }

    /// Decibels the song has at each step above or below the goal, with the
    /// middle of the range as the measure of both.
    pub fn balance(&self) -> [f64; STEPS] {
        let raw: [f64; STEPS] = std::array::from_fn(|step| {
            let at = frequency(step);
            // Half an octave to each side: the shape, and not the key.
            let bins = self.between(at / 1.41, at * 1.41);
            let power: f64 = bins.iter().map(|[left, right, ..]| left + right).sum();
            decibels(power / bins.len() as f64) - goal(at)
        });
        let middle: Vec<f64> = (0..STEPS)
            .filter(|s| (200.0..3000.0).contains(&frequency(*s)))
            .map(|s| raw[s])
            .collect();
        let middle = middle.iter().sum::<f64>() / middle.len() as f64;
        raw.map(|v| v - middle)
    }

    /// 0 when every sound is as loud left as right, 1 when each has one side to
    /// itself, looked at where the ears are used to hear both sides.
    pub fn one_sided(&self) -> f64 {
        let (apart, all) = self
            .between(120.0, 1000.0)
            .iter()
            .fold((0.0, 0.0), |(apart, all), [left, right, ..]| {
                (apart + (left - right).abs(), all + left + right)
            });
        if all > 0.0 { apart / all } else { 0.0 }
    }

    /// Decibels of the sides against the middle, above the bass.
    pub fn width(&self) -> f64 {
        let (middle, sides) = self
            .between(250.0, 8000.0)
            .iter()
            .fold((0.0, 0.0), |(m, s), [_, _, middle, sides]| (m + middle, s + sides));
        decibels(sides) - decibels(middle)
    }

    /// How much room its drums have, from 0 to 1.
    fn space(&self) -> f64 {
        let crest = decibels(self.peak * self.peak) - self.loudness.total().unwrap_or(0.0);
        ((crest - CREST[0]) / (CREST[1] - CREST[0])).clamp(0.0, 1.0)
    }

    /// What the song needs.
    pub fn recipe(&self, taste: &Taste) -> Recipe {
        self.levelled(self.treatment(taste))
    }

    /// The same but for its level.
    fn treatment(&self, taste: &Taste) -> Recipe {
        let one_sided = self.one_sided();
        let room = if one_sided > 0.12 {
            -((one_sided - 0.12) / 0.4).min(1.0) * 0.7
        } else {
            // A song in mono has no sides, and stays so.
            ((-9.0 - self.width()) / 9.0).clamp(0.0, 1.0) * 0.6
        };
        Recipe {
            tone: fit(&self.curve(taste)).map(|gain| gain as f32),
            strike: (0.35 * self.space() * taste.strength) as f32,
            detail: (0.2 * taste.strength) as f32,
            room: (room * taste.strength) as f32,
            ..Recipe::PLAIN
        }
    }

    /// The recipe with the levels at which the treated song and the song as it is
    /// are equally loud, found by trying it on parts of the song.
    fn levelled(&self, recipe: Recipe) -> Recipe {
        /// Low enough for the limiter to stay out of it.
        const QUIET: f64 = -30.0;
        let quiet = Recipe {
            level: QUIET as f32,
            ..recipe
        };
        let mut chain = Chain::new(RATE as f64, quiet);
        let [mut treated, mut bare] = [Loudness::new(), Loudness::new()];
        let mut treated_peak = 0.0f64;
        for sound in self.parts.iter() {
            let changed = chain.pass(sound);
            treated_peak = treated_peak.max(changed[0].abs()).max(changed[1].abs());
            treated.hear(changed);
            bare.hear(sound);
        }
        let (Some(treated), Some(bare), Some(whole)) = (treated.total(), bare.total(), self.loudness.total()) else {
            return recipe;
        };
        let peak = |peak: f64| decibels(peak * peak);
        let treated = whole + treated - bare - QUIET;
        let treated_peak = peak(treated_peak) - QUIET;
        // As loud as both can be without pressing their peaks too hard, and never
        // quieter than the song is.
        let loudness = LOUDNESS
            .min(treated - treated_peak + PRESSED)
            .min(whole - peak(self.peak) + PRESSED)
            .max(whole);
        Recipe {
            level: (loudness - treated) as f32,
            bare_level: (loudness - whole) as f32,
            ..recipe
        }
    }

    /// The decibels wanted at every step.
    pub fn curve(&self, taste: &Taste) -> [f64; STEPS] {
        let balance = self.balance();
        let share = likeness(&balance) * taste.strength;
        let warmth = if taste.headphones.is_some() {
            0.0
        } else {
            WARMTH * share
        };
        std::array::from_fn(|step| {
            let at = frequency(step);
            let off = balance[step];
            // Where there is next to nothing, there is only noise to bring up.
            let there = ((off + 24.0) / 12.0).clamp(0.0, 1.0);
            // Much bass is meant, and much treble mostly. Too much in between is
            // mud below and sharpness above.
            let kept = if at < 140.0 {
                f64::INFINITY
            } else if at < 4000.0 {
                2.0
            } else {
                5.0
            };
            // What a compressed file has left at the very top is coarse.
            let most = if at < 7000.0 { 7.0 } else { 4.0 };
            let wanted = if off < 0.0 {
                (-0.8 * off).min(most) * there
            } else {
                -((off - kept).max(0.0) * 0.5).min(5.0)
            };
            // Below the lowest string and above the last overtone less and less.
            let edge = ((at / 28.0).log2()).clamp(0.0, 1.0) * ((18_000.0 / at).log2() * 2.0).clamp(0.0, 1.0);
            let own = (taste.bass + warmth) * (1.0 - (at / 110.0).log2()).clamp(0.0, 1.0)
                + taste.treble * ((at / 3500.0).log2()).clamp(0.0, 1.0);
            let hp = taste
                .headphones
                .as_ref()
                .map_or(0.0, |hp| hp.curve[step] * taste.headphones_strength);
            wanted * edge * share + own + hp
        })
    }
}

/// How much a song is of the kind the goal was measured on, by the decibels it
/// is away from it on average: records with a band on them are up to 4.5, a
/// piano alone is 8 and more, and is not to be made into a band.
fn likeness(balance: &[f64; STEPS]) -> f64 {
    let heard = (0..STEPS).filter(|step| (60.0..8000.0).contains(&frequency(*step)));
    let away: Vec<f64> = heard.map(|step| balance[step].abs()).collect();
    let away = away.iter().sum::<f64>() / away.len() as f64;
    (1.0 - (away - 4.5) / 6.0).clamp(0.25, 1.0)
}

/// What the listener wants more or less of.
#[derive(Clone, Debug, PartialEq)]
pub struct Taste {
    /// 1 for all that a song needs, 0 for nothing.
    pub strength: f64,
    /// Decibels on top, whatever the song has.
    pub bass: f64,
    pub treble: f64,
    /// Optional headphone correction curve and its strength (0..=1).
    pub headphones: Option<Arc<Headphones>>,
    pub headphones_strength: f64,
}

/// Compact cache key for a `Taste`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TasteKey {
    pub strength: f64,
    pub bass: f64,
    pub treble: f64,
    pub headphones: u64,
    pub headphones_strength: f64,
}

impl Taste {
    pub fn key(&self) -> TasteKey {
        TasteKey {
            strength: self.strength,
            bass: self.bass,
            treble: self.treble,
            headphones: self.headphones.as_ref().map_or(0, |h| h.id),
            headphones_strength: if self.headphones.is_some() {
                self.headphones_strength
            } else {
                0.0
            },
        }
    }
}

/// The gains with which the tone filters together come closest to a curve.
/// Neighbours overlap, so each round moves every filter by what is still
/// missing around it.
fn fit(curve: &[f64; STEPS]) -> [f64; CENTRES.len()] {
    let rate = RATE as f64;
    let mut gains = [0.0; CENTRES.len()];
    // Where each filter has its say, from its curve at one decibel.
    let says: [[f64; STEPS]; CENTRES.len()] = std::array::from_fn(|band| {
        std::array::from_fn(|step| Filter::tone(rate, band, 1.0).gain(rate, frequency(step)))
    });
    for _ in 0..80 {
        let filters: Vec<Filter> = gains
            .iter()
            .enumerate()
            .map(|(band, gain)| Filter::tone(rate, band, *gain))
            .collect();
        let missing: [f64; STEPS] = std::array::from_fn(|step| {
            curve[step]
                - filters
                    .iter()
                    .map(|filter| filter.gain(rate, frequency(step)))
                    .sum::<f64>()
        });
        for (gain, says) in gains.iter_mut().zip(&says) {
            let (sum, weight) = missing
                .iter()
                .zip(says)
                .fold((0.0, 0.0), |(sum, weight), (missing, say)| {
                    (sum + missing * say, weight + say * say)
                });
            *gain += 0.5 * sum / weight;
        }
    }
    gains.map(|gain| gain.clamp(-12.0, 12.0))
}

#[cfg(test)]
mod tests {
    use mutty_filter::chain::factor;

    use super::*;
    use crate::tuning::tone_at;

    fn even() -> Taste {
        Taste {
            strength: 1.0,
            bass: 0.0,
            treble: 0.0,
            headphones: None,
            headphones_strength: 0.85,
        }
    }

    fn sound(seconds: usize, wave: impl Fn(f64) -> Pair) -> impl Iterator<Item = Pair> {
        (0..seconds * RATE).map(move |i| wave(i as f64 / RATE as f64 * std::f64::consts::TAU))
    }

    #[test]
    fn loudness_is_that_of_the_standard() {
        // The first test of EBU Tech 3341: this tone has to read -23.
        let mut loudness = Loudness::new();
        for pair in sound(20, |t| [(1000.0 * t).sin() * factor(-23.0); 2]) {
            loudness.hear(pair);
        }
        assert!((loudness.total().unwrap() + 23.0).abs() < 0.1, "{:?}", loudness.total());
        assert_eq!(Loudness::new().total(), None);
    }

    #[test]
    fn both_halves_of_the_usual_balance_meet() {
        let meet = 30.0 * 2f64.powf(99.0 / 60.0);
        assert!((usual(meet * 0.9999) - usual(meet * 1.0001)).abs() < 0.05);
        assert!(usual(30.0) < usual(94.0) && usual(94.0) > usual(1000.0));
    }

    #[test]
    fn the_filters_come_close_to_a_curve() {
        let curve: [f64; STEPS] = std::array::from_fn(|step| 4.0 * (step as f64 / 8.0).sin());
        let gains = fit(&curve);
        for (step, wanted) in curve.iter().enumerate().skip(3) {
            let at = frequency(step);
            let got: f64 = (0..CENTRES.len())
                .map(|b| Filter::tone(RATE as f64, b, gains[b]).gain(RATE as f64, at))
                .sum();
            assert!((got - wanted).abs() < 1.2, "{at}: {got} for {wanted}");
        }
    }

    /// A song with a drum and a tune, and with too little bass.
    fn song(t: f64) -> Pair {
        let beat = (t / std::f64::consts::TAU * 2.0).fract();
        let tune: f64 = [220.0, 440.0, 880.0, 1760.0, 3500.0]
            .iter()
            .map(|at| (at * t).sin() * 60.0 / at)
            .sum();
        let drum = (60.0 * t).sin() * (-beat * 20.0).exp();
        [tune * 0.4 + drum * 0.3, tune * 0.3 + drum * 0.3]
    }

    #[test]
    fn both_versions_of_a_song_are_equally_loud() {
        let recipe = recipe_of(song);
        let loudness = [0.0, 1.0].map(|mix| {
            let mut chain = Chain::new(RATE as f64, Recipe { mix, ..recipe });
            let mut loudness = Loudness::new();
            sound(12, song).for_each(|pair| loudness.hear(chain.pass(pair)));
            loudness.total().unwrap()
        });
        assert!((loudness[0] - loudness[1]).abs() < 0.3, "{loudness:?}");
    }

    /// The same song as it is after a hard limiter.
    fn pressed(t: f64) -> Pair {
        song(t).map(|v| (v * 12.0).tanh() * 0.95)
    }

    fn recipe_of(wave: fn(f64) -> Pair) -> Recipe {
        let mut measure = Measure::new();
        sound(12, wave).for_each(|pair| measure.hear(pair));
        measure.recipe(&even())
    }

    #[test]
    fn a_loud_song_stays_as_loud_as_it_is() {
        let recipe = recipe_of(pressed);
        assert_eq!(recipe.bare_level, 0.0);
        let mut chain = Chain::new(RATE as f64, recipe);
        let [mut before, mut after] = [Loudness::new(), Loudness::new()];
        for pair in sound(12, pressed) {
            before.hear(pair);
            after.hear(chain.pass(pair));
        }
        let [before, after] = [before, after].map(|loudness| loudness.total().unwrap());
        assert!(
            before > LOUDNESS + 3.0 && (before - after).abs() < 0.5,
            "{before} {after}"
        );
    }

    #[test]
    fn only_drums_with_room_above_them_are_lifted() {
        let open = |t: f64| {
            let beat = (t / std::f64::consts::TAU * 2.0).fract();
            song(t).map(|v| v * 0.1 + (90.0 * t).sin() * (-beat * 30.0).exp() * 0.8)
        };
        assert!(recipe_of(open).strike > 0.2);
        assert_eq!(recipe_of(pressed).strike, 0.0);
    }

    #[test]
    fn no_song_loses_its_bass() {
        let mut measure = Measure::new();
        // Far more bass than most records have.
        let deep = |t: f64| {
            let bass = (50.0 * t).sin() * 0.5;
            song(t).map(|v| v * 0.1 + bass)
        };
        sound(8, deep).for_each(|pair| measure.hear(pair));
        let recipe = measure.recipe(&even());
        for at in [35.0, 50.0, 70.0, 100.0] {
            let given = tone_at(&recipe, at);
            assert!(given > 0.0, "{at}: {given}");
        }
    }

    #[test]
    fn a_lone_instrument_is_not_made_into_a_band() {
        let near: [f64; STEPS] = std::array::from_fn(|step| 6.0 * (step as f64 / 9.0).sin());
        assert_eq!(likeness(&near), 1.0);
        let mut measure = Measure::new();
        // One string, with overtones that get weaker fast.
        let string = |t: f64| {
            let wave: f64 = (1..12).map(|n| (f64::from(n) * 262.0 * t).sin() * 0.5f64.powi(n)).sum();
            [wave, wave]
        };
        sound(4, string).for_each(|pair| measure.hear(pair));
        let highest = measure.curve(&even()).into_iter().fold(0.0, f64::max);
        assert!(highest <= 2.0, "{highest}");
    }

    #[test]
    fn fourteen_bands_fit_cmf_buds_pro_2_closely() {
        let hp = Headphones::load("cmf-buds-pro-2").unwrap();
        let gains = fit(&hp.curve);
        let rate = RATE as f64;
        let mut sq = 0.0;
        let mut count = 0;
        for (step, &wanted) in hp.curve.iter().enumerate().take(STEPS - 2).skip(3) {
            let at = frequency(step);
            let got: f64 = (0..CENTRES.len())
                .map(|b| Filter::tone(rate, b, gains[b]).gain(rate, at))
                .sum();
            sq += (got - wanted).powi(2);
            count += 1;
        }
        let rms = (sq / f64::from(count)).sqrt();
        assert!(rms < 0.7, "CMF Buds Pro 2 14-band RMS fit error = {rms:.2} dB");
    }

    #[test]
    fn a_long_song_is_tried_on_parts_from_all_of_it() {
        for (stretches, parts, every) in [(1, 1, 3), (3 * Parts::MOST, 25, 3), (400, 17, 24)] {
            let mut song = Parts::new();
            for i in 0..stretches * Parts::STRETCH {
                song.hear([(i / Parts::STRETCH) as f64; 2]);
            }
            assert_eq!((song.kept.len(), song.every), (parts, every), "{stretches}");
            for (part, at) in song.kept.iter().zip((0..).step_by(every)) {
                assert_eq!(part.len(), Parts::STRETCH);
                assert!(part.iter().all(|pair| *pair == [at as f32; 2]), "{at}");
            }
        }
    }

    #[test]
    fn silence_asks_for_nothing_impossible() {
        let mut measure = Measure::new();
        sound(1, |_| [0.0; 2]).for_each(|pair| measure.hear(pair));
        assert!(measure.recipe(&even()).to_numbers().iter().all(|n| n.is_finite()));
    }
}
