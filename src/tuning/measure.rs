//! What a song measures, and what mutty makes of it.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};
use serde::{Deserialize, Serialize};

use mutty_filter::chain::{CENTRES, Chain, DryReference, Filter, Memory, Output, Pair, Recipe, decibels};

use super::headphones::Headphones;
use crate::blind::Ear;

/// Songs are measured at this many samples a second, whatever they have.
pub const RATE: usize = 48_000;
const WINDOW: usize = 8192;
const HOP: usize = WINDOW / 2;
/// Frames quieter than -50 dBFS are ignored in spectral balance so long silent
/// intros and outros do not skew the curve.
const GATE: f64 = 1e-5;

/// How loud a quiet song becomes, after ITU-R BS.1770, as streaming has it. One
/// that is louder stays as close to its raw loudness as clean headroom allows.
const LOUDNESS: f64 = -14.0;
/// Decibels the limiter may shave off the highest raw peaks when raising quiet tracks.
const PRESSED: f64 = 3.0;
/// Limiter cleanliness ceilings for the treated output: at most ~2.5 dB shave
/// on sustained 99.9th-percentile 1 ms peaks and ~5.5 dB on isolated single
/// peaks. The limiter also checks peaks between samples.
const MAX_SHAVE_999: f64 = 2.5;
const MAX_SHAVE_PEAK: f64 = 5.5;

/// Decibels between the loudness of a song and its highest peak. Below the
/// first, a master is compressed hard enough that peak-safe sustain contrast
/// works better than positive transient boost; above the second, positive
/// transient lift has ample headroom.
const CREST: [f64; 2] = [7.5, 13.5];

/// The balance is looked at in steps of a sixth of an octave.
pub const STEPS: usize = 54;
const LOWEST: f64 = 30.0;

fn bin_index(at: f64) -> usize {
    (at * WINDOW as f64 / RATE as f64).round() as usize
}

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

/// Modern broadband spectral reference: follows Elowsson & Friberg `usual(at)`
/// through the bass and midrange, then transitions above 1.2 kHz to a realistic
/// modern mastering treble slope (~ -4.5 dB/oct) so contemporary rock, metal,
/// and hip-hop highs are not misclassified as +6..+10 dB excessive.
fn reference(at: f64) -> f64 {
    let base = usual(at);
    if at <= 1200.0 {
        base
    } else {
        let oct = (at / 1200.0).log2();
        base + (2.7 * oct).min(10.5)
    }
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
            filters: Self::weights(),
            memories: Default::default(),
            sum: 0.0,
            count: 0,
            tenths: Vec::new(),
        }
    }

    /// The two filters of BS.1770-4, given for 48 kHz.
    fn weights() -> [Filter; 2] {
        [
            Filter::new(
                [1.53512485958697, -2.69169618940638, 1.19839281085285],
                [1.0, -1.69065929318241, 0.73248077421585],
            ),
            Filter::new([1.0, -2.0, 1.0], [1.0, -1.99004745483398, 0.99007225036621]),
        ]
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

/// The room around a song, about 10 dB below it. It is the same for every song, as
/// a room is.
const AROUND: f64 = 0.173;

/// Parts of a song on which a recipe is tried: every third stretch of a few
/// seconds, and of a long song fewer, so that they take no more than 40 MB.
struct Parts {
    kept: Vec<Vec<[f32; 2]>>,
    /// How many stretches lie from the start of one part to that of the next.
    every: usize,
    heard: usize,
    keeping: bool,
    /// The stretch that is passed over now, and the loudest before it. A song can be
    /// silent in all the others.
    passed: [Vec<[f32; 2]>; 2],
}

impl Parts {
    const STRETCH: usize = 4 * RATE;
    const MOST: usize = 25;

    fn new() -> Self {
        Parts {
            kept: Vec::new(),
            every: 3,
            heard: 0,
            keeping: false,
            passed: Default::default(),
        }
    }

    /// The loudest stretch that was passed over, where nothing is heard in the parts.
    fn instead(&self) -> Option<Parts> {
        let mut kept = Loudness::new();
        self.iter().for_each(|sound| kept.hear(sound));
        if kept.total().is_some() {
            return None;
        }
        let loudest = self.passed.iter().max_by(|a, b| power(a).total_cmp(&power(b)))?;
        (!loudest.is_empty()).then(|| Parts {
            kept: vec![loudest.clone()],
            ..Parts::new()
        })
    }

    fn hear(&mut self, sound: Pair) {
        if self.heard.is_multiple_of(Self::STRETCH) {
            let stretch = self.heard / Self::STRETCH;
            if stretch.is_multiple_of(self.every) && self.kept.len() == Self::MOST {
                for (place, part) in std::mem::take(&mut self.kept).into_iter().enumerate() {
                    if place % 2 == 0 {
                        self.kept.push(part);
                    } else if power(&part) > power(&self.passed[1]) {
                        self.passed[1] = part;
                    }
                }
                self.every *= 2;
            }
            self.keeping = stretch.is_multiple_of(self.every);
            let [now, loudest] = &mut self.passed;
            if power(now) > power(loudest) {
                std::mem::swap(now, loudest);
            }
            now.clear();
            if self.keeping {
                self.kept.push(Vec::with_capacity(Self::STRETCH));
            }
        }
        self.heard += 1;
        let part = match self.keeping {
            true => self.kept.last_mut().expect("started stretch"),
            false => &mut self.passed[0],
        };
        part.push(sound.map(|v| v as f32));
    }

    fn iter(&self) -> impl Iterator<Item = Pair> {
        // Taper only artificial boundaries, leaving the true opening intact.
        self.kept.iter().enumerate().flat_map(move |(index, part)| {
            part.iter().enumerate().map(move |(i, pair)| {
                const FADE: usize = RATE / 50;
                if i >= FADE && i + FADE < part.len() {
                    return pair.map(f64::from);
                }
                let fade = |n: usize| {
                    let x = (n as f64 / FADE as f64).min(1.);
                    x * x * (3. - 2. * x)
                };
                let head = if index == 0 { 1. } else { fade(i) };
                let tail = if index + 1 == self.kept.len() {
                    1.
                } else {
                    fade(part.len() - 1 - i)
                };
                pair.map(|v| f64::from(v) * head * tail)
            })
        })
    }
}

fn power(part: &[[f32; 2]]) -> f64 {
    part.iter().flatten().map(|v| f64::from(*v).powi(2)).sum()
}

/// What counts as the bass of a song, in Hertz.
const BASS: [f64; 2] = [25.0, 140.0];
/// The most that is given back of it, in decibels: more than any headphone curve
/// takes.
const BASS_MOST: f64 = 30.0;

/// Hears a song once and keeps what a recipe is made from.
pub struct Measure {
    loudness: Loudness,
    peak: f64,
    parts: Parts,
    fft: Arc<dyn RealToComplex<f64>>,
    wave: Vec<f64>,
    spectra: [Vec<Complex<f64>>; 2],
    scratch: Vec<Complex<f64>>,
    shape: Vec<f64>,
    held: Vec<Pair>,
    /// The power of left, right, middle and sides at every frequency, for
    /// non-silent frames and for all frames (fallback for ultra-quiet tracks).
    powers: Vec<[f64; 4]>,
    has_music: bool,
}

impl Measure {
    pub fn new() -> Self {
        let turn = std::f64::consts::TAU / WINDOW as f64;
        let fft = RealFftPlanner::new().plan_fft_forward(WINDOW);
        Measure {
            loudness: Loudness::new(),
            peak: 0.0,
            parts: Parts::new(),
            wave: fft.make_input_vec(),
            spectra: std::array::from_fn(|_| fft.make_output_vec()),
            scratch: fft.make_scratch_vec(),
            fft,
            shape: (0..WINDOW).map(|i| 0.5 - 0.5 * (i as f64 * turn).cos()).collect(),
            held: Vec::with_capacity(WINDOW),
            powers: vec![[0.0; 4]; WINDOW / 2 + 1],
            has_music: false,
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
        // Until the first audible frame the same accumulator serves as
        // the fallback for very quiet recordings.
        if is_music && !self.has_music {
            self.powers.fill([0.; 4]);
            self.has_music = true;
        } else if !is_music && self.has_music {
            return;
        }
        for (side, spectrum) in self.spectra.iter_mut().enumerate() {
            for ((v, pair), shape) in self.wave.iter_mut().zip(&self.held).zip(&self.shape) {
                *v = pair[side] * shape;
            }
            self.fft
                .process_with_scratch(&mut self.wave, spectrum, &mut self.scratch)
                .expect("buffers sized by the FFT plan");
        }
        let [left, right] = &self.spectra;
        for ((sum, &l), &r) in self.powers.iter_mut().zip(left).zip(right) {
            sum[0] += l.norm_sqr();
            sum[1] += r.norm_sqr();
            sum[2] += (l + r).norm_sqr() / 2.;
            sum[3] += (l - r).norm_sqr() / 2.;
        }
    }

    /// The bins between two frequencies.
    fn between(&self, low: f64, high: f64) -> &[[f64; 4]] {
        let powers = &self.powers;
        let bin = bin_index;
        let from = bin(low).min(powers.len() - 1);
        &powers[from..bin(high).clamp(from + 1, powers.len())]
    }

    /// Decibels the song has at each step above or below the broadband musical
    /// reference (`reference`), anchored around the 250–2500 Hz midrange.
    pub fn balance(&self) -> [f64; STEPS] {
        let raw: [f64; STEPS] = std::array::from_fn(|step| {
            let at = frequency(step);
            // Half an octave to each side: the shape, and not the key.
            let bins = self.between(at / 1.41, at * 1.41);
            let power: f64 = bins.iter().map(|[left, right, ..]| left + right).sum();
            let first = bin_index(at / 1.41);
            let expected: f64 = (first..first + bins.len())
                .map(|i| {
                    let hz = i as f64 * RATE as f64 / WINDOW as f64;
                    10f64.powf(reference(hz) / 10.)
                })
                .sum();
            decibels(power / bins.len() as f64) - decibels(expected / bins.len() as f64)
        });
        let middle: Vec<f64> = (0..STEPS)
            .filter(|s| (250.0..2500.0).contains(&frequency(*s)))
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

    /// Crest factor in dB (`peak - integrated LUFS`).
    fn crest(&self) -> f64 {
        decibels(self.peak * self.peak) - self.loudness.total().unwrap_or(0.0)
    }

    /// How much room its drums have, from 0 (brickwalled) to 1 (open dynamics).
    fn space(&self) -> f64 {
        ((self.crest() - CREST[0]) / (CREST[1] - CREST[0])).clamp(0.0, 1.0)
    }

    /// What the song needs.
    pub fn recipe(&self, taste: &Taste) -> Recipe {
        let instead = self.parts.instead();
        self.levelled(self.treatment(taste), instead.as_ref().unwrap_or(&self.parts))
    }

    /// Stage 1 (universal musical refinement) + Stage 2 (hardware calibration),
    /// prior to level matching.
    fn treatment(&self, taste: &Taste) -> Recipe {
        let balance = self.balance();
        let like = likeness(&balance);
        let strength = taste.strength;
        let one_sided = self.one_sided();
        let width = self.width();
        let space = self.space();

        let room = if one_sided > 0.12 {
            // Hard-panned stereo: delayed ITD+ILD head-shadow crossfeed.
            -((one_sided - 0.12) / 0.35).min(1.0) * 0.55
        } else if width > -28.0 && width < -9.0 {
            // Narrow stereo (not mono): gentle widening above 450 Hz.
            ((-9.0 - width) / 10.0).clamp(0.0, 1.0) * 0.45
        } else if width > -5.5 {
            // Very wide modern stereo: subtle natural ITD cohesion.
            -0.08
        } else {
            0.0
        };

        // Mid/Side 3D stage: active on stereo mixes, zero on mono, tapered on
        // already ultra-wide mixes so stereo space opens naturally without hollowing.
        let stereo_present = ((width + 26.0) / 10.0).clamp(0.0, 1.0);
        let not_too_wide = ((-1.5 - width) / 6.0).clamp(0.45, 1.0);
        // The room widener already lifts the upper side signal. Share
        // the opening between it and the stage instead of stacking both.
        let stage = 0.5 * stereo_present * not_too_wide * (1. - room.max(0.)) * strength;

        // Open tracks get crisp positive transient punch (`strike`); dense/hot
        // masters combine gentle strike with peak-safe sustain breathing (`contrast`).
        let strike = 0.65 * space * strength;
        let contrast = (1.0 - space * 0.75) * 0.90 * like * strength;

        let mut recipe = Recipe::PLAIN;
        if let Some(hp) = &taste.headphones {
            let strength = taste.headphones_strength;
            if hp.filters.is_empty() {
                recipe.hp_tone = fit(&hp.curve.map(|g| g * strength)).map(|g| g as f32);
            } else {
                for (i, &(band, gain)) in hp.filters.iter().enumerate() {
                    recipe.bands[i] = band;
                    recipe.hp_tone[i] = gain * strength as f32;
                }
            }
            recipe.preamp = hp.preamp * strength as f32;
        }
        let tone = fit(&self.curve(taste)).map(|gain| gain as f32);
        recipe.around = (AROUND * taste.room) as f32;
        // What the listener asked for on top is theirs, also where it is less.
        let own = Taste {
            bass: 0.0,
            treble: 0.0,
            ..taste.clone()
        };
        let needed = match (taste.bass, taste.treble) {
            (0.0, 0.0) => tone,
            _ => fit(&self.curve(&own)).map(|gain| gain as f32),
        };
        recipe.bass = self.missing_bass(&Recipe { tone: needed, ..recipe });
        Recipe {
            tone,
            strike: strike as f32,
            contrast: contrast as f32,
            room: (room * strength) as f32,
            stage: stage as f32,
            ..recipe
        }
    }

    /// Decibels of bass that a recipe leaves the song short of, once it is as loud
    /// as before: a headphone curve takes some, and so does a room, which is loud
    /// above the bass only. A tuned song never has less bass than the song itself.
    fn missing_bass(&self, recipe: &Recipe) -> f32 {
        let hertz = |bin: usize| bin as f64 * RATE as f64 / WINDOW as f64;
        let weights = Loudness::weights();
        // The power of every bin in the song and behind the curves, and how much it
        // counts for the loudness.
        let bins: Vec<(f64, [f64; 2], f64)> = (bin_index(20.0)..bin_index(20_000.0))
            .map(|bin| {
                let (at, [left, right, ..]) = (hertz(bin), self.powers[bin]);
                let weight: f64 = weights.iter().map(|filter| filter.gain(RATE as f64, at)).sum();
                let before = left + right;
                let given = super::tone_at(recipe, at);
                (
                    at,
                    [before, before * 10f64.powf(given / 10.0)],
                    10f64.powf(weight / 10.0),
                )
            })
            .collect();
        let room = super::louder_by_room(recipe);
        let short = |bass: f64| {
            let shelf = Filter::bass(RATE as f64, bass);
            let (mut low, mut loud) = ([1e-20; 2], [1e-20; 2]);
            for (at, [before, after], weight) in &bins {
                let after = after * 10f64.powf(shelf.gain(RATE as f64, *at) / 10.0);
                for (side, power) in [*before, after].into_iter().enumerate() {
                    loud[side] += power * weight;
                    if (BASS[0]..BASS[1]).contains(at) {
                        low[side] += power;
                    }
                }
            }
            room + decibels(loud[1] / loud[0]) - decibels(low[1] / low[0])
        };
        // More of the shelf always leaves less short, so halving finds the least.
        let (mut least, mut most) = (0.0, BASS_MOST);
        if short(0.0) <= 0.0 {
            return 0.0;
        }
        while most - least > 0.05 {
            let middle = (least + most) / 2.0;
            match short(middle) > 0.0 {
                true => least = middle,
                false => most = middle,
            }
        }
        most as f32
    }

    /// The recipe with levels at which the treated song and the raw song are
    /// equally loud without slamming the limiter.
    fn levelled(&self, recipe: Recipe, parts: &Parts) -> Recipe {
        let mut chain = Chain::new(RATE as f64, recipe);
        let [mut treated_l, mut bare_l] = [Loudness::new(), Loudness::new()];
        let mut treated_peak = 0.0f64;
        let mut ms_peaks = Vec::new();
        let mut ms_now = 0.0f64;
        let mut n = 0usize;
        let ms_len = RATE / 1000;
        // Kept for the trims tried below: only the limiter hears those. mpv hands
        // the filter no finer numbers either.
        let mut wet: Vec<[f32; 2]> = Vec::with_capacity(parts.kept.iter().map(Vec::len).sum());
        for sound in parts.iter() {
            let changed = chain.process_wet(sound);
            wet.push(changed.map(|v| v as f32));
            let p = changed[0].abs().max(changed[1].abs());
            treated_peak = treated_peak.max(p);
            ms_now = ms_now.max(p);
            n += 1;
            if n == ms_len {
                ms_peaks.push(ms_now);
                ms_now = 0.0;
                n = 0;
            }
            treated_l.hear(changed);
            bare_l.hear(sound);
        }
        let (Some(treated_open), Some(bare_open), Some(whole)) =
            (treated_l.total(), bare_l.total(), self.loudness.total())
        else {
            return recipe;
        };
        let peak_db = |p: f64| decibels(p * p);
        let treated = whole + treated_open - bare_open;
        let treated_pk = peak_db(treated_peak);

        let treated_p999 = if ms_peaks.is_empty() {
            treated_pk
        } else {
            let idx = ((ms_peaks.len() - 1) as f64 * 0.999) as usize;
            peak_db(*ms_peaks.select_nth_unstable_by(idx, f64::total_cmp).1)
        };

        // Bring quiet songs up toward -14 LUFS (respecting raw peak room), keep
        // louder songs at `whole`, then enforce clean limiter headroom so neither
        // hot masters nor strong headphone EQ curves slam the limiter into dirt.
        let desired = LOUDNESS.min(whole - peak_db(self.peak) + PRESSED).max(whole);
        let clean_cap = (treated - treated_p999 + MAX_SHAVE_999).min(treated - treated_pk + MAX_SHAVE_PEAK);
        let loudness = desired.min(clean_cap);

        let mut level = loudness - treated;
        let mut bare_level = loudness - whole;

        // Closed-loop post-limiter verification: measure actual output LUFS of
        // both treated and bare through the real limiter and trim any residual
        // loudness mismatch without driving further into the limiter.
        let mut best = (f64::INFINITY, level, bare_level);
        let mut at = None;
        let mut ab = None;
        loop {
            // Each correction changes only the louder path.
            if at.is_none() {
                let mut treated = Output::new(RATE as f64, level as f32);
                let mut meter = Loudness::new();
                for sound in &wet {
                    meter.hear(treated.pass(sound.map(f64::from)));
                }
                at = meter.total();
            }
            if ab.is_none() {
                let mut bare = DryReference::new(RATE as f64, bare_level as f32);
                let mut meter = Loudness::new();
                for sound in parts.iter() {
                    meter.hear(bare.pass(sound));
                }
                ab = meter.total();
            }
            let (Some(wet), Some(dry)) = (at, ab) else {
                break;
            };
            let diff = dry - wet;
            if diff.abs() >= best.0 {
                (level, bare_level) = (best.1, best.2);
                break;
            }
            if diff.abs() <= 0.05 {
                break;
            }
            best = (diff.abs(), level, bare_level);
            if diff > 0. {
                bare_level -= diff;
                ab = None;
            } else {
                level += diff;
                at = None;
            }
        }

        Recipe {
            level: level as f32,
            bare_level: bare_level as f32,
            ..recipe
        }
    }

    /// Stage 1: intent-preserving adaptive spectral contour (universal,
    /// headphone-agnostic). Combines macro foundation/air restoration gated by
    /// real musical energy with 2-octave local outlier smoothing (de-mud and
    /// de-harsh) and headroom-aware positive boost scaling.
    pub fn curve(&self, taste: &Taste) -> [f64; STEPS] {
        let balance = self.balance();
        let share = likeness(&balance) * taste.strength;
        let local_env = smooth_envelope(&balance);
        // Scale positive boosts modestly on ultra-hot masters so they still
        // sound unmistakable without slamming the limiter.
        let boost_room = ((self.crest() - 4.5) / 5.0).clamp(0.72, 1.0);

        std::array::from_fn(|step| {
            let at = frequency(step);
            let off = balance[step];
            let residual = off - local_env[step];

            // Real-energy gate: ignore bands sitting in the noise floor (e.g.,
            // sub-bass rumble on solo acoustic guitar/piano or codec cutoff hiss).
            let there = ((off + 18.0) / 10.0).clamp(0.0, 1.0);
            let bass_there = ((off + 11.0) / 8.0).clamp(0.0, 1.0);

            let wanted = contour(at, off, residual, boost_room, there, bass_there);

            // Preserve 35 Hz sub-bass shelf while tapering sub-22 Hz rumble and >16 kHz.
            let edge = ((at / 22.0).log2() * 1.6).clamp(0.0, 1.0) * ((18_000.0 / at).log2() * 2.0).clamp(0.0, 1.0);
            let own = taste.bass * (1.0 - (at / 110.0).log2()).clamp(0.0, 1.0)
                + taste.treble * ((at / 3500.0).log2()).clamp(0.0, 1.0);
            wanted * edge * share + own
        })
    }
}

/// Crossfade on the log-frequency axis. Positive correction recedes as
/// the band comes forward, before a local peak needs attenuation.
fn contour(at: f64, off: f64, residual: f64, headroom: f64, energy: f64, bass_energy: f64) -> f64 {
    let smooth = |x: f64| {
        let x = x.clamp(0., 1.);
        x * x * (3. - 2. * x)
    };
    let blend = |a: f64, b: f64, hz: f64| a + (b - a) * smooth((at / hz).log2() + 0.5);
    let lift = headroom * energy * smooth((3. - off) / 3.) * smooth((3. - residual) / 2.);
    let deficit = (-off).max(0.);
    let bass = (0.95 + (0.58 * deficit).min(4.2)) * bass_energy * headroom;
    let body = ((deficit - 2.).max(0.) * 0.38).min(2.) * lift
        - ((residual - 1.4).max(0.) * 0.45 * smooth(off / 3.))
            .min(1.6)
            .max(((off - 4.).max(0.) * 0.35).min(1.5));
    let mid = (((-residual - 0.5).max(0.) * 0.45 + (deficit - 1.5).max(0.) * 0.35).min(3.)) * lift
        - ((residual - 2.8).max(0.) * 0.35).min(1.2) * smooth((off - 4.) / 2.);
    let high = (0.25 + deficit * 0.25).min(3.8) * lift
        - ((residual - 3.2).max(0.) * 0.35 + (off - 6.5).max(0.) * 0.25).min(1.5);
    let air = (0.45 + deficit * 0.22).min(4.5) * lift - ((off - 7.).max(0.) * 0.30).min(1.4);
    let low = blend(bass, body, 155.);
    blend(blend(blend(low, mid, 420.), high, 3800.), air, 8000.)
}

/// Triangular-weighted 2-octave local smoothed spectral envelope.
fn smooth_envelope(balance: &[f64; STEPS]) -> [f64; STEPS] {
    const RADIUS: isize = 6; // +/- 1 octave (6 sixth-octave steps)
    std::array::from_fn(|step| {
        let mut sum = 0.0;
        let mut weight = 0.0;
        for d in -RADIUS..=RADIUS {
            let idx = step as isize + d;
            if (0..STEPS as isize).contains(&idx) {
                let w = (RADIUS + 1 - d.abs()) as f64;
                sum += balance[idx as usize] * w;
                weight += w;
            }
        }
        sum / weight
    })
}

/// How much a song is of the full-band kind, by the decibels it is away from
/// the reference on average: band recordings sit up to 4.5, solo instruments at
/// 8 and more, and are left closer to their natural acoustics.
fn likeness(balance: &[f64; STEPS]) -> f64 {
    let heard = (0..STEPS).filter(|step| (60.0..8000.0).contains(&frequency(*step)));
    let away: Vec<f64> = heard.map(|step| balance[step].abs()).collect();
    let away = away.iter().sum::<f64>() / away.len() as f64;
    (1.0 - (away - 4.5) / 5.5).clamp(0.25, 1.0)
}

/// What the listener wants more or less of.
#[derive(Clone, Debug, PartialEq)]
pub struct Taste {
    /// 1 for all that a song needs, 0 for nothing.
    pub strength: f64,
    /// Decibels on top, whatever the song has.
    pub bass: f64,
    pub treble: f64,
    /// How much of a room is around the song, 1 for as much as is meant.
    pub room: f64,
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
    pub room: f64,
    pub headphones: u64,
    pub headphones_strength: f64,
}

impl Taste {
    pub fn ear(&self) -> Ear {
        Ear {
            strength: self.strength,
            bass: self.bass,
            treble: self.treble,
            room: self.room,
        }
    }

    pub fn with(&self, ear: Ear) -> Self {
        Taste {
            strength: ear.strength,
            bass: ear.bass,
            treble: ear.treble,
            room: ear.room,
            ..self.clone()
        }
    }

    pub fn key(&self) -> TasteKey {
        TasteKey {
            strength: self.strength,
            bass: self.bass,
            treble: self.treble,
            room: self.room,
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
            *gain = (*gain + 0.5 * sum / weight).clamp(-12., 12.);
        }
    }
    gains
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
            room: 1.0,
            headphones: None,
            headphones_strength: 0.85,
        }
    }

    fn sound(seconds: usize, wave: impl Fn(f64) -> Pair) -> impl Iterator<Item = Pair> {
        (0..seconds * RATE).map(move |i| wave(i as f64 / RATE as f64 * std::f64::consts::TAU))
    }

    #[test]
    fn quiet_frames_count_only_if_the_whole_recording_is_quiet() {
        let mut m = Measure::new();
        m.held.resize(WINDOW, [0.001, 0.]);
        m.weigh();
        assert!(m.powers[0][0] > 0.);
        m.held.fill([0., 0.1]);
        m.weigh();
        assert_eq!(m.powers[0][0], 0.);
        assert!(m.powers[0][1] > 0.);
        let music = m.powers.clone();
        m.held.fill([0.001, 0.]);
        m.weigh();
        assert_eq!(m.powers, music);
    }

    #[test]
    fn a_local_rise_in_thin_low_mids_does_not_call_for_a_cut() {
        let body = |off| contour(260., off, 4., 1., 1., 1.);
        assert!(body(-1.) >= 0.);
        assert!(body(5.) < 0.);
    }

    #[test]
    fn reference_bins_have_no_bias_and_only_subtle_warmth() {
        let mut m = Measure::new();
        for (i, bin) in m.powers.iter_mut().enumerate().skip(1) {
            bin[0] = factor(reference(i as f64 * RATE as f64 / WINDOW as f64)).powi(2);
        }
        let curve = m.curve(&even());
        assert!(
            curve[6] > 0. && curve[6] < 1.5 && curve.windows(2).all(|p| (p[1] - p[0]).abs() < 0.4),
            "{curve:?}"
        );
        assert!(m.balance().iter().all(|b| b.abs() < 1e-6));
    }

    #[test]
    fn contour_is_continuous_across_frequency_and_brightness_boundaries() {
        for hz in [120., 420., 3800., 8000., 10000.] {
            for off in [0., 3.2, 3.5, 4.5, 5., 6.5, 7.] {
                let at = |d: f64| contour(hz + d, off + d, off + d, 1., 1., 1.);
                assert!((at(0.00001) - at(-0.00001)).abs() < 0.001);
            }
        }
    }

    #[test]
    fn saturated_bands_leave_the_residual_for_neighbours() {
        let curve = std::array::from_fn(|i| Filter::tone(RATE as f64, 6, 24.).gain(RATE as f64, frequency(i)));
        let g = fit(&curve);
        assert!(g[6] == 12. && g[5] > 1. && g[7] > 1., "{g:?}");
    }

    #[test]
    fn retained_parts_do_not_meet_in_a_step() {
        let parts = Parts {
            kept: vec![vec![[1.; 2]; RATE], vec![[-1.; 2]; RATE]],
            ..Parts::new()
        };
        let samples: Vec<_> = parts.iter().collect();
        assert!(samples.windows(2).all(|p| (p[1][0] - p[0][0]).abs() < 0.01));
    }

    #[test]
    fn larger_apo_profiles_fit_every_filter_and_keep_the_preamp() {
        let mut text = String::from("Preamp: -4dB\n");
        for i in 1..=14 {
            text.push_str(&format!("Filter {i}: ON PK Fc 250Hz Gain 0.1dB Q 1\n"));
        }
        let parse = |s: &str| Headphones::parse(s, std::path::Path::new("ParametricEQ.txt")).unwrap();
        assert_eq!(parse(&text).filters.len(), 14);
        text.push_str("Filter 15: ON PK Fc 4000Hz Gain -8dB Q 1\n");
        let hp = parse(&text);
        let r = Measure::new().treatment(&Taste {
            headphones: Some(Arc::new(hp)),
            headphones_strength: 0.5,
            ..even()
        });
        assert_eq!(r.preamp, -2.);
        assert!(tone_at(&r, 4000.) - tone_at(&r, 1000.) < -2.);
    }

    #[test]
    fn apo_keeps_narrow_peaks_and_understands_shelf_variants() {
        let hp=Headphones::parse("Preamp: -3dB\nFilter 1: ON LSQ Fc 105Hz Gain -7.7dB Q 0.7\nFilter 2: ON HSQ Fc 10000Hz Gain 2dB Q 0.7\nFilter 3: ON PK Fc 4321Hz Gain -10dB Q 15",std::path::Path::new("test")).unwrap();
        let r = Measure::new().treatment(&Taste {
            headphones: Some(Arc::new(hp)),
            headphones_strength: 1.,
            ..even()
        });
        assert_eq!(r.preamp, -3.);
        assert_eq!(Recipe::from_numbers(r.to_numbers()), r);
        assert!((tone_at(&r, 4321.) - tone_at(&r, 3000.)) < -9.);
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
        for hp in [None, Some(Arc::new(Headphones::load("cmf-buds-pro-2").unwrap()))] {
            let mut measure = Measure::new();
            sound(12, song).for_each(|pair| measure.hear(pair));
            let recipe = measure.recipe(&Taste {
                headphones: hp.clone(),
                ..even()
            });
            let loudness = [0.0, 1.0].map(|mix| {
                let mut chain = Chain::new(RATE as f64, Recipe { mix, ..recipe });
                let mut loudness = Loudness::new();
                sound(12, song).for_each(|pair| loudness.hear(chain.pass(pair)));
                loudness.total().unwrap()
            });
            assert!(
                (loudness[0] - loudness[1]).abs() < 0.25,
                "hp={}: {loudness:?}",
                hp.is_some()
            );
        }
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
    fn a_loud_song_stays_clean_and_close_in_loudness() {
        let recipe = recipe_of(pressed);
        let mut chain = Chain::new(RATE as f64, recipe);
        let [mut before, mut after] = [Loudness::new(), Loudness::new()];
        for pair in sound(12, pressed) {
            before.hear(pair);
            after.hear(chain.pass(pair));
        }
        let [before, after] = [before, after].map(|loudness| loudness.total().unwrap());
        assert!(
            before > LOUDNESS + 3.0 && (before - after).abs() < 1.0,
            "{before} {after}"
        );
    }

    #[test]
    fn open_drums_get_strike_and_pressed_masters_get_contrast() {
        let open = |t: f64| {
            let beat = (t / std::f64::consts::TAU * 2.0).fract();
            song(t).map(|v| v * 0.1 + (90.0 * t).sin() * (-beat * 30.0).exp() * 0.8)
        };
        let open_r = recipe_of(open);
        let pressed_r = recipe_of(pressed);
        assert!(open_r.strike > 0.2, "{open_r:?}");
        assert_eq!(pressed_r.strike, 0.0);
        assert!(pressed_r.contrast > 0.1, "{pressed_r:?}");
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
            assert!(given >= -0.05, "{at}: {given}");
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
        // Solo instrument must not invent sub-bass out of silence.
        let sub_bass = measure.curve(&even())[0..6].iter().copied().fold(0.0, f64::max);
        assert!(sub_bass < 0.5, "sub_bass={sub_bass}");
    }

    #[test]
    fn cmf_calibration_follows_the_target_between_the_fixed_centres() {
        let hp = Arc::new(Headphones::load("cmf-buds-pro-2").unwrap());
        for strength in [0.5, 0.85, 1.] {
            let r = Measure::new().treatment(&Taste {
                headphones: Some(hp.clone()),
                headphones_strength: strength,
                ..even()
            });
            for rate in [44100., 48000., 96000.] {
                let mut sq = 0.;
                let mut peak = 0_f64;
                for i in 0..=2000 {
                    let hz = 20. * (19871_f64 / 20.).powf(i as f64 / 2000.);
                    let gain: f64 = r
                        .hp_tone
                        .iter()
                        .enumerate()
                        .map(|(i, &g)| r.bands[i].filter(rate, i, g.into()).gain(rate, hz))
                        .sum();
                    let error = gain - strength * super::super::headphones::cmf_target(hz);
                    sq += error * error;
                    peak = peak.max(error.abs());
                }
                let rms = (sq / 2001.).sqrt();
                assert!(
                    rms < 0.04 && peak < 0.24,
                    "{rate} Hz, {strength}: RMS {rms:.5}, max {peak:.5}"
                );
            }
        }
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
    fn a_quiet_song_behind_a_long_silence_is_raised_too() {
        let recipe = |silence: f64| {
            let mut measure = Measure::new();
            sound(10, |t| {
                [if t < silence * std::f64::consts::TAU {
                    0.0
                } else {
                    0.02 * (1000.0 * t).sin()
                }; 2]
            })
            .for_each(|pair| measure.hear(pair));
            measure.recipe(&Taste {
                strength: 0.0,
                ..even()
            })
        };
        let (without, behind) = (recipe(0.0), recipe(4.0));
        assert!(without.level > 6.0, "{}", without.level);
        assert!((without.level - behind.level).abs() < 0.5, "{}", behind.level);
        assert!((without.bare_level - behind.bare_level).abs() < 0.5);
        // Nor does one get lost that is let go of in a long song.
        let mut parts = Parts::new();
        for at in 0..Parts::STRETCH * 90 {
            let is_sound = (Parts::STRETCH * 3..Parts::STRETCH * 4).contains(&at);
            parts.hear([if is_sound { 0.1 } else { 0.0 }; 2]);
        }
        assert!(parts.every > 3 && power(&parts.instead().unwrap().kept[0]) > 1.0);
    }

    #[test]
    fn silence_asks_for_nothing_impossible() {
        let mut measure = Measure::new();
        sound(1, |_| [0.0; 2]).for_each(|pair| measure.hear(pair));
        assert!(measure.recipe(&even()).to_numbers().iter().all(|n| n.is_finite()));
    }

    #[test]
    fn hot_master_with_headphone_eq_matches_loudness_cleanly() {
        let hp = Arc::new(Headphones::load("cmf-buds-pro-2").unwrap());
        let mut measure = Measure::new();
        sound(12, pressed).for_each(|pair| measure.hear(pair));
        let recipe = measure.recipe(&Taste {
            headphones: Some(hp),
            ..even()
        });
        let loudness = [0.0, 1.0].map(|mix| {
            let mut chain = Chain::new(RATE as f64, Recipe { mix, ..recipe });
            let mut l = Loudness::new();
            sound(12, pressed).for_each(|pair| l.hear(chain.pass(pair)));
            l.total().unwrap()
        });
        assert!(
            (loudness[0] - loudness[1]).abs() < 0.25,
            "hot master + CMF loudness mismatch: {loudness:?}"
        );
    }

    #[test]
    fn modern_forward_mix_is_not_dulled_in_midrange() {
        // Guitar/vocal-forward mix with strong 1.5–3 kHz presence and solid bass.
        let forward = |t: f64| {
            let bass = (65.0 * t).sin() * 0.35 + (110.0 * t).sin() * 0.25;
            let mids = (800.0 * t).sin() * 0.2 + (1600.0 * t).sin() * 0.25 + (2800.0 * t).sin() * 0.2;
            let highs = (6000.0 * t).sin() * 0.08 + (10_000.0 * t).sin() * 0.04;
            let v = (bass + mids + highs) * 0.5;
            [v, v * 0.9]
        };
        let recipe = recipe_of(forward);
        for at in [1500.0, 2500.0, 3500.0] {
            let g = tone_at(&recipe, at);
            assert!(g > -0.5, "forward mix dulled at {at} Hz: {g:.2} dB");
        }
    }

    #[test]
    fn a_headphone_curve_takes_no_bass_from_a_song() {
        let bass = |x: f64| Filter::low_pass(RATE as f64, x, std::f64::consts::FRAC_1_SQRT_2);
        let mut measure = Measure::new();
        // Bass, a tune and some treble, in balance.
        let even_song = |t: f64| {
            let wave: f64 = [
                (60.0, 0.3),
                (100.0, 0.2),
                (220.0, 0.12),
                (700.0, 0.1),
                (3000.0, 0.05),
                (9000.0, 0.02),
            ]
            .iter()
            .map(|(at, size)| (at * t).sin() * size)
            .sum();
            [wave; 2]
        };
        sound(12, even_song).for_each(|pair| measure.hear(pair));
        let taste = Taste {
            headphones: Some(Arc::new(Headphones::load("cmf-buds-pro-2").unwrap())),
            headphones_strength: 1.0,
            ..even()
        };
        let low = |recipe: Recipe| {
            let mut chain = Chain::new(RATE as f64, recipe);
            let (filter, mut a, mut b) = (bass(140.0), Memory::default(), Memory::default());
            let heard = sound(12, even_song).map(|pair| b.pass(&filter, a.pass(&filter, chain.pass(pair)))[0].powi(2));
            decibels(heard.sum())
        };
        let recipe = measure.recipe(&taste);
        assert!(recipe.bass > 0.5, "{}", recipe.bass);
        let more = low(recipe) - low(Recipe { mix: 0.0, ..recipe });
        assert!((-0.2..1.5).contains(&more), "{more}");
        // Nor does one that takes nearly all of it.
        let harsh = Headphones::parse(
            "GraphicEQ: 20 -14; 200 -14; 400 0; 10000 0",
            std::path::Path::new("GraphicEQ.txt"),
        );
        let recipe_of = |taste: &Taste| measure.recipe(taste);
        let steep = recipe_of(&Taste {
            headphones: Some(Arc::new(harsh.unwrap())),
            ..taste.clone()
        });
        let more = low(steep) - low(Recipe { mix: 0.0, ..steep });
        assert!(steep.bass > 6.0 && more > -0.5, "{} {more}", steep.bass);
        // Less of it by one's own choice stays less.
        let less = measure.recipe(&Taste { bass: -4.0, ..taste });
        assert_eq!(less.bass, recipe.bass);
        assert!(low(less) < low(recipe) - 1.0);
        // Nothing is given back where nothing was taken.
        let plain = Taste {
            strength: 0.0,
            room: 0.0,
            ..even()
        };
        assert_eq!(measure.recipe(&plain).bass, 0.0);
    }

    #[test]
    fn stage_1_and_stage_2_curves_remain_independent() {
        let mut measure = Measure::new();
        sound(8, song).for_each(|pair| measure.hear(pair));
        let no_hp = measure.recipe(&even());
        let with_hp = measure.recipe(&Taste {
            headphones: Some(Arc::new(Headphones::load("cmf-buds-pro-2").unwrap())),
            ..even()
        });
        assert_eq!(no_hp.tone, with_hp.tone);
        assert_eq!(no_hp.stage, with_hp.stage);
        assert_eq!(no_hp.strike, with_hp.strike);
        assert_ne!(with_hp.hp_tone, [0.0; CENTRES.len()]);
        assert_eq!(no_hp.hp_tone, [0.0; CENTRES.len()]);
    }
}
