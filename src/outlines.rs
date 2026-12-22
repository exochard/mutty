//! The outlines of songs: how loud each is from start to end. They are measured
//! in the background for the songs on screen and kept for the next time.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::analysis;
use crate::library::{Song, pack, read_kept, write_whole};

/// Steps of an outline. The widest song on a screen has about as many cells.
const STEPS: usize = 160;
/// Goes up when what is kept changes its form.
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Kept {
    #[serde(with = "crate::library::raw_path")]
    file: PathBuf,
    /// Of the file that was measured; another size is another recording.
    size: u64,
    /// Empty for a file without sound.
    outline: Vec<u8>,
}

#[derive(Default)]
pub struct State {
    known: HashMap<PathBuf, Kept>,
    /// What is on screen and not known, the last of it first.
    wanted: Vec<Arc<Song>>,
    at_work: HashSet<PathBuf>,
    /// Could not be read. Another run of mutty tries again.
    failed: HashSet<PathBuf>,
    unsaved: bool,
}

impl State {
    /// `None` until the song has been measured.
    pub fn of(&self, song: &Song) -> Option<&[u8]> {
        let kept = self.known.get(&song.path).filter(|kept| kept.size == song.size)?;
        Some(&kept.outline)
    }
}

struct Shared {
    state: Mutex<State>,
    /// There is something to measure, or nobody wants it any more.
    news: Condvar,
    over: AtomicBool,
    /// Held while the file is written, and always taken before the state.
    keep_in: Mutex<PathBuf>,
    /// Another one is ready.
    tell: Box<dyn Fn() + Send + Sync>,
}

/// Dropping it ends the measuring.
pub struct Outlines(Arc<Shared>);

impl Outlines {
    pub fn open(keep_in: PathBuf, tell: impl Fn() + Send + Sync + 'static) -> Self {
        let kept: Vec<Kept> = read_kept(&keep_in, VERSION).unwrap_or_default();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                known: kept.into_iter().map(|k| (k.file.clone(), k)).collect(),
                ..State::default()
            }),
            news: Condvar::new(),
            over: AtomicBool::new(false),
            keep_in: Mutex::new(keep_in),
            tell: Box::new(tell),
        });
        // Half of the machine stays free for the music and everything else.
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
        for _ in 0..workers {
            let ours = shared.clone();
            let started = std::thread::Builder::new()
                .name("outlines".into())
                .spawn(move || ours.work());
            // With fewer of them it takes longer, and without any nothing shows.
            if started.is_err() {
                break;
            }
        }
        // What was kept can be drawn from now on.
        (shared.tell)();
        Outlines(shared)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.state()
    }

    /// Measure these next, the first of them first, and forget what was wanted
    /// before.
    pub fn want<'a>(&self, songs: impl DoubleEndedIterator<Item = &'a Arc<Song>>) {
        let mut state = self.0.state();
        let is_new = |song: &Song| {
            let tried = [&state.at_work, &state.failed]
                .iter()
                .any(|set| set.contains(&song.path));
            song.size > 0 && state.of(song).is_none() && !tried
        };
        let wanted = songs.rev().filter(|song| is_new(song));
        state.wanted = wanted.cloned().collect();
        if !state.wanted.is_empty() {
            self.0.news.notify_all();
        }
    }
}

impl Drop for Outlines {
    fn drop(&mut self) {
        {
            let _state = self.0.state();
            self.0.over.store(true, Ordering::Relaxed);
            self.0.news.notify_all();
        }
        self.0.save();
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn work(&self) {
        let mut state = self.state();
        while !self.over.load(Ordering::Relaxed) {
            let Some(song) = state.wanted.pop() else {
                if state.at_work.is_empty() && state.unsaved {
                    // Drawing needs the state, so it is free meanwhile.
                    drop(state);
                    self.save();
                    give_back_memory();
                    state = self.state();
                    continue;
                }
                state = self.news.wait(state).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            state.at_work.insert(song.path.clone());
            drop(state);
            let outline = analysis::outline(&song.path, STEPS, &self.over);
            state = self.state();
            state.at_work.remove(&song.path);
            let Ok(outline) = outline else {
                state.failed.insert(song.path.clone());
                continue;
            };
            let kept = Kept {
                file: song.path.clone(),
                size: song.size,
                outline,
            };
            state.known.insert(song.path.clone(), kept);
            state.unsaved = true;
            (self.tell)();
        }
    }

    fn save(&self) {
        let file = self.keep_in.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state = self.state();
        if !std::mem::take(&mut state.unsaved) {
            return;
        }
        let all: Vec<&Kept> = state.known.values().collect();
        let packed = pack(VERSION, &all);
        drop(state);
        // They can be measured again, which is not worth a message.
        let _ = packed.and_then(|bytes| write_whole(&file, &bytes));
    }
}

/// Decoding many songs at once leaves the allocator with a few hundred
/// megabytes that it would keep for the next time.
fn give_back_memory() {
    #[cfg(target_env = "gnu")]
    // SAFETY: it may be called at any time and from any thread.
    unsafe {
        libc::malloc_trim(0);
    }
}
