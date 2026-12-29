//! Listening history uses one path per local song. A new play adds its index,
//! including repeats. Removing a folder from the view never erases its history.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::config;
use crate::library::{pack, raw_path, write_whole};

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

#[derive(Default, Serialize, Deserialize)]
pub struct Listening {
    tracks: Vec<Track>,
    favorites: Vec<usize>,
    plays: Vec<usize>,
    #[serde(skip)]
    index: HashMap<PathBuf, usize>,
    #[serde(skip)]
    starred: HashSet<usize>,
}

const VERSION: u32 = 1;

impl Listening {
    fn path() -> PathBuf {
        config::base_dir("XDG_STATE_HOME", ".local/state").join("mutty/listening")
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
        ensure!(version == VERSION, "Unknown listening history format");
        let mut data: Self = postcard::from_bytes(rest)?;
        data.index = data.tracks.iter().enumerate().map(|(i, t)| (t.0.clone(), i)).collect();
        data.starred.extend(&data.favorites);
        ensure!(
            data.index.len() == data.tracks.len()
                && data
                    .plays
                    .iter()
                    .chain(&data.favorites)
                    .all(|&id| id < data.tracks.len()),
            "Invalid listening history"
        );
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
            data.plays.push(id);
        })
    }

    pub fn favorite(&self, path: &Path) -> bool {
        self.index.get(path).is_some_and(|id| self.starred.contains(id))
    }

    pub fn toggle(&mut self, paths: &[&Path]) -> Result<bool> {
        self.change(|data| {
            let add = !paths.iter().all(|path| data.favorite(path));
            for path in paths {
                let id = data.id(path);
                if add {
                    if data.starred.insert(id) {
                        data.favorites.push(id);
                    }
                } else {
                    data.starred.remove(&id);
                }
            }
            if !add {
                data.favorites.retain(|id| data.starred.contains(id));
            }
            add
        })
    }

    /// Merge favorites and plays imported from peer devices' sync logs.
    pub fn merge_synced(&mut self, favs: &[(PathBuf, bool)], plays: &[PathBuf]) -> Result<()> {
        if favs.is_empty() && plays.is_empty() {
            return Ok(());
        }
        self.change(|data| {
            for (path, starred) in favs {
                let id = data.id(path);
                if *starred {
                    if data.starred.insert(id) {
                        data.favorites.push(id);
                    }
                } else if data.starred.remove(&id) {
                    data.favorites.retain(|&cur| cur != id);
                }
            }
            let existing: HashSet<usize> = data.plays.iter().copied().collect();
            for path in plays {
                let id = data.id(path);
                if !existing.contains(&id) {
                    data.plays.push(id);
                }
            }
        })
    }

    pub fn rows(&self, kind: Collection, library: &HashMap<PathBuf, usize>) -> Vec<usize> {
        let row = |id: usize| library.get(&self.tracks[id].0).copied();
        match kind {
            Collection::Favorites => self.favorites.iter().rev().copied().filter_map(row).collect(),
            Collection::Added => (0..self.tracks.len()).rev().filter_map(row).collect(),
            Collection::History => self.plays.iter().rev().copied().filter_map(row).collect(),
            Collection::Recent => {
                let mut seen = HashSet::new();
                self.plays
                    .iter()
                    .rev()
                    .copied()
                    .filter(|id| seen.insert(*id))
                    .filter_map(row)
                    .collect()
            }
        }
    }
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
                    data.plays.push(id);
                })
            });
            ready.recv().unwrap();
            let mut first = Listening::default();
            let id = first.id(Path::new("/first"));
            first.plays.push(id);
            write_whole(&path, &pack(VERSION, &first).unwrap()).unwrap();
            // Give the second player an opportunity to attempt the held lock.
            std::thread::sleep(std::time::Duration::from_millis(30));
            drop(lock);
            player.join().unwrap()
        });
        let data = Listening::read(&path).unwrap();
        updated.unwrap();
        assert_eq!(data.plays, [0, 1]);
    }

    #[test]
    fn unavailable_folders_hide_plays_until_they_return() {
        let mut data = Listening::default();
        let a = data.id(Path::new("/a/song"));
        let b = data.id(Path::new("/b/song"));
        data.plays = vec![a, b, b, a];
        let mut library = HashMap::from([(PathBuf::from("/b/song"), 5)]);
        assert_eq!(data.rows(Collection::History, &library), [5, 5]);
        library.insert("/a/song".into(), 9);
        assert_eq!(data.rows(Collection::History, &library), [9, 5, 5, 9]);
        assert_eq!(data.rows(Collection::Recent, &library), [9, 5]);
        assert_eq!(data.rows(Collection::Added, &library), [5, 9]);
    }
}
