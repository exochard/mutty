//! Listening history uses one path per local song. A new play adds its index,
//! including repeats. Removing a folder from the view never erases its history.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::config;
use crate::library::{pack, raw_path, write_whole};
use crate::sync::new_name;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Collection {
    Favorites,
    Recent,
    Added,
    History,
}

impl Collection {
    pub const ALL: [Self; 4] = [Self::Favorites, Self::Recent, Self::Added, Self::History];

    pub fn label(self) -> &'static str {
        match self {
            Self::Favorites => "Favorites",
            Self::Recent => "Recently played",
            Self::Added => "Recently added",
            Self::History => "History",
        }
    }

    pub fn empty(self) -> &'static str {
        match self {
            Self::Favorites => "No favorites yet",
            Self::Recent | Self::History => "No plays in this library yet",
            Self::Added => "No songs added yet",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Track(#[serde(with = "raw_path")] PathBuf);

/// What this device did, and when. It is written down whether it is shared or
/// not, and what other devices did never gets into it.
#[derive(Default, Serialize, Deserialize)]
pub struct Listening {
    /// What this device is called where it shares this. Kept with it: under
    /// another name its own plays would come back to it as those of another.
    device: String,
    tracks: Vec<Track>,
    /// The last choice for each song, the latest at the end: whether it is a
    /// favorite, and since when.
    choices: Vec<(usize, bool, u64)>,
    plays: Vec<(usize, u64)>,
    #[serde(skip)]
    index: HashMap<PathBuf, usize>,
    #[serde(skip)]
    others: Arc<Others>,
    /// The choice that holds for each song, of all devices.
    #[serde(skip)]
    chosen: HashMap<PathBuf, Choice>,
}

/// What other devices did, as they tell it.
#[derive(Debug, Default, PartialEq)]
pub struct Others {
    pub choices: Vec<(PathBuf, bool, u64)>,
    pub plays: Vec<(PathBuf, u64)>,
}

/// Since when, and whether a favorite. The greater of two holds on every device,
/// also of two that were made in the same second.
type Choice = (u64, bool);

/// The first form, without any times.
#[derive(Deserialize)]
struct Untimed {
    tracks: Vec<Track>,
    favorites: Vec<usize>,
    plays: Vec<usize>,
}

const UNTIMED: u32 = 1;
const VERSION: u32 = 2;

impl Listening {
    fn path() -> PathBuf {
        config::base_dir("XDG_STATE_HOME", ".local/state").join("mutty/listening")
    }

    /// The name of this device, which gets one when it first shares.
    pub fn named() -> Result<String> {
        Self::load()?.name_at(&Self::path())
    }

    fn name_at(&mut self, path: &Path) -> Result<String> {
        if self.device.is_empty() {
            self.change_at(path, |data| {
                if data.device.is_empty() {
                    data.device = new_name();
                }
            })?;
        }
        Ok(self.device.clone())
    }

    pub fn load() -> Result<Self> {
        Self::read(&Self::path())
    }

    fn read(path: &Path) -> Result<Self> {
        let bytes = match fs::read(path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.into()),
        };
        let (version, rest) = postcard::take_from_bytes::<u32>(&bytes)?;
        let mut data: Self = match version {
            VERSION => postcard::from_bytes(rest)?,
            UNTIMED => {
                let old: Untimed = postcard::from_bytes(rest)?;
                Listening {
                    tracks: old.tracks,
                    // Whatever has a time came later.
                    choices: old.favorites.into_iter().map(|id| (id, true, 0)).collect(),
                    plays: old.plays.into_iter().map(|id| (id, 0)).collect(),
                    ..Self::default()
                }
            }
            _ => bail!("Unknown listening history format"),
        };
        data.index = data.tracks.iter().enumerate().map(|(i, t)| (t.0.clone(), i)).collect();
        let ids = data.choices.iter().map(|(id, ..)| id);
        ensure!(
            data.index.len() == data.tracks.len()
                && data
                    .plays
                    .iter()
                    .map(|(id, _)| id)
                    .chain(ids)
                    .all(|&id| id < data.tracks.len()),
            "Invalid listening history"
        );
        data.choose();
        Ok(data)
    }

    /// The lock stays on a separate inode when the snapshot is replaced. A
    /// second player must see the first player's plays before adding its own.
    fn change<T>(&mut self, update: impl FnOnce(&mut Self) -> T) -> Result<T> {
        self.change_at(&Self::path(), update)
    }

    fn change_at<T>(&mut self, path: &Path, update: impl FnOnce(&mut Self) -> T) -> Result<T> {
        let change = || -> Result<T> {
            fs::create_dir_all(path.parent().context("Missing state folder")?)?;
            let lock = fs::File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path.with_extension("lock"))?;
            lock.lock().context("Cannot lock listening history")?;
            let mut latest = Self::read(path)?;
            // An older mutty reads only the first form, and may be used again.
            let is_untimed = |bytes: Vec<u8>| postcard::take_from_bytes::<u32>(&bytes).is_ok_and(|(v, _)| v == UNTIMED);
            let untimed = path.with_extension("untimed");
            if !untimed.exists() && fs::read(path).is_ok_and(is_untimed) {
                fs::copy(path, untimed)?;
            }
            latest.others = self.others.clone();
            latest.choose();
            let result = update(&mut latest);
            write_whole(path, &pack(VERSION, &latest)?)?;
            *self = latest;
            Ok(result)
        };
        change().with_context(|| format!("Cannot update {}", path.display()))
    }

    fn id(&mut self, path: &Path) -> usize {
        *self.index.entry(path.to_owned()).or_insert_with(|| {
            self.tracks.push(Track(path.to_owned()));
            self.tracks.len() - 1
        })
    }

    pub fn discover<'a>(&mut self, paths: impl Iterator<Item = &'a Path>) -> Result<()> {
        let mut new: Vec<_> = paths.filter(|p| !self.index.contains_key(*p)).collect();
        if new.is_empty() {
            return Ok(());
        }
        // A single scan has no finer arrival order. Break ties by path.
        new.sort_unstable();
        self.change(|data| {
            for path in new.into_iter().rev() {
                data.id(path);
            }
        })
    }

    pub fn played(&mut self, path: &Path) -> Result<()> {
        self.change(|data| {
            let id = data.id(path);
            data.plays.push((id, now()));
        })
    }

    pub fn favorite(&self, path: &Path) -> bool {
        self.chosen.get(path).is_some_and(|(_, is_favorite)| *is_favorite)
    }

    pub fn toggle(&mut self, paths: &[&Path]) -> Result<bool> {
        self.change(|data| data.turn(paths, now()))
    }

    fn turn(&mut self, paths: &[&Path], now: u64) -> bool {
        let add = !paths.iter().all(|path| self.favorite(path));
        for path in paths {
            if self.favorite(path) == add {
                continue;
            }
            // It holds from here on, also where the clock of another device,
            // or this one's until lately, is ahead.
            let when = self
                .chosen
                .get(*path)
                .map_or(now, |(before, _)| now.max(before.saturating_add(1)));
            let id = self.id(path);
            self.choices.retain(|(other, ..)| *other != id);
            self.choices.push((id, add, when));
            self.chosen.insert(path.to_path_buf(), (when, add));
        }
        add
    }

    /// Take in what other devices did by now.
    pub fn join(&mut self, others: Others) {
        self.others = Arc::new(others);
        self.choose();
    }

    fn choose(&mut self) {
        self.chosen.clear();
        let own = self
            .choices
            .iter()
            .map(|(id, is, when)| (&self.tracks[*id].0, *is, *when));
        let others = self.others.choices.iter().map(|(path, is, when)| (path, *is, *when));
        for (path, is_favorite, when) in own.chain(others) {
            let latest = self.chosen.entry(path.clone()).or_default();
            *latest = (*latest).max((when, is_favorite));
        }
    }

    /// The choices for songs and the plays of this device alone, the oldest first.
    pub fn own_choices(&self) -> impl Iterator<Item = (&Path, bool, u64)> {
        let path = |id: usize| self.tracks[id].0.as_path();
        self.choices.iter().map(move |(id, is, when)| (path(*id), *is, *when))
    }

    pub fn own_plays(&self) -> impl Iterator<Item = (&Path, u64)> {
        self.plays
            .iter()
            .map(|(id, when)| (self.tracks[*id].0.as_path(), *when))
    }

    /// The favorites and the plays of all devices, the latest first.
    fn favorites(&self) -> Vec<&Path> {
        // In the order they were chosen in, also those without a time.
        let own = self.own_choices().map(|(path, ..)| path);
        let others = self.others.choices.iter().map(|(path, ..)| path.as_path());
        let mut seen = HashSet::new();
        let mut paths: Vec<&Path> = own
            .chain(others)
            .filter(|path| self.favorite(path) && seen.insert(*path))
            .collect();
        paths.sort_by_key(|path| self.chosen.get(*path));
        paths.reverse();
        paths
    }

    fn all_plays(&self) -> Vec<&Path> {
        let others = self.others.plays.iter().map(|(path, when)| (path.as_path(), *when));
        let mut plays: Vec<(&Path, u64)> = self.own_plays().chain(others).collect();
        plays.sort_by_key(|(_, when)| *when);
        plays.into_iter().rev().map(|(path, _)| path).collect()
    }

    pub fn rows(&self, kind: Collection, library: &HashMap<PathBuf, usize>) -> Vec<usize> {
        let row = |path: &Path| library.get(path).copied();
        match kind {
            Collection::Favorites => self.favorites().into_iter().filter_map(row).collect(),
            Collection::Added => self.tracks.iter().rev().filter_map(|track| row(&track.0)).collect(),
            Collection::History => self.all_plays().into_iter().filter_map(row).collect(),
            Collection::Recent => {
                let mut seen = HashSet::new();
                let plays = self.all_plays().into_iter().filter(|path| seen.insert(*path));
                plays.filter_map(row).collect()
            }
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::Folder;

    #[test]
    fn a_second_player_waits_for_the_first_players_snapshot() {
        let folder = Folder::new("mutty-listening");
        let path = folder.join("listening");
        let (started, ready) = std::sync::mpsc::channel();
        // Both have ended before the folder goes, also when one of them fails.
        let updated = std::thread::scope(|scope| {
            let lock = fs::File::create(path.with_extension("lock")).unwrap();
            lock.lock().unwrap();
            let player = scope.spawn(|| {
                started.send(()).unwrap();
                Listening::default().change_at(&path, |data| {
                    let id = data.id(Path::new("/second"));
                    data.plays.push((id, 0));
                })
            });
            ready.recv().unwrap();
            let mut first = Listening::default();
            let id = first.id(Path::new("/first"));
            first.plays.push((id, 0));
            write_whole(&path, &pack(VERSION, &first).unwrap()).unwrap();
            // Give the second player an opportunity to attempt the held lock.
            std::thread::sleep(std::time::Duration::from_millis(30));
            drop(lock);
            player.join().unwrap()
        });
        let data = Listening::read(&path).unwrap();
        updated.unwrap();
        assert_eq!(data.plays, [(0, 0), (1, 0)]);
    }

    fn paths(names: &str) -> Vec<PathBuf> {
        names.chars().map(|name| PathBuf::from(format!("/{name}"))).collect()
    }

    #[test]
    fn the_same_song_played_on_two_devices_was_played_twice() {
        let mut data = Listening::default();
        for (path, when) in paths("aba").iter().zip([0, 10, 30]) {
            let id = data.id(path);
            data.plays.push((id, when));
        }
        let others = || Others {
            choices: Vec::new(),
            plays: paths("ac").into_iter().zip([20, 40]).collect(),
        };
        // They tell all of it at every start.
        data.join(others());
        data.join(others());
        let latest: Vec<_> = data.all_plays().into_iter().map(Path::to_path_buf).collect();
        assert_eq!(latest, paths("caaba"));
        assert_eq!(data.own_plays().count(), 3, "and only its own are told on");
        data.join(Others::default());
        assert_eq!(data.all_plays().len(), 3);
    }

    #[test]
    fn the_latest_choice_holds_on_every_device() {
        let [a, b] = [Path::new("/a"), Path::new("/b")];
        let mut data = Listening::default();
        assert!(data.turn(&[a, b], 5));
        let told = |choices: &[(&Path, bool, u64)]| Others {
            choices: choices
                .iter()
                .map(|(path, is, when)| (path.to_path_buf(), *is, *when))
                .collect(),
            plays: Vec::new(),
        };
        // One of the same second is settled alike from both sides.
        data.join(told(&[(a, false, 90), (b, false, 5)]));
        assert!(!data.favorite(a) && data.favorite(b));
        let mut other = Listening::default();
        other.turn(&[b], 4);
        other.turn(&[b], 5);
        other.join(told(&[(b, true, 5)]));
        assert!(other.favorite(b));
        // The clock of the other device is far ahead.
        assert!(data.turn(&[a], 6));
        assert!(data.favorite(a));
        assert_eq!(data.own_choices().last(), Some((a, true, 91)));
        assert_eq!(data.favorites(), [a, b]);
    }

    #[test]
    fn a_device_keeps_its_name_and_no_two_have_the_same() {
        let folder = Folder::new("mutty-device");
        let [here, there] = ["here", "there"].map(|name| folder.join(name));
        // Another player of this device has read it before.
        let mut second = Listening::read(&here).unwrap();
        let name = Listening::read(&here).unwrap().name_at(&here).unwrap();
        assert_eq!(second.name_at(&here).unwrap(), name);
        assert_ne!(Listening::default().name_at(&there).unwrap(), name);
    }

    #[test]
    fn a_history_without_times_is_read_and_kept_beside_the_new_one() {
        let folder = Folder::new("mutty-untimed");
        let path = folder.join("listening");
        let tracks: Vec<Track> = paths("ab").into_iter().map(Track).collect();
        let old = pack(UNTIMED, &(tracks, vec![1usize, 0], vec![0usize, 1, 0])).unwrap();
        fs::write(&path, &old).unwrap();
        let mut data = Listening::read(&path).unwrap();
        assert_eq!(data.favorites(), [Path::new("/a"), Path::new("/b")]);
        data.change_at(&path, |data| data.turn(&[Path::new("/b")], 7)).unwrap();
        data.change_at(&path, |data| data.turn(&[Path::new("/b")], 8)).unwrap();
        assert_eq!(fs::read(path.with_extension("untimed")).unwrap(), old);
        let data = Listening::read(&path).unwrap();
        assert_eq!(data.favorites(), [Path::new("/b"), Path::new("/a")]);
        assert_eq!(data.own_plays().map(|(path, _)| path).collect::<Vec<_>>(), paths("aba"));
    }

    #[test]
    fn unavailable_folders_hide_plays_until_they_return() {
        let mut data = Listening::default();
        let a = data.id(Path::new("/a/song"));
        let b = data.id(Path::new("/b/song"));
        data.plays = [a, b, b, a].map(|id| (id, 0)).into();
        let mut library = HashMap::from([(PathBuf::from("/b/song"), 5)]);
        assert_eq!(data.rows(Collection::History, &library), [5, 5]);
        library.insert("/a/song".into(), 9);
        assert_eq!(data.rows(Collection::History, &library), [9, 5, 5, 9]);
        assert_eq!(data.rows(Collection::Recent, &library), [9, 5]);
        assert_eq!(data.rows(Collection::Added, &library), [5, 9]);
    }
}
