//! What mutty goes on with the next time: the queue, the second its song was
//! at, where the cursor stood, and what the listener changed while it ran. The
//! queue is kept with all that is known of its songs, so it shows before any
//! folder has been read, or without the disk.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::blind::Ear;
use crate::browser::Browsing;
use crate::config;
use crate::layout::Hidden;
use crate::library::{self, pack, raw_path, read_kept, write_whole};
use crate::queue::Queue;

/// What was kept in another form is not read. A queue holds songs, so theirs
/// counts too.
const PREVIOUS_QUEUE: u32 = library::SONG_VERSION * 1000 + 1;
const QUEUE_VERSION: u32 = PREVIOUS_QUEUE + 1;
const PREVIOUS_STAND: u32 = library::SONG_VERSION * 1000 + 2;
const STAND_VERSION: u32 = PREVIOUS_STAND + 4;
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

/// Strength, bass, treble and room where they were changed from the settings file, each
/// by itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Turned {
    strength: Option<Chosen<f64>>,
    bass: Option<Chosen<f64>>,
    treble: Option<Chosen<f64>>,
    room: Option<Chosen<f64>>,
}

impl Turned {
    pub fn new(from: Ear, to: Ear) -> Self {
        Turned {
            strength: Chosen::new(from.strength, to.strength),
            bass: Chosen::new(from.bass, to.bass),
            treble: Chosen::new(from.treble, to.treble),
            room: Chosen::new(from.room, to.room),
        }
    }

    /// What holds beside a settings file that has these.
    pub fn apply(&self, file: Ear) -> Ear {
        let to = |chosen: &Option<Chosen<f64>>, now: f64| chosen.clone().and_then(|c| c.apply(&now)).unwrap_or(now);
        Ear {
            strength: to(&self.strength, file.strength),
            bass: to(&self.bass, file.bass),
            treble: to(&self.treble, file.treble),
            room: to(&self.room, file.room),
        }
    }

    /// What the settings file has where these hold now.
    pub fn file(&self, now: Ear) -> Ear {
        let from = |chosen: &Option<Chosen<f64>>, now: f64| chosen.as_ref().map_or(now, |c| c.from);
        Ear {
            strength: from(&self.strength, now.strength),
            bass: from(&self.bass, now.bass),
            treble: from(&self.treble, now.treble),
            room: from(&self.room, now.room),
        }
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

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub stand: Stand,
    pub browsing: Browsing,
    pub queue_at: u32,
    pub lyric_row: Option<usize>,
    pub headphones: Option<Chosen<String>>,
    /// Strength, bass, treble and room, by ear or by hand.
    pub turned: Turned,
}

/// Keeps them in two files: the queue, which may be long, only when it has
/// changed. Both begin with a number that tells whether they belong together, for
/// another player may have written one of them.
pub struct Keeper {
    folder: PathBuf,
    number: u64,
    queue: Queue,
    stand: Saved,
    at: Instant,
    /// There is a queue in a form that is not read, as from a newer mutty.
    is_foreign: bool,
    pending: Option<std::thread::JoinHandle<Result<()>>>,
}

impl Keeper {
    pub fn new() -> Self {
        Keeper {
            folder: config::base_dir("XDG_STATE_HOME", ".local/state").join("mutty"),
            number: 0,
            queue: Queue::default(),
            stand: Saved::default(),
            at: Instant::now(),
            is_foreign: false,
            pending: None,
        }
    }

    pub fn read(&mut self) -> (Queue, Saved) {
        let file = self.folder.join("queue");
        let kept: Option<(u64, Queue, Vec<u32>)> = read_kept(&file, QUEUE_VERSION).or_else(|| {
            // Up to 0.1.3 nothing was said of what had been heard.
            let (number, queue) = read_kept(&file, PREVIOUS_QUEUE)?;
            Some((number, queue, Vec::new()))
        });
        self.is_foreign = kept.is_none() && file.exists();
        let (number, queue, heard) = kept.unwrap_or_default();
        let (of, mut stand) = self.read_stand();
        if of != number {
            stand.stand.secs = None;
            stand.queue_at = 0;
            stand.lyric_row = None;
        }
        (self.number, self.queue, self.stand) = (number, queue.resumed(heard), stand);
        (self.queue.clone(), self.stand.clone())
    }

    pub fn choices(&self) -> Saved {
        self.read_stand().1
    }

    fn read_stand(&self) -> (u64, Saved) {
        let path = self.folder.join("stand");
        read_kept(&path, STAND_VERSION).unwrap_or_else(|| {
            // Earlier snapshots had no room, ended after the headphones, and before
            // that after the lyric row.
            if let Some((number, stand, browsing, queue_at, lyric_row, headphones, (strength, bass, treble))) =
                read_kept(&path, STAND_VERSION - 1)
            {
                return (
                    number,
                    Saved {
                        stand,
                        browsing,
                        queue_at,
                        lyric_row,
                        headphones,
                        turned: Turned {
                            strength,
                            bass,
                            treble,
                            room: None,
                        },
                    },
                );
            }
            if let Some((number, stand, browsing, queue_at, lyric_row, headphones)) =
                read_kept(&path, STAND_VERSION - 2)
            {
                return (
                    number,
                    Saved {
                        stand,
                        browsing,
                        queue_at,
                        lyric_row,
                        headphones,
                        turned: Turned::default(),
                    },
                );
            }
            if let Some((number, stand, browsing, queue_at, lyric_row)) = read_kept(&path, STAND_VERSION - 3) {
                return (
                    number,
                    Saved {
                        stand,
                        browsing,
                        queue_at,
                        lyric_row,
                        headphones: None,
                        turned: Turned::default(),
                    },
                );
            }
            let (number, stand) = read_kept(&path, PREVIOUS_STAND).unwrap_or_default();
            (
                number,
                Saved {
                    stand,
                    ..Saved::default()
                },
            )
        })
    }

    fn has(&self, queue: &Queue) -> bool {
        self.queue.is_like(queue) && self.queue.repeat == queue.repeat
    }

    /// How long until this has to be written, if it has to be.
    pub fn wait(&self, queue: &Queue, stand: &Saved) -> Option<Duration> {
        let is_kept = self.stand == *stand && self.has(queue);
        (!is_kept).then(|| PACE.saturating_sub(self.at.elapsed()))
    }

    /// Write what has changed, or `all` of it.
    pub fn write(&mut self, queue: &Queue, stand: Saved, all: bool) -> Result<()> {
        self.at = Instant::now();
        // It stays for whom it is from, until there is one to put in its place.
        if self.is_foreign && queue.len() == 0 {
            return Ok(());
        }
        self.is_foreign = false;
        if let Some(pending) = &self.pending
            && !all
            && !pending.is_finished()
        {
            return Ok(());
        }
        if let Some(pending) = self.pending.take() {
            pending.join().map_err(|_| anyhow::anyhow!("resume writer stopped"))??;
        }
        let changed = all || !self.has(queue);
        if changed {
            self.number = RandomState::new().hash_one(0);
            self.queue = queue.clone();
        }
        self.stand = stand.clone();
        let queue = changed.then(|| queue.local());
        let folder = self.folder.clone();
        let number = self.number;
        let save = move || -> Result<()> {
            if let Some(queue) = queue {
                write_whole(
                    &folder.join("queue"),
                    &pack(QUEUE_VERSION, &(number, &queue, queue.heard()))?,
                )?;
            }
            write_whole(&folder.join("stand"), &pack(STAND_VERSION, &(number, &stand))?)
        };
        if all {
            save()?;
        } else {
            self.pending = Some(std::thread::Builder::new().name("resume".into()).spawn(save)?);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;
    use crate::folder::Folder;

    #[test]
    fn a_previous_stand_opens_with_its_song_and_switches() {
        let folder = Folder::new("mutty-stand");
        let mut keeper = Keeper::new();
        keeper.folder = folder.to_path_buf();
        let stand = Stand {
            secs: Some(19.0),
            song: "/a/record.flac".into(),
            muted: true,
            ..Stand::default()
        };
        let path = keeper.folder.join("stand");
        write_whole(&path, &pack(PREVIOUS_STAND, &(7_u64, &stand)).unwrap()).unwrap();
        let (number, saved) = keeper.read_stand();
        assert_eq!(number, 7);
        assert!(saved.stand == stand);
        assert_eq!(keeper.read().1.stand.secs, None);
        assert_eq!(std::fs::read_dir(&*folder).unwrap().count(), 1);
    }

    #[test]
    fn stands_of_every_earlier_form_open() {
        let folder = Folder::new("mutty-stands");
        let mut keeper = Keeper::new();
        keeper.folder = folder.to_path_buf();
        let path = keeper.folder.join("stand");
        let phones = Chosen::new(String::new(), "mine.txt".to_string());
        let kept = (7_u64, Stand::default(), Browsing::default(), 3_u32, Some(4_usize));
        write_whole(&path, &pack(STAND_VERSION - 3, &kept).unwrap()).unwrap();
        let (number, saved) = keeper.read_stand();
        assert_eq!((number, saved.queue_at, saved.lyric_row), (7, 3, Some(4)));
        let kept = (kept.0, kept.1, kept.2, kept.3, kept.4, phones.clone());
        write_whole(&path, &pack(STAND_VERSION - 2, &kept).unwrap()).unwrap();
        let (number, saved) = keeper.read_stand();
        assert_eq!((number, saved.queue_at, saved.headphones), (7, 3, phones));
        assert_eq!(saved.turned, Turned::default());
        // Kept by 0.1.2.
        let bass = Chosen::new(0.0, -2.0);
        let none = None::<Chosen<f64>>;
        let kept = (kept.0, kept.1, kept.2, kept.3, kept.4, kept.5, (&none, &bass, &none));
        write_whole(&path, &pack(STAND_VERSION - 1, &kept).unwrap()).unwrap();
        let (number, saved) = keeper.read_stand();
        assert_eq!((number, saved.queue_at), (7, 3));
        assert_eq!(
            saved.turned,
            Turned {
                bass,
                ..Turned::default()
            }
        );
    }

    #[test]
    fn what_was_heard_is_known_after_a_restart() {
        let folder = Folder::new("mutty-heard");
        let mut keeper = Keeper::new();
        keeper.folder = folder.to_path_buf();
        let song = |name: &str| Arc::new(library::by_place(Path::new(name), Path::new("/")));
        let mut queue = Queue::default();
        queue.replace(["/a", "/b", "/c", "/d"].map(song), 1);
        queue.jump(2);
        queue.jump(3);
        keeper.write(&queue, Saved::default(), true).unwrap();
        let (mut kept, _) = keeper.read();
        assert_eq!(kept.at(), Some(3));
        // Of four songs three have been heard, so only the first comes.
        kept.toggle_shuffle();
        assert_eq!((kept.at(), kept.len()), (Some(2), 4));
        assert_eq!(kept.song(3).unwrap().path, Path::new("/a"));
        // One that 0.1.3 kept opens without that.
        let before = pack(PREVIOUS_QUEUE, &(7_u64, &queue)).unwrap();
        write_whole(&folder.join("queue"), &before).unwrap();
        assert_eq!(keeper.read().0.at(), Some(3));
    }

    #[test]
    fn a_value_of_the_tuning_is_let_go_by_itself() {
        let ear = |strength, bass, treble| Ear {
            strength,
            bass,
            treble,
            room: 1.0,
        };
        let turned = Turned::new(ear(1.0, 0.0, 0.0), ear(1.4, -2.0, 0.0));
        assert_eq!(turned.apply(ear(1.0, 0.0, 0.0)), ear(1.4, -2.0, 0.0));
        assert_eq!(
            turned.apply(ear(1.0, 3.0, 0.0)),
            ear(1.4, 3.0, 0.0),
            "the file asks for more bass"
        );
        assert_eq!(turned.file(ear(1.4, -2.0, 0.0)), ear(1.0, 0.0, 0.0));
    }

    #[test]
    fn a_choice_holds_until_the_settings_file_asks_for_another() {
        assert_eq!(Chosen::new(80.0, 80.0), None);
        let kept = Chosen::new(80.0, 42.0).unwrap();
        assert_eq!(kept.clone().apply(&80.0), Some(42.0));
        assert_eq!(kept.apply(&65.0), None);
    }
}
