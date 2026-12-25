//! What plays, in which order.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use crate::command::Step;
use crate::library::Song;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub fn cycle(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    song: Arc<Song>,
    /// Its turn before any shuffling, to go back to.
    turn: u32,
}

/// A part of what comes next: a song, or as many as follow each other on one
/// record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coming {
    /// Their places in the queue.
    pub songs: Range<usize>,
    pub is_record: bool,
}

#[derive(Debug, Default)]
pub struct Queue {
    entries: Vec<Entry>,
    at: Option<usize>,
    turns: u32,
    pub shuffled: bool,
    pub repeat: Repeat,
}

impl Queue {
    /// Take over what has been read about songs since they were queued.
    pub fn renew(&mut self, songs: &[Arc<Song>]) {
        if self.entries.is_empty() {
            return;
        }
        let read = songs.iter().filter(|s| s.secs > 0.0);
        let read: HashMap<&Path, &Arc<Song>> = read.map(|s| (s.path.as_path(), s)).collect();
        for entry in &mut self.entries {
            if let Some(song) = read.get(entry.song.path.as_path()) {
                entry.song = Arc::clone(song);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The place of the song that plays.
    pub fn at(&self) -> Option<usize> {
        self.at
    }

    pub fn current(&self) -> Option<&Arc<Song>> {
        Some(&self.entries.get(self.at?)?.song)
    }

    fn entries(&mut self, songs: impl IntoIterator<Item = Arc<Song>>) -> Vec<Entry> {
        let entry = |song| {
            self.turns += 1;
            Entry { song, turn: self.turns }
        };
        songs.into_iter().map(entry).collect()
    }

    /// Start over with these songs, from the one at `start`.
    pub fn replace(&mut self, songs: impl IntoIterator<Item = Arc<Song>>, start: usize) {
        self.entries = self.entries(songs);
        self.at = (start < self.entries.len()).then_some(start);
        if self.shuffled {
            // The rest of the list is still to come, whatever came before it.
            if let Some(start) = self.at {
                self.entries.swap(0, start);
                self.at = Some(0);
            }
            self.mix();
        }
    }

    pub fn push(&mut self, songs: impl IntoIterator<Item = Arc<Song>>) {
        let more = self.entries(songs);
        self.entries.extend(more);
    }

    pub fn push_next(&mut self, songs: impl IntoIterator<Item = Arc<Song>>) {
        let more = self.entries(songs);
        let place = self.at.map_or(0, |at| at + 1);
        self.entries.splice(place..place, more);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.at = None;
    }

    /// What comes next: the rest of the record that plays song by song, then
    /// record by record.
    pub fn coming(&self) -> Vec<Coming> {
        let mut parts = Vec::new();
        let from = self.at.map_or(0, |at| at + 1);
        let Some(rest) = self.entries.get(from..) else {
            return parts;
        };
        let mut start = from;
        for run in rest.chunk_by(|a, b| a.song.shares_record(&b.song)) {
            let songs = start..start + run.len();
            start = songs.end;
            let goes_on = songs.start == from && self.current().is_none_or(|now| now.shares_record(&run[0].song));
            if goes_on {
                parts.extend(songs.map(|i| Coming {
                    songs: i..i + 1,
                    is_record: false,
                }));
            } else {
                parts.push(Coming { songs, is_record: true });
            }
        }
        parts
    }

    /// Take songs out that are still to come.
    pub fn remove(&mut self, songs: Range<usize>) {
        if self.at.is_none_or(|at| songs.start > at) && songs.end <= self.entries.len() {
            self.entries.drain(songs);
        }
    }

    /// Let a part of what comes next change places with the one before or after
    /// it, and return where it begins from then on.
    pub fn carry(&mut self, from: usize, step: Step) -> usize {
        let parts = self.coming();
        let here = parts.iter().position(|part| part.songs.contains(&from));
        let pair = here.and_then(|here| match step {
            Step::Next => Some((here, here.checked_add(1).filter(|i| *i < parts.len())?)),
            Step::Previous => Some((here.checked_sub(1)?, here)),
        });
        let Some((first, second)) = pair.map(|(a, b)| (parts[a].songs.clone(), parts[b].songs.clone())) else {
            return from;
        };
        self.entries[first.start..second.end].rotate_left(first.len());
        match step {
            Step::Next => first.start + second.len(),
            Step::Previous => first.start,
        }
    }

    pub fn jump(&mut self, index: usize) {
        if index < self.entries.len() {
            self.at = Some(index);
        }
    }

    /// The place that follows when the listener asks for it.
    pub fn beside(&self, step: Step) -> Option<usize> {
        let last = self.entries.len().checked_sub(1)?;
        let Some(at) = self.at else {
            return (step == Step::Next).then_some(0);
        };
        match step {
            Step::Next if at < last => Some(at + 1),
            Step::Previous if at > 0 => Some(at - 1),
            Step::Next if self.repeat != Repeat::Off => Some(0),
            Step::Previous if self.repeat != Repeat::Off => Some(last),
            _ => None,
        }
    }

    /// The place that follows when the song runs out.
    pub fn upcoming(&self) -> Option<usize> {
        if self.repeat == Repeat::One {
            self.at
        } else {
            self.beside(Step::Next)
        }
    }

    pub fn song(&self, index: usize) -> Option<&Arc<Song>> {
        Some(&self.entries.get(index)?.song)
    }

    /// Mix what is still to come, or put everything back in its order.
    pub fn toggle_shuffle(&mut self) {
        self.shuffled = !self.shuffled;
        if self.shuffled {
            for (entry, turn) in self.entries.iter_mut().zip(1..) {
                entry.turn = turn;
            }
            self.turns = self.entries.len() as u32;
            self.mix();
        } else {
            let playing = self.at.map(|at| self.entries[at].turn);
            self.entries.sort_by_key(|e| e.turn);
            self.at = self.entries.iter().position(|e| Some(e.turn) == playing);
        }
    }

    fn mix(&mut self) {
        // Every RandomState has fresh keys, which makes its hash a random order.
        let random = RandomState::new();
        let from = self.at.map_or(0, |at| at + 1);
        self.entries[from..].sort_by_cached_key(|e| random.hash_one(e.turn));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::by_place;

    fn queue(count: u16, start: usize) -> Queue {
        let mut q = Queue::default();
        q.replace((0..count).map(song), start);
        q
    }

    fn song(no: u16) -> Arc<Song> {
        let path = format!("/{no}");
        Arc::new(Song {
            title: no.to_string(),
            no,
            secs: 1.0,
            ..by_place(Path::new(&path), Path::new("/"))
        })
    }

    fn order(q: &Queue) -> Vec<u16> {
        q.entries.iter().map(|e| e.song.no).collect()
    }

    #[test]
    fn a_queued_song_learns_what_is_read_later() {
        let mut q = queue(3, 2);
        let named = |title: &str, secs| {
            Arc::new(Song {
                title: title.into(),
                secs,
                ..(*song(2)).clone()
            })
        };
        q.renew(&[named("Lantern", 9.0)]);
        assert_eq!(q.current().unwrap().title, "Lantern");
        // What has not been read knows less than what is there.
        q.renew(&[named("02 lantern final", 0.0)]);
        assert_eq!(q.current().unwrap().title, "Lantern");
    }

    #[test]
    fn shuffling_keeps_the_past_and_can_be_undone() {
        let mut q = queue(50, 3);
        q.toggle_shuffle();
        let mixed = order(&q);
        assert_eq!(mixed[..4], [0, 1, 2, 3]);
        assert_ne!(mixed, (0..50).collect::<Vec<_>>());
        q.toggle_shuffle();
        assert_eq!(order(&q), (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn a_shuffled_queue_still_holds_every_song_of_the_list() {
        let mut q = queue(0, 0);
        q.toggle_shuffle();
        q.replace((0..20).map(song), 12);
        assert_eq!((q.at(), q.current().unwrap().no), (Some(0), 12));
        let mut all = order(&q);
        all.sort();
        assert_eq!(all, (0..20).collect::<Vec<_>>());
    }

    /// A song that is on a record of this name.
    fn on(album: &str, no: u16) -> Arc<Song> {
        Arc::new(Song {
            album: album.into(),
            ..(*song(no)).clone()
        })
    }

    fn records() -> Queue {
        let mut q = Queue::default();
        let songs = [("a", 1), ("a", 2), ("a", 3), ("b", 4), ("b", 5), ("c", 6)];
        q.replace(songs.map(|(album, no)| on(album, no)), 0);
        q
    }

    #[test]
    fn what_comes_next_is_told_by_song_and_then_by_record() {
        let q = records();
        let parts: Vec<_> = q
            .coming()
            .into_iter()
            .map(|part| (part.songs, part.is_record))
            .collect();
        assert_eq!(parts, [(1..2, false), (2..3, false), (3..5, true), (5..6, true)]);
        assert!(queue(1, 0).coming().is_empty());
        assert!(Queue::default().coming().is_empty());
    }

    #[test]
    fn songs_and_records_change_places() {
        let mut q = records();
        // The record goes ahead of the last song before it, and back.
        assert_eq!(q.carry(3, Step::Previous), 2);
        assert_eq!(order(&q), [1, 2, 4, 5, 3, 6]);
        assert_eq!(q.carry(2, Step::Next), 3);
        assert_eq!(order(&q), [1, 2, 3, 4, 5, 6]);
        assert_eq!((q.carry(1, Step::Previous), q.carry(5, Step::Next)), (1, 5));
        q.remove(3..5);
        assert_eq!((order(&q), q.at()), (vec![1, 2, 3, 6], Some(0)));
        // The song that plays is not to come any more.
        q.remove(0..1);
        assert_eq!(q.len(), 4);
        q.push_next([song(9)]);
        assert_eq!(order(&q), [1, 9, 2, 3, 6]);
    }

    #[test]
    fn without_shuffle_a_song_is_followed_by_its_neighbour() {
        let mut q = queue(0, 0);
        q.toggle_shuffle();
        q.replace((0..20).map(song), 12);
        q.toggle_shuffle();
        assert_eq!((q.at(), order(&q)), (Some(12), (0..20).collect()));
    }

    #[test]
    fn a_queue_without_a_playing_song_starts_at_the_top() {
        let mut q = queue(0, 0);
        q.push([song(1), song(2)]);
        assert_eq!(
            (q.at(), q.beside(Step::Next), q.beside(Step::Previous)),
            (None, Some(0), None)
        );
    }

    #[test]
    fn what_follows_depends_on_repeat() {
        let mut q = queue(2, 1);
        assert_eq!(q.upcoming(), None);
        q.repeat = Repeat::All;
        assert_eq!(q.upcoming(), Some(0));
        q.repeat = Repeat::One;
        assert_eq!((q.upcoming(), q.beside(Step::Next)), (Some(1), Some(0)));
    }
}
