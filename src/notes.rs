//! The notes of a song: which pitches stand out, from when to when and how
//! loud. Far more is measured than anybody hears, so most of it is thrown away:
//! overtones, hiss, scraps, and shadows beside a stronger note.

use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

use crate::analysis::{RATE, listen};

/// Moments per second.
pub const MOMENTS: usize = 60;
/// Pitches are counted in fifths of a semitone from the low E of a bass.
const SEMITONE: f32 = 5.0;
const OCTAVE: f32 = 60.0;
const LOWEST: f32 = 41.2;
const PITCHES: usize = 480;

/// Windows of so many samples, as powers of two. Long ones tell pitches apart,
/// short ones tell when something begins.
const LENSES: Range<u32> = 9..14;
const LONGEST: usize = 1 << (LENSES.end - 1);
/// Decibels that the highest pitch gets ahead of the lowest, as an ear does.
const TILT: f32 = 20.0;
/// Decibels from the loudest of a song to what counts as silence.
const DEPTH: f32 = 38.0;

/// A pitch that is held or bent for a while.
#[derive(Clone, Debug)]
pub struct Note {
    /// The moment it begins.
    pub start: usize,
    /// Its pitch and how loud it is, 0 to 1, moment by moment.
    pub pitch: Vec<f32>,
    pub loud: Vec<f32>,
}

impl Note {
    pub fn end(&self) -> usize {
        self.start + self.pitch.len()
    }

    fn peak(&self) -> f32 {
        self.loud.iter().copied().fold(0.0, f32::max)
    }
}

/// What was found in a song, in the order it begins.
#[derive(Debug, Default)]
pub struct Found {
    pub notes: Vec<Note>,
    /// The lowest and the highest pitch worth the room.
    pub reach: (f32, f32),
}

pub struct Notes {
    pub file: PathBuf,
    found: OnceLock<Found>,
    cancelled: AtomicBool,
}

impl Notes {
    /// Begin in the background, and `tell` when all of it is there.
    pub fn start(file: &Path, tell: impl Fn() + Send + 'static) -> io::Result<Arc<Self>> {
        let notes = Arc::new(Notes {
            file: file.to_path_buf(),
            found: OnceLock::new(),
            cancelled: AtomicBool::new(false),
        });
        let ours = notes.clone();
        std::thread::Builder::new().name("notes".into()).spawn(move || {
            let mut finder = Finder::new();
            // Without its notes the song still plays, so a failure stays quiet.
            let _ = listen(&ours.file, RATE, &ours.cancelled, |samples| {
                finder.hear(samples.iter().map(|[left, right]| (left + right) / 2.0));
            });
            if !ours.cancelled.load(Ordering::Relaxed) {
                let _ = ours.found.set(finder.finish());
                tell();
            }
        })?;
        Ok(notes)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// `None` until all of the song has been heard.
    pub fn found(&self) -> Option<&Found> {
        self.found.get()
    }
}

/// One size of window.
struct Lens {
    transform: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    /// The pitches it has a say in: how much of one, and where it is between two
    /// lines of the spectrum.
    says: Vec<(usize, f32, usize, f32)>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
}

impl Lens {
    fn new(planner: &mut RealFftPlanner<f32>, power: u32) -> Self {
        let size = 1usize << power;
        let transform = planner.plan_fft_forward(size * 2);
        let window = (0..size).map(|i| 0.5 - 0.5 * (TAU * i as f32 / (size - 1) as f32).cos());
        let window: Vec<f32> = window.collect();
        let whole: f32 = window.iter().sum();
        let says = (0..PITCHES).filter_map(|pitch| {
            let frequency = LOWEST * (pitch as f32 / OCTAVE).exp2();
            // About thirty waves of it, and two neighbours share what is between.
            let wanted = (30.0 * RATE as f32 / frequency).log2().clamp(9.5, 13.0);
            let share = 1.0 - (wanted - power as f32).abs();
            let line = frequency * (size * 2) as f32 / RATE as f32;
            (share > 0.0).then_some((pitch, share, line as usize, line.fract()))
        });
        Lens {
            says: says.collect(),
            window: window.iter().map(|part| part / whole).collect(),
            input: transform.make_input_vec(),
            output: transform.make_output_vec(),
            scratch: transform.make_scratch_vec(),
            transform,
        }
    }

    /// Add what it sees around the middle of these samples.
    fn look(&mut self, samples: &[f32], levels: &mut [f32]) {
        let size = self.window.len();
        let from = (samples.len() - size) / 2;
        let (seen, rest) = self.input.split_at_mut(size);
        for ((to, sample), part) in seen.iter_mut().zip(&samples[from..]).zip(&self.window) {
            *to = sample * part;
        }
        rest.fill(0.0);
        self.transform
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .expect("the buffers are its own");
        for (pitch, share, line, between) in &self.says {
            let [a, b] = [self.output[*line].norm(), self.output[*line + 1].norm()];
            levels[*pitch] += share * 20.0 * (a + (b - a) * between + 1e-6).log10();
        }
    }
}

/// A pitch that stands out at one moment.
struct Peak {
    pitch: f32,
    level: f32,
    is_overtone: bool,
    is_free: bool,
}

/// Peaks linked from moment to moment.
struct Track {
    start: usize,
    pitch: Vec<f32>,
    level: Vec<f32>,
    /// Moments at which it was an overtone of something else, and whether it
    /// was one the last time.
    overtones: usize,
    is_overtone: bool,
    /// Moments since it was last there.
    gap: usize,
}

struct Finder {
    lenses: Vec<Lens>,
    /// Samples around the next moment and after it.
    heard: VecDeque<f32>,
    /// Samples that have been let go of, with the silence before the song.
    gone: usize,
    moment: usize,
    /// The loudest pitch of every moment.
    loudest: Vec<f32>,
    top: f32,
    live: Vec<Track>,
    done: Vec<Track>,
}

/// Moments that a note can be gone for.
const GAP: usize = 4;
/// Moments below which nothing is a note.
const SHORT: usize = 7;

impl Finder {
    fn new() -> Self {
        let mut planner = RealFftPlanner::new();
        Finder {
            lenses: LENSES.map(|power| Lens::new(&mut planner, power)).collect(),
            heard: std::iter::repeat_n(0.0, LONGEST / 2).collect(),
            gone: 0,
            moment: 0,
            loudest: Vec::new(),
            top: f32::MIN,
            live: Vec::new(),
            done: Vec::new(),
        }
    }

    fn hear(&mut self, samples: impl Iterator<Item = f32>) {
        self.heard.extend(samples);
        loop {
            // The silence before the song puts its middle on the moment.
            let from = self.moment * RATE / MOMENTS;
            let ready = from - self.gone;
            if self.heard.len() < ready + LONGEST {
                return;
            }
            self.heard.drain(..ready);
            self.gone = from;
            let mut levels: Vec<f32> = (0..PITCHES).map(|pitch| TILT * pitch as f32 / PITCHES as f32).collect();
            let samples = &self.heard.make_contiguous()[..LONGEST];
            for lens in &mut self.lenses {
                lens.look(samples, &mut levels);
            }
            self.follow(&levels);
            self.moment += 1;
        }
    }

    fn finish(mut self) -> Found {
        self.hear(std::iter::repeat_n(0.0, LONGEST / 2));
        let Finder {
            mut loudest,
            live,
            mut done,
            ..
        } = self;
        done.extend(live);
        loudest.sort_unstable_by(f32::total_cmp);
        let top = loudest.get(loudest.len() * 9 / 10).copied().unwrap_or(0.0);
        tidy(done, top)
    }

    /// Link the peaks of this moment to what sounded before.
    fn follow(&mut self, levels: &[f32]) {
        let loudest = levels.iter().copied().fold(f32::MIN, f32::max);
        self.loudest.push(loudest);
        self.top = self.top.max(loudest);
        let mut peaks = peaks(levels, self.top - DEPTH - 12.0);
        // The loudest of them choose first.
        self.live
            .sort_unstable_by(|a, b| b.level.last().unwrap_or(&0.0).total_cmp(a.level.last().unwrap_or(&0.0)));
        for mut track in std::mem::take(&mut self.live) {
            let (Some(&pitch), Some(&level)) = (track.pitch.last(), track.level.last()) else {
                continue;
            };
            let free = peaks.iter_mut().filter(|peak| peak.is_free);
            let away = |peak: &Peak| (peak.pitch - pitch).abs();
            let nearest = free.min_by(|a, b| away(a).total_cmp(&away(b)));
            match nearest.filter(|peak| away(peak) < 3.2 + track.gap as f32 * 0.5) {
                Some(peak) => {
                    peak.is_free = false;
                    track.pitch.extend(std::iter::repeat_n(pitch, track.gap));
                    track.level.extend(std::iter::repeat_n(level, track.gap));
                    track.overtones += if track.is_overtone { track.gap } else { 0 };
                    track.gap = 0;
                    track.pitch.push(peak.pitch);
                    track.level.push(peak.level);
                    track.overtones += usize::from(peak.is_overtone);
                    track.is_overtone = peak.is_overtone;
                    self.live.push(track);
                }
                None => {
                    track.gap += 1;
                    if track.gap < GAP {
                        self.live.push(track);
                    } else if track.pitch.len() >= SHORT {
                        self.done.push(track);
                    }
                }
            }
        }
        let new = peaks.iter().filter(|peak| peak.is_free).map(|peak| Track {
            start: self.moment,
            pitch: vec![peak.pitch],
            level: vec![peak.level],
            overtones: peak.is_overtone.into(),
            is_overtone: peak.is_overtone,
            gap: 0,
        });
        self.live.extend(new);
    }
}

/// The pitches that stand out from what is around them.
fn peaks(levels: &[f32], least: f32) -> Vec<Peak> {
    const PART: usize = 15;
    let around = |part: usize| {
        let middle = part * PART;
        let near = levels[middle.saturating_sub(45)..(middle + 46).min(PITCHES)].iter();
        let mut near: Vec<f32> = near.step_by(3).copied().collect();
        let half = near.len() / 2;
        *near.select_nth_unstable_by(half, f32::total_cmp).1
    };
    let floor: Vec<f32> = (0..PITCHES / PART).map(around).collect();
    let is_peak = |i: &usize| {
        let [before, here, after] = [levels[*i - 1], levels[*i], levels[*i + 1]];
        here > before && here >= after && here > floor[*i / PART] + 9.0 && here > least
    };
    let places: Vec<usize> = (1..PITCHES - 1).filter(is_peak).collect();
    // A pitch is as strong as all that rings along with it.
    let strength = |i: usize| {
        let parts = (1..9).map(|h| (i + (OCTAVE * (h as f32).log2()).round() as usize, 0.82f32.powi(h - 1)));
        let heard = parts.filter_map(|(at, share)| Some(share * 10f32.powf(levels.get(at)? / 20.0)));
        heard.sum::<f32>()
    };
    let found: Vec<(f32, f32)> = places
        .iter()
        .map(|&i| {
            let [before, here, after] = [levels[i - 1], levels[i], levels[i + 1]];
            // The top of the arch through the three of them.
            let shift = 0.5 * (before - after) / (before - 2.0 * here + after - 1e-6);
            (i as f32 + shift, strength(i))
        })
        .collect();
    let is_overtone = |(pitch, strong): (f32, f32)| {
        let below = |h: u8| pitch - OCTAVE * f32::from(h).log2();
        let mut below = (2..11).map(below).filter(|root| *root > -3.0);
        below.any(|root| {
            let near = found.iter().filter(|(other, _)| (other - root).abs() < 2.2);
            near.map(|(_, s)| *s).fold(0.0, f32::max) > strong * 0.8
        })
    };
    let peak = |(&place, &(pitch, strong)): (&usize, &(f32, f32))| Peak {
        pitch,
        level: levels[place],
        is_overtone: is_overtone((pitch, strong)),
        is_free: true,
    };
    places.iter().zip(&found).map(peak).collect()
}

/// Even out what goes up and down, with a soft window of so many moments.
fn smooth(values: &[f32], wide: usize) -> Vec<f32> {
    let reach = 3 * wide as isize;
    let share = |i: isize| (-0.5 * (i as f32 / wide as f32).powi(2)).exp();
    let shares: Vec<f32> = (-reach..=reach).map(share).collect();
    let whole: f32 = shares.iter().sum();
    let at = |i: isize| values[i.clamp(0, values.len() as isize - 1) as usize];
    let near = |i: isize| (-reach..).zip(&shares).map(|(d, share)| at(i + d) * share).sum::<f32>();
    (0..values.len() as isize).map(|i| near(i) / whole).collect()
}

/// From what was measured to what is played: held notes lie flat on their pitch,
/// bends stay bends, and scraps go.
fn tidy(tracks: Vec<Track>, top: f32) -> Found {
    let mut notes: Vec<(Note, bool)> = tracks.iter().filter_map(|track| cut(track, top)).collect();
    // How far the whole song is out of tune.
    let (mut x, mut y) = (0.0, 0.0);
    for (note, _) in notes.iter().filter(|(_, is_held)| *is_held) {
        let angle = TAU * median(&note.pitch) / SEMITONE;
        x += angle.cos() * note.pitch.len() as f32;
        y += angle.sin() * note.pitch.len() as f32;
    }
    let tune = y.atan2(x) / TAU * SEMITONE;
    for (note, _) in notes.iter_mut().filter(|(_, is_held)| *is_held) {
        let flat = ((median(&note.pitch) - tune) / SEMITONE).round() * SEMITONE + tune;
        note.pitch.fill(flat);
    }
    notes.sort_by_key(|(note, _)| note.start);
    let mut notes = without_shadows(joined(notes));
    let weight = |note: &Note| note.peak().powi(2) * note.pitch.len() as f32;
    let pitches = notes.iter().map(|note| (mean(&note.pitch), weight(note)));
    // What stands alone far outside is an overtone or a hiss.
    let (low, high) = within(pitches.collect(), 0.004, 0.965);
    let is_inside = |note: &Note| (low - SEMITONE * 3.0..=high + SEMITONE * 5.0).contains(&mean(&note.pitch));
    notes.retain(is_inside);
    for note in &mut notes {
        note.loud = even(&note.loud);
    }
    notes.sort_by_key(|note| note.start);
    let all = notes.iter().flat_map(|note| note.pitch.iter().zip(&note.loud));
    let (low, high) = within(all.map(|(pitch, loud)| (*pitch, loud * loud)).collect(), 0.003, 0.998);
    let (low, high) = (low - SEMITONE * 2.0, high + SEMITONE * 2.0);
    let (middle, half) = ((low + high) / 2.0, ((high - low) / 2.0).max(OCTAVE * 1.25));
    Found {
        notes,
        reach: (middle - half, middle + half),
    }
}

/// The part of a track that can be heard, and whether it stays on one pitch.
fn cut(track: &Track, top: f32) -> Option<(Note, bool)> {
    if track.pitch.len() < SHORT || track.overtones * 2 >= track.pitch.len() {
        return None;
    }
    let level = smooth(&track.level, 4);
    let loud: Vec<f32> = level
        .iter()
        .map(|v| ((v - (top - DEPTH)) / DEPTH).clamp(0.0, 1.0))
        .collect();
    let peak = loud.iter().copied().fold(0.0, f32::max);
    let is_heard = |loud: &f32| *loud > (peak * 0.3).max(0.22);
    let from = loud.iter().position(is_heard)?;
    let to = loud.iter().rposition(is_heard)?;
    let least = if peak > 0.7 { 8 } else { 14 };
    if peak < 0.36 || to - from < least {
        return None;
    }
    let pitch = smooth(&track.pitch, 5)[from..=to].to_vec();
    // It slides in and out of where it is held.
    let edge = pitch.len() / 6;
    let held = &pitch[edge..pitch.len() - edge];
    let (low, high) = held
        .iter()
        .fold((f32::MAX, f32::MIN), |(low, high), p| (low.min(*p), high.max(*p)));
    let note = Note {
        start: track.start + from,
        loud: loud[from..=to].to_vec(),
        pitch,
    };
    Some((note, high - low < SEMITONE * 0.9))
}

/// The same pitch going on after a breath is one note, unless it is struck
/// again: then there is air between the two.
fn joined(notes: Vec<(Note, bool)>) -> Vec<Note> {
    let mut out: Vec<(Note, bool)> = Vec::new();
    for (mut note, is_held) in notes {
        let goes_on = |(before, was_held): &&mut (Note, bool)| {
            let gap = note.start as isize - before.end() as isize;
            let is_same = before
                .pitch
                .last()
                .is_some_and(|pitch| (pitch - note.pitch[0]).abs() < 0.5);
            is_held && *was_held && is_same && (-7..=5).contains(&gap)
        };
        let Some((before, _)) = out.iter_mut().rev().take(24).find(goes_on) else {
            out.push((note, is_held));
            continue;
        };
        let least = |loud: &[f32]| loud.iter().copied().fold(1.0, f32::min);
        let tail = &before.loud[before.loud.len().saturating_sub(6)..];
        let dip = least(tail).min(least(&note.loud[..note.loud.len().min(6)]));
        let from = note.start - before.start;
        if dip < 0.72 * before.peak().min(note.peak()) {
            let end = from.saturating_sub(3).max(6);
            before.pitch.truncate(end);
            before.loud.truncate(end);
            out.push((note, is_held));
            continue;
        }
        let last = before.loud.last().copied().unwrap_or(0.0);
        let all = before.loud.len().max(from + note.loud.len());
        before.loud.resize(from.max(before.loud.len()), last);
        before.loud.resize(all, 0.0);
        before.pitch.resize(all, note.pitch[0]);
        for (to, loud) in before.loud[from..].iter_mut().zip(note.loud.drain(..)) {
            *to = to.max(loud);
        }
    }
    out.into_iter().map(|(note, _)| note).collect()
}

/// Moments that notes are looked up by.
const STRETCH: usize = 256;

/// Something right beside a stronger note, while that sounds, is no note.
fn without_shadows(mut notes: Vec<Note>) -> Vec<Note> {
    let strong = |note: &Note| note.peak() * (note.pitch.len() as f32).sqrt();
    notes.sort_by_cached_key(|note| std::cmp::Reverse((strong(note) * 1000.0) as u32));
    let mut kept: Vec<Note> = Vec::new();
    // Which of them sound in each stretch of the song: only those can hide one.
    let mut during: Vec<Vec<usize>> = Vec::new();
    for note in notes {
        let pitch = mean(&note.pitch);
        let stretches = note.start / STRETCH..note.end().div_ceil(STRETCH);
        if during.len() < stretches.end {
            during.resize_with(stretches.end, Vec::new);
        }
        let hides = |other: &Note| {
            let (from, to) = (note.start.max(other.start), note.end().min(other.end()));
            to > from
                && (to - from) as f32 > 0.35 * note.pitch.len() as f32
                && (mean(&other.pitch[from - other.start..to - other.start]) - pitch).abs() < SEMITONE * 1.6
        };
        if !during[stretches.clone()].iter().flatten().any(|i| hides(&kept[*i])) {
            during[stretches].iter_mut().for_each(|sounds| sounds.push(kept.len()));
            kept.push(note);
        }
    }
    kept
}

/// The light of a note: full at once, then a slow fall, without the ripples of
/// the measurement.
fn even(loud: &[f32]) -> Vec<f32> {
    let peak = loud.iter().copied().fold(0.0, f32::max);
    let mut out = smooth(loud, 3);
    let mut most = 0.0f32;
    for loud in out.iter_mut().rev() {
        most = most.max(*loud);
        *loud = most;
    }
    for loud in &mut out {
        *loud = (*loud / most.max(1e-6)).clamp(0.55, 1.0) * peak;
    }
    if out.len() > 12 { smooth(&out, 5) } else { out }
}

fn mean(values: &[f32]) -> f32 {
    values.iter().sum::<f32>() / values.len().max(1) as f32
}

fn median(values: &[f32]) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_unstable_by(f32::total_cmp);
    sorted.get(sorted.len() / 2).copied().unwrap_or(0.0)
}

/// The pitches between which these shares of all the weight lie.
fn within(mut pitches: Vec<(f32, f32)>, low: f32, high: f32) -> (f32, f32) {
    pitches.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let whole: f64 = pitches.iter().map(|(_, weight)| f64::from(*weight)).sum();
    let at = |share: f32| {
        let mut sum = 0.0;
        let reached = pitches.iter().find(|(_, weight)| {
            sum += f64::from(*weight);
            sum >= whole * f64::from(share)
        });
        reached.or(pitches.last()).map_or(0.0, |(pitch, _)| *pitch)
    };
    (at(low), at(high))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tones of a frequency and a loudness from one second to another, each with
    /// overtones and fading as a string does.
    fn found(tones: &[(f32, f32, f32, f32)], secs: usize) -> Found {
        let sample = |i: usize| {
            let at = i as f32 / RATE as f32;
            let sounding = tones.iter().filter(|(_, _, from, to)| (*from..*to).contains(&at));
            let tone = |(frequency, loud, from, _): &(f32, f32, f32, f32)| {
                let part = |h: u8| (TAU * frequency * f32::from(h) * at).sin() / f32::from(h).powi(2);
                loud * ((at - from) * 100.0).min(1.0) * (-2.0 * (at - from)).exp() * (1..6).map(part).sum::<f32>()
            };
            sounding.map(tone).sum::<f32>()
        };
        let mut finder = Finder::new();
        let samples: Vec<f32> = (0..RATE * secs).map(sample).collect();
        // However it is cut up.
        samples.chunks(4999).for_each(|part| finder.hear(part.iter().copied()));
        finder.finish()
    }

    /// Semitones above the lowest pitch, and seconds.
    fn told(note: &Note) -> (f32, f32, f32) {
        let time = |moment: usize| moment as f32 / MOMENTS as f32;
        (mean(&note.pitch) / SEMITONE, time(note.start), time(note.end()))
    }

    #[test]
    fn what_is_played_is_found_and_its_overtones_are_not() {
        // An A, then a C sharp above it with a low A below.
        let tones = [(220.0, 0.2, 0.5, 1.5), (277.18, 0.2, 1.7, 2.7), (110.0, 0.3, 1.7, 2.7)];
        let found = found(&tones, 3);
        let notes: Vec<_> = found.notes.iter().map(told).collect();
        assert_eq!(notes.len(), 3, "{notes:?}");
        for (frequency, _, from, to) in tones {
            let pitch = 12.0 * (frequency / LOWEST).log2();
            let is_it = |note: &&(f32, f32, f32)| (note.0 - pitch).abs() < 0.3;
            let note = notes
                .iter()
                .find(is_it)
                .unwrap_or_else(|| panic!("{pitch} in {notes:?}"));
            assert!((note.1 - from).abs() < 0.1 && (note.2 - to).abs() < 0.2, "{notes:?}");
        }
        assert!(found.reach.0 < 85.0 && found.reach.1 > 180.0, "{:?}", found.reach);
    }

    #[test]
    fn a_note_goes_on_after_a_breath_unless_it_is_struck_again() {
        let note = |start: usize, loud: &[f32]| {
            let pitch = vec![145.0; loud.len()];
            let loud = loud.to_vec();
            (Note { start, pitch, loud }, true)
        };
        let told = |notes: Vec<Note>| notes.iter().map(|n| (n.start, n.end())).collect::<Vec<_>>();
        assert_eq!(
            told(joined(vec![note(10, &[0.8; 20]), note(33, &[0.8; 20])])),
            [(10, 53)]
        );
        // It has faded by the time the next one comes.
        let fading: Vec<f32> = (0..20).map(|i| 0.9 - 0.03 * i as f32).collect();
        assert_eq!(
            told(joined(vec![note(10, &fading), note(30, &fading)])),
            [(10, 27), (30, 50)]
        );
    }

    #[test]
    fn silence_has_no_notes() {
        assert!(found(&[], 1).notes.is_empty());
        assert!(Finder::new().finish().notes.is_empty());
    }
}
