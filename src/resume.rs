//! What mutty goes on with the next time: the queue, the second its song was
//! at, and where the cursor stood. The queue is kept with all that is known of
//! its songs, so it shows before any folder has been read, or without the disk.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config;
use crate::library::{pack, raw_path, read_kept, write_whole};
use crate::queue::Queue;

/// What was kept in another form is not read. It changes with that of a song.
const VERSION: u32 = 1;
/// Between two writings while something changes, for the day the power goes.
const PACE: Duration = Duration::from_secs(10);

/// Where things stand beside the queue. An empty path is none.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stand {
    /// The entry of the queue that was on.
    pub on: Option<u32>,
    /// The second it was at, unless it had ended.
    pub secs: Option<f64>,
    /// The folder that was open.
    #[serde(with = "raw_path")]
    pub place: PathBuf,
    /// The song under the cursor.
    #[serde(with = "raw_path")]
    pub song: PathBuf,
}

/// Keeps them in two files: the queue, which may be long, only when it has
/// changed.
pub struct Keeper {
    folder: PathBuf,
    queue: Queue,
    stand: Stand,
    at: Instant,
}

impl Keeper {
    pub fn new() -> Self {
        Keeper {
            folder: config::base_dir("XDG_STATE_HOME", ".local/state").join("mutty"),
            queue: Queue::default(),
            stand: Stand::default(),
            at: Instant::now(),
        }
    }

    pub fn read(&mut self) -> (Queue, Stand) {
        let queue = read_kept(&self.folder.join("queue"), VERSION);
        self.queue = queue.map(Queue::resumed).unwrap_or_default();
        self.stand = read_kept(&self.folder.join("stand"), VERSION).unwrap_or_default();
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

    pub fn write(&mut self, queue: &Queue, stand: Stand) -> Result<()> {
        self.at = Instant::now();
        if !self.has(queue) {
            write_whole(&self.folder.join("queue"), &pack(VERSION, queue)?)?;
            self.queue = queue.clone();
        }
        write_whole(&self.folder.join("stand"), &pack(VERSION, &stand)?)?;
        self.stand = stand;
        Ok(())
    }
}
