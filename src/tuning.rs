//! mutty's own sound. Each song is heard once in the background, compared with
//! what recordings usually measure, and played through the filter in `filter/`
//! with what it is short of. Off until it is asked for.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
#[cfg(not(target_os = "android"))]
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{Result, bail, ensure};
use mutty_filter::chain::{BASS_SHELF, CENTRES, Filter, NUMBERS, Shape, heard};
use mutty_filter::{CONTROLS, JOINED, SENT, SONG};
#[cfg(not(target_os = "android"))]
use rustix::fs::{MemfdFlags, memfd_create};
use serde::{Deserialize, Serialize};

use crate::analysis::listen;
use crate::engine;
use crate::library::{Song, read_kept};
use crate::mpv::{EndReason, Event, Load};

pub mod compare;
mod headphones;
mod measure;
pub mod passage;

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
pub(crate) const VERSION: u32 = 14;

/// Whether songs are tuned, and what has been found out for it.
pub struct Tuning {
    pub is_on: bool,
    /// The song as it is, equally loud, to compare with.
    pub is_raw: bool,
    /// Which filter this mpv takes. `None` until it has been asked.
    mode: Option<Mode>,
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
            mode: None,
            known: Known::read(kept),
            at_work: None,
            count: Cell::new(0),
        }
    }

    /// Find out which filter this mpv takes.
    pub fn check(&mut self) -> Result<()> {
        if self.mode.is_none() {
            self.mode = Some(check()?);
        }
        Ok(())
    }

    /// Whether mpv's own equalizer stands in for the filter.
    pub fn is_equalizer(&self) -> bool {
        self.mode == Some(Mode::Equalizer)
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
        if self.is_equalizer() {
            return Some(written_eq(recipe));
        }
        // Without memory for it the song plays as it is.
        written(controls(recipe, self.next_number(), 0.0, before.is_some())).ok()
    }

    /// Silence to play after the last song, and its filter: the end of the song is
    /// still in there, and only what follows brings it out. It has to have the rate
    /// of the song, or the filter would begin anew.
    pub fn silence(&self, song: &Song, taste: &Taste, rate: f64) -> Option<(PathBuf, String)> {
        let filter = self
            .filter(song, taste, Some(song))
            .filter(|_| rate > 0.0 && !self.is_equalizer())?;
        Some((format!("av://lavfi:anullsrc=r={rate}:cl=stereo:d=0.1").into(), filter))
    }

    /// The equalizer that a song which plays should have by now, unless it has
    /// it. One that runs takes no other recipe.
    pub fn renewed(&self, song: &Song, taste: &Taste, has: Option<&str>) -> Option<String> {
        let filter = self.filter(song, taste, None).filter(|_| self.is_equalizer());
        filter.filter(|filter| has != Some(filter))
    }

    /// What the filter of a song that plays is sent, so that it goes over to the
    /// recipe that holds by now.
    pub fn sent(&self, song: &Song, taste: &Taste) -> Option<f32> {
        if self.mode != Some(Mode::Ladspa) {
            return None;
        }
        // Until it is heard it keeps what it has. One that cannot be heard would do so
        // for good.
        self.known.find(song, taste.key()).filter(|_| self.is_on)?;
        let recipe = self.recipe(song, taste).unwrap_or(Recipe::PLAIN);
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
            is_unknown(song) && known.is_none_or(|(entry, _)| entry.taste != key)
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

    /// Drop what was found out about files that hold another recording now.
    pub fn forget(&mut self, songs: &[PathBuf]) {
        for song in songs {
            self.known.songs.remove(song);
        }
        // It may have heard the one before.
        if let Some(old) = self.at_work.take_if(|work| songs.contains(&work.file)) {
            old.cancelled.store(true, Ordering::Relaxed);
        }
        self.known.save();
    }

    /// Take in what other devices found out about files that are the same here,
    /// where it holds for this taste and this one has not found it out itself.
    /// The songs it was new for.
    pub fn import(&mut self, found: impl IntoIterator<Item = Shared>, taste: &Taste) -> HashSet<PathBuf> {
        self.known.import(found, taste.key())
    }

    /// All recipes that were found out here, for other devices.
    pub fn shared(&self) -> Vec<Shared> {
        self.known
            .songs
            .keys()
            .filter_map(|path| self.shared_of(path))
            .collect()
    }

    pub fn shared_of(&self, path: &Path) -> Option<Shared> {
        let (entry, numbers) = self.known.songs.get(path)?;
        Some((path.to_owned(), entry.size, entry.taste, (*numbers)?))
    }
}

/// A recipe with the song, the size of its file and the taste it holds for.
pub type Shared = (PathBuf, u64, TasteKey, [f32; NUMBERS]);

/// Recipes by song. One that could not be heard has none, and is not tried again
/// before its disk comes back.
type Snapshot = Vec<(Vec<u8>, Entry, Vec<f32>)>;
struct Known {
    writer: crate::cache::Writer<Snapshot>,
    songs: HashMap<PathBuf, (Entry, Option<[f32; NUMBERS]>)>,
    /// What other devices found out. They are asked again at every start, so it
    /// is neither kept nor passed on.
    others: HashMap<PathBuf, (Entry, [f32; NUMBERS])>,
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
            others: HashMap::new(),
            writer: crate::cache::Writer::new(kept, VERSION),
        }
    }

    fn find(&self, song: &Song, taste: TasteKey) -> Option<Option<Recipe>> {
        let wanted = Entry::new(song, taste);
        let own = self.songs.get(&song.path).filter(|(entry, _)| *entry == wanted);
        if let Some((_, Some(numbers))) = own {
            return Some(Some(Recipe::from_numbers(*numbers)));
        }
        let other = self.others.get(&song.path).filter(|(entry, _)| *entry == wanted);
        match other {
            Some((_, numbers)) => Some(Some(Recipe::from_numbers(*numbers))),
            None => own.map(|_| None),
        }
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

    fn import(&mut self, found: impl IntoIterator<Item = Shared>, wanted: TasteKey) -> HashSet<PathBuf> {
        self.others.clear();
        for (path, size, taste, numbers) in found {
            let entry = Entry { size, taste };
            let has_own = |(own, numbers): &(Entry, Option<_>)| *own == entry && numbers.is_some();
            if taste == wanted && !self.songs.get(&path).is_some_and(has_own) {
                self.others.insert(path, (entry, numbers));
            }
        }
        self.others.keys().cloned().collect()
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
    stage1 + stage2 + Filter::bass(rate, recipe.bass.into()).gain(rate, at)
}

const FILTER_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/filter.so"));

/// Path to the embedded filter library. On desktop Linux it stays in memory via
/// `memfd_create`; on Android Bionic's linker cannot `dlopen` `/proc/self/fd`,
/// so it is cached once in the private cache folder.
#[cfg(not(target_os = "android"))]
fn library() -> io::Result<&'static str> {
    static LIBRARY: OnceLock<(OwnedFd, String)> = OnceLock::new();
    if let Some((_, path)) = LIBRARY.get() {
        return Ok(path.as_str());
    }
    let mut made = File::from(memfd_create("mutty-filter", MemfdFlags::CLOEXEC)?);
    made.write_all(FILTER_BYTES)?;
    let fd: OwnedFd = made.into();
    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    Ok(LIBRARY.get_or_init(|| (fd, path)).1.as_str())
}

#[cfg(target_os = "android")]
fn library() -> io::Result<&'static str> {
    use std::os::unix::fs::PermissionsExt;
    static LIBRARY: OnceLock<String> = OnceLock::new();
    if let Some(path) = LIBRARY.get() {
        return Ok(path.as_str());
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in FILTER_BYTES {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let dir = crate::app::cache_folder();
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(format!("filter-{hash:016x}.so"));
    let ready = std::fs::metadata(&target).is_ok_and(|m| m.len() == FILTER_BYTES.len() as u64);
    if !ready {
        let part = dir.join(format!(".filter-{hash:016x}-{}.part", std::process::id()));
        let mut file = File::create(&part)?;
        file.write_all(FILTER_BYTES)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&part, &target)?;
    }
    let path = target.to_string_lossy().into_owned();
    Ok(LIBRARY.get_or_init(|| path).as_str())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Ladspa,
    /// Fallback when mpv's ffmpeg was compiled without LADSPA: applies Stage 1
    /// tonal curve + Stage 2 headphone EQ via FFmpeg's built-in biquads.
    Equalizer,
}

fn written(controls: [f32; CONTROLS]) -> io::Result<String> {
    let numbers = controls.iter().enumerate();
    let numbers: Vec<String> = numbers.map(|(at, number)| format!("c{at}={number}")).collect();
    Ok(format!(
        "@{LABEL}:lavfi=[aformat=channel_layouts=stereo,ladspa=file={}:plugin=mutty:controls={}]",
        library()?,
        numbers.join("|"),
    ))
}

/// The trim of a tuned song that has no room around it. A recipe makes up for what
/// the room adds: 0.5 dB as it is meant and 1.7 at twice that, in the middle of 30
/// songs. Recipes are shared between devices, so they are not made without one.
fn level_without_room(recipe: &Recipe) -> f32 {
    recipe.level + louder_by_room(recipe) as f32
}

/// The same for its bass, of which the room would have cost that much.
fn bass_without_room(recipe: &Recipe) -> f32 {
    (recipe.bass - louder_by_room(recipe) as f32).max(0.0)
}

/// Decibels that a song gets louder by the room around it.
fn louder_by_room(recipe: &Recipe) -> f64 {
    let around = f64::from(recipe.around);
    10.0 * (1.0 + 4.0 * around * around).log10()
}

/// What `written_eq` plays of a recipe.
fn equalized(recipe: Recipe) -> Recipe {
    Recipe {
        tone: recipe.tone,
        bands: recipe.bands,
        preamp: recipe.preamp,
        hp_tone: recipe.hp_tone,
        bass: bass_without_room(&recipe),
        level: level_without_room(&recipe),
        bare_level: recipe.bare_level,
        mix: recipe.mix,
        ..Recipe::PLAIN
    }
}

/// FFmpeg-native biquad approximation of Stage 1 tone + Stage 2 headphone EQ
/// for mpv builds whose ffmpeg lacks LADSPA.
fn written_eq(recipe: Recipe) -> String {
    let mut parts = vec!["aformat=channel_layouts=stereo".to_string()];
    let gain_db = if recipe.mix > 0.01 {
        f64::from(level_without_room(&recipe)) + f64::from(recipe.preamp * recipe.mix)
    } else {
        f64::from(recipe.bare_level)
    };
    if gain_db.abs() > 0.05 {
        parts.push(format!("volume={gain_db:.2}dB"));
    }
    if recipe.mix > 0.01 {
        for (i, &g) in recipe.tone.iter().enumerate() {
            let db = f64::from(g * recipe.mix);
            if db.abs() <= 0.05 {
                continue;
            }
            let f = CENTRES[i];
            if i == 0 {
                parts.push(format!("lowshelf=f={f:.1}:t=q:w=0.707:g={db:.2}"));
            } else if i + 1 == CENTRES.len() {
                parts.push(format!("highshelf=f={f:.1}:t=q:w=0.707:g={db:.2}"));
            } else {
                parts.push(format!("equalizer=f={f:.1}:t=q:w=1.4:g={db:.2}"));
            }
        }
        for (i, &g) in recipe.hp_tone.iter().enumerate() {
            let db = f64::from(g * recipe.mix);
            if db.abs() <= 0.05 {
                continue;
            }
            let band = recipe.bands[i];
            let f = if band.hz > 0.0 { f64::from(band.hz) } else { CENTRES[i] };
            let q = if band.hz > 0.0 && band.q > 0.0 {
                f64::from(band.q)
            } else if i == 0 || i + 1 == CENTRES.len() {
                0.707
            } else {
                1.4
            };
            let kind = if band.hz > 0.0 {
                band.kind
            } else if i == 0 {
                Shape::Low
            } else if i + 1 == CENTRES.len() {
                Shape::High
            } else {
                Shape::Peak
            };
            match kind {
                Shape::Low => parts.push(format!("lowshelf=f={f:.1}:t=q:w={q:.3}:g={db:.2}")),
                Shape::High => parts.push(format!("highshelf=f={f:.1}:t=q:w={q:.3}:g={db:.2}")),
                Shape::Peak => parts.push(format!("equalizer=f={f:.1}:t=q:w={q:.3}:g={db:.2}")),
            }
        }
        let db = f64::from(bass_without_room(&recipe) * recipe.mix);
        if db > 0.05 {
            let [f, q] = BASS_SHELF;
            parts.push(format!("lowshelf=f={f:.1}:t=q:w={q:.3}:g={db:.2}"));
        }
    }
    parts.push("alimiter=limit=0.966:attack=5:release=50:level=disabled".to_string());
    // One thread: ffmpeg would hand every short block to a pool once for each of
    // the bands, and waking its threads costs more than the arithmetic.
    format!("@{LABEL}:lavfi=[{}]:o=[threads=1]", parts.join(","))
}

type Publish = unsafe extern "C" fn(f32, *const [f32; NUMBERS]);
static PUBLISH: OnceLock<Publish> = OnceLock::new();

fn publisher() -> Result<Publish> {
    let path = std::ffi::CString::new(library()?)?;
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

fn probe_filter(filter: &str) -> bool {
    let Ok(core) = engine::core(&[("ao", "pcm"), ("ao-pcm-file", "/dev/null"), ("af", filter)]) else {
        return false;
    };
    if core
        .load(Path::new("av://lavfi:anullsrc=d=0.05"), Load::Now, &[])
        .is_err()
    {
        return false;
    }
    loop {
        match core.wait_event(-1.0) {
            Event::EndFile(_, EndReason::Eof) => return true,
            Event::EndFile(..) | Event::Shutdown => return false,
            _ => {}
        }
    }
}

/// Which filter this mpv can load: prefers full LADSPA (`mutty-filter`),
/// falling back to FFmpeg's built-in biquad equalizer when LADSPA is absent.
pub fn check() -> Result<Mode> {
    if let Ok(publish) = publisher()
        && let Ok(filter) = written(controls(Recipe::PLAIN, 0.0, 0.0, false))
        && probe_filter(&filter)
    {
        PUBLISH.get_or_init(|| publish);
        return Ok(Mode::Ladspa);
    }
    let eq = written_eq(Recipe::PLAIN);
    if probe_filter(&eq) {
        return Ok(Mode::Equalizer);
    }
    bail!("no LADSPA or lavfi equalizer in the ffmpeg of this mpv")
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use mutty_filter::chain::Chain;

    use crate::folder::Folder;
    use crate::library::by_place;

    use super::*;

    fn even() -> Taste {
        Taste {
            strength: 1.0,
            bass: 0.0,
            treble: 0.0,
            room: 0.0,
            headphones: None,
            headphones_strength: 0.85,
        }
    }

    #[test]
    fn fallback_uses_the_dry_reference_gain_during_bypass() {
        let recipe = Recipe {
            level: 2.,
            bare_level: -1.,
            preamp: -6.,
            tone: [3.; CENTRES.len()],
            ..Recipe::PLAIN
        };
        let bare = written_eq(Recipe { mix: 0., ..recipe });
        assert!(bare.contains("volume=-1.00dB"), "{bare}");
        assert!(!bare.contains("equalizer="));
        assert!(written_eq(recipe).contains("volume=-4.00dB"));
        let roomy = |around| written_eq(Recipe { around, ..recipe });
        assert!(roomy(0.173).contains("volume=-3.51dB"), "{}", roomy(0.173));
        assert!(roomy(0.346).contains("volume=-2.30dB"), "{}", roomy(0.346));
    }

    #[test]
    fn mpv_takes_the_equalizer_without_a_pool_of_threads() {
        let filter = written_eq(Recipe {
            tone: [3.; CENTRES.len()],
            ..Recipe::PLAIN
        });
        assert!(filter.ends_with(":o=[threads=1]"), "{filter}");
        assert!(probe_filter(&filter), "{filter}");
    }

    #[test]
    fn an_equalizer_is_renewed_when_a_song_should_sound_otherwise() {
        let mut tuning = Tuning::new(PathBuf::from("/nowhere/tuning"));
        (tuning.is_on, tuning.mode) = (true, Some(Mode::Equalizer));
        let song = by_place(Path::new("/nowhere/song.flac"), Path::new("/"));
        let even = even();
        let began = tuning.filter(&song, &even, None).unwrap();
        assert_eq!(tuning.renewed(&song, &even, Some(&began)), None, "nothing is new");
        // It is heard while it plays.
        let recipe = Recipe {
            tone: [3.; CENTRES.len()],
            ..Recipe::PLAIN
        };
        let entry = Entry::new(&song, even.key());
        let heard = (entry, Some(recipe.to_numbers()));
        tuning.known.songs.insert(song.path.clone(), heard);
        // The same song may come next, with the new one already.
        let next = tuning.filter(&song, &even, Some(&song)).unwrap();
        let tuned = tuning.renewed(&song, &even, Some(&began)).unwrap();
        assert!(tuned != began && tuned.contains("equalizer="), "{tuned}");
        assert_eq!(tuning.renewed(&song, &even, Some(&next)), None, "it has it by now");
        tuning.is_raw = true;
        let raw = tuning.renewed(&song, &even, Some(&tuned)).unwrap();
        assert!(!raw.contains("equalizer="));
        tuning.mode = Some(Mode::Ladspa);
        tuning.is_raw = false;
        assert_eq!(
            tuning.renewed(&song, &even, None),
            None,
            "that filter is sent its recipes"
        );
    }

    #[test]
    fn recipes_of_other_devices_fill_gaps_and_replace_nothing() {
        let folder = Folder::new("mutty-import");
        let mut tuning = Tuning::new(folder.join("kept"));
        let (here, there) = (even(), Taste { bass: 3., ..even() });
        let recipe = |level| {
            let recipe = Recipe { level, ..Recipe::PLAIN };
            recipe.to_numbers()
        };
        let [own, gap, other, stale] = ["own", "gap", "other", "stale"].map(|name| Path::new("/lib").join(name));
        let entry = |taste: &Taste| Entry {
            size: 1,
            taste: taste.key(),
        };
        tuning.known.songs.insert(own.clone(), (entry(&here), Some(recipe(1.))));
        let before = (entry(&here), Some(recipe(1.)));
        tuning.known.songs.insert(stale.clone(), before);
        let found = [
            (stale.clone(), 2, here.key(), recipe(6.)),
            (own.clone(), 1, there.key(), recipe(2.)),
            (own.clone(), 1, here.key(), recipe(3.)),
            (gap.clone(), 1, here.key(), recipe(4.)),
            (other.clone(), 1, there.key(), recipe(5.)),
        ];
        let new = tuning.import(found, &here);
        assert_eq!(new, HashSet::from([gap.clone(), stale.clone()]));
        let level = |path: &Path, size| {
            let song = Song {
                size,
                ..by_place(path, Path::new("/"))
            };
            tuning.recipe(&song, &here).map(|recipe| recipe.level)
        };
        assert_eq!(level(&own, 1), Some(1.));
        assert_eq!(level(&gap, 1), Some(4.));
        assert_eq!(level(&stale, 2), Some(6.), "the file is another");
        assert_eq!(level(&other, 1), None, "it is of no use here");
        let mut passed_on: Vec<_> = tuning.shared().into_iter().map(|(path, ..)| path).collect();
        passed_on.sort();
        assert_eq!(passed_on, [own, stale], "only what was found out here");
    }

    #[test]
    #[cfg_attr(target_os = "android", ignore = "the ffmpeg of Termux has no LADSPA")]
    fn mpv_plays_what_the_chain_makes() {
        let folder = Folder::new("mutty-tuning");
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
        loop {
            match core.wait_event(-1.0) {
                Event::EndFile(_, EndReason::Eof) => break,
                Event::EndFile(..) => panic!("mpv does not play it"),
                _ => {}
            }
        }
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
    }

    #[test]
    fn a_recipe_is_kept_until_the_song_or_the_taste_changes() {
        let folder = Folder::new("mutty-known");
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
        let folder = Folder::new("mutty-gone");
        let mut tuning = Tuning::new(folder.join("kept"));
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
        // Keep the receiver alive until the last worker has reported.
        rx.recv().unwrap();
        assert_eq!(tuning.heard(), Some(song.path.clone()));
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
        let folder = Folder::new("mutty-prune");
        let kept = folder.join("kept");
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
    }
}
