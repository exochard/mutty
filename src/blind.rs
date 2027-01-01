//! The blind test: passages of the listener's own songs in two versions, one of
//! which is picked without knowing which it is. What is picked steadily is taken
//! over. The test has a player of its own, so the queue, the history and what is
//! kept of them have nothing to do with it.

use std::cell::Cell;
use std::fs::File;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::command::Knob;
use crate::engine;
use crate::library::Song;
use crate::mpv::{Event, Load, Mpv};
use crate::tuning::Taste;
use crate::tuning::passage::{Passage, Sound};

/// Songs in a test. Each question is asked once of every song, and only a version
/// that was picked every time is steady. Four questions answered by eight fair
/// coins each find something in 3 % of tests, by five in 23 %.
pub const SONGS: usize = 8;
/// What has just come up cannot have been answered yet.
const GLANCE: Duration = Duration::from_millis(250);
/// Samples of a version that have to be written before it can be picked. Up to 0.12 s
/// of them still wait in the pipe and in mpv then.
const KNOWN: usize = RATE / 5;
/// What the versions are away from the present setting.
const STRENGTH: f64 = 0.4;
const TONE: f64 = 2.0;

const RATE: usize = 48_000;
/// Samples handed to mpv at once, and those in which one version fades to the
/// other.
const CHUNK: usize = RATE / 100;
/// Silence before the passage begins again.
const REST: usize = RATE * 4 / 10;

/// The part of the taste that is asked about, which the listener can also set.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ear {
    /// 1 for all that a song needs.
    pub strength: f64,
    pub bass: f64,
    pub treble: f64,
    /// 1 for the room as it is meant.
    pub room: f64,
}

impl Ear {
    pub fn turned(mut self, knob: Knob, to: f64) -> Self {
        *match knob {
            Knob::Strength => &mut self.strength,
            Knob::Bass => &mut self.bass,
            Knob::Treble => &mut self.treble,
            Knob::Room => &mut self.room,
        } = to;
        self
    }

    /// As far as each of them goes, and without what adding leaves behind: 1.4 - 0.4
    /// is not 1, and recipes are kept for exact settings.
    pub fn within(self) -> Self {
        let exact = |number: f64| (number * 1e6).round() / 1e6;
        Ear {
            strength: exact(self.strength * 100.0).clamp(0.0, 200.0) / 100.0,
            bass: exact(self.bass).clamp(-9.0, 9.0),
            treble: exact(self.treble).clamp(-9.0, 9.0),
            room: exact(self.room * 100.0).clamp(0.0, 200.0) / 100.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Question {
    Tuned,
    Strength,
    Bass,
    Treble,
}

impl Question {
    pub const ALL: [Question; 4] = [Self::Tuned, Self::Strength, Self::Bass, Self::Treble];

    pub fn label(self) -> &'static str {
        match self {
            Question::Tuned => "sound",
            Question::Strength => "strength",
            Question::Bass => "bass",
            Question::Treble => "treble",
        }
    }

    /// Those whose two versions differ. A tuning set to nothing is the song itself.
    fn asked(taste: &Taste) -> Vec<Question> {
        let Ear {
            strength,
            bass,
            treble,
            room,
        } = taste.ear();
        let has_headphones = taste.headphones.is_some() && taste.headphones_strength > 0.0;
        let is_plain = [strength, bass, treble, room] == [0.0; 4] && !has_headphones;
        let mut all = Self::ALL.to_vec();
        all.retain(|question| !(is_plain && *question == Question::Tuned));
        all
    }

    /// The two versions, the lesser one first. `None` is the song as it is.
    fn versions(self, now: Ear) -> [Option<Ear>; 2] {
        let both = |change: fn(&mut Ear, f64), by: f64| {
            [-by, by].map(|by| {
                let mut ear = now;
                change(&mut ear, by);
                Some(ear.within())
            })
        };
        match self {
            Question::Tuned => [None, Some(now)],
            Question::Strength => both(|ear, by| ear.strength += by, STRENGTH),
            Question::Bass => both(|ear, by| ear.bass += by, TONE),
            Question::Treble => both(|ear, by| ear.treble += by, TONE),
        }
    }

    /// What a version is called once it may be known.
    pub fn told(self, version: Option<Ear>) -> String {
        match (self, version) {
            (_, None) => "raw".into(),
            (Question::Tuned, _) => "tuned".into(),
            (Question::Strength, Some(ear)) => format!("{}%", tenths(ear.strength * 100.0)),
            (Question::Bass, Some(ear)) => format!("{:+} dB", tenths(ear.bass)),
            (Question::Treble, Some(ear)) => format!("{:+} dB", tenths(ear.treble)),
        }
    }
}

fn tenths(number: f64) -> f64 {
    // Without the sign of a zero.
    (number * 10.0).round() / 10.0 + 0.0
}

/// How often each of the two versions was picked, and how often neither.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picks([usize; 3]);

impl Picks {
    fn steady(self) -> Option<usize> {
        self.0[..2].iter().position(|picks| *picks >= SONGS)
    }
}

/// One question about one song.
struct Round {
    song: Arc<Song>,
    question: Question,
    /// Which version is A.
    first: usize,
    sounds: Arc<[Sound; 2]>,
}

/// A line of the result.
pub struct Finding {
    pub question: Question,
    pub versions: [String; 2],
    pub picks: [usize; 3],
    /// Which was picked steadily, where that changes something.
    pub steady: Option<usize>,
}

pub struct Blind {
    now: Ear,
    picks: [Picks; 4],
    questions: Vec<Question>,
    rounds: Receiver<Result<Round, String>>,
    round: Option<Round>,
    asked: usize,
    all: usize,
    pub is_over: bool,
    /// Why there is no question at all.
    pub failed: Option<String>,
    /// Gone once the test is over.
    player: Option<Player>,
    /// When what is shown came up.
    shown: Instant,
    cancelled: Arc<AtomicBool>,
    /// Whether the song goes on afterwards.
    pub was_playing: bool,
    /// The first row of the result that shows, where not all of them have room.
    pub top: Cell<usize>,
}

impl Blind {
    pub fn start(
        songs: Vec<Arc<Song>>,
        (taste, is_equalizer): (Taste, bool),
        (output, volume): (&str, f64),
        tell: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let questions = Question::asked(&taste);
        let all = SONGS * questions.len();
        let now = taste.ear();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (tx, rounds) = sync_channel(1);
        let player = Player::start(output, volume)?;
        let is_cancelled = cancelled.clone();
        let asked = questions.clone();
        std::thread::Builder::new().name("blind".into()).spawn(move || {
            prepare(&songs, &asked, (&taste, is_equalizer), &is_cancelled, &tx, &tell);
            drop(tx);
            tell();
        })?;
        Ok(Blind {
            now,
            picks: Default::default(),
            questions,
            rounds,
            round: None,
            asked: 0,
            all,
            is_over: false,
            failed: None,
            player: Some(player),
            shown: Instant::now(),
            cancelled,
            was_playing: false,
            top: Cell::new(0),
        })
    }

    /// Take the next question, if one is waited for and ready.
    pub fn go_on(&mut self) {
        if self.round.is_some() || self.is_over {
            return;
        }
        match self.rounds.try_recv() {
            Ok(Ok(round)) => {
                self.asked += 1;
                if let Some(player) = &self.player {
                    player.play(Some((round.sounds.clone(), round.first)));
                }
                self.round = Some(round);
                self.shown = Instant::now();
            }
            Ok(Err(why)) => self.failed = Some(why),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.end(),
        }
    }

    /// Show what has been found out by now.
    pub fn end(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        // Whoever makes the rounds may be waiting for room for the next one.
        self.rounds = sync_channel(1).1;
        self.player = None;
        self.round = None;
        self.is_over = true;
        self.shown = Instant::now();
    }

    pub fn is_settled(&self) -> bool {
        self.shown.elapsed() >= GLANCE
    }

    pub fn level(&self, volume: f64) -> Result<(), crate::mpv::Error> {
        let mpv = self.player.as_ref().and_then(|player| player.mpv.as_ref());
        mpv.map_or(Ok(()), |mpv| mpv.command(&["set", "volume", &volume.to_string()]))
    }

    /// Whether the version that is chosen has been heard by now.
    pub fn is_heard(&self) -> bool {
        let heard = |player: &Player| player.sounded[player.side.load(Ordering::Relaxed)].load(Ordering::Relaxed);
        self.player.as_ref().is_some_and(|player| heard(player) >= KNOWN)
    }

    /// Hear A (0) or B (1).
    pub fn hear(&mut self, side: usize) {
        if let Some((round, player)) = self.round.as_ref().zip(self.player.as_ref()) {
            player.side.store(side ^ round.first, Ordering::Relaxed);
        }
    }

    /// Which of A and B sounds.
    pub fn side(&self) -> Option<usize> {
        let (round, player) = self.round.as_ref().zip(self.player.as_ref())?;
        Some(player.side.load(Ordering::Relaxed) ^ round.first)
    }

    /// Pick what sounds, or neither.
    pub fn answer(&mut self, is_pick: bool) {
        let Some((round, player)) = self.round.take().zip(self.player.as_ref()) else {
            return;
        };
        let version = match is_pick {
            true => player.side.load(Ordering::Relaxed),
            false => 2,
        };
        self.picks[round.question as usize].0[version] += 1;
        player.play(None);
        self.go_on();
    }

    pub fn song(&self) -> Option<&Arc<Song>> {
        self.round.as_ref().map(|round| &round.song)
    }

    pub fn answered(&self) -> usize {
        self.picks.iter().flat_map(|picks| picks.0).sum()
    }

    /// The question that is asked, from 1, and how many there are.
    pub fn count(&self) -> (usize, usize) {
        (self.asked, self.all)
    }

    /// How far the passage is, from 0 to 1.
    pub fn progress(&self) -> f64 {
        let long = self.round.as_ref().map_or(1, |round| round.sounds[0].len());
        let at = self
            .player
            .as_ref()
            .map_or(0, |player| player.at.load(Ordering::Relaxed));
        (at as f64 / long as f64).min(1.0)
    }

    /// Whether nothing of it can be heard.
    pub fn is_silent(&self) -> bool {
        self.player.as_ref().is_some_and(Player::is_dead)
    }

    pub fn findings(&self) -> Vec<Finding> {
        let finding = |question: Question| {
            let picks = self.picks[question as usize];
            Finding {
                question,
                versions: question.versions(self.now).map(|version| question.told(version)),
                picks: picks.0,
                steady: settled(self.now, &self.picks, question),
            }
        };
        self.questions.iter().copied().map(finding).collect()
    }

    /// Whether songs are to be tuned, and what of the tuning is to be set, where
    /// picks were steady.
    pub fn chosen(&self) -> (Option<bool>, Vec<(Knob, f64)>) {
        chosen(self.now, &self.picks)
    }
}

impl Drop for Blind {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// The version that is to be taken over. Where songs are better left as they are,
/// nothing is said about the tuning, and what is set already is no change.
fn settled(now: Ear, picks: &[Picks; 4], question: Question) -> Option<usize> {
    let version = picks[question as usize].steady()?;
    let is_change = match question {
        Question::Tuned => true,
        _ => picks[Question::Tuned as usize].steady() != Some(0) && question.versions(now)[version] != Some(now),
    };
    is_change.then_some(version)
}

fn chosen(now: Ear, picks: &[Picks; 4]) -> (Option<bool>, Vec<(Knob, f64)>) {
    let steady = |question: Question| settled(now, picks, question);
    let turned = Question::ALL.into_iter().filter_map(|question| {
        let ear = question.versions(now)[steady(question)?]?;
        match question {
            Question::Tuned => None,
            Question::Strength => Some((Knob::Strength, ear.strength)),
            Question::Bass => Some((Knob::Bass, ear.bass)),
            Question::Treble => Some((Knob::Treble, ear.treble)),
        }
    });
    (steady(Question::Tuned).map(|side| side == 1), turned.collect())
}

/// Make the rounds one after the other, a little ahead of the listener.
fn prepare(
    songs: &[Arc<Song>],
    questions: &[Question],
    (taste, is_equalizer): (&Taste, bool),
    cancelled: &AtomicBool,
    tx: &SyncSender<Result<Round, String>>,
    tell: &impl Fn(),
) {
    let mut count = 0;
    let mut why = None;
    for song in songs {
        if count == SONGS || cancelled.load(Ordering::Relaxed) {
            break;
        }
        // One that cannot be used is passed over, and named if none can.
        let found = Passage::find(&song.path, cancelled).and_then(|passage| {
            let level = passage.level(taste, is_equalizer, cancelled)?;
            Ok((passage, level))
        });
        let (passage, level) = match found {
            Ok(found) => found,
            Err(error) => {
                why = Some(format!("{} · {error:#}", song.title));
                continue;
            }
        };
        let mut questions = questions.to_vec();
        shuffle(&mut questions);
        let mut is_any = false;
        for question in questions {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let tastes = question.versions(taste.ear()).map(|ear| ear.map(|ear| taste.with(ear)));
            let sounds = match passage.versions(tastes.each_ref().map(Option::as_ref), is_equalizer, level, cancelled) {
                Ok(sounds) => Arc::new(sounds),
                Err(error) => {
                    why = Some(format!("{} · {error:#}", song.title));
                    continue;
                }
            };
            is_any = true;
            let round = Round {
                song: song.clone(),
                question,
                first: chance(2),
                sounds,
            };
            // It waits here until the one before has been taken.
            if tx.send(Ok(round)).is_err() {
                return;
            }
            tell();
        }
        count += usize::from(is_any);
    }
    // With fewer nothing can be steady, whatever was picked.
    if let Some(why) = why.filter(|_| count < SONGS) {
        // Nobody may be waiting for it any more.
        let _ = tx.send(Err(format!("{count} of {SONGS} songs could be used, {why}")));
    }
}

/// A number below another, by chance: the hasher has new keys every time.
fn chance(below: usize) -> usize {
    (RandomState::new().hash_one(0u8) % below as u64) as usize
}

pub fn shuffle<T>(items: &mut [T]) {
    for last in (1..items.len()).rev() {
        items.swap(last, chance(last + 1));
    }
}

/// Both versions run side by side, and one of them is heard.
type Playing = Option<Arc<[Sound; 2]>>;

struct Player {
    /// Dropped first: with it the last reader of the pipe goes, and the thread
    /// that writes ends.
    mpv: Option<Mpv>,
    pipe: Option<OwnedFd>,
    playing: Arc<Mutex<Playing>>,
    side: Arc<AtomicUsize>,
    /// Samples into the passage.
    at: Arc<AtomicUsize>,
    /// Samples that were written of each version of the passage.
    sounded: Arc<[AtomicUsize; 2]>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    fn start(output: &str, volume: f64) -> Result<Self> {
        let (reader, writer) = pipe().context("No pipe for the sound")?;
        let mpv = engine::core(&[
            ("ao", engine::default_output(output)),
            ("audio-client-name", "mutty"),
            ("volume", &volume.to_string()),
            ("volume-max", "100"),
            ("demuxer", "rawaudio"),
            ("demuxer-rawaudio-rate", "48000"),
            ("demuxer-rawaudio-channels", "2"),
            ("demuxer-rawaudio-format", "floatle"),
            // What waits to be heard is heard late when the version changes.
            ("cache", "no"),
            ("demuxer-readahead-secs", "0"),
            ("audio-buffer", "0.1"),
        ])?;
        let playing = Arc::new(Mutex::new(None));
        let (side, at) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let sounded = Arc::<[AtomicUsize; 2]>::default();
        let ours = (playing.clone(), side.clone(), at.clone(), sounded.clone());
        let thread = std::thread::Builder::new()
            .name("blind-sound".into())
            .spawn(move || write(File::from(writer), &ours.0, &ours.1, &ours.2, &ours.3))?;
        // mpv opens a descriptor of its own.
        let path = format!("/proc/self/fd/{}", reader.as_raw_fd());
        mpv.load(Path::new(&path), Load::Now, &[])?;
        Ok(Player {
            mpv: Some(mpv),
            pipe: Some(reader),
            playing,
            side,
            at,
            sounded,
            thread: Some(thread),
        })
    }

    fn play(&self, sounds: Option<(Arc<[Sound; 2]>, usize)>) {
        let mut playing = self.playing.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, side)) = &sounds {
            self.side.store(*side, Ordering::Relaxed);
        }
        self.sounded
            .iter()
            .for_each(|sounded| sounded.store(0, Ordering::Relaxed));
        *playing = sounds.map(|(sounds, _)| sounds);
    }

    /// Whether mpv has given up, as without an output that works. What it plays
    /// has no end. It says so once.
    fn is_dead(&self) -> bool {
        let Some(mpv) = &self.mpv else { return true };
        loop {
            match mpv.wait_event(0.0) {
                Event::EndFile(..) | Event::Shutdown => return true,
                Event::Nothing => return false,
                _ => {}
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Until mpv is gone it is written to, or it would wait for more.
        drop(self.mpv.take());
        drop(self.pipe.take());
        if let Some(thread) = self.thread.take() {
            // A panic in there has been told by its own hook.
            let _ = thread.join();
        }
    }
}

/// Write what is to be heard until nobody reads it.
fn write(mut pipe: File, playing: &Mutex<Playing>, side: &AtomicUsize, at: &AtomicUsize, sounded: &[AtomicUsize; 2]) {
    let mut bytes = Vec::with_capacity(CHUNK * 8);
    let mut heard = 0;
    // The passage that sounds, which ends with the chunk after it was changed.
    let mut current: Playing = None;
    loop {
        bytes.clear();
        {
            let playing = playing.lock().unwrap_or_else(PoisonError::into_inner);
            let is_same = match (&current, &*playing) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            let wanted = if is_same { side.load(Ordering::Relaxed) } else { heard };
            let from = at.load(Ordering::Relaxed);
            for i in 0..CHUNK {
                let share = (i + 1) as f32 / CHUNK as f32;
                let sample = |version: usize| {
                    let sounds = current.as_ref().map(|sounds| &sounds[version]);
                    sounds
                        .and_then(|sound| sound.get(from + i))
                        .copied()
                        .unwrap_or_default()
                };
                let (old, new) = (sample(heard), sample(wanted));
                for (old, new) in old.into_iter().zip(new) {
                    let mixed = match is_same {
                        true => old + (new - old) * share,
                        // It has been replaced: fade it out.
                        false => old * (1.0 - share),
                    };
                    bytes.extend(mixed.to_le_bytes());
                }
            }
            if is_same {
                heard = wanted;
                let end = current.as_ref().map_or(0, |sounds| sounds[0].len() + REST);
                if from + CHUNK + REST <= end {
                    sounded[heard].fetch_add(CHUNK, Ordering::Relaxed);
                }
                at.store(if from + CHUNK < end { from + CHUNK } else { 0 }, Ordering::Relaxed);
            } else {
                current.clone_from(&playing);
                heard = side.load(Ordering::Relaxed);
                at.store(0, Ordering::Relaxed);
            }
        }
        if pipe.write_all(&bytes).is_err() {
            return;
        }
    }
}

/// A pipe that holds no more than a moment.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
    // Where the system refuses, changes are only heard later.
    let _ = rustix::pipe::fcntl_setpipe_size(&writer, 8192);
    Ok((reader, writer))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Ear = Ear {
        strength: 1.0,
        bass: 0.0,
        treble: 8.0,
        room: 1.0,
    };

    #[test]
    fn only_steady_picks_change_something() {
        let picks =
            |all: [[usize; 2]; 4]| all.map(|[less, more]| Picks([less, more, SONGS.saturating_sub(less + more)]));
        assert_eq!(
            chosen(NOW, &picks([[1, 7], [7, 1], [7, 0], [0, 0]])),
            (None, vec![]),
            "seven of eight may be chance"
        );
        assert_eq!(
            chosen(NOW, &picks([[0, 8], [8, 0], [0, 8], [0, 8]])),
            (
                Some(true),
                vec![(Knob::Strength, 0.6), (Knob::Bass, 2.0), (Knob::Treble, 9.0)]
            ),
            "each as it was heard"
        );
        assert_eq!(
            chosen(NOW, &picks([[8, 0], [0; 2], [0; 2], [0; 2]])),
            (Some(false), vec![])
        );
    }

    #[test]
    fn guessing_seldom_finds_anything() {
        // All ways in which a coin can answer one question of every song.
        let ways = 1usize << SONGS;
        let steady = (0..ways)
            .filter(|way| {
                let more = way.count_ones() as usize;
                Picks([SONGS - more, more, 0]).steady().is_some()
            })
            .count();
        let none = (1.0 - steady as f64 / ways as f64).powi(Question::ALL.len() as i32);
        assert!(none >= 0.95, "{:.1} % find something", 100.0 * (1.0 - none));
    }

    #[test]
    fn no_difference_speaks_against_a_steady_pick() {
        assert_eq!(Picks([0, SONGS, 0]).steady(), Some(1));
        assert_eq!(Picks([0, SONGS - 1, 1]).steady(), None);
    }

    #[test]
    fn raw_leaves_the_tuning_as_it_was_set() {
        let all = Picks([0, SONGS, 0]);
        let raw = Picks([SONGS, 0, 0]);
        assert_eq!(chosen(NOW, &[raw, all, all, all]), (Some(false), vec![]));
    }

    #[test]
    fn what_is_set_already_is_no_finding() {
        let most = Ear { treble: 9.0, ..NOW };
        let all = Picks([0, SONGS, 0]);
        assert_eq!(
            chosen(most, &[Picks::default(), Picks::default(), Picks::default(), all]),
            (None, vec![])
        );
    }

    #[test]
    fn there_and_back_is_the_same_setting() {
        // Recipes are kept for the exact numbers of the settings.
        for (question, all, get) in [
            (Question::Strength, 0..=2000, (|ear| ear.strength) as fn(Ear) -> f64),
            (Question::Bass, -90..=90, |ear| ear.bass),
            (Question::Treble, -90..=90, |ear| ear.treble),
        ] {
            for step in all {
                let tenth = f64::from(step) / 10.0;
                let now = match question {
                    Question::Strength => NOW.turned(Knob::Strength, tenth / 100.0),
                    Question::Bass => NOW.turned(Knob::Bass, tenth),
                    _ => NOW.turned(Knob::Treble, tenth),
                };
                assert_eq!(now.within(), now, "a setting from the file is left alone");
                let [less, more] = question.versions(now).map(Option::unwrap);
                for (there, back) in [(less, 1), (more, 0)] {
                    let step = if question == Question::Strength { STRENGTH } else { TONE };
                    let is_at_an_end = (get(there) - get(now)).abs() < step - 1e-9;
                    if !is_at_an_end {
                        assert_eq!(question.versions(there)[back], Some(now), "{question:?} {tenth}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_tuning_set_to_nothing_is_not_compared_with_the_song() {
        let taste = |strength| Taste {
            strength,
            bass: 0.0,
            treble: 0.0,
            room: 0.0,
            headphones: None,
            headphones_strength: 0.85,
        };
        assert_eq!(Question::asked(&taste(1.0)), Question::ALL);
        assert_eq!(Question::asked(&taste(0.0)), Question::ALL[1..]);
    }

    #[test]
    fn versions_are_called_what_they_are() {
        let half = Ear { bass: 0.5, ..NOW };
        let told = |question: Question| question.versions(half).map(|version| question.told(version));
        assert_eq!(told(Question::Tuned), ["raw", "tuned"]);
        assert_eq!(told(Question::Strength), ["60%", "140%"]);
        assert_eq!(told(Question::Bass), ["-1.5 dB", "+2.5 dB"]);
    }

    #[test]
    fn a_change_of_version_goes_on_at_the_same_moment() {
        let (reader, writer) = pipe().unwrap();
        let playing = Arc::new(Mutex::new(None));
        let (side, at) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let ours = (playing.clone(), side.clone(), at.clone());
        let thread =
            std::thread::spawn(move || write(File::from(writer), &ours.0, &ours.1, &ours.2, &Default::default()));
        let count = RATE;
        let rising = |sign: f32| (0..count).map(|i| [sign * (i + 1) as f32; 2]).collect::<Sound>();
        *playing.lock().unwrap() = Some(Arc::new([rising(1.0), rising(-1.0)]));
        let mut file = File::from(reader);
        let mut chunk = || {
            let mut bytes = [0; CHUNK * 8];
            io::Read::read_exact(&mut file, &mut bytes).unwrap();
            f32::from_le_bytes(bytes[CHUNK * 8 - 8..CHUNK * 8 - 4].try_into().unwrap())
        };
        let mut last = 0.0;
        while last == 0.0 {
            last = chunk();
        }
        assert_eq!(last, CHUNK as f32);
        side.store(1, Ordering::Relaxed);
        let mut before = last;
        loop {
            let now = chunk();
            assert_eq!(now.abs(), before.abs() + CHUNK as f32, "no sample is left out");
            if now < 0.0 {
                break;
            }
            before = now;
        }
        drop(file);
        thread.join().unwrap();
    }
}
