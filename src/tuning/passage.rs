//! A passage of a song in two versions, for a blind test: the same moment, and
//! equally loud over what is heard of it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};
use mutty_filter::chain::{Chain, Pair, Recipe, factor, heard};

use super::measure::{Loudness, Measure};
use super::{RATE, Taste, equalized};
use crate::analysis::{listen, listen_range};

pub type Sound = Vec<[f32; 2]>;

const LONGEST: usize = 12 * RATE;
/// Less than this tells too little of a song.
const SHORTEST: usize = 6 * RATE;
/// Played ahead of the passage, so that the filters are under way.
const AHEAD: usize = 2 * RATE;
/// Both ends of the passage, which is heard over and over, fade.
const FADE: usize = RATE / 50;
const TENTH: usize = RATE / 10;

/// A song with its fullest passage.
pub struct Passage {
    measure: Measure,
    /// The passage and what comes before it, as decoded.
    source: Vec<Pair>,
    ahead: usize,
}

impl Passage {
    pub fn find(file: &Path, cancelled: &AtomicBool) -> Result<Self> {
        let mut measure = Measure::new();
        let (mut count, mut power, mut tenths) = (0, 0.0, Vec::new());
        listen(file, RATE, cancelled, |samples| {
            for pair in samples {
                let pair = heard(*pair);
                measure.hear(pair);
                power += pair[0] * pair[0] + pair[1] * pair[1];
                count += 1;
                if count % TENTH == 0 {
                    tenths.push(std::mem::take(&mut power));
                }
            }
        })?;
        ensure!(!cancelled.load(Ordering::Relaxed), "nobody waits for it");
        ensure!(count >= SHORTEST, "too short");
        let start = fullest(&tenths, LONGEST / TENTH) * TENTH;
        let ahead = start.min(AHEAD);
        let long = ahead + LONGEST.min(count - start);
        let secs = |samples: usize| format!("{:.3}", samples as f64 / RATE as f64);
        let (from, to) = (secs(start - ahead), secs(start - ahead + long + RATE));
        let mut source = Vec::with_capacity(long);
        listen_range(file, RATE, Some(&from), Some(&to), cancelled, |samples| {
            let free = long - source.len();
            source.extend(samples.iter().take(free).map(|pair| heard(*pair)));
        })?;
        ensure!(source.len() >= ahead + SHORTEST / 2, "too short");
        Ok(Passage { measure, source, ahead })
    }

    /// Both versions, the louder one turned down to the other as they are heard,
    /// with their ends faded. Where mpv's equalizer stands in for the filter they
    /// have no more than it plays.
    pub fn versions(&self, tastes: [Option<&Taste>; 2], is_equalizer: bool) -> Result<[Sound; 2]> {
        let made = tastes.map(|taste| {
            let mut sound = self.version(taste, is_equalizer);
            let last = sound.len() - 1;
            for (i, pair) in sound.iter_mut().enumerate() {
                let edge = (i.min(last - i) as f64 / FADE as f64).min(1.0);
                *pair = pair.map(|v| v * edge);
            }
            sound
        });
        let loud = made.each_ref().map(|sound| {
            let mut meter = Loudness::new();
            sound.iter().for_each(|pair| meter.hear(*pair));
            meter.total()
        });
        let [Some(a), Some(b)] = loud else {
            anyhow::bail!("silent");
        };
        let least = a.min(b);
        let mut at = 0;
        Ok(made.map(|sound| {
            let down = factor(least - [a, b][at]);
            at += 1;
            sound.iter().map(|pair| pair.map(|v| (v * down) as f32)).collect()
        }))
    }

    /// `None` for the song as it is. It takes the same way through the limiter,
    /// so that both are late by as much.
    fn version(&self, taste: Option<&Taste>, is_equalizer: bool) -> Vec<Pair> {
        let recipe = match taste {
            Some(taste) if is_equalizer => equalized(self.measure.recipe(taste)),
            Some(taste) => self.measure.recipe(taste),
            None => Recipe::PLAIN,
        };
        let mut chain = Chain::new(RATE as f64, recipe);
        let late = chain.latency();
        let rest = std::iter::repeat_n([0.0; 2], late);
        let sound = self.source.iter().copied().chain(rest);
        sound.map(|pair| chain.pass(pair)).skip(self.ahead + late).collect()
    }
}

/// Where the so many parts begin that have the most power together.
fn fullest(powers: &[f64], many: usize) -> usize {
    let sums = powers.windows(many.max(1)).map(|part| part.iter().sum::<f64>());
    let best = sums.enumerate().max_by(|(_, a), (_, b)| a.total_cmp(b));
    best.map_or(0, |(at, _)| at)
}

/// Decibels of the loudness of a sound, for tests.
#[cfg(test)]
fn loudness(sound: &Sound) -> f64 {
    let mut meter = Loudness::new();
    sound.iter().for_each(|pair| meter.hear(pair.map(f64::from)));
    meter.total().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mutty_filter::chain::decibels;
    use std::process::Command;

    #[test]
    fn the_fullest_part_is_found() {
        assert_eq!(fullest(&[1.0, 0.0, 3.0, 4.0, 0.0], 2), 2);
        assert_eq!(fullest(&[1.0], 2), 0);
    }

    #[test]
    fn both_versions_are_the_same_moment_and_equally_loud() {
        let folder = crate::folder::Folder::new("mutty-passage");
        let file = folder.join("song.flac");
        // Quiet at first, then a beat of low and high tones.
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(
                "aevalsrc='(0.02+0.2*gt(t,14))*(sin(2*PI*70*t)+0.4*sin(2*PI*900*t)+0.2*sin(2*PI*6000*t))\
                 *(0.3+0.7*lt(mod(t,0.5),0.1))':s=48000:d=30:c=stereo",
            )
            .arg(&file)
            .status();
        assert!(made.unwrap().success());
        let passage = Passage::find(&file, &AtomicBool::new(false)).unwrap();
        let taste = |bass| Taste {
            strength: 1.0,
            bass,
            treble: 0.0,
            room: 1.0,
            headphones: None,
            headphones_strength: 0.85,
        };
        let [less, more] = [taste(-2.0), taste(2.0)];
        let [raw, tuned] = passage.versions([None, Some(&more)], false).unwrap();
        let [low, high] = passage.versions([Some(&less), Some(&more)], false).unwrap();
        // Without its tone nothing is left of a tuning that is an equalizer's.
        let recipe = passage.measure.recipe(&more);
        assert!(recipe.strike + recipe.contrast + recipe.unmask + recipe.detail > 0.0);
        let bare = |recipe| Recipe {
            tone: Recipe::PLAIN.tone,
            level: 0.0,
            bare_level: 0.0,
            ..recipe
        };
        assert!(bare(equalized(recipe)) == Recipe::PLAIN && bare(recipe) != Recipe::PLAIN);
        let [_, by_equalizer] = passage.versions([None, Some(&more)], true).unwrap();
        assert!(by_equalizer != tuned);
        for [a, b] in [[&raw, &tuned], [&low, &high], [&raw, &by_equalizer]] {
            assert_eq!([a.len(), b.len()], [LONGEST; 2]);
            assert!((loudness(a) - loudness(b)).abs() < 0.1);
            assert_eq!([a[0], b[0], a[LONGEST - 1], b[LONGEST - 1]], [[0.0; 2]; 4]);
            // The beat falls on the same samples: they are most alike unmoved.
            let alike = |by: usize| {
                let pairs = a[RATE..2 * RATE].iter().zip(&b[RATE + by..]);
                pairs.map(|(a, b)| f64::from(a[0]) * f64::from(b[0])).sum::<f64>()
            };
            assert!([48, 240, 588].iter().all(|by| alike(0) > alike(*by)));
        }
        let peak = high.iter().flatten().fold(0f32, |most, v| most.max(v.abs()));
        assert!(decibels(f64::from(peak).powi(2)) < 0.0);
    }
}
