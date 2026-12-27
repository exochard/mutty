//! What mutty goes on with the next time: the queue, the second its song was
//! at, where the cursor stood, and what the listener changed while it ran. The
//! queue is kept with all that is known of its songs, so it shows before any
//! folder has been read, or without the disk.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config;
use crate::layout::Hidden;
use crate::library::{self, pack, raw_path, read_kept, write_whole};
use crate::queue::Queue;

/// What was kept in another form is not read. A queue holds songs, so theirs
/// counts too.
const QUEUE_VERSION: u32 = library::SONG_VERSION * 1000 + 1;
const STAND_VERSION: u32 = library::SONG_VERSION * 1000 + 2;
/// Between two writings while something changes, for the day the power goes.
const PACE: Duration = Duration::from_secs(10);

/// A value chosen while mutty ran, beside what the settings file had then.
/// It holds until the settings file asks for something else.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chosen<T> {
    pub from: T,
    pub value: T,
}

impl<T: PartialEq> Chosen<T> {
    pub fn new(from: T, value: T) -> Option<Self> {
        (from != value).then_some(Chosen { from, value })
    }

    pub fn apply(self, now: &T) -> Option<T> {
        (self.from == *now).then_some(self.value)
    }
}

/// Where things stand beside the queue. An empty path or name is none.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stand {
    /// The second the song was at, unless it had ended.
    pub secs: Option<f64>,
    /// The folder that was open.
    #[serde(with = "raw_path")]
    pub place: PathBuf,
    /// The song under the cursor.
    #[serde(with = "raw_path")]
    pub song: PathBuf,
    /// Volume, if changed from the settings file.
    pub volume: Option<Chosen<f64>>,
    pub muted: bool,
    /// Whether songs are tuned, if changed from the settings file.
    pub tuning: Option<Chosen<bool>>,
    /// Theme chosen with `:theme`, if changed from the settings file.
    pub theme: Option<Chosen<String>>,
    /// Hidden views and panes, if changed from the settings file.
    pub hidden: Option<Chosen<Hidden>>,
    /// The open view, by name, if changed from the first one in the settings file.
    pub tab: Option<Chosen<String>>,
}

/// Keeps them in two files: the queue, which may be long, only when it has
/// changed. Both begin with a number that tells whether they belong together, for
/// another player may have written one of them.
pub struct Keeper {
    folder: PathBuf,
    number: u64,
    queue: Queue,
    stand: Stand,
    at: Instant,
    /// There is a queue in a form that is not read, as from a newer mutty.
    is_foreign: bool,
}

impl Keeper {
    pub fn new() -> Self {
        Keeper {
            folder: config::base_dir("XDG_STATE_HOME", ".local/state").join("mutty"),
            number: 0,
            queue: Queue::default(),
            stand: Stand::default(),
            at: Instant::now(),
            is_foreign: false,
        }
    }

    pub fn read(&mut self) -> (Queue, Stand) {
        let file = self.folder.join("queue");
        let kept: Option<(u64, Queue)> = read_kept(&file, QUEUE_VERSION);
        self.is_foreign = kept.is_none() && file.exists();
        let (number, queue) = kept.unwrap_or_default();
        let (of, mut stand): (u64, Stand) = read_kept(&self.folder.join("stand"), STAND_VERSION).unwrap_or_default();
        stand.secs.take_if(|_| of != number);
        (self.number, self.queue, self.stand) = (number, queue.resumed(), stand);
        (self.queue.clone(), self.stand.clone())
    }

    /// Only what was kept beside the queue, without touching it.
    pub fn read_stand(&self) -> Stand {
        let (_, stand): (u64, Stand) = read_kept(&self.folder.join("stand"), STAND_VERSION).unwrap_or_default();
        stand
    }

    fn has(&self, queue: &Queue) -> bool {
        self.queue.is_like(queue) && self.queue.repeat == queue.repeat
    }

    /// How long until this has to be written, if it has to be.
    pub fn wait(&self, queue: &Queue, stand: &Stand) -> Option<Duration> {
        let is_kept = self.stand == *stand && self.has(queue);
        (!is_kept).then(|| PACE.saturating_sub(self.at.elapsed()))
    }

    /// Write what has changed, or `all` of it.
    pub fn write(&mut self, queue: &Queue, stand: Stand, all: bool) -> Result<()> {
        self.at = Instant::now();
        // It stays for whom it is from, until there is one to put in its place.
        if self.is_foreign && queue.len() == 0 {
            return Ok(());
        }
        self.is_foreign = false;
        if all || !self.has(queue) {
            self.number = RandomState::new().hash_one(0);
            write_whole(&self.folder.join("queue"), &pack(QUEUE_VERSION, &(self.number, queue))?)?;
            self.queue = queue.clone();
        }
        write_whole(
            &self.folder.join("stand"),
            &pack(STAND_VERSION, &(self.number, &stand))?,
        )?;
        self.stand = stand;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_holds_until_the_settings_file_asks_for_another() {
        assert_eq!(Chosen::new(80.0, 80.0), None);
        let kept = Chosen::new(80.0, 42.0).unwrap();
        assert_eq!(kept.clone().apply(&80.0), Some(42.0));
        assert_eq!(kept.apply(&65.0), None);
    }
}
