//! What mutty does to the samples of a song: tone, strike, detail, room and
//! level, then a limiter. It keeps its memory from one song to the next, so
//! music that runs on over the join does so here too.
//!
//! The filters follow Robert Bristow-Johnson's cookbook, the crossovers
//! Linkwitz and Riley, and the limiter Geraint Luff's design for Signalsmith
//! Audio.

use std::collections::VecDeque;
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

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

/// Between these the strike works on bass, middle and treble by itself.
const SPLITS: [f64; 2] = [140.0, 2800.0];
/// Decibels by which two of the three have to rise at once to be a strike. The
/// one after it counts for less, and beyond another three all of it counts.
const STRIKE_FROM: f64 = 5.0;
/// Milliseconds in which a strike dies away.
const STRIKE_LASTS: f64 = 60.0;
/// The most a strike is lifted in each of the three, in decibels.
const STRIKE_MOST: [f64; 3] = [6.0, 5.0, 4.5];
/// The same for what is quiet. The bass would only get blurred by it.
const DETAIL_MOST: [f64; 3] = [0.0, 3.0, 4.0];

/// The loudest a sample may be, or the wave between two samples. Most records
/// are made to come this close to the limit, and any lower they would have to be
/// pressed once more to stay as loud as they are.
const CEILING: f64 = 0.966;

/// How one song is treated.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recipe {
    /// Decibels at each of the `CENTRES`.
    pub tone: [f32; CENTRES.len()],
    /// How much of a sudden rise is added to it once more.
    pub strike: f32,
    /// How much of what a quiet moment is short of comes back.
    pub detail: f32,
    /// Below zero, how much of the low end crosses to the other side; above,
    /// how much more the sides are given.
    pub room: f32,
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

/// Where they stand, behind those of the tone. The last one is the glide.
const STRIKE: usize = CENTRES.len();
const DETAIL: usize = STRIKE + 1;
const ROOM: usize = STRIKE + 2;
const LEVEL: usize = STRIKE + 3;
const BARE_LEVEL: usize = STRIKE + 4;
const MIX: usize = STRIKE + 5;

impl Recipe {
    /// The song as it is, but for the limiter.
    pub const PLAIN: Recipe = Recipe {
        tone: [0.0; CENTRES.len()],
        strike: 0.0,
        detail: 0.0,
        room: 0.0,
        level: 0.0,
        bare_level: 0.0,
        mix: 1.0,
        glide: 0.0,
    };

    pub fn to_numbers(self) -> [f32; NUMBERS] {
        let mut numbers = [0.0; NUMBERS];
        let (tone, rest) = numbers.split_at_mut(CENTRES.len());
        tone.copy_from_slice(&self.tone);
        rest.copy_from_slice(&[
            self.strike,
            self.detail,
            self.room,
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
        let [strike, detail, room, level, bare_level, mix, glide] = std::array::from_fn(|i| numbers[CENTRES.len() + i]);
        Recipe {
            tone,
            strike,
            detail,
            room,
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
    pub fn new(ahead: [f64; 3], back: [f64; 3]) -> Self {
        Filter {
            ahead: ahead.map(|v| v / back[0]),
            back: [back[1] / back[0], back[2] / back[0]],
        }
    }

    /// The cosine of the angle and the width that all of them are made from.
    fn angle(rate: f64, at: f64, q: f64) -> (f64, f64) {
        let angle = TAU * (at / rate).min(0.49);
        (angle.cos(), angle.sin() / (2.0 * q))
    }

    pub fn low_pass(rate: f64, at: f64, q: f64) -> Self {
        let (cos, width) = Self::angle(rate, at, q);
        let half = (1.0 - cos) / 2.0;
        Self::new([half, 2.0 * half, half], [1.0 + width, -2.0 * cos, 1.0 - width])
    }

    pub fn high_pass(rate: f64, at: f64, q: f64) -> Self {
        let (cos, width) = Self::angle(rate, at, q);
        let half = (1.0 + cos) / 2.0;
        Self::new([half, -2.0 * half, half], [1.0 + width, -2.0 * cos, 1.0 - width])
    }

    /// Low and high pass of the first order. The two add up to what went in.
    fn gentle(rate: f64, at: f64) -> [Self; 2] {
        let width = (TAU / 2.0 * (at / rate).min(0.49)).tan();
        let back = [1.0 + width, width - 1.0, 0.0];
        [Self::new([width, width, 0.0], back), Self::new([1.0, -1.0, 0.0], back)]
    }

    pub fn peak(rate: f64, at: f64, q: f64, gain: f64) -> Self {
        let (cos, width) = Self::angle(rate, at, q);
        let a = factor(gain / 2.0);
        Self::new(
            [1.0 + width * a, -2.0 * cos, 1.0 - width * a],
            [1.0 + width / a, -2.0 * cos, 1.0 - width / a],
        )
    }

    /// Everything above `at`, or below it, up or down.
    pub fn shelf(rate: f64, at: f64, q: f64, gain: f64, above: bool) -> Self {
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
            held: vec![[0.0; 2]; length],
            at: 0,
        }
    }

    fn pass(&mut self, input: Pair) -> Pair {
        let output = std::mem::replace(&mut self.held[self.at], input);
        self.at = (self.at + 1) % self.held.len();
        output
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

/// How suddenly one band gets louder, and how quiet it is for this song: its
/// level now against those before, in decibels, so that quiet and loud music are
/// treated alike.
#[derive(Clone, Copy, Default)]
struct Rise {
    /// The loudest of the last milliseconds. In the bass that spans half a wave,
    /// which would otherwise count as a rise of its own.
    recent: [f64; Rise::LONGEST],
    now: f64,
    before: f64,
    /// Its level over the last quarter of a second, and over the last seconds.
    lately: f64,
    usual: f64,
    /// What the last strike is still lifted by.
    lift: f64,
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
        self.recent[0] = power + 1e-10;
        let peak = self.recent[..Self::SPANS[band]].iter().copied().fold(0.0, f64::max);
        let toward = |level: &mut f64, up: f64, down: f64| {
            *level += (peak - *level) * if peak > *level { up } else { down };
        };
        toward(&mut self.now, 0.7, 0.03);
        toward(&mut self.before, 0.03, 0.03);
        toward(&mut self.lately, 0.004, 0.004);
        toward(&mut self.usual, 0.0005, 0.0005);
        decibels(self.now) - decibels(self.before)
    }

    /// The gain in decibels, with that of a strike on top. It moves no faster
    /// than one hears as loudness: any faster would sound rough.
    fn gain(&mut self, strike: f64, band: usize, detail: f64) -> f64 {
        self.lift = strike
            .clamp(0.0, STRIKE_MOST[band])
            .max(self.lift * (-1.0 / STRIKE_LASTS).exp());
        let quiet = decibels(self.usual) - decibels(self.lately);
        // What is far below the music is its end, or noise.
        let is_music = ((36.0 - quiet) / 12.0).clamp(0.0, 1.0);
        self.gains.rotate_right(1);
        self.gains[0] = self.lift + (detail * quiet).clamp(0.0, DETAIL_MOST[band]) * is_music;
        self.gains
            .iter()
            .zip(Self::EASE)
            .map(|(gain, share)| gain * share)
            .sum()
    }
}

/// How far left and right stand apart. Only their difference is changed, so what
/// both share, mostly the voice, the bass and the drum, keeps its colour.
struct Room {
    low: Filter,
    sub: Filter,
    high: Filter,
    memories: [Memory; 3],
}

impl Room {
    fn new(rate: f64) -> Self {
        Room {
            // As gentle as a head in the way, and late by a quarter of a
            // millisecond, which is what sound takes from ear to ear.
            low: Filter::low_pass(rate, 1000.0, 0.5),
            // Keeps sub-bass focused in the middle when widening the upper image.
            sub: Filter::low_pass(rate, 95.0, 0.7),
            high: Filter::high_pass(rate, 450.0, 0.5),
            memories: Default::default(),
        }
    }

    #[inline(always)]
    fn pass(&mut self, [left, right]: Pair, room: f64) -> Pair {
        let apart = (left - right) / 2.0;
        let low = self.memories[0].pass(&self.low, [apart, 0.0])[0];
        let sub = self.memories[1].pass(&self.sub, [apart, 0.0])[0];
        let high = self.memories[2].pass(&self.high, [apart, 0.0])[0];
        let change = if room < 0.0 {
            low * room
        } else {
            high * room - sub * (room * 0.5).min(0.6)
        };
        [left + change, right - change]
    }
}

/// Finds the peaks of the wave between the samples, at four times the rate.
struct Between {
    held: [Pair; Between::REACH],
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
            held: [[0.0; 2]; Self::REACH],
            shares,
        }
    }

    fn peak(&mut self, input: Pair) -> f64 {
        self.held.copy_within(1.., 0);
        self.held[Self::REACH - 1] = input;
        let mut peak = input[0].abs().max(input[1].abs());
        // Nothing between the samples goes far above them.
        if peak < CEILING / 2.0 && self.held.iter().flatten().all(|v| v.abs() < CEILING / 2.0) {
            return peak;
        }
        for shares in &self.shares {
            let mut wave = [0.0; 2];
            for (pair, share) in self.held.iter().zip(shares) {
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
    smooth: VecDeque<f64>,
    sum: f64,
    delay: Delay,
}

impl Limiter {
    const AHEAD: f64 = 0.004;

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
            smooth: VecDeque::from(vec![1.0; ahead]),
            sum: ahead as f64,
            // A peak between samples is only known once those after it are in.
            delay: Delay::new(ahead + Between::REACH),
        }
    }

    #[inline(always)]
    fn pass(&mut self, input: Pair) -> Pair {
        let gain = (CEILING / self.between.peak(input).max(CEILING)).min(1.0);
        while self.needed.back().is_some_and(|(_, later)| *later >= gain) {
            self.needed.pop_back();
        }
        self.needed.push_back((self.time, gain));
        let span = (self.smooth.len() + Between::REACH) as u64;
        while self.needed.front().is_some_and(|(when, _)| when + span < self.time) {
            self.needed.pop_front();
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
        self.smooth.push_back(target);
        self.sum += target - self.smooth.pop_front().unwrap_or(1.0);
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

pub struct Chain {
    rate: f64,
    recipe: Recipe,
    values: [Glide; NUMBERS],
    /// The two levels as factors: the treated song, and the song as it is.
    levels: [f64; 2],
    /// Samples in a millisecond, and how many of this one have passed.
    millisecond: usize,
    passed: usize,
    tone: [(Filter, Memory); CENTRES.len()],
    split: Split,
    rises: [Rise; 3],
    powers: [f64; 3],
    /// The gain of each band at the last millisecond, and its step per sample.
    gains: [(f64, f64); 3],
    /// The same for the mix, which goes over fast enough to be heard as steps.
    mix: (f64, f64),
    waiting: Delay,
    lift: Lift,
    room: Room,
    bare: Delay,
    limiter: Limiter,
}

impl Chain {
    /// Milliseconds the sound waits, so that a lift is there when its strike is.
    const AHEAD: usize = 4;

    pub fn new(rate: f64, recipe: Recipe) -> Self {
        let millisecond = ((rate / 1000.0).round() as usize).max(1);
        let ahead = millisecond * Self::AHEAD;
        let mut chain = Chain {
            rate,
            recipe,
            values: recipe.to_numbers().map(|value| Glide {
                now: value.into(),
                goal: value.into(),
            }),
            levels: [1.0; 2],
            millisecond,
            passed: 0,
            tone: [(Filter::default(), Memory::default()); CENTRES.len()],
            split: Split::new(rate),
            rises: Default::default(),
            powers: [0.0; 3],
            gains: [(1.0, 0.0); 3],
            mix: (recipe.mix.into(), 0.0),
            waiting: Delay::new(ahead),
            lift: Lift::new(rate),
            room: Room::new(rate),
            bare: Delay::new(ahead),
            limiter: Limiter::new(rate),
        };
        chain.tune();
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
        self.recipe = recipe;
        for (value, goal) in self.values.iter_mut().zip(recipe.to_numbers()) {
            value.goal = goal.into();
        }
    }

    /// Set the filters of the tone to where their gains are now.
    fn tune(&mut self) {
        for (band, (filter, _)) in self.tone.iter_mut().enumerate() {
            *filter = Filter::tone(self.rate, band, self.values[band].now);
        }
    }

    /// What is worked out once in a millisecond: the way to a new recipe, and
    /// how much each band is lifted.
    fn tick(&mut self) {
        let glide = f64::from(self.recipe.glide) * 1000.0;
        let mut retune = false;
        for (at, value) in self.values.iter_mut().enumerate() {
            let moved = value.step(if at == MIX { 20.0 } else { glide.max(4.0) });
            retune |= moved && at < CENTRES.len();
        }
        if retune {
            self.tune();
        }
        let [strike, detail, level, bare_level] = [STRIKE, DETAIL, LEVEL, BARE_LEVEL].map(|at| self.values[at].now);
        self.levels = [factor(level), factor(bare_level)];
        self.mix.1 = (self.values[MIX].now - self.mix.0) / self.millisecond as f64;
        let powers = std::mem::take(&mut self.powers).map(|power| power / self.millisecond as f64);
        let rises: [f64; 3] = std::array::from_fn(|band| self.rises[band].hear(powers[band], band));
        // A drum is sudden in more than one band. A voice or a string that wavers
        // in one of them is not to be touched.
        let [a, b, c] = rises;
        let second = a.min(b).max(a.max(b).min(c));
        let hit = ((second - STRIKE_FROM) / 3.0).clamp(0.0, 1.0);
        for band in 0..3 {
            let gain = factor(self.rises[band].gain(strike * hit * rises[band], band, detail));
            let (now, step) = &mut self.gains[band];
            *step = (gain - *now) / self.millisecond as f64;
        }
    }

    #[inline(always)]
    pub fn pass(&mut self, input: Pair) -> Pair {
        if self.passed == 0 {
            self.tick();
        }
        self.passed = (self.passed + 1) % self.millisecond;
        let room = self.values[ROOM].now;
        self.mix.0 += self.mix.1;
        let mix = self.mix.0;

        let mut sound = input.map(|v| v * self.levels[0]);
        for (filter, memory) in &mut self.tone {
            sound = memory.pass(filter, sound);
        }
        for (power, band) in self.powers.iter_mut().zip(self.split.pass(sound)) {
            *power += band[0] * band[0] + band[1] * band[1];
        }
        let gains = self.gains.each_mut().map(|(gain, step)| {
            *gain += *step;
            *gain
        });
        sound = self.lift.pass(self.waiting.pass(sound), gains);
        sound = self.room.pass(sound, room);

        let bare = self.bare.pass(input.map(|v| v * self.levels[1]));
        self.limiter.pass([
            sound[0] * mix + bare[0] * (1.0 - mix),
            sound[1] * mix + bare[1] * (1.0 - mix),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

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
            strike: 1.0,
            detail: 0.3,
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
            let late = 2 * 192 + Between::REACH;
            for (now, before) in out[late..].iter().zip(&song) {
                assert!((now + before).abs() < 1e-9);
            }
        }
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
    fn room_leaves_what_both_sides_share() {
        for room in [-0.7, 0.6] {
            let mut chain = Chain::new(RATE, Recipe { room, ..Recipe::PLAIN });
            let mut plain = Chain::new(RATE, Recipe::PLAIN);
            for v in tone(440.0, 0.5, 0.1) {
                assert_eq!(chain.pass([v, v]), plain.pass([v, v]));
            }
            // A sound on one side reaches the other one only when it may cross.
            let quiet: f64 = tone(600.0, 0.5, 0.5)
                .map(|v| chain.pass([v, 0.0])[1].abs())
                .fold(0.0, f64::max);
            assert!(quiet > 0.05, "{room}: {quiet}");
        }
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
