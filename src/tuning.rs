//! mutty's own sound. Each song is heard once in the background, compared with
//! what recordings usually measure, and played through the filter in `filter/`
//! with what it is short of. Off until it is asked for.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{Result, bail, ensure};
use mutty_filter::chain::{Filter, NUMBERS, heard};
use mutty_filter::{CONTROLS, JOINED, SENT, SONG};
use rustix::fs::{MemfdFlags, memfd_create};
use serde::{Deserialize, Serialize};

use crate::analysis::listen;
use crate::engine;
use crate::library::{Song, read_kept};
use crate::mpv::{EndReason, Event, Load};

pub mod compare;
mod headphones;
mod measure;

pub use headphones::{BUILTIN as HEADPHONES, Headphones};
use measure::{Measure, RATE};
pub use measure::{Taste, TasteKey};
pub use mutty_filter::chain::Recipe;

/// What the filter is called in mpv's list of them.
pub const LABEL: &str = "mutty";

/// Seconds a song takes to its own sound when that is found while it plays, and
/// to that of the song it runs on from.
const EASE: f32 = 0.6;

/// Recipes made another way than this version makes them are made again.
const VERSION: u32 = 5;

/// Whether songs are tuned, and what has been found out for it.
pub struct Tuning {
    pub is_on: bool,
    /// The song as it is, equally loud, to compare with.
    pub is_raw: bool,
    known: Known,
    at_work: Option<Arc<Listener>>,
    /// How many filters there were, and recipes sent to one that runs: each has a
    /// number of its own.
    count: Cell<u32>,
}

fn available(file: &Path) -> bool {
    !crate::library::phone_path(file) || crate::phone::copy::retained(file)
}

impl Tuning {
    /// With what earlier runs have kept in a file.
    pub fn new(kept: PathBuf) -> Self {
        Tuning {
            is_on: false,
            is_raw: false,
            known: Known::read(kept),
            at_work: None,
            count: Cell::new(0),
        }
    }

    /// `None` while a song has not been heard yet.
    pub fn recipe(&self, song: &Song, taste: &Taste) -> Option<Recipe> {
        let recipe = self.known.find(song, taste.key())??;
        let mix = if self.is_raw { 0.0 } else { 1.0 };
        Some(Recipe { mix, ..recipe })
    }

    /// Whether this song is being heard now.
    pub fn is_listening(&self, song: &Song) -> bool {
        self.at_work.as_ref().is_some_and(|work| work.file == song.path)
    }

    fn next_number(&self) -> f32 {
        self.count.set(self.count.get() + 1);
        self.count.get() as f32
    }

    /// The filter for a song, as mpv's option `af` has it, and for a song that
    /// runs into it. One that has not been heard yet begins as it is.
    pub fn filter(&self, song: &Song, taste: &Taste, before: Option<&Song>) -> Option<String> {
        if !self.is_on {
            return None;
        }
        let recipe = Recipe {
            glide: if before.is_some() { EASE } else { 0.0 },
            ..self.recipe(song, taste).unwrap_or(Recipe::PLAIN)
        };
        // Without memory for it the song plays as it is.
        written(controls(recipe, self.next_number(), 0.0, before.is_some())).ok()
    }

    /// What the filter of a song that plays is sent, so that it goes over to the
    /// recipe that holds by now.
    pub fn sent(&self, song: &Song, taste: &Taste) -> Option<f32> {
        let recipe = self.recipe(song, taste).filter(|_| self.is_on)?;
        let serial = self.next_number();
        let publish = PUBLISH.get()?;
        // SAFETY: both sides are built from the same chain module. The
        // library copies this array before returning.
        unsafe { publish(serial, &Recipe { glide: EASE, ..recipe }.to_numbers()) };
        Some(serial)
    }

    /// Hear the first song that is not known, and `tell` when it is. Those needed
    /// `now` are not kept waiting by one that is only heard for `later`.
    pub fn listen<'a>(
        &mut self,
        now: impl IntoIterator<Item = &'a Song>,
        later: impl IntoIterator<Item = &'a Song>,
        taste: &Taste,
        tell: impl Fn() + Send + 'static,
    ) {
        let key = taste.key();
        let is_unknown = |song: &&Song| self.is_on && self.known.find(song, key).is_none() && available(&song.path);
        let now: Vec<&Song> = now.into_iter().filter(is_unknown).collect();
        if let Some(old) = &self.at_work {
            // Any of them goes on: short songs would else throw each other out, one
            // at every change, and none would ever be heard.
            let is_old = |song: &&Song| old.file == song.path && old.entry == Entry::new(song, key);
            let goes_on = match now.is_empty() {
                true => self.is_on && old.entry.taste == key && available(&old.file),
                false => now.iter().any(is_old),
            };
            if goes_on {
                return;
            }
            old.cancelled.store(true, Ordering::Relaxed);
        }
        // Of one file two forms may be about, as before and after a change. To hear
        // both in turn would never end.
        let is_new = |song: &&Song| {
            let known = self.known.songs.get(&song.path);
            self.is_on && known.is_none_or(|(entry, _)| entry.taste != key) && available(&song.path)
        };
        let song = now.first().copied().or_else(|| later.into_iter().find(is_new));
        // Without a thread for it the song plays as it is.
        self.at_work = song.and_then(|song| Listener::start(song, taste.clone(), tell).ok());
    }

    /// Take in the song that has been heard, once one is, and tell which.
    pub fn heard(&mut self) -> Option<PathBuf> {
        let done = self.at_work.take_if(|work| work.found.get().is_some())?;
        if available(&done.file) {
            self.known.keep(&done);
        }
        Some(done.file.clone())
    }

    /// A song that could not be heard is tried again, since it is played.
    pub fn try_again(&mut self, song: &Song) {
        if let Some((_, None)) = self.known.songs.get(&song.path) {
            self.known.songs.remove(&song.path);
        }
    }

    /// Songs that could not be heard are tried again: their disk is back.
    pub fn come_back(&mut self) {
        self.known.songs.retain(|_, (_, numbers)| numbers.is_some());
    }

    /// Drop cached recipes for files removed from a folder that finished
    /// scanning cleanly, leaving other folders and offline disks untouched.
    pub fn prune_folder(&mut self, folder: &Path, keep: &HashSet<&Path>) {
        self.known.prune_folder(folder, keep);
    }
}

/// Recipes by song. One that could not be heard has none, and is not tried again
/// before its disk comes back.
type Snapshot = Vec<(Vec<u8>, Entry, Vec<f32>)>;
struct Known {
    writer: crate::cache::Writer<Snapshot>,
    songs: HashMap<PathBuf, (Entry, Option<[f32; NUMBERS]>)>,
}

/// What a recipe was made for: a file of this size, and this taste.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    size: u64,
    taste: TasteKey,
}

impl Entry {
    fn new(song: &Song, taste: TasteKey) -> Self {
        Entry { size: song.size, taste }
    }
}

impl Known {
    fn read(kept: PathBuf) -> Self {
        let songs: Snapshot = read_kept(&kept, VERSION).unwrap_or_default();
        let songs = songs.into_iter().filter_map(|(path, entry, numbers)| {
            Some((
                PathBuf::from(OsString::from_vec(path)),
                (entry, Some(numbers.try_into().ok()?)),
            ))
        });
        Known {
            songs: songs.collect(),
            writer: crate::cache::Writer::new(kept, VERSION),
        }
    }

    fn find(&self, song: &Song, taste: TasteKey) -> Option<Option<Recipe>> {
        let (entry, numbers) = self.songs.get(&song.path)?;
        (*entry == Entry::new(song, taste)).then(|| numbers.map(Recipe::from_numbers))
    }

    fn keep(&mut self, heard: &Listener) {
        let recipe = heard.found.get().copied().flatten();
        self.songs
            .insert(heard.file.clone(), (heard.entry, recipe.map(Recipe::to_numbers)));
        self.save();
    }

    fn prune_folder(&mut self, folder: &Path, keep: &HashSet<&Path>) {
        let before = self.songs.len();
        self.songs
            .retain(|path, _| !path.starts_with(folder) || keep.contains(path.as_path()));
        if self.songs.len() < before {
            self.save();
        }
    }

    fn save(&self) {
        let songs = self.songs.iter().filter_map(|(path, (entry, numbers))| {
            if !path.is_absolute() {
                return None;
            }
            Some((path.as_os_str().as_bytes().to_vec(), *entry, numbers.as_ref()?.to_vec()))
        });
        self.writer.save(songs.collect());
    }
}

/// Hears one song in the background.
struct Listener {
    file: PathBuf,
    entry: Entry,
    /// `None` inside for a song that cannot be heard.
    found: OnceLock<Option<Recipe>>,
    cancelled: AtomicBool,
}

impl Listener {
    fn start(song: &Song, taste: Taste, tell: impl Fn() + Send + 'static) -> io::Result<Arc<Self>> {
        let listener = Arc::new(Listener {
            file: song.path.clone(),
            entry: Entry::new(song, taste.key()),
            found: OnceLock::new(),
            cancelled: AtomicBool::new(false),
        });
        let ours = listener.clone();
        std::thread::Builder::new().name("tuning".into()).spawn(move || {
            let recipe = find(&ours.file, &taste, &ours.cancelled).ok();
            if !ours.cancelled.load(Ordering::Relaxed) {
                let _ = ours.found.set(recipe);
                tell();
            }
        })?;
        Ok(listener)
    }
}

/// Hear a song and work out what it needs.
fn find(file: &Path, taste: &Taste, cancelled: &AtomicBool) -> Result<Recipe> {
    let mut measure = Measure::new();
    listen(file, RATE, cancelled, |samples| {
        samples.iter().for_each(|pair| measure.hear(heard(*pair)));
    })?;
    ensure!(!cancelled.load(Ordering::Relaxed), "nobody waits for it");
    Ok(measure.recipe(taste))
}

/// The controls of the filter in their order.
fn controls(recipe: Recipe, song: f32, sent: f32, joined: bool) -> [f32; CONTROLS] {
    let mut controls = [0.0; CONTROLS];
    controls[..NUMBERS].copy_from_slice(&recipe.to_numbers());
    controls[SONG] = song;
    controls[SENT] = sent;
    controls[JOINED] = f32::from(joined);
    controls
}

/// Decibels a recipe gives to a pitch (Stage 1 musical tone + Stage 2 hardware EQ).
pub fn tone_at(recipe: &Recipe, at: f64) -> f64 {
    let rate = RATE as f64;
    let stage1: f64 = recipe
        .tone
        .iter()
        .enumerate()
        .map(|(band, gain)| Filter::tone(rate, band, (*gain).into()).gain(rate, at))
        .sum();
    let stage2: f64 = recipe
        .hp_tone
        .iter()
        .enumerate()
        .filter(|(_, gain)| gain.abs() > 1e-4)
        .map(|(band, gain)| recipe.bands[band].filter(rate, band, (*gain).into()).gain(rate, at))
        .sum();
    stage1 + stage2
}

/// The library with the filter has no file: mpv finds it where the system shows
/// what a program has open.
fn library() -> io::Result<&'static OwnedFd> {
    static LIBRARY: OnceLock<OwnedFd> = OnceLock::new();
    if let Some(library) = LIBRARY.get() {
        return Ok(library);
    }
    let mut made = File::from(memfd_create("mutty-filter", MemfdFlags::CLOEXEC)?);
    made.write_all(include_bytes!(concat!(env!("OUT_DIR"), "/filter.so")))?;
    Ok(LIBRARY.get_or_init(|| made.into()))
}

fn written(controls: [f32; CONTROLS]) -> io::Result<String> {
    let numbers = controls.iter().enumerate();
    let numbers: Vec<String> = numbers.map(|(at, number)| format!("c{at}={number}")).collect();
    Ok(format!(
        "@{LABEL}:lavfi=[aformat=channel_layouts=stereo,ladspa=file=/proc/self/fd/{}:plugin=mutty:controls={}]",
        library()?.as_raw_fd(),
        numbers.join("|"),
    ))
}

type Publish = unsafe extern "C" fn(f32, *const [f32; NUMBERS]);
static PUBLISH: OnceLock<Publish> = OnceLock::new();

fn publisher() -> Result<Publish> {
    let path = std::ffi::CString::new(format!("/proc/self/fd/{}", library()?.as_raw_fd()))?;
    // SAFETY: this is our embedded library, kept loaded by -z nodelete.
    // The exported symbol has exactly the Publish ABI in filter/src/lib.rs.
    unsafe {
        let handle = libc::dlopen(path.as_ptr(), libc::RTLD_NOW);
        ensure!(!handle.is_null(), "Cannot open tuning filter");
        let symbol = libc::dlsym(handle, c"mutty_publish".as_ptr());
        libc::dlclose(handle);
        ensure!(!symbol.is_null(), "Missing tuning control");
        Ok(std::mem::transmute::<*mut libc::c_void, Publish>(symbol))
    }
}

/// Whether this mpv can load the filter: it needs an ffmpeg with LADSPA.
pub fn check() -> Result<()> {
    if PUBLISH.get().is_some() {
        return Ok(());
    }
    let publish = publisher()?;
    let filter = written(controls(Recipe::PLAIN, 0.0, 0.0, false))?;
    // Into a file it goes faster than through an output that keeps time.
    let core = engine::core(&[("ao", "pcm"), ("ao-pcm-file", "/dev/null"), ("af", &filter)])?;
    core.load(Path::new("av://lavfi:anullsrc=d=0.05"), Load::Now, &[])?;
    loop {
        match core.wait_event(-1.0) {
            Event::EndFile(_, EndReason::Eof) => {
                PUBLISH.get_or_init(|| publish);
                return Ok(());
            }
            Event::EndFile(..) | Event::Shutdown => bail!("no LADSPA in the ffmpeg of this mpv"),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use mutty_filter::chain::Chain;

    use crate::library::by_place;

    use super::*;

    fn even() -> Taste {
        Taste {
            strength: 1.0,
            bass: 0.0,
            treble: 0.0,
            headphones: None,
            headphones_strength: 0.85,
        }
    }

    #[test]
    fn mpv_plays_what_the_chain_makes() {
        let folder = std::env::temp_dir().join(format!("mutty-tuning-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let [song, out] = ["song.flac", "out"].map(|name| folder.join(name));
        let made = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("aevalsrc=0.9*sin(330*t)*exp(-30*mod(t\\,0.5))|0.02*sin(2000*t):s=48000:d=2")
            .arg(&song)
            .status();
        assert!(made.unwrap().success());
        let taste = Taste { bass: 2.0, ..even() };
        let recipe = find(&song, &taste, &AtomicBool::new(false)).unwrap();
        assert!(recipe.level != 0.0 && recipe.strike > 0.0, "{recipe:?}");

        let core = engine::core(&[
            ("ao", "pcm"),
            ("ao-pcm-file", out.to_str().unwrap()),
            ("ao-pcm-waveheader", "no"),
            ("audio-format", "float"),
        ]);
        let core = core.unwrap();
        core.load(
            &song,
            Load::Now,
            &[("af", &written(controls(recipe, 1.0, 0.0, false)).unwrap())],
        )
        .unwrap();
        while !matches!(core.wait_event(-1.0), Event::EndFile(_, EndReason::Eof)) {}
        drop(core);
        let mut plain = Vec::new();
        listen(&song, RATE, &AtomicBool::new(false), |samples| {
            plain.extend_from_slice(samples)
        })
        .unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let heard: Vec<[f32; 2]> = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| [0, 4].map(|at| f32::from_ne_bytes([c[at], c[at + 1], c[at + 2], c[at + 3]])))
            .collect();
        assert_eq!(heard.len(), plain.len());
        let mut chain = Chain::new(RATE as f64, recipe);
        for (at, (heard, plain)) in heard.iter().zip(plain).enumerate() {
            let made = chain.pass(plain.map(f64::from));
            let is_same = (0..2).all(|side| (f64::from(heard[side]) - made[side]).abs() < 1e-4);
            assert!(is_same, "{at}: {heard:?} for {made:?}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_recipe_is_kept_until_the_song_or_the_taste_changes() {
        let folder = std::env::temp_dir().join(format!("mutty-known-{}", std::process::id()));
        let kept = folder.join("kept");
        let mut song = by_place(Path::new("/nowhere/song.flac"), Path::new("/"));
        let recipe = Recipe {
            level: -3.5,
            ..Recipe::PLAIN
        };
        let even = even();
        let mut known = Known::read(kept.clone());
        assert_eq!(known.find(&song, even.key()), None);
        known.keep(&Listener {
            file: song.path.clone(),
            entry: Entry::new(&song, even.key()),
            found: OnceLock::from(Some(recipe)),
            cancelled: AtomicBool::new(false),
        });
        drop(known);
        let known = Known::read(kept);
        assert_eq!(known.find(&song, even.key()), Some(Some(recipe)));
        assert_eq!(
            known.find(
                &song,
                Taste {
                    bass: 3.0,
                    ..even.clone()
                }
                .key()
            ),
            None
        );
        song.size += 1;
        assert_eq!(known.find(&song, even.key()), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn unretained_phone_lookahead_never_starts_a_decoder() {
        let mut tuning = Tuning::new(PathBuf::from("/nowhere/tuning"));
        tuning.is_on = true;
        let song = by_place(Path::new("mutty-phone://88/42"), Path::new("/"));
        tuning.listen([], [&song], &even(), || {});
        assert!(tuning.at_work.is_none());
        tuning.listen([&song], [], &even(), || {});
        assert!(tuning.at_work.is_none());
    }

    #[test]
    fn a_song_that_is_gone_is_tried_once_until_its_disk_is_back() {
        let kept = std::env::temp_dir().join(format!("mutty-gone-{}", std::process::id()));
        let mut tuning = Tuning::new(kept.clone());
        tuning.is_on = true;
        let song = by_place(Path::new("/nowhere/song.flac"), Path::new("/"));
        let even = even();
        let (tx, rx) = std::sync::mpsc::channel();
        let listen = |tuning: &mut Tuning| {
            let tx = tx.clone();
            tuning.listen([&song], [], &even, move || tx.send(()).unwrap());
        };
        listen(&mut tuning);
        rx.recv().unwrap();
        assert_eq!(tuning.heard(), Some(song.path.clone()));
        listen(&mut tuning);
        assert!(!tuning.is_listening(&song) && tuning.recipe(&song, &even).is_none());
        tuning.try_again(&song);
        listen(&mut tuning);
        rx.recv().unwrap();
        tuning.heard().unwrap();
        tuning.come_back();
        listen(&mut tuning);
        assert!(tuning.is_listening(&song));
        let _ = std::fs::remove_file(kept);
    }

    #[test]
    fn a_song_that_is_needed_now_goes_before_others() {
        let mut tuning = Tuning::new(PathBuf::from("/nowhere/tuning"));
        let songs = ["now", "first", "second"].map(|name| by_place(&Path::new("/nowhere").join(name), Path::new("/")));
        let [now, first, second] = &songs;
        let even = even();
        let known = |tuning: &mut Tuning, song: &Song| {
            tuning
                .known
                .songs
                .insert(song.path.clone(), (Entry::new(song, even.key()), None));
        };
        tuning.listen([], [first], &even, || {});
        assert!(tuning.at_work.is_none(), "while it is off");
        tuning.is_on = true;
        tuning.listen([], [first, second], &even, || {});
        assert!(tuning.is_listening(first));
        // The cursor has moved on.
        tuning.listen([], [second, first], &even, || {});
        assert!(tuning.is_listening(first));
        let old = tuning.at_work.clone().unwrap();
        tuning.listen([now], [second], &even, || {});
        assert!(tuning.is_listening(now) && old.cancelled.load(Ordering::Relaxed));
        tuning.listen([first, now], [], &even, || {});
        assert!(tuning.is_listening(now), "it is the next one by now");
        known(&mut tuning, now);
        tuning.at_work = None;
        tuning.listen([now], [second], &even, || {});
        assert!(tuning.is_listening(second));
        // The same file as it was before it changed.
        let mut old = now.clone();
        old.size = 5;
        tuning.at_work = None;
        tuning.listen([now], [&old], &even, || {});
        assert!(tuning.at_work.is_none(), "in turn for ever");
        tuning.listen([now], [second], &Taste { bass: 1.0, ..even }, || {});
        assert!(tuning.is_listening(now), "for another taste");
    }

    #[test]
    fn deleted_files_are_pruned_from_their_scanned_folder_only() {
        let kept = std::env::temp_dir().join(format!("mutty-prune-{}", std::process::id()));
        let mut tuning = Tuning::new(kept.clone());
        let even = even();
        let kept_song = by_place(Path::new("/lib/a/kept.flac"), Path::new("/"));
        let gone_song = by_place(Path::new("/lib/a/gone.flac"), Path::new("/"));
        let other_song = by_place(Path::new("/lib/b/other.flac"), Path::new("/"));
        for song in [&kept_song, &gone_song, &other_song] {
            tuning.known.songs.insert(
                song.path.clone(),
                (Entry::new(song, even.key()), Some(Recipe::PLAIN.to_numbers())),
            );
        }
        tuning.known.save();
        let keep = HashSet::from([kept_song.path.as_path()]);
        tuning.prune_folder(Path::new("/lib/a"), &keep);
        drop(tuning);
        let reloaded = Known::read(kept.clone());
        assert!(reloaded.find(&kept_song, even.key()).is_some());
        assert!(reloaded.find(&gone_song, even.key()).is_none());
        assert!(reloaded.find(&other_song, even.key()).is_some());
        let _ = std::fs::remove_file(kept);
    }
}
