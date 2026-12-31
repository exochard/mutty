//! What mutty does to the samples of a song:
//! - Stage 1 (universal musical refinement): adaptive tone, zero-zipper dynamic
//!   unmasking, transient strike / peak-safe micro-contrast & quiet detail, and
//!   coloration-free ITD+ILD headphone staging with Mid/Side clarity.
//! - Stage 2 (hardware calibration): optional headphone correction curve,
//!   applied after musical dynamics so detection always hears the music itself.
//! - True-peak lookahead limiter with two-stage release.
//!
//! It keeps its memory from one song to the next, so music that runs on over
//! the join does so here too. The filters follow Robert Bristow-Johnson's
//! cookbook, the crossovers Linkwitz and Riley, and the limiter Geraint Luff's
//! design for Signalsmith Audio.

use std::collections::VecDeque;
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

use crate::around::Around;

/// A moment of left and right.
pub type Pair = [f64; 2];

/// Samples as they come from a file. A damaged one can hold any size, and some
/// that are no number, which would stay in the filters for good.
pub fn heard(samples: [f32; 2]) -> Pair {
    samples.map(|v| if v.is_nan() { 0.0 } else { f64::from(v).clamp(-4.0, 4.0) })
}

/// Where the filters of the tone sit. The outer two are shelves.
pub const CENTRES: [f64; 14] = [
    35.0, 65.0, 115.0, 200.0, 350.0, 600.0, 1000.0, 1600.0, 2500.0, 3700.0, 5200.0, 7200.0, 10_000.0, 13_500.0,
];
const PEAK_Q: f64 = 1.4;

/// Between these the dynamics work on bass, middle and treble by itself.
const SPLITS: [f64; 2] = [140.0, 2800.0];
/// Decibels by which two of the three have to rise at once to be a strike. The
/// one after it counts for less, and beyond another three all of it counts.
const STRIKE_FROM: f64 = 5.0;
/// Lower onset threshold for peak-safe sustain breathing (`contrast`), kept
/// above guitar-chord beating so steady chords stay untouched.
const CONTRAST_FROM: f64 = 4.5;
/// Milliseconds in which a strike dies away.
const STRIKE_LASTS: f64 = 50.0;
/// The most a strike is lifted in each of the three, in decibels.
const STRIKE_MOST: [f64; 3] = [6.5, 5.5, 5.0];
/// The most post-transient sustain breathing dips in each band, in decibels.
/// Subtractive only, so it adds rhythmic separation without raising true peak.
const CONTRAST_MOST: [f64; 3] = [1.2, 2.2, 1.8];
/// The same for what is quiet. The bass would only get blurred by it.
const DETAIL_MOST: [f64; 3] = [0.0, 2.2, 2.8];

/// The loudest a sample may be, or the wave between two samples. Most records
/// are made to come this close to the limit, and any lower they would have to be
/// pressed once more to stay as loud as they are.
const CEILING: f64 = 0.966;

/// Parametric bands use their original centre and Q. A zero centre selects
/// the corresponding fixed band for graphic curves.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Band {
    pub hz: f32,
    pub q: f32,
    pub kind: Shape,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Shape {
    #[default]
    Peak,
    Low,
    High,
}

impl Band {
    pub fn filter(self, rate: f64, index: usize, gain: f64) -> Filter {
        if self.hz == 0. {
            return Filter::tone(rate, index, gain);
        }
        let (hz, q) = (self.hz.into(), self.q.into());
        match self.kind {
            Shape::Peak => Filter::peak(rate, hz, q, gain),
            Shape::Low | Shape::High => Filter::shelf(rate, hz, q, gain, self.kind == Shape::High),
        }
    }
}

/// How one song is treated.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recipe {
    /// Stage 1: decibels of musical tonal shaping at each of the `CENTRES`.
    pub tone: [f32; CENTRES.len()],
    /// Stage 2: decibels of hardware / headphone calibration at each of the
    /// `CENTRES`, applied after Stage 1 dynamics and staging.
    pub bands: [Band; CENTRES.len()],
    pub preamp: f32,
    pub hp_tone: [f32; CENTRES.len()],
    /// How much of a sudden rise is lifted on dynamic recordings.
    pub strike: f32,
    /// Peak-safe micro-contrast (post-transient sustain breathing for dense/hot masters).
    pub contrast: f32,
    /// Subtractive dynamic unmasking depth (low-mid mud pocket + harshness guard).
    pub unmask: f32,
    /// How much of what a quiet moment is short of comes back.
    pub detail: f32,
    /// Below zero, how much of the low end crosses to the other side with ITD;
    /// above, how much more the sides are given.
    pub room: f32,
    /// Mid/Side clarity staging: sub-bass center anchor, side low-mid
    /// de-congestion, and side air shimmer (bit-exact identity on mono).
    pub stage: f32,
    /// How loud the room around the song is.
    pub around: f32,
    /// Decibels that make the treated song as loud as it should be.
    pub level: f32,
    /// The same for the song as it is.
    pub bare_level: f32,
    /// 1 for the treated song, 0 for the song as it is.
    pub mix: f32,
    /// Seconds in which these values take the place of those before.
    pub glide: f32,
}

/// The numbers of a recipe, in the order they are handed to the filter.
pub const NUMBERS: usize = MIX + 2;

/// Where they stand, behind `tone` and `hp_tone`. The last one is the glide.
const HP_TONE: usize = CENTRES.len();
const PREAMP: usize = HP_TONE + CENTRES.len();
const SHAPES: usize = PREAMP + 1;
const STRIKE: usize = SHAPES + 3 * CENTRES.len();
const CONTRAST: usize = STRIKE + 1;
const UNMASK: usize = STRIKE + 2;
const DETAIL: usize = STRIKE + 3;
const ROOM: usize = STRIKE + 4;
const STAGE: usize = STRIKE + 5;
const AROUND: usize = STRIKE + 6;
const LEVEL: usize = STRIKE + 7;
const BARE_LEVEL: usize = STRIKE + 8;
const MIX: usize = STRIKE + 9;

impl Recipe {
    /// The song as it is, but for the limiter.
    pub const PLAIN: Recipe = Recipe {
        tone: [0.0; CENTRES.len()],
        bands: [Band {
            hz: 0.,
            q: 0.,
            kind: Shape::Peak,
        }; CENTRES.len()],
        preamp: 0.,
        hp_tone: [0.0; CENTRES.len()],
        strike: 0.0,
        contrast: 0.0,
        unmask: 0.0,
        detail: 0.0,
        room: 0.0,
        stage: 0.0,
        around: 0.0,
        level: 0.0,
        bare_level: 0.0,
        mix: 1.0,
        glide: 0.0,
    };

    pub fn to_numbers(self) -> [f32; NUMBERS] {
        let mut numbers = [0.0; NUMBERS];
        numbers[..CENTRES.len()].copy_from_slice(&self.tone);
        numbers[HP_TONE..PREAMP].copy_from_slice(&self.hp_tone);
        numbers[PREAMP] = self.preamp;
        for (fields, band) in numbers[SHAPES..STRIKE]
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(self.bands)
        {
            fields.copy_from_slice(&[band.hz, band.q, band.kind as u8 as f32]);
        }
        numbers[STRIKE..].copy_from_slice(&[
            self.strike,
            self.contrast,
            self.unmask,
            self.detail,
            self.room,
            self.stage,
            self.around,
            self.level,
            self.bare_level,
            self.mix,
            self.glide,
        ]);
        numbers
    }

    pub fn from_numbers(numbers: [f32; NUMBERS]) -> Recipe {
        let mut tone = [0.0; CENTRES.len()];
        tone.copy_from_slice(&numbers[..CENTRES.len()]);
        let mut hp_tone = [0.0; CENTRES.len()];
        hp_tone.copy_from_slice(&numbers[HP_TONE..PREAMP]);
        let bands = std::array::from_fn(|i| {
            let at = SHAPES + 3 * i;
            Band {
                hz: numbers[at],
                q: numbers[at + 1],
                kind: match numbers[at + 2] {
                    1. => Shape::Low,
                    2. => Shape::High,
                    _ => Shape::Peak,
                },
            }
        });
        let [
            strike,
            contrast,
            unmask,
            detail,
            room,
            stage,
            around,
            level,
            bare_level,
            mix,
            glide,
        ] = std::array::from_fn(|i| numbers[STRIKE + i]);
        Recipe {
            tone,
            hp_tone,
            bands,
            preamp: numbers[PREAMP],
            strike,
            contrast,
            unmask,
            detail,
            room,
            stage,
            around,
            level,
            bare_level,
            mix,
            glide,
        }
    }
}

pub fn factor(decibels: f64) -> f64 {
    10f64.powf(decibels / 20.0)
}

pub fn decibels(power: f64) -> f64 {
    10.0 * power.max(1e-12).log10()
}

/// A filter of the second order.
#[derive(Clone, Copy, Debug, Default)]
pub struct Filter {
    ahead: [f64; 3],
    back: [f64; 2],
}

impl Filter {
    const IDENTITY: Self = Self {
        ahead: [1., 0., 0.],
        back: [0.; 2],
    };
    pub fn new(ahead: [f64; 3], back: [f64; 3]) -> Self {
        Filter {
            ahead: ahead.map(|v| v / back[0]),
            back: [back[1] / back[0], back[2] / back[0]],
        }
    }

    /// The cosine of the angle and the width that all of them are made from.
    fn angle(rate: f64, at: f64, q: f64) -> (f64, f64) {
        let angle = TAU * at / rate;
        (angle.cos(), angle.sin() / (2.0 * q))
    }

    pub fn low_pass(rate: f64, at: f64, q: f64) -> Self {
        let (cos, width) = Self::angle(rate, at, q);
        if at >= rate * 0.49 {
            return Self::IDENTITY;
        }
        let half = (1.0 - cos) / 2.0;
        Self::new([half, 2.0 * half, half], [1.0 + width, -2.0 * cos, 1.0 - width])
    }

    pub fn high_pass(rate: f64, at: f64, q: f64) -> Self {
        let (cos, width) = Self::angle(rate, at, q);
        if at >= rate * 0.49 {
            return Self::default();
        }
        let half = (1.0 + cos) / 2.0;
        Self::new([half, -2.0 * half, half], [1.0 + width, -2.0 * cos, 1.0 - width])
    }

    /// Constant 0 dB peak gain band-pass (exact unity gain and 0 phase at `at`).
    /// Subtracting `g * bp(x)` from `x` forms a smooth, zipper-free dynamic cut.
    pub fn band_pass_unity(rate: f64, at: f64, q: f64) -> Self {
        if at >= 0.49 * rate {
            return Self::default();
        }
        let (cos, width) = Self::angle(rate, at, q);
        Self::new([width, 0.0, -width], [1.0 + width, -2.0 * cos, 1.0 - width])
    }

    /// Low and high pass of the first order. The two add up to what went in.
    pub(crate) fn gentle(rate: f64, at: f64) -> [Self; 2] {
        if at >= rate * 0.49 {
            return [Self::IDENTITY, Self::default()];
        }
        let width = (TAU / 2.0 * at / rate).tan();
        let back = [1.0 + width, width - 1.0, 0.0];
        [Self::new([width, width, 0.0], back), Self::new([1.0, -1.0, 0.0], back)]
    }

    pub fn peak(rate: f64, at: f64, q: f64, gain: f64) -> Self {
        if at >= 0.49 * rate {
            return Self::IDENTITY;
        }
        let (cos, width) = Self::angle(rate, at, q);
        let a = factor(gain / 2.0);
        Self::new(
            [1.0 + width * a, -2.0 * cos, 1.0 - width * a],
            [1.0 + width / a, -2.0 * cos, 1.0 - width / a],
        )
    }

    /// Everything above `at`, or below it, up or down.
    pub fn shelf(rate: f64, at: f64, q: f64, gain: f64, above: bool) -> Self {
        if at >= 0.49 * rate {
            return Self::IDENTITY;
        }
        let (cos, width) = Self::angle(rate, at, q);
        let a = factor(gain / 2.0);
        let slope = 2.0 * a.sqrt() * width;
        let cos = if above { -cos } else { cos };
        let (more, less) = (a + 1.0, a - 1.0);
        let ahead = [
            a * (more - less * cos + slope),
            2.0 * a * (less - more * cos),
            a * (more - less * cos - slope),
        ];
        let back = [
            more + less * cos + slope,
            -2.0 * (less + more * cos),
            more + less * cos - slope,
        ];
        // The upper shelf is the lower one with every other sample turned over.
        let turn = |[x, y, z]: [f64; 3]| if above { [x, -y, z] } else { [x, y, z] };
        Self::new(turn(ahead), turn(back))
    }

    /// The tone filter at one of the `CENTRES`.
    pub fn tone(rate: f64, band: usize, gain: f64) -> Self {
        let at = CENTRES[band];
        match band {
            0 => Self::shelf(rate, at, FRAC_1_SQRT_2, gain, false),
            _ if band == CENTRES.len() - 1 => Self::shelf(rate, at, FRAC_1_SQRT_2, gain, true),
            _ => Self::peak(rate, at, PEAK_Q, gain),
        }
    }

    /// Decibels it adds at a frequency.
    pub fn gain(&self, rate: f64, at: f64) -> f64 {
        let (sin, cos) = (TAU * at / rate).sin_cos();
        let (sin2, cos2) = (2.0 * TAU * at / rate).sin_cos();
        let power = |[x, y, z]: [f64; 3]| (x + y * cos + z * cos2).powi(2) + (y * sin + z * sin2).powi(2);
        decibels(power(self.ahead)) - decibels(power([1.0, self.back[0], self.back[1]]))
    }
}

/// What a filter remembers of the samples before.
#[derive(Clone, Copy, Default)]
pub struct Memory([Pair; 2]);

impl Memory {
    #[inline(always)]
    pub fn pass(&mut self, filter: &Filter, input: Pair) -> Pair {
        let mut output = [0.0; 2];
        let [first, second] = &mut self.0;
        for side in 0..2 {
            let x = input[side];
            let y = filter.ahead[0] * x + first[side];
            first[side] = filter.ahead[1] * x - filter.back[0] * y + second[side];
            second[side] = filter.ahead[2] * x - filter.back[1] * y;
            output[side] = y;
        }
        output
    }
}

/// Samples that wait for what is found out about them.
struct Delay {
    held: Vec<Pair>,
    at: usize,
}

impl Delay {
    fn new(length: usize) -> Self {
        Delay {
            held: vec![[0.0; 2]; length.max(1)],
            at: 0,
        }
    }

    #[inline(always)]
    fn pass(&mut self, input: Pair) -> Pair {
        let output = std::mem::replace(&mut self.held[self.at], input);
        self.at += 1;
        if self.at == self.held.len() {
            self.at = 0;
        }
        output
    }
}

/// Subtractive zero-zipper dynamic unmasking:
/// - Low-mid mud pocket (~270 Hz) dips gently only when boxiness masks bass & presence.
/// - Upper-mid harshness guard (~4.6 kHz) tames piercing sibilance/ringing spikes.
///
/// Uses fixed unity-peak band-pass filters with smoothly ramped scalar gains,
/// so there is zero filter-coefficient zipper noise and strictly negative peak impact.
struct Unmask {
    mud: Filter,
    harsh: Filter,
    mid_ref: Filter,
    memories: [Memory; 3],
    /// Accumulated per-millisecond powers: mud, harsh, mid reference, broadband.
    powers: [f64; 4],
    /// Smoothed power envelopes (updated once per ms).
    env: [f64; 4],
    /// Current scalar subtraction amount and per-sample ramp for mud & harsh.
    gains: [(f64, f64); 2],
    /// Smoothed target gains to avoid envelope flutter.
    smooth: [[f64; 5]; 2],
}

impl Unmask {
    const EASE: [f64; 5] = [0.1, 0.2, 0.4, 0.2, 0.1];
    /// Maximum subtraction factors (~ -1.4 dB mud, ~ -1.5 dB sibilance spikes).
    /// Conditional only: preserves warm lower-mid body and crisp guitar/hat bite.
    const MAX_MUD: f64 = 0.15;
    const MAX_HARSH: f64 = 0.16;

    fn new(rate: f64) -> Self {
        Unmask {
            mud: Filter::band_pass_unity(rate, 240.0, 1.3),
            harsh: Filter::band_pass_unity(rate, 6200.0, 2.0),
            mid_ref: Filter::band_pass_unity(rate, 1100.0, 0.7),
            memories: Default::default(),
            powers: [0.0; 4],
            env: [1e-10; 4],
            gains: [(0.0, 0.0); 2],
            smooth: [[0.0; 5]; 2],
        }
    }

    fn tick(&mut self, millisecond: usize, amount: f64) {
        let inv = 1.0 / millisecond as f64;
        let p = std::mem::take(&mut self.powers).map(|v| v * inv + 1e-12);
        // Slow-attack / slower-release envelopes (~35 ms attack, ~180 ms release)
        // stay well below audio-rate modulation so flutter stays negligible.
        for (env, power) in self.env.iter_mut().zip(p) {
            let rate = if power > *env { 0.028 } else { 0.0055 };
            *env += (power - *env) * rate;
        }
        // Only engage on real musical signal (above ~ -55 dBFS).
        let is_music = ((decibels(self.env[3]) + 55.0) / 10.0).clamp(0.0, 1.0);
        let mud_ratio = decibels(self.env[0]) - decibels(self.env[3]);
        let harsh_ratio = decibels(self.env[1]) - decibels(self.env[2]);

        // Only engage when 240 Hz mud or 6.2 kHz sibilance genuinely dominates,
        // leaving warm body and crisp guitars untouched on well-balanced mixes.
        let raw_mud = ((mud_ratio + 8.0) / 7.5).clamp(0.0, 1.0) * Self::MAX_MUD * amount * is_music;
        let raw_harsh = ((harsh_ratio + 1.5) / 6.5).clamp(0.0, 1.0) * Self::MAX_HARSH * amount * is_music;

        for (idx, raw) in [raw_mud, raw_harsh].into_iter().enumerate() {
            self.smooth[idx].rotate_right(1);
            self.smooth[idx][0] = raw.clamp(0.0, 0.30);
            let target: f64 = self.smooth[idx].iter().zip(Self::EASE).map(|(g, w)| g * w).sum();
            let (now, step) = &mut self.gains[idx];
            *step = (target - *now) * inv;
        }
    }

    #[inline(always)]
    fn pass(&mut self, input: Pair, active: bool) -> Pair {
        let mud = self.memories[0].pass(&self.mud, input);
        let harsh = self.memories[1].pass(&self.harsh, input);
        let mid = self.memories[2].pass(&self.mid_ref, input);
        self.powers[0] += mud[0] * mud[0] + mud[1] * mud[1];
        self.powers[1] += harsh[0] * harsh[0] + harsh[1] * harsh[1];
        self.powers[2] += mid[0] * mid[0] + mid[1] * mid[1];
        self.powers[3] += input[0] * input[0] + input[1] * input[1];
        self.gains[0].0 += self.gains[0].1;
        self.gains[1].0 += self.gains[1].1;
        if !active {
            return input;
        }
        let (gm, gh) = (self.gains[0].0, self.gains[1].0);
        [
            input[0] - gm * mud[0] - gh * harsh[0],
            input[1] - gm * mud[1] - gh * harsh[1],
        ]
    }
}

/// Bass, middle and treble, kept well apart. They are only listened to: added
/// up again their phase would be turned, and a song that was pressed hard for
/// loudness gets peaks of 3 dB more from that alone.
struct Split {
    /// Low pass and high pass at each of the two frequencies.
    filters: [[Filter; 2]; 2],
    memories: [Memory; 8],
}

impl Split {
    fn new(rate: f64) -> Self {
        Split {
            filters: SPLITS.map(|at| {
                [
                    Filter::low_pass(rate, at, FRAC_1_SQRT_2),
                    Filter::high_pass(rate, at, FRAC_1_SQRT_2),
                ]
            }),
            memories: Default::default(),
        }
    }

    #[inline(always)]
    fn pass(&mut self, input: Pair) -> [Pair; 3] {
        let [[low, high], [upper_low, upper_high]] = &self.filters;
        let [a, b, c, d, e, f, g, h] = &mut self.memories;
        let rest = d.pass(high, c.pass(high, input));
        [
            b.pass(low, a.pass(low, input)),
            f.pass(upper_low, e.pass(upper_low, rest)),
            h.pass(upper_high, g.pass(upper_high, rest)),
        ]
    }
}

/// Makes bass, middle and treble louder each by its own gain. With the same gain
/// for all three, the sound is exactly what it was.
struct Lift {
    bass: Filter,
    treble: Filter,
    memories: [Memory; 2],
}

impl Lift {
    fn new(rate: f64) -> Self {
        let [[bass, _], [_, treble]] = SPLITS.map(|at| Filter::gentle(rate, at));
        Lift {
            bass,
            treble,
            memories: Default::default(),
        }
    }

    #[inline(always)]
    fn pass(&mut self, input: Pair, [low, middle, high]: [f64; 3]) -> Pair {
        let bass = self.memories[0].pass(&self.bass, input);
        let treble = self.memories[1].pass(&self.treble, input);
        std::array::from_fn(|side| input[side] * middle + bass[side] * (low - middle) + treble[side] * (high - middle))
    }
}

/// How suddenly one band gets louder, how dense its sustain is, and how quiet
/// it is for this song: its level now against those before, in decibels, so
/// that quiet and loud music are treated alike.
#[derive(Clone, Copy, Default)]
struct Rise {
    /// The loudest of the last milliseconds. In the bass that spans half a wave,
    /// which would otherwise count as a rise of its own.
    recent: [f64; Rise::LONGEST],
    now: f64,
    before: f64,
    elapsed: usize,
    /// Its level over the last quarter of a second, and over the last seconds.
    lately: f64,
    usual: f64,
    /// What the last strike is still lifted by.
    lift: f64,
    /// Two envelopes of recent multi-band hits: `hit_slow - hit_fast` isolates
    /// the post-attack sustain tail so hits pop without touching steady notes.
    hit_fast: f64,
    hit_slow: f64,
    gains: [f64; Rise::EASE.len()],
}

impl Rise {
    const LONGEST: usize = 12;
    /// Milliseconds looked back on in bass, middle and treble.
    const SPANS: [usize; 3] = [12, 3, 1];
    /// Turns the steps from one millisecond to the next into a curve.
    const EASE: [f64; 5] = [0.1, 0.2, 0.4, 0.2, 0.1];

    /// Take in the power of a millisecond, and tell how many decibels it rose.
    fn hear(&mut self, power: f64, band: usize) -> f64 {
        self.recent.rotate_right(1);
        self.recent[0] = power;
        // A slow envelope starting from zero mistakes even a fade-in for
        // a drum. Grow its averaging window from the first audible block.
        if self.elapsed == 0 && power < 1e-10 {
            return 0.;
        }
        self.elapsed += 1;
        let follow = (2. / (self.elapsed as f64 + 1.)).max(0.03);
        let peak = self.recent[..Self::SPANS[band]].iter().copied().fold(0.0, f64::max);
        let toward = |level: &mut f64, up: f64, down: f64| {
            *level += (peak - *level) * if peak > *level { up } else { down };
        };
        toward(&mut self.now, 0.7, 0.03);
        toward(&mut self.before, follow, follow);
        toward(&mut self.lately, 0.004, 0.004);
        toward(&mut self.usual, 0.0005, 0.0005);
        decibels(self.now.max(1e-10)) - decibels(self.before.max(1e-10))
    }

    /// The gain in decibels: strike lift, peak-safe sustain contrast, and quiet
    /// micro-detail. It moves no faster than one hears as loudness: any faster
    /// would sound rough.
    fn gain(&mut self, strike: f64, hit: f64, band: usize, contrast: f64, detail: f64, headroom: f64) -> f64 {
        // Ease into the boost ceiling so the sharpest hits leave room
        // for the headphone filters before reaching the limiter.
        let limit = STRIKE_MOST[band];
        let lift = limit * (strike.max(0.) / limit).tanh();
        self.lift = lift.min(headroom).max(self.lift * (-1.0 / STRIKE_LASTS).exp());
        let quiet = decibels(self.usual) - decibels(self.lately);
        // What is far below the music is its end, or noise.
        let is_music = ((36.0 - quiet) / 12.0).clamp(0.0, 1.0);
        // Peak-safe micro-contrast: `hit_slow - hit_fast` is 0 on steady notes
        // and during the initial ~35 ms of a hit, then dips gently in the
        // post-attack sustain tail (~40..200 ms) so drums breathe on hot masters
        // without raising true peak or modulating steady tones.
        let follow = |env: &mut f64, up: f64, down: f64| {
            *env += (hit - *env) * if hit > *env { up } else { down };
        };
        follow(&mut self.hit_fast, 0.35, 0.025);
        follow(&mut self.hit_slow, 0.12, 0.006);
        let tail = ((self.hit_slow - self.hit_fast) * 2.2).clamp(0.0, 1.0);
        let pocket = -contrast * tail * CONTRAST_MOST[band] * is_music;

        self.gains.rotate_right(1);
        self.gains[0] = self.lift + pocket + (detail * quiet).clamp(0.0, DETAIL_MOST[band]) * is_music;
        self.gains
            .iter()
            .zip(Self::EASE)
            .map(|(gain, share)| gain * share)
            .sum()
    }
}

/// How far left and right stand apart, plus Mid/Side tonal clarity.
/// The side energy controls how much crosses. A mono recording stays untouched.
struct Room {
    /// Head-shadow low-pass (~750 Hz) + ~220 us ITD delay for crossfeed (`room < 0`).
    low: Filter,
    itd: Delay,
    energy: Pair,
    decay: f64,
    /// Sub-bass mono anchor (< 105 Hz).
    sub: Filter,
    /// Upper stereo widener (> 450 Hz, when `room > 0`).
    high: Filter,
    /// Subtle side low-mid clarity (~260 Hz) + broadband stereo space (> 380 Hz)
    /// + silky side air shimmer (> 5.5 kHz).
    side_mud: Filter,
    side_space: Filter,
    side_air: Filter,
    memories: [Memory; 6],
}

impl Room {
    /// ~220 microseconds interaural time difference for head-shadow crossfeed.
    const ITD_SECS: f64 = 0.00022;

    fn new(rate: f64) -> Self {
        let itd_samples = ((rate * Self::ITD_SECS).round() as usize).max(1);
        Room {
            low: Filter::gentle(rate, 750.)[0],
            energy: [0.; 2],
            decay: (-1.0 / (0.02 * rate)).exp(),
            itd: Delay::new(itd_samples),
            // First-order complementary filters avoid 2nd-order phase-cancellation
            // dips when added/subtracted in parallel against `apart`.
            sub: Filter::gentle(rate, 105.0)[0],
            high: Filter::gentle(rate, 450.0)[1],
            side_mud: Filter::band_pass_unity(rate, 260.0, 1.2),
            side_space: Filter::gentle(rate, 380.0)[1],
            side_air: Filter::gentle(rate, 5500.0)[1],
            memories: Default::default(),
        }
    }

    #[inline(always)]
    fn pass(&mut self, [left, right]: Pair, room: f64, stage: f64) -> Pair {
        let apart = (left - right) / 2.0;
        // A first-order low pass has a complementary high pass. Attenuate
        // locally without delay and delay only what travels to the far ear.
        let low = self.memories[0].pass(&self.low, [left, right]);
        let far = self.itd.pass(low);
        self.energy[0] = self.decay * self.energy[0] + (left - right).powi(2);
        self.energy[1] = self.decay * self.energy[1] + left * left + right * right;
        let cross = (-room).max(0.) * 0.5 * (self.energy[0] / self.energy[1].max(1e-20)).min(1.);
        let sub = self.memories[1].pass(&self.sub, [apart, 0.0])[0];
        let high = self.memories[2].pass(&self.high, [apart, 0.0])[0];
        let mud = self.memories[3].pass(&self.side_mud, [apart, 0.0])[0];
        let space = self.memories[4].pass(&self.side_space, [apart, 0.0])[0];
        let air = self.memories[5].pass(&self.side_air, [apart, 0.0])[0];

        let widen = room.max(0.);
        // Widening and staging target the same side signal. Adding the
        // cuts can take it through zero and reverse bass polarity.
        let sub_cut = (widen * 0.5).max(stage * 0.60).min(0.72);
        let mut change = high * widen - sub * sub_cut;
        if stage > 0.0 {
            // Lock sub-bass (< 105 Hz) cleanly to center, keep a light touch on
            // side mud, and open broadband stereo space (> 380 Hz) + top air
            // (> 5.5 kHz) so instruments bloom outward while center stays solid.
            change -= mud * (stage * 0.09).min(0.12);
            change += space * (stage * 0.32).min(0.42);
            change += air * (stage * 0.28).min(0.38);
        }
        [
            left + change + cross * (far[1] - low[0]),
            right - change + cross * (far[0] - low[1]),
        ]
    }
}

/// Finds the peaks of the wave between the samples, at four times the rate.
struct Between {
    active: usize,
    held: [Pair; 2 * Between::REACH],
    cursor: usize,
    shares: [[f64; Between::REACH]; 3],
}

impl Between {
    const REACH: usize = 12;

    fn new() -> Self {
        let middle = (Self::REACH / 2) as f64;
        let shares = [0.25, 0.5, 0.75].map(|part| {
            let share = |i: usize| {
                let away = (i as f64 + 1.0 - middle - part) * TAU / 2.0;
                let window = (away / middle / 2.0).cos().powi(2);
                away.sin() / away * window
            };
            let shares: [f64; Self::REACH] = std::array::from_fn(share);
            let sum: f64 = shares.iter().sum();
            shares.map(|s| s / sum)
        });
        Between {
            active: 0,
            held: [[0.0; 2]; Self::REACH * 2],
            cursor: 0,
            shares,
        }
    }

    fn peak(&mut self, input: Pair) -> f64 {
        // Mirror the ring so the interpolation window is always contiguous.
        self.held[self.cursor] = input;
        self.held[self.cursor + Self::REACH] = input;
        self.cursor = (self.cursor + 1) % Self::REACH;
        let mut peak = input[0].abs().max(input[1].abs());
        // Each phase has absolute weights summing to less than two.
        // Keep checking until the last large sample has left the FIR.
        if peak >= CEILING / 2.0 {
            self.active = Self::REACH;
        }
        if self.active == 0 {
            return peak;
        }
        self.active -= 1;
        let window = &self.held[self.cursor..self.cursor + Self::REACH];
        for shares in &self.shares {
            let mut wave = [0.0; 2];
            for (pair, share) in window.iter().zip(shares) {
                wave[0] += pair[0] * share;
                wave[1] += pair[1] * share;
            }
            peak = peak.max(wave[0].abs()).max(wave[1].abs());
        }
        peak
    }
}

/// Turns down before a peak that would go over the ceiling. The least gain that
/// any sample ahead needs is held while its mean is taken, so the mean is there
/// when the peak is.
struct Limiter {
    between: Between,
    /// Gains and when they were needed, each smaller than the one before.
    needed: VecDeque<(u64, f64)>,
    time: u64,
    /// Fast release for isolated transients; slow floor for sustained loudness.
    fast: f64,
    slow: f64,
    recover_fast: f64,
    recover_slow: f64,
    hold_slow: f64,
    smooth: Vec<f64>,
    cursor: usize,
    sum: f64,
    window_sum: f64,
    delay: Delay,
}

impl Limiter {
    const AHEAD: f64 = 0.008;

    fn new(rate: f64) -> Self {
        let ahead = ((rate * Self::AHEAD) as usize).max(1);
        Limiter {
            between: Between::new(),
            needed: VecDeque::with_capacity(ahead + Between::REACH + 1),
            time: 0,
            fast: 1.0,
            slow: 1.0,
            recover_fast: 1.0 - (-1.0 / (0.035 * rate)).exp(),
            recover_slow: 1.0 - (-1.0 / (0.140 * rate)).exp(),
            hold_slow: 1.0 - (-1.0 / (0.120 * rate)).exp(),
            smooth: vec![1.0; ahead],
            cursor: 0,
            sum: ahead as f64,
            window_sum: 0.,
            // A peak between samples is only known once those after it are in.
            delay: Delay::new(ahead + Between::REACH),
        }
    }

    #[inline(always)]
    fn pass(&mut self, input: Pair) -> Pair {
        let peak = self.between.peak(input);
        let span = self.delay.held.len() as u64;
        while self.needed.front().is_some_and(|(when, _)| when + span < self.time) {
            self.needed.pop_front();
        }
        // Unity is implicit when no peak in the lookahead needs limiting.
        if peak > CEILING {
            let gain = CEILING / peak;
            while self.needed.back().is_some_and(|(_, later)| *later >= gain) {
                self.needed.pop_back();
            }
            self.needed.push_back((self.time, gain));
        }
        self.time += 1;
        let least = self.needed.front().map_or(1.0, |(_, gain)| *gain);
        self.fast = least.min(self.fast + (1.0 - self.fast) * self.recover_fast);
        if least < self.slow {
            self.slow += (least - self.slow) * self.hold_slow;
        } else {
            self.slow += (1.0 - self.slow) * self.recover_slow;
        }
        let target = self.fast.min(self.slow);
        self.sum += target - std::mem::replace(&mut self.smooth[self.cursor], target);
        self.cursor += 1;
        // Each complete window replaces the running difference, bounding roundoff.
        self.window_sum += target;
        if self.cursor == self.smooth.len() {
            self.cursor = 0;
            self.sum = std::mem::take(&mut self.window_sum);
        }
        let gain = (self.sum / self.smooth.len() as f64).min(1.0);
        self.delay.pass(input).map(|v| (v * gain).clamp(-1.0, 1.0))
    }
}

/// A value on its way to another.
#[derive(Clone, Copy)]
struct Glide {
    now: f64,
    goal: f64,
}

impl Glide {
    /// One millisecond further, where the whole way takes about `length` of them.
    fn step(&mut self, length: f64) -> bool {
        if (self.goal - self.now).abs() < 1e-4 {
            let moved = self.now != self.goal;
            self.now = self.goal;
            return moved;
        }
        self.now += (self.goal - self.now) * (4.0 / length).min(1.0);
        true
    }
}

/// The output trim and the limiter behind it. Nothing before them depends on
/// the trim, so another one is tried without the rest of the chain.
pub struct Output {
    gain: f64,
    limiter: Limiter,
}

impl Output {
    pub fn new(rate: f64, level: f32) -> Self {
        Self {
            gain: factor(level.into()),
            limiter: Limiter::new(rate),
        }
    }

    pub fn pass(&mut self, input: Pair) -> Pair {
        self.limiter.pass(input.map(|v| v * self.gain))
    }
}

/// Fixed dry reference for matching loudness. Live bypass still runs the
/// wet path so that switching back never starts with cold filters.
pub struct DryReference {
    delay: Delay,
    output: Output,
}

impl DryReference {
    pub fn new(rate: f64, level: f32) -> Self {
        Self {
            delay: Delay::new(Chain::millisecond(rate) * Chain::AHEAD),
            output: Output::new(rate, level),
        }
    }

    pub fn pass(&mut self, input: Pair) -> Pair {
        self.output.pass(self.delay.pass(input))
    }
}

pub struct Chain {
    rate: f64,
    recipe: Recipe,
    values: [Glide; NUMBERS],
    gliding: bool,
    /// Gains on the treated and raw paths, and Stage 2 preamp.
    levels: [f64; 3],
    level_steps: [f64; 3],
    /// Samples in a millisecond, and how many of this one have passed.
    millisecond: usize,
    passed: usize,
    /// Stage 1: musical tone bank.
    tone: [(Filter, Memory); CENTRES.len()],
    /// Stage 2: hardware / headphone calibration bank (after dynamics & staging).
    hp_tone: [(Filter, Memory); CENTRES.len()],
    bands: [Band; CENTRES.len()],
    hp_active: bool,
    unmask: Unmask,
    split: Split,
    rises: [Rise; 3],
    powers: [f64; 3],
    peak: f64,
    /// The gain of each band at the last millisecond, and its step per sample.
    gains: [(f64, f64); 3],
    /// The same for the mix, which goes over fast enough to be heard as steps.
    mix: (f64, f64),
    waiting: Delay,
    lift: Lift,
    room: Room,
    /// Only while there is one: it costs as much as all the rest.
    around: Option<Box<Around>>,
    bare: Delay,
    limiter: Limiter,
}

impl Chain {
    /// Delay shared by the dry and processed paths, in stereo frames.
    pub fn latency(&self) -> usize {
        self.bare.held.len() + self.limiter.delay.held.len()
    }

    /// Milliseconds the sound waits, so that a lift is there when its strike is.
    const AHEAD: usize = 4;

    fn millisecond(rate: f64) -> usize {
        ((rate / 1000.0).round() as usize).max(1)
    }

    pub fn new(rate: f64, recipe: Recipe) -> Self {
        let millisecond = Self::millisecond(rate);
        let ahead = millisecond * Self::AHEAD;
        let mut chain = Chain {
            rate,
            recipe,
            gliding: false,
            values: recipe.to_numbers().map(|value| Glide {
                now: value.into(),
                goal: value.into(),
            }),
            levels: [recipe.level, recipe.bare_level, recipe.preamp].map(|v| factor(v.into())),
            level_steps: [0.; 3],
            millisecond,
            passed: 0,
            tone: [(Filter::default(), Memory::default()); CENTRES.len()],
            hp_tone: [(Filter::default(), Memory::default()); CENTRES.len()],
            bands: recipe.bands,
            hp_active: false,
            unmask: Unmask::new(rate),
            split: Split::new(rate),
            rises: Default::default(),
            powers: [0.0; 3],
            peak: 0.,
            gains: [(1.0, 0.0); 3],
            mix: (recipe.mix.into(), 0.0),
            waiting: Delay::new(ahead),
            lift: Lift::new(rate),
            room: Room::new(rate),
            around: (recipe.around > 0.).then(|| Box::new(Around::new(rate))),
            bare: Delay::new(ahead),
            limiter: Limiter::new(rate),
        };
        chain.tune();
        chain.tune_hp();
        chain
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn recipe(&self) -> Recipe {
        self.recipe
    }

    /// Treat what comes from here on by another recipe.
    pub fn follow(&mut self, recipe: Recipe) {
        if recipe == self.recipe {
            return;
        }
        self.gliding = true;
        self.recipe = recipe;
        for (value, goal) in self.values.iter_mut().zip(recipe.to_numbers()) {
            value.goal = goal.into();
        }
        if recipe.around > 0. && self.around.is_none() {
            self.around = Some(Box::new(Around::new(self.rate)));
        }
    }

    /// Set Stage 1 tone filters to where their gains are now.
    fn tune(&mut self) {
        for (band, (filter, _)) in self.tone.iter_mut().enumerate() {
            *filter = Filter::tone(self.rate, band, self.values[band].now);
        }
    }

    /// Set Stage 2 hardware calibration filters to where their gains are now.
    fn tune_hp(&mut self) {
        self.hp_active = self.values[HP_TONE..PREAMP]
            .iter()
            .any(|v| v.now.abs() > 1e-4 || v.goal.abs() > 1e-4);
        for (band, (filter, _)) in self.hp_tone.iter_mut().enumerate() {
            *filter = self.bands[band].filter(self.rate, band, self.values[HP_TONE + band].now);
        }
    }

    // Most songs spend almost their entire duration at fixed settings.
    fn advance_recipe(&mut self) {
        self.gliding = false;
        let glide = f64::from(self.recipe.glide) * 1000.0;
        let mut retune = false;
        let mut retune_hp = false;
        for (at, value) in self.values.iter_mut().enumerate() {
            if (SHAPES..STRIKE).contains(&at) {
                continue;
            }
            if (HP_TONE..PREAMP).contains(&at) {
                let i = at - HP_TONE;
                if self.bands[i] != self.recipe.bands[i] {
                    // Change the poles only after the old band has faded away.
                    if value.now.abs() < 1e-4 {
                        self.hp_tone[i].1 = Memory::default();
                        self.bands[i] = self.recipe.bands[i];
                        value.goal = self.recipe.hp_tone[i].into();
                        retune_hp = true;
                    } else {
                        value.goal = 0.;
                    }
                }
            }
            let moved = value.step(if at == MIX { 20.0 } else { glide.max(80.0) });
            self.gliding |= moved;
            retune |= moved && at < HP_TONE;
            retune_hp |= moved && (HP_TONE..PREAMP).contains(&at);
        }
        if retune {
            self.tune();
        }
        if retune_hp {
            self.tune_hp();
        }
        let levels = [LEVEL, BARE_LEVEL, PREAMP].map(|i| factor(self.values[i].now));
        if self.values[AROUND].now == 0. && self.values[AROUND].goal == 0. {
            self.around = None;
        }
        if self.gliding {
            self.level_steps = std::array::from_fn(|i| (levels[i] - self.levels[i]) / self.millisecond as f64);
            self.mix.1 = (self.values[MIX].now - self.mix.0) / self.millisecond as f64;
        } else {
            // The final sample ramp has arrived. Discard its rounding error.
            self.levels = levels;
            self.level_steps = [0.; 3];
            self.mix = (self.values[MIX].now, 0.);
        }
    }

    fn tick(&mut self) {
        if self.gliding {
            self.advance_recipe();
        }
        let [strike, contrast, unmask, detail] = [STRIKE, CONTRAST, UNMASK, DETAIL].map(|at| self.values[at].now);
        self.unmask.tick(self.millisecond, unmask);

        let powers = std::mem::take(&mut self.powers).map(|power| power / self.millisecond as f64);
        let rises: [f64; 3] = std::array::from_fn(|band| self.rises[band].hear(powers[band], band));
        // A drum is sudden in more than one band. A voice or a string that wavers
        // in one of them is not to be touched.
        let [a, b, c] = rises;
        let second = a.min(b).max(a.max(b).min(c));
        let hit = ((second - STRIKE_FROM) / 2.8).clamp(0.0, 1.0);
        let pulse = ((second - CONTRAST_FROM) / 2.4).clamp(0.0, 1.0);
        // Preserve the attack of a hit that already fills the available
        // range. Adding gain here only forces the limiter to take it back.
        let headroom = (-decibels((self.peak / CEILING).powi(2))).max(0.);
        self.peak *= (-1. / STRIKE_LASTS).exp();
        let total: f64 = self.rises.iter().map(|rise| rise.lately).sum();
        for band in 0..3 {
            // A bass note can leave a brief trace in the upper detectors.
            // As it decays, lifting that empty band modulates the note.
            let share = self.rises[band].lately / total.max(1e-12);
            let detail = detail * ((decibels(share) + 36.) / 12.).clamp(0., 1.);
            let gain =
                factor(self.rises[band].gain(strike * hit * rises[band], pulse, band, contrast, detail, headroom));
            let (now, step) = &mut self.gains[band];
            *step = (gain - *now) / self.millisecond as f64;
        }
    }

    /// Wet signal before output trim and limiting. Use a separate chain
    /// for this measurement because the dry path and limiter do not advance.
    #[inline(always)]
    pub fn process_wet(&mut self, input: Pair) -> Pair {
        if self.passed == self.millisecond {
            self.tick();
            self.passed = 0;
        }
        self.passed += 1;
        if self.gliding {
            for (level, step) in self.levels.iter_mut().zip(self.level_steps) {
                *level += step;
            }
            self.mix.0 += self.mix.1;
        }
        let room = self.values[ROOM].now;
        let stage = self.values[STAGE].now;
        let unmask_active = self.values[UNMASK].now > 1e-4 || self.values[UNMASK].goal > 1e-4;

        // Stage 1: universal musical refinement (tone -> dynamic unmasking ->
        // transient/sustain dynamics -> ITD+ILD staging & M/S clarity).
        let mut sound = input;
        for (filter, memory) in &mut self.tone {
            sound = memory.pass(filter, sound);
        }
        sound = self.unmask.pass(sound, unmask_active);
        self.peak = self.peak.max(sound[0].abs()).max(sound[1].abs());
        for (power, band) in self.powers.iter_mut().zip(self.split.pass(sound)) {
            *power += band[0] * band[0] + band[1] * band[1];
        }
        let gains = self.gains.each_mut().map(|(gain, step)| {
            *gain += *step;
            *gain
        });
        sound = self.lift.pass(self.waiting.pass(sound), gains);
        sound = self.room.pass(sound, room, stage);
        if let Some(around) = &mut self.around {
            let back = around.pass(sound);
            let share = self.values[AROUND].now;
            sound = [sound[0] + back[0] * share, sound[1] + back[1] * share];
        }

        // Stage 2: hardware calibration (after dynamics so detection always
        // responds to the music, never to headphone EQ).
        sound = sound.map(|v| v * self.levels[2]);
        if self.hp_active {
            for (filter, memory) in &mut self.hp_tone {
                sound = memory.pass(filter, sound);
            }
        }

        sound
    }

    #[inline(always)]
    pub fn pass(&mut self, input: Pair) -> Pair {
        // The loudness trim includes Stage 2. Applying it before Stage 1
        // would change the detectors every time the headphones changed.
        let wet = self.process_wet(input);
        let wet_gain = self.levels[0] * self.mix.0;
        let dry_gain = 1. - self.mix.0;
        let bare = self.bare.pass(input.map(|v| v * self.levels[1]));
        self.limiter.pass([
            wet[0] * wet_gain + bare[0] * dry_gain,
            wet[1] * wet_gain + bare[1] * dry_gain,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    #[test]
    fn opening_silence_and_a_soft_note_have_no_strike() {
        for size in [0.0, 0.00001, 0.001, 0.03] {
            let mut chain = Chain::new(
                RATE,
                Recipe {
                    strike: 1.,
                    contrast: 1.,
                    ..Recipe::PLAIN
                },
            );
            for (i, v) in tone(440., size, 0.1).enumerate() {
                let v = v * (i as f64 / 2400.).min(1.);
                chain.pass([v; 2]);
                assert!(chain.rises.iter().all(|r| r.lift == 0. && r.hit_fast == 0.));
            }
        }
    }

    #[test]
    fn hard_pan_has_no_delayed_notch_on_the_near_side() {
        let mut previous = 0.;
        for at in [100., 500., 750., 1000., 2000., 4000.] {
            let mut room = Room::new(RATE);
            let samples: Vec<_> = tone(at, 1., 0.2)
                .map(|v| room.pass([v, 0.], -0.35, 0.)[0])
                .skip(4800)
                .collect();
            let gain = found(&samples, at).0;
            assert!(gain >= previous && gain <= 1., "{at} {gain}");
            previous = gain;
        }
    }

    #[test]
    fn widening_preserves_sub_bass_polarity_at_full_strength() {
        // At -19 dB width, 200% strength gives room 0.9 and stage 1.4.
        let mut room = Room::new(RATE);
        let mut projection = 0.;
        let mut power = 0.;
        for (i, v) in tone(20., 1., 0.5).enumerate() {
            let [l, r] = room.pass([v, -v], 0.9, 1.4);
            if i >= 4800 {
                projection += v * (l - r) / 2.;
                power += v * v;
            }
        }
        assert!(projection / power > 0., "side gain {}", projection / power);
    }

    #[test]
    fn widening_keeps_the_sub_anchor() {
        let at = |width| {
            let mut r = Room::new(RATE);
            (0..4800).map(|_| r.pass([1., -1.], width, 1.)[0]).last().unwrap()
        };
        assert!((at(0.) - at(1e-8)).abs() < 1e-6);
    }

    #[test]
    fn high_bands_drop_out_on_low_rate_sources() {
        for rate in [8000., 16000., 22050.] {
            for (i, &at) in CENTRES.iter().enumerate() {
                if at >= rate * 0.49 {
                    assert_eq!(Memory::default().pass(&Filter::tone(rate, i, 6.), [1.; 2]), [1.; 2]);
                }
            }
        }
    }

    #[test]
    fn a_join_ramps_the_level_between_samples() {
        let mut c = Chain::new(RATE, Recipe::PLAIN);
        c.follow(Recipe {
            level: 6.,
            ..Recipe::PLAIN
        });
        let mut last = 1.;
        for _ in 0..200 {
            c.pass([0.; 2]);
            assert!((c.levels[0] - last).abs() < 0.01);
            last = c.levels[0];
        }
        assert!(last > 1.);
    }

    #[test]
    fn dry_reference_matches_live_bypass_through_limiting_and_release() {
        for rate in [44100., RATE, 96000.] {
            let recipe = Recipe {
                mix: 0.,
                bare_level: 3.,
                ..all()
            };
            let mut reference = DryReference::new(rate, recipe.bare_level);
            let mut live = Chain::new(rate, recipe);
            for i in 0..24000 {
                let v = (i as f64 * 0.8).sin() * if i % 6000 < 200 { 1. } else { 0.1 };
                let pair = [v, -v * 0.5];
                assert_eq!(reference.pass(pair), live.pass(pair));
            }
        }
    }

    #[test]
    fn the_wet_path_behind_another_trim_is_the_whole_chain_at_that_trim() {
        let recipe = Recipe { level: 4., ..all() };
        let mut whole = Chain::new(RATE, recipe);
        let mut wet = Chain::new(RATE, Recipe { level: -9., ..recipe });
        let mut output = Output::new(RATE, recipe.level);
        for i in 0..24000 {
            let v = (i as f64 * 0.8).sin() * if i % 6000 < 200 { 1. } else { 0.1 };
            let pair = [v, -v * 0.5];
            assert_eq!(output.pass(wet.process_wet(pair)), whole.pass(pair));
        }
    }

    #[test]
    fn quiet_interpolation_cannot_cross_the_ceiling() {
        for phase in Between::new().shares {
            assert!(phase.iter().map(|v| v.abs()).sum::<f64>() < 2.);
        }
    }

    #[test]
    fn limiter_spreads_a_drum_attack_across_the_lookahead() {
        let mut limiter = Limiter::new(RATE);
        let mut previous = 1.;
        let mut steepest = 0_f64;
        // The quiet channel carries the linked gain without the hit.
        for i in 0..2000 {
            let hit = if i == 1000 { CEILING * 2. } else { 0. };
            let gain = limiter.pass([hit, 0.1])[1] / 0.1;
            if i >= 1000 {
                steepest = steepest.max(previous - gain);
            }
            previous = gain;
        }
        assert!(steepest <= 0.5 / (0.008 * RATE) + 1e-10, "{steepest}");
    }

    #[test]
    fn limiter_rebases_after_a_window() {
        let mut l = Limiter::new(RATE);
        l.sum -= 1e-8;
        for _ in 0..l.smooth.len() {
            l.pass([0.; 2]);
        }
        assert_eq!(l.sum, l.smooth.len() as f64);
    }

    fn tone(at: f64, size: f64, seconds: f64) -> impl Iterator<Item = f64> {
        (0..(RATE * seconds) as usize).map(move |i| (TAU * at * i as f64 / RATE).sin() * size)
    }

    /// The size of a tone in a sound, and that of all the rest, over whole waves.
    fn found(sound: &[f64], at: f64) -> (f64, f64) {
        let turn = |i: usize| (TAU * at * i as f64 / RATE).sin_cos();
        let half = sound.len() as f64 / 2.0;
        let (sin, cos) = sound.iter().enumerate().fold((0.0, 0.0), |(sin, cos), (i, v)| {
            let (s, c) = turn(i);
            (sin + v * s / half, cos + v * c / half)
        });
        let rest = sound.iter().enumerate().map(|(i, v)| {
            let (s, c) = turn(i);
            (v - sin * s - cos * c).powi(2)
        });
        (sin.hypot(cos), (rest.sum::<f64>() / half).sqrt())
    }

    fn all() -> Recipe {
        Recipe {
            tone: [3.0, -2.0, 1.0, 0.0, 2.0, -1.0, 0.0, 2.0, -1.5, 3.0, -3.0, 2.0, 1.0, 4.0],
            hp_tone: [-4.0, -3.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 0.0, -2.0, 0.0, 1.0],
            strike: 1.0,
            contrast: 0.7,
            unmask: 0.8,
            detail: 0.3,
            stage: 0.7,
            around: 0.2,
            ..Recipe::PLAIN
        }
    }

    #[test]
    fn a_song_that_needs_nothing_only_comes_later() {
        let untouched = Recipe { mix: 0.0, ..all() };
        for recipe in [Recipe::PLAIN, untouched] {
            let mut chain = Chain::new(RATE, recipe);
            let song: Vec<f64> = tone(61.0, 0.4, 0.5)
                .zip(tone(3333.0, 0.4, 0.5))
                .map(|(a, b)| a + b)
                .collect();
            let out: Vec<f64> = song.iter().map(|v| chain.pass([*v, -v])[1]).collect();
            let late = chain.latency();
            for (now, before) in out[late..].iter().zip(&song) {
                assert!((now + before).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn detail_does_not_modulate_a_steady_bass_note() {
        let mut chain = Chain::new(
            RATE,
            Recipe {
                detail: 0.22,
                ..Recipe::PLAIN
            },
        );
        let out: Vec<_> = tone(70., 0.5, 4.).map(|v| chain.pass([v, v])[0]).collect();
        let (size, rest) = found(&out[48_000..144_000], 70.);
        assert!(rest / size < 1e-6, "{}", rest / size);
    }

    #[test]
    fn a_steady_note_stays_clean() {
        for (at, most) in [(50.0, 0.01), (110.0, 0.005), (1000.0, 0.001), (6000.0, 0.001)] {
            let mut chain = Chain::new(RATE, all());
            let out: Vec<f64> = tone(at, 0.3, 4.0).map(|v| chain.pass([v, v])[0]).collect();
            let (size, rest) = found(&out[96_000..], at);
            assert!(rest / size < most, "{at}: {}", rest / size);
        }
    }

    #[test]
    fn music_without_a_hit_is_not_made_rough() {
        // A chord of a loud guitar, whose tones rub against each other.
        let chord = |i: usize| {
            let wave: f64 = [98.0, 147.0, 196.5, 247.0, 294.0]
                .iter()
                .map(|at| (TAU * at * i as f64 / RATE).sin())
                .sum();
            (wave * 1.5).tanh() * 0.3
        };
        let recipe = Recipe {
            strike: 1.0,
            contrast: 1.0,
            ..Recipe::PLAIN
        };
        let mut chains = [recipe, Recipe::PLAIN].map(|recipe| Chain::new(RATE, recipe));
        let (mut apart, mut all) = (0.0, 0.0);
        for i in 0..96_000 {
            let [treated, plain] = chains.each_mut().map(|chain| chain.pass([chord(i); 2])[0]);
            if i > 48_000 {
                apart += (treated - plain).powi(2);
                all += plain.powi(2);
            }
        }
        assert!(decibels(apart / all) < -60.0, "{}", decibels(apart / all));
    }

    #[test]
    fn a_full_scale_attack_gets_no_extra_strike() {
        let mut chain = Chain::new(
            RATE,
            Recipe {
                strike: 1.,
                ..Recipe::PLAIN
            },
        );
        for i in 0..24000 {
            chain.pass([(i as f64 * 0.07).sin() * 0.001; 2]);
        }
        chain.pass([1.; 2]);
        for _ in 0..48 {
            chain.pass([0.; 2]);
        }
        assert!(chain.rises.iter().all(|rise| rise.lift == 0.));
    }

    #[test]
    fn a_hit_is_lifted_alike_when_quiet_and_when_loud() {
        let lift = |size: f64| {
            let recipe = Recipe {
                strike: 0.6,
                ..Recipe::PLAIN
            };
            let mut chains = [recipe, Recipe::PLAIN].map(|recipe| Chain::new(RATE, recipe));
            let mut peaks = [0.0f64; 2];
            for (i, v) in tone(1000.0, size, 0.6).enumerate() {
                let v = if i < 24_000 { v * 0.1 } else { v };
                for (chain, peak) in chains.iter_mut().zip(&mut peaks) {
                    let out = chain.pass([v, v])[0].abs();
                    if (24_000..26_000).contains(&i) {
                        *peak = peak.max(out);
                    }
                }
            }
            20.0 * (peaks[0] / peaks[1]).log10()
        };
        let (quiet, loud) = (lift(0.004), lift(0.4));
        assert!(loud > 3.0 && (quiet - loud).abs() < 0.2, "{quiet} {loud}");
    }

    #[test]
    fn nothing_goes_over_the_ceiling_not_even_between_samples() {
        // Every sample sits at 0.92 of the wave, which goes higher in between.
        let recipe = Recipe {
            level: 6.0,
            ..Recipe::PLAIN
        };
        let mut chain = Chain::new(RATE, recipe);
        let mut between = Between::new();
        for i in 0..48_000 {
            let burst = if i % 9000 < 3000 { 1.0 } else { 0.05 };
            let v = (TAU * (0.25 * f64::from(i) + 0.125)).sin() * burst;
            let peak = between.peak(chain.pass([v, v]));
            assert!(peak <= CEILING * 1.01, "{i}: {peak}");
        }
    }

    #[test]
    fn a_damaged_file_spoils_only_its_own_moment() {
        // The rate of a file can be wrong too.
        for rate in [100.0, 400.0, RATE] {
            let mut chain = Chain::new(rate, all());
            let spoiled = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX];
            for sample in spoiled {
                chain.pass(heard([sample, 0.1]));
            }
            let after = (0..2 * RATE as usize).map(|_| chain.pass(heard([0.0; 2])));
            let last = after.last().unwrap();
            assert!(last.iter().all(|v| v.abs() < 1e-3), "{rate}: {last:?}");
        }
    }

    #[test]
    fn room_and_stage_leave_what_both_sides_share() {
        for (room, stage) in [(-0.7, 0.0), (0.6, 0.0), (0.0, 1.0), (-0.4, 0.8)] {
            let mut chain = Chain::new(
                RATE,
                Recipe {
                    room,
                    stage,
                    ..Recipe::PLAIN
                },
            );
            let mut plain = Chain::new(RATE, Recipe::PLAIN);
            for v in tone(440.0, 0.5, 0.1) {
                assert_eq!(chain.pass([v, v]), plain.pass([v, v]));
            }
            if room != 0.0 {
                // A sound on one side reaches the other one only when it may cross.
                let quiet: f64 = tone(600.0, 0.5, 0.5)
                    .map(|v| chain.pass([v, 0.0])[1].abs())
                    .fold(0.0, f64::max);
                assert!(quiet > 0.05, "{room}/{stage}: {quiet}");
            }
        }
    }

    #[test]
    fn dynamic_unmasking_cuts_mud_and_harshness_without_raising_peaks() {
        for (at, min_cut_db) in [(240.0, 0.6), (6200.0, 0.6)] {
            let recipe = Recipe {
                unmask: 1.0,
                ..Recipe::PLAIN
            };
            let mut chain = Chain::new(RATE, recipe);
            let mut plain = Chain::new(RATE, Recipe::PLAIN);
            let (mut treated_p, mut plain_p, mut peak_t, mut peak_p) = (0.0, 0.0, 0.0f64, 0.0f64);
            for (i, v) in tone(at, 0.4, 0.8).enumerate() {
                let t = chain.pass([v, v])[0];
                let p = plain.pass([v, v])[0];
                if i > 24_000 {
                    treated_p += t * t;
                    plain_p += p * p;
                    peak_t = peak_t.max(t.abs());
                    peak_p = peak_p.max(p.abs());
                }
            }
            let delta = decibels(treated_p / plain_p);
            assert!(delta <= -min_cut_db, "{at} Hz: delta {delta:.2} dB");
            assert!(peak_t <= peak_p + 1e-6, "{at} Hz: peak raised {peak_t} > {peak_p}");
        }
    }

    #[test]
    fn stage_2_headphone_eq_does_not_alter_stage_1_dynamics_detection() {
        // Two recipes with identical Stage 1 but drastic Stage 2 bass cut:
        // Stage 1 transient detector must still fire identically.
        let base = Recipe {
            strike: 0.8,
            ..Recipe::PLAIN
        };
        let with_hp = Recipe {
            // The final loudness trim includes the headphone response.
            level: -3.,
            preamp: -6.,
            hp_tone: [-10.0, -8.0, -4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ..base
        };
        let mut c1 = Chain::new(RATE, base);
        let mut c2 = Chain::new(RATE, with_hp);
        // High-frequency hit at 2 kHz (where hp_tone is ~0 dB) + 60 Hz bass step.
        let mut peaks = [0.0f64; 2];
        for i in 0..30_000 {
            let amp = if i < 24_000 { 0.05 } else { 0.35 };
            let v = amp * ((TAU * 60.0 * i as f64 / RATE).sin() + (TAU * 2000.0 * i as f64 / RATE).sin()) * 0.5;
            let o1 = c1.pass([v, v])[0];
            let o2 = c2.pass([v, v])[0];
            assert_eq!(c1.powers, c2.powers);
            assert_eq!(c1.unmask.env, c2.unmask.env);
            if (24_000..26_000).contains(&i) {
                // Compare the 2 kHz component via high-passed difference isn't needed;
                // check c1.rises[0].lift vs c2.rises[0].lift directly!
                let _ = (o1, o2);
                peaks[0] = peaks[0].max(c1.rises[0].lift);
                peaks[1] = peaks[1].max(c2.rises[0].lift);
            }
        }
        assert!(peaks[0] > 0.5 && (peaks[0] - peaks[1]).abs() < 1e-9, "{peaks:?}");
    }

    #[test]
    fn itd_crossfeed_delays_contralateral_channel_and_preserves_mono() {
        let mut chain = Chain::new(
            RATE,
            Recipe {
                room: -0.5,
                ..Recipe::PLAIN
            },
        );
        let mut plain = Chain::new(RATE, Recipe::PLAIN);
        // Send a single hard-left impulse and locate the onset on L vs R.
        let (mut l_at, mut r_at) = (None, None);
        for i in 0..1000 {
            let x = if i == 100 { [0.6, 0.0] } else { [0.0, 0.0] };
            let out = chain.pass(x);
            let _ = plain.pass(x);
            if l_at.is_none() && out[0].abs() > 0.1 {
                l_at = Some(i);
            }
            if r_at.is_none() && out[1].abs() > 1e-4 {
                r_at = Some(i);
            }
        }
        assert_eq!(l_at, Some(100 + chain.latency()));
        let delay = r_at.unwrap() - l_at.unwrap();
        // ~220 us at 48 kHz is ~10-11 samples of genuine ITD delay.
        assert!((8..=16).contains(&delay), "ITD delay = {delay} samples");
    }

    #[test]
    fn stage_clears_side_mud_and_lifts_side_air_without_coloring_mono() {
        let recipe = Recipe {
            stage: 1.0,
            ..Recipe::PLAIN
        };
        let measure_side_delta = |at: f64| {
            let mut c = Chain::new(RATE, recipe);
            let mut p = Chain::new(RATE, Recipe::PLAIN);
            let (mut pt, mut pp) = (0.0, 0.0);
            for (i, v) in tone(at, 0.3, 0.5).enumerate() {
                let t = c.pass([v, -v]);
                let b = p.pass([v, -v]);
                if i > 12_000 {
                    pt += (t[0] - t[1]).powi(2);
                    pp += (b[0] - b[1]).powi(2);
                }
            }
            decibels(pt / pp)
        };
        assert!(measure_side_delta(60.0) < -3.0, "sub-bass side must be anchored");
        assert!(measure_side_delta(1500.0) > 1.5, "1.5 kHz side space must open");
        assert!(measure_side_delta(9000.0) > 2.5, "9 kHz side air must be lifted");
    }

    #[test]
    fn contrast_breathes_sustain_tail_without_raising_peak() {
        let recipe = Recipe {
            contrast: 1.0,
            ..Recipe::PLAIN
        };
        let mut c = Chain::new(RATE, recipe);
        let mut p = Chain::new(RATE, Recipe::PLAIN);
        let (mut peak_t, mut peak_p) = (0.0f64, 0.0f64);
        let (mut tail_t, mut tail_p) = (0.0f64, 0.0f64);
        // Quiet lead-in, then a sudden broadband hit at 0.5 s that sustains.
        for i in 0..48_000 {
            let amp = if i < 24_000 { 0.04 } else { 0.45 };
            let v = amp
                * ((TAU * 90.0 * i as f64 / RATE).sin()
                    + (TAU * 900.0 * i as f64 / RATE).sin()
                    + (TAU * 4200.0 * i as f64 / RATE).sin())
                / 3.0;
            let t = c.pass([v, v])[0];
            let b = p.pass([v, v])[0];
            if (24_000..26_000).contains(&i) {
                peak_t = peak_t.max(t.abs());
                peak_p = peak_p.max(b.abs());
            }
            if (27_000..31_000).contains(&i) {
                tail_t += t * t;
                tail_p += b * b;
            }
        }
        assert!(peak_t <= peak_p * 1.005, "contrast raised peak: {peak_t} > {peak_p}");
        assert!(
            decibels(tail_t / tail_p) < -0.3,
            "sustain tail not breathed: {:.2} dB",
            decibels(tail_t / tail_p)
        );
    }

    #[test]
    fn a_settled_chain_can_switch_headphone_shapes_again() {
        let mut chain = Chain::new(RATE, all());
        let mut target = all();
        target.bands[0] = Band {
            hz: 100.,
            q: 1.,
            kind: Shape::Peak,
        };
        for recipe in [target, Recipe::PLAIN, all()] {
            chain.follow(recipe);
            for _ in 0..48000 {
                chain.pass([0.; 2]);
            }
            assert!(!chain.gliding);
            assert_eq!(chain.bands, recipe.bands);
            assert_eq!(chain.values[HP_TONE].now, f64::from(recipe.hp_tone[0]));
            assert_eq!(chain.hp_active, recipe != Recipe::PLAIN);
        }
    }

    #[test]
    fn a_room_comes_and_goes_without_a_step_and_leaves_nothing() {
        let with = |around| Recipe {
            around,
            glide: 0.1,
            ..Recipe::PLAIN
        };
        let mut chain = Chain::new(RATE, with(0.0));
        let mut plain = Chain::new(RATE, Recipe::PLAIN);
        assert_eq!(chain.latency(), plain.latency());
        let (mut before, mut most, mut room) = (0.0, 0.0f64, 0.0f64);
        for (i, v) in tone(400.0, 0.3, 6.0).enumerate() {
            match i {
                48_000 => chain.follow(with(0.173)),
                144_000 => chain.follow(with(0.0)),
                _ => {}
            }
            let rest = chain.pass([v, v])[0] - plain.pass([v, v])[0];
            most = most.max(f64::abs(rest - before));
            before = rest;
            if (96_000..144_000).contains(&i) {
                room = room.max(rest.abs());
            }
            if !(48_000..160_000).contains(&i) {
                assert_eq!(rest, 0.0, "{i}");
            }
        }
        assert!(room > 0.01, "{room}");
        // No steeper than a tone of that size is by itself.
        assert!(most < 1.5 * room * TAU * 400.0 / RATE, "{most} {room}");
        assert!(chain.around.is_none());
    }

    #[test]
    fn music_that_runs_on_gets_a_new_recipe_without_a_step() {
        let mut chain = Chain::new(RATE, Recipe::PLAIN);
        let mut last = 0.0;
        for (i, v) in tone(200.0, 0.3, 1.0).enumerate() {
            if i == 24_000 {
                chain.follow(Recipe {
                    glide: 0.3,
                    level: 4.0,
                    ..all()
                });
            }
            let now = chain.pass([v, v])[0];
            // The steepest a wave of this size gets, and a little more.
            assert!((now - last).abs() < 0.3 * 2.2 * TAU * 200.0 / RATE, "{i}");
            last = now;
        }
    }
}
