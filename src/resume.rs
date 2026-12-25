//! What mutty goes on with the next time: the queue, the second its song was
//! at, and where the cursor stood. The queue is kept with all that is known of
//! its songs, so it shows before any folder has been read, or without the disk.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config;
use crate::library::{self, pack, raw_path, read_kept, write_whole};
use crate::queue::Queue;

/// What was kept in another form is not read. A queue holds songs, so theirs
/// counts too.
const VERSION: u32 = library::CACHE_VERSION * 1000 + 1;
/// Between two writings while something changes, for the day the power goes.
const PACE: Duration = Duration::from_secs(10);

/// Where things stand beside the queue. An empty path is none.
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
        let kept: Option<(u64, Queue)> = read_kept(&file, VERSION);
        self.is_foreign = kept.is_none() && file.exists();
        let (number, queue) = kept.unwrap_or_default();
        let (of, mut stand): (u64, Stand) = read_kept(&self.folder.join("stand"), VERSION).unwrap_or_default();
        stand.secs.take_if(|_| of != number);
        (self.number, self.queue, self.stand) = (number, queue.resumed(), stand);
        (self.queue.clone(), self.stand.clone())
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
            write_whole(&self.folder.join("queue"), &pack(VERSION, &(self.number, queue))?)?;
            self.queue = queue.clone();
        }
        write_whole(&self.folder.join("stand"), &pack(VERSION, &(self.number, &stand))?)?;
        self.stand = stand;
        Ok(())
    }
}
