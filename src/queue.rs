//! What plays, in which order.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::command::Step;
use crate::library::Song;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    song: Arc<Song>,
    /// Its own among all that were ever queued.
    id: u32,
    /// Its turn before any shuffling, to go back to.
    turn: u32,
    /// Put here by hand and still to come.
    is_added: bool,
    /// What was added as one, such as a record, shares a number. 0 is a song by
    /// itself.
    piece: u32,
}

/// A part of what comes next: a song, or several that belong together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coming {
    /// Their places in the queue.
    pub songs: Range<usize>,
    pub is_added: bool,
    pub is_record: bool,
}

/// What is told about a queue, worked out once until something changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Told {
    coming: Vec<Coming>,
    /// Which of the added songs each is, counted from 1. One that was added
    /// twice goes by the first time.
    added: HashMap<PathBuf, usize>,
    /// How many of them are on each record.
    records: HashMap<String, usize>,
}

/// The songs of a list from the one that was chosen, and those added by hand.
/// The added ones always come right after the song that plays, and stay when
/// another list takes the place of this one.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Queue {
    entries: Vec<Entry>,
    at: Option<usize>,
    /// The last number given to an entry or a piece.
    numbers: u32,
    /// The songs that were on, by their entries, one after the other.
    #[serde(skip)]
    began: Vec<u32>,
    pub shuffled: bool,
    pub repeat: Repeat,
    #[serde(skip)]
    told: OnceCell<Told>,
}

impl Queue {
    /// Connection-local URIs must never become playable after a restart.
    pub fn local(&self) -> Self {
        self.without(Song::on_phone)
    }

    /// The same queue, as if these songs had never been in it.
    pub fn without(&self, is_gone: impl Fn(&Song) -> bool) -> Self {
        let mut left = self.clone();
        let on = self.at.and_then(|at| self.id(at));
        left.change().retain(|e| !is_gone(&e.song));
        left.at = on.and_then(|id| left.place(id));
        left
    }

    /// The entries that were on, each where it was last, for the next time.
    pub fn heard(&self) -> Vec<u32> {
        let mut left: HashSet<u32> = self.entries.iter().map(|entry| entry.id).collect();
        let mut heard: Vec<u32> = self.began.iter().rev().copied().filter(|id| left.remove(id)).collect();
        heard.reverse();
        heard
    }

    /// A queue that was kept, and what was `heard` of it, with the song it stopped
    /// at on again.
    pub fn resumed(mut self, heard: Vec<u32>) -> Self {
        self.began = heard;
        self.at.take_if(|at| *at >= self.entries.len());
        self.begin();
        self
    }

    /// The entries, for something that changes them.
    fn change(&mut self) -> &mut Vec<Entry> {
        self.told.take();
        &mut self.entries
    }

    /// Take over what has been read about songs since they were queued.
    pub fn renew(&mut self, read: &HashMap<&Path, &Arc<Song>>) {
        for entry in self.change() {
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

    pub fn song(&self, place: usize) -> Option<&Arc<Song>> {
        Some(&self.entries.get(place)?.song)
    }

    /// What tells an entry from all others, wherever it moves.
    pub fn id(&self, place: usize) -> Option<u32> {
        Some(self.entries.get(place)?.id)
    }

    /// The first place of what is still to come.
    fn ahead(&self) -> usize {
        self.at.map_or(0, |at| at + 1)
    }

    /// The songs that were added and are still to come, in their order.
    pub fn added(&self) -> impl ExactSizeIterator<Item = &Arc<Song>> {
        let from = self.ahead();
        let count = self.entries[from..].iter().take_while(|e| e.is_added).count();
        self.entries[from..from + count].iter().map(|e| &e.song)
    }

    /// Which of the added songs this one is, counted from 1.
    pub fn which_added(&self, song: &Path) -> Option<usize> {
        self.told().added.get(song).copied()
    }

    /// How many of the added songs are on a record.
    pub fn added_on(&self, record: &str) -> usize {
        self.told().records.get(record).copied().unwrap_or(0)
    }

    fn number(&mut self) -> u32 {
        self.numbers += 1;
        self.numbers
    }

    fn entries(&mut self, songs: impl IntoIterator<Item = Arc<Song>>) -> Vec<Entry> {
        let entry = |song| {
            let id = self.number();
            Entry {
                song,
                id,
                turn: id,
                is_added: false,
                piece: 0,
            }
        };
        songs.into_iter().map(entry).collect()
    }

    /// The added songs step aside while the list is changed.
    fn take_added(&mut self) -> Vec<Entry> {
        self.change().extract_if(.., |entry| entry.is_added).collect()
    }

    /// Put songs in as added ones, first or last of those, and tell which of
    /// them the first one is, counted from 1.
    fn put_added(&mut self, mut songs: Vec<Entry>, first: bool) -> usize {
        for entry in &mut songs {
            entry.is_added = true;
        }
        let behind = if first { 0 } else { self.added().len() };
        let place = self.ahead() + behind;
        self.change().splice(place..place, songs);
        behind + 1
    }

    /// Play another list from the song at `start`. That one no longer waits
    /// among the added ones.
    pub fn replace(&mut self, songs: impl IntoIterator<Item = Arc<Song>>, start: usize) {
        let mut added = self.take_added();
        self.entries = self.entries(songs);
        self.at = (start < self.entries.len()).then_some(start);
        if let Some(song) = self.current()
            && let Some(waits) = added.iter().position(|entry| entry.song.path == song.path)
        {
            added.remove(waits);
        }
        if self.shuffled {
            // The rest of the list is still to come, whatever came before it.
            if let Some(start) = self.at {
                self.entries.swap(0, start);
                self.at = Some(0);
            }
            self.mix();
        }
        self.put_added(added, true);
        self.begin();
    }

    /// The song it points at is on from now.
    fn begin(&mut self) {
        let on = self.at.and_then(|at| self.id(at));
        if on.is_some() && self.began.last().copied() != on {
            self.began.extend(on);
        }
    }

    /// Add songs by hand, as one piece or each by itself. They come first or
    /// last of the added ones: which of them, counted from 1.
    pub fn add(&mut self, songs: impl IntoIterator<Item = Arc<Song>>, first: bool, as_one: bool) -> usize {
        let mut songs = self.entries(songs);
        if as_one {
            let piece = self.number();
            songs.iter_mut().for_each(|entry| entry.piece = piece);
        }
        self.put_added(songs, first)
    }

    /// Make a part of what comes next one of the added ones, or move it there.
    pub fn bring(&mut self, part: Coming, first: bool) -> usize {
        let mut songs: Vec<Entry> = self.change().drain(part.songs).collect();
        if part.is_record && !part.is_added {
            let piece = self.number();
            songs.iter_mut().for_each(|entry| entry.piece = piece);
        }
        self.put_added(songs, first)
    }

    /// Put these songs among the added ones. Those that are to come move there,
    /// a record of which none is missing as one.
    pub fn gather(&mut self, songs: &[Arc<Song>], first: bool) -> usize {
        let from = self.ahead();
        let paths: HashSet<&Path> = songs.iter().map(|song| song.path.as_path()).collect();
        let mut pieces = HashMap::new();
        for part in self.coming().to_vec().into_iter().filter(|part| part.is_record) {
            let entries = &self.entries[part.songs.clone()];
            if entries.iter().all(|entry| paths.contains(entry.song.path.as_path())) {
                let piece = match entries[0].piece {
                    0 => self.number(),
                    piece => piece,
                };
                pieces.extend(self.entries[part.songs].iter().map(|entry| (entry.id, piece)));
            }
        }
        let mut waiting: HashMap<PathBuf, Vec<Entry>> = HashMap::new();
        for entry in self.extract(from, songs, |_| true) {
            waiting.entry(entry.song.path.clone()).or_default().push(entry);
        }
        let mut all = Vec::new();
        for song in songs {
            let waited = waiting.remove(&song.path);
            all.extend(waited.unwrap_or_else(|| self.entries([song.clone()])));
        }
        for entry in &mut all {
            entry.piece = pieces.get(&entry.id).copied().unwrap_or(0);
        }
        self.put_added(all, first)
    }

    pub fn clear(&mut self) {
        self.change().clear();
        self.at = None;
    }

    /// Take out all that is still to come: whether there was something.
    pub fn clear_coming(&mut self) -> bool {
        let from = self.ahead();
        self.change().drain(from..).len() > 0
    }

    /// What comes next: what was added, the rest of the record that plays song
    /// by song, then record by record.
    pub fn coming(&self) -> &[Coming] {
        &self.told().coming
    }

    fn told(&self) -> &Told {
        let tell = || {
            let (mut added, mut records) = (HashMap::new(), HashMap::new());
            for (song, which) in self.added().zip(1..) {
                added.entry(song.path.clone()).or_insert(which);
                *records.entry(song.record()).or_insert(0) += 1;
            }
            Told {
                coming: self.parts(),
                added,
                records,
            }
        };
        let told = self.told.get_or_init(tell);
        debug_assert_eq!(*told, tell());
        told
    }

    fn parts(&self) -> Vec<Coming> {
        let mut parts = Vec::new();
        let mut start = self.ahead();
        let list = start + self.added().len();
        let belong = |a: &Entry, b: &Entry| {
            a.is_added == b.is_added
                && (!a.is_added || (a.piece > 0 && a.piece == b.piece))
                && a.song.shares_record(&b.song)
        };
        for run in self.entries[start..].chunk_by(belong) {
            let songs = start..start + run.len();
            start = songs.end;
            let is_added = run[0].is_added;
            let goes_on = songs.start == list && self.current().is_none_or(|now| now.shares_record(&run[0].song));
            if !is_added && goes_on {
                parts.extend(songs.map(|i| Coming {
                    songs: i..i + 1,
                    is_added,
                    is_record: false,
                }));
            } else {
                parts.push(Coming {
                    songs,
                    is_added,
                    is_record: !is_added || run[0].piece > 0,
                });
            }
        }
        parts
    }

    /// Take songs out that are still to come: the places they had.
    pub fn remove(&mut self, songs: Range<usize>) -> Vec<usize> {
        if songs.start < self.ahead() || songs.end > self.entries.len() {
            return Vec::new();
        }
        self.change().drain(songs.clone());
        songs.collect()
    }

    /// Take these songs out wherever they are still to come, or only where they
    /// were added: the places they had.
    pub fn take_out(&mut self, songs: &[Arc<Song>], only_added: bool) -> Vec<usize> {
        let from = self.ahead();
        let places: HashMap<u32, usize> = self.entries.iter().map(|entry| entry.id).zip(0..).collect();
        let gone = self.extract(from, songs, |entry| entry.is_added || !only_added);
        gone.iter().map(|entry| places[&entry.id]).collect()
    }

    /// Let go of songs whose files are gone, wherever they are. The one that is
    /// on stays until another is.
    pub fn forget(&mut self, gone: &HashSet<&Path>) {
        let on = self.at.map(|at| self.entries[at].id);
        self.change()
            .retain(|entry| Some(entry.id) == on || !gone.contains(entry.song.path.as_path()));
        self.at = on.and_then(|id| self.place(id));
    }

    /// Take out the entries of these songs from a place on, where one may go.
    fn extract(&mut self, from: usize, songs: &[Arc<Song>], may_go: impl Fn(&Entry) -> bool) -> Vec<Entry> {
        let paths: HashSet<&Path> = songs.iter().map(|song| song.path.as_path()).collect();
        let goes = |entry: &mut Entry| may_go(entry) && paths.contains(entry.song.path.as_path());
        self.change().extract_if(from.., goes).collect()
    }

    /// Let a part of what comes next change places with the one before or after
    /// it. What gets ahead of an added song counts as added from then on.
    pub fn carry(&mut self, from: usize, step: Step) {
        let parts = self.coming();
        let here = parts.iter().position(|part| part.songs.contains(&from));
        let pair = here.and_then(|here| match step {
            Step::Next => Some((here, here.checked_add(1).filter(|i| *i < parts.len())?)),
            Step::Previous => Some((here.checked_sub(1)?, here)),
        });
        let Some((first, second)) = pair.map(|(a, b)| (parts[a].clone(), parts[b].clone())) else {
            return;
        };
        if first.is_added && !second.is_added {
            let piece = if second.is_record { self.number() } else { 0 };
            for entry in &mut self.change()[second.songs.clone()] {
                (entry.is_added, entry.piece) = (true, piece);
            }
        }
        self.change()[first.songs.start..second.songs.end].rotate_left(first.songs.len());
    }

    /// Go on from another place. What was added still comes next.
    pub fn jump(&mut self, to: usize) {
        let before = self.at.map_or(0, |at| self.entries[at].turn);
        let Some(entry) = self.change().get_mut(to) else {
            return;
        };
        if std::mem::take(&mut entry.is_added) {
            // It has no turn in the list but the one it was put in after.
            entry.turn = before;
        }
        let id = entry.id;
        let added = self.take_added();
        self.at = self.place(id);
        self.put_added(added, true);
        self.begin();
    }

    /// Where an entry is, as long as it is there.
    pub fn place(&self, id: u32) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    /// Whether it holds the same in the same order.
    pub fn is_like(&self, other: &Queue) -> bool {
        let tell = |entry: &Entry| (entry.id, entry.is_added, entry.piece);
        (self.at, self.shuffled) == (other.at, other.shuffled)
            && self.entries.iter().map(tell).eq(other.entries.iter().map(tell))
    }

    /// Go back to an earlier queue, exactly as it was.
    pub fn restore(&mut self, before: Queue) {
        *self = Queue {
            numbers: self.numbers,
            repeat: self.repeat,
            ..before
        };
    }

    /// Go back to an earlier queue, but stay with the song that is on now. What
    /// has been heard on the way to it does not come again, and all else still
    /// does. A song that was not in that queue only stays while it `plays`.
    pub fn restore_around(&mut self, before: Queue, plays: bool) {
        let now = std::mem::take(self);
        (self.numbers, self.repeat) = (now.numbers, now.repeat);
        let since = now.began.get(before.began.len()..).unwrap_or_default();
        let was_mixed = before.shuffled != now.shuffled;
        self.restore(before);
        let Some(on) = now.at.map(|at| &now.entries[at]) else {
            return;
        };
        let mut from = self.ahead();
        // A shuffle can bring up a song from behind that was never heard.
        let is_unheard = was_mixed && !self.began.contains(&on.id);
        if let Some(place) = self.place(on.id).filter(|place| *place < from && !is_unheard) {
            self.at = Some(place);
        } else {
            let turn = self.at.map_or(0, |at| self.entries[at].turn);
            let last = since.iter().position(|id| *id == on.id);
            let mut heard = Vec::new();
            for id in &since[..last.map_or(0, |last| last + 1)] {
                let mut entry = match self.place(*id) {
                    Some(place) if place >= from => self.change().remove(place),
                    Some(place) if was_mixed && !self.began.contains(id) => {
                        from -= 1;
                        self.change().remove(place)
                    }
                    None if *id == on.id && plays => on.clone(),
                    _ => continue,
                };
                if std::mem::take(&mut entry.is_added) {
                    entry.turn = turn;
                }
                heard.push(entry);
            }
            self.at = (from + heard.len()).checked_sub(1);
            self.change().splice(from..from, heard);
        }
        self.began = now.began;
        let added = self.take_added();
        self.put_added(added, true);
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

    /// Up to `count` places that follow the current song, wrapping around to
    /// the start when repeating all.
    pub fn ahead_places(&self, count: usize) -> Vec<usize> {
        let Some(at) = self.at else {
            return Vec::new();
        };
        let len = self.entries.len();
        if len == 0 || self.repeat == Repeat::One {
            return Vec::new();
        }
        let after = (at + 1)..len;
        let wrapped = (self.repeat == Repeat::All).then_some(0..at).into_iter().flatten();
        after.chain(wrapped).take(count).collect()
    }

    /// Mix all of the list that was not heard, or put it back in its order.
    pub fn toggle_shuffle(&mut self) {
        self.shuffled = !self.shuffled;
        let added = self.take_added();
        if self.shuffled {
            for (entry, turn) in self.entries.iter_mut().zip(1..) {
                entry.turn = turn;
            }
            // Where one began in the list says nothing about what was heard,
            // which stays behind the song that is on.
            if let Some(on) = self.at.and_then(|at| self.id(at)) {
                let heard: HashSet<u32> = self.began.iter().copied().collect();
                // With nothing left unheard, all of it comes round again.
                let is_left = self.entries.iter().any(|e| e.id != on && !heard.contains(&e.id));
                let was_heard = |entry: &Entry| is_left && entry.id != on && heard.contains(&entry.id);
                let entries = std::mem::take(self.change()).into_iter();
                let (mut past, rest): (Vec<_>, Vec<_>) = entries.partition(was_heard);
                self.at = Some(past.len());
                past.extend(rest.iter().filter(|entry| entry.id == on).cloned());
                past.extend(rest.into_iter().filter(|entry| entry.id != on));
                *self.change() = past;
            }
            self.mix();
        } else {
            let playing = self.at.map(|at| self.entries[at].id);
            self.entries.sort_by_key(|e| e.turn);
            self.at = playing.and_then(|id| self.place(id));
        }
        self.put_added(added, true);
    }

    fn mix(&mut self) {
        // Every RandomState has fresh keys, which makes its hash a random order.
        let random = RandomState::new();
        let from = self.ahead();
        self.entries[from..].sort_by_cached_key(|e| random.hash_one(e.id));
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
    fn a_saved_mixed_queue_keeps_only_the_local_entries_and_their_position() {
        let mut phone = song(3);
        Arc::make_mut(&mut phone).path = "mutty-phone://1/3".into();
        let mut q = Queue::default();
        q.replace([phone.clone(), song(1), phone, song(2)], 3);
        let kept = q.local().resumed(Vec::new());
        assert_eq!(order(&kept), [1, 2]);
        assert_eq!(kept.at(), Some(1));
        q.jump(2);
        assert_eq!(q.local().resumed(Vec::new()).at(), None);
        assert_eq!(order(&q), [3, 1, 3, 2]);
    }

    #[test]
    fn a_queued_song_learns_what_is_read_later() {
        let mut q = queue(3, 2);
        let renew = |q: &mut Queue, song: Arc<Song>| q.renew(&HashMap::from([(song.path.as_path(), &song)]));
        let named = |title: &str, secs| {
            Arc::new(Song {
                title: title.into(),
                secs,
                ..(*song(2)).clone()
            })
        };
        renew(&mut q, named("Lantern", 9.0));
        assert_eq!(q.current().unwrap().title, "Lantern");
    }

    #[test]
    fn a_song_that_is_gone_goes_from_everywhere_but_the_place_that_is_on() {
        let mut q = queue(5, 2);
        q.add([song(1)], false, false);
        let gone = [song(1), song(2)];
        q.forget(&gone.iter().map(|song| song.path.as_path()).collect());
        assert_eq!((order(&q), q.current().unwrap().no), (vec![0, 2, 3, 4], 2));
        q.jump(2);
        q.forget(&gone.iter().map(|song| song.path.as_path()).collect());
        assert_eq!((order(&q), q.current().unwrap().no), (vec![0, 3, 4], 3));
    }

    #[test]
    fn shuffle_mixes_all_that_was_not_heard_and_can_be_undone() {
        // Started near the end: almost all of the list stands before it.
        let mut q = queue(50, 47);
        q.jump(48);
        q.toggle_shuffle();
        let mixed = order(&q);
        assert_eq!((q.at(), q.len(), &mixed[..2]), (Some(1), 50, &[47, 48][..]));
        assert!(mixed[2..].iter().any(|no| *no < 47));
        q.toggle_shuffle();
        assert_eq!((q.at(), order(&q)), (Some(48), (0..50).collect()));
        // Back at the first of the two, the second does not come again.
        q.jump(47);
        q.toggle_shuffle();
        assert_eq!((q.at(), &order(&q)[..2]), (Some(1), &[48, 47][..]));
    }

    #[test]
    fn with_all_heard_shuffle_brings_it_all_round_again() {
        let mut q = queue(5, 0);
        (1..5).for_each(|to| q.jump(to));
        q.jump(0);
        q.toggle_shuffle();
        assert_eq!((q.at(), q.current().unwrap().no), (Some(0), 0));
    }

    #[test]
    fn an_undone_shuffle_leaves_what_was_not_heard_where_it_was() {
        let before = queue(10, 8);
        let mut q = before.clone();
        q.toggle_shuffle();
        let third = order(&q).iter().position(|no| *no == 3).unwrap();
        q.jump(third);
        q.restore_around(before, true);
        assert_eq!((order(&q), q.at()), (vec![0, 1, 2, 4, 5, 6, 7, 8, 3, 9], Some(8)));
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
            .iter()
            .map(|part| (part.songs.clone(), part.is_record, part.is_added))
            .collect();
        let list = [
            (1..2, false, false),
            (2..3, false, false),
            (3..5, true, false),
            (5..6, true, false),
        ];
        assert_eq!(parts, list);
        assert!(queue(1, 0).coming().is_empty());
        assert!(Queue::default().coming().is_empty());
    }

    #[test]
    fn songs_and_records_change_places() {
        let mut q = records();
        // The record goes ahead of the last song before it, and back.
        q.carry(3, Step::Previous);
        assert_eq!(order(&q), [1, 2, 4, 5, 3, 6]);
        q.carry(2, Step::Next);
        assert_eq!(order(&q), [1, 2, 3, 4, 5, 6]);
        q.carry(1, Step::Previous);
        q.carry(5, Step::Next);
        assert_eq!((order(&q), q.added().len()), (vec![1, 2, 3, 4, 5, 6], 0));
        q.remove(3..5);
        assert_eq!((order(&q), q.at()), (vec![1, 2, 3, 6], Some(0)));
        // The song that plays is not to come any more.
        q.remove(0..1);
        assert_eq!(q.len(), 4);
    }

    fn added(q: &Queue) -> Vec<u16> {
        q.added().map(|song| song.no).collect()
    }

    #[test]
    fn what_was_added_comes_next_whatever_else_changes() {
        let mut q = records();
        assert_eq!((q.add([song(7)], false, false), q.add([song(8)], false, false)), (1, 2));
        assert_eq!((q.add([song(9)], true, false), added(&q)), (1, vec![9, 7, 8]));
        assert_eq!(order(&q), [1, 9, 7, 8, 2, 3, 4, 5, 6]);
        // Another list, from its second song.
        q.replace((20..23).map(song), 1);
        assert_eq!((order(&q), q.at()), (vec![20, 21, 9, 7, 8, 22], Some(1)));
        q.toggle_shuffle();
        assert_eq!((added(&q), q.at()), (vec![9, 7, 8], Some(0)));
        q.toggle_shuffle();
        assert_eq!(order(&q), [20, 21, 9, 7, 8, 22]);
        // A jump past them and one to the last of them.
        q.jump(5);
        assert_eq!((order(&q), q.at()), (vec![20, 21, 22, 9, 7, 8], Some(2)));
        q.jump(5);
        assert_eq!((added(&q), q.current().unwrap().no), (vec![9, 7], 8));
        // What starts to play does not wait any longer.
        q.replace((6..9).map(song), 1);
        assert_eq!((order(&q), added(&q)), (vec![6, 7, 9, 8], vec![9]));
    }

    #[test]
    fn a_song_that_was_added_keeps_its_place_once_the_list_is_in_order_again() {
        let mut q = queue(20, 3);
        q.toggle_shuffle();
        q.add([song(90)], false, false);
        q.jump(1);
        q.toggle_shuffle();
        assert_eq!(order(&q)[..6], [0, 1, 2, 3, 90, 4]);
        assert_eq!(q.at(), Some(4));
    }

    #[test]
    fn a_record_that_was_added_stays_in_one_piece() {
        let mut q = records();
        q.add([on("d", 7), on("d", 8)], false, true);
        q.add([on("d", 9)], false, false);
        let parts = |q: &Queue| {
            q.coming()
                .iter()
                .map(|p| (p.songs.clone(), p.is_added))
                .collect::<Vec<_>>()
        };
        assert_eq!(parts(&q)[..3], [(1..3, true), (3..4, true), (4..5, false)]);
        // It may come behind the song that was added after it, and one from the
        // list gets ahead of both.
        q.carry(1, Step::Next);
        assert_eq!(order(&q)[..5], [1, 9, 7, 8, 2]);
        q.carry(4, Step::Previous);
        assert_eq!(
            (order(&q)[..5].to_vec(), added(&q)),
            (vec![1, 9, 2, 7, 8], vec![9, 2, 7, 8])
        );
        // A record of the list is brought to the front.
        let record = q.coming().iter().find(|part| q.song(part.songs.start).unwrap().no == 4);
        assert_eq!(q.bring(record.unwrap().clone(), true), 1);
        assert_eq!(
            (order(&q), parts(&q)[0].clone()),
            (vec![1, 4, 5, 9, 2, 7, 8, 3, 6], (1..3, true))
        );
        assert_eq!(q.take_out(&[on("a", 3), on("b", 4)], true), [1]);
        assert_eq!(q.take_out(&[on("a", 3), on("a", 1)], false), [6]);
        assert_eq!(order(&q), [1, 5, 9, 2, 7, 8, 6]);
        assert!(q.clear_coming() && !q.clear_coming());
        assert_eq!(order(&q), [1]);
    }

    #[test]
    fn a_queue_goes_back_to_what_it_was() {
        let mut q = records();
        let before = q.clone();
        q.add([song(7)], false, false);
        assert!(!q.is_like(&before));
        q.jump(3);
        q.restore(before.clone());
        assert!(q.is_like(&before));
        assert_eq!((order(&q), q.at()), (vec![1, 2, 3, 4, 5, 6], Some(0)));
    }

    /// Undo with the songs at these places played one after the other since.
    fn undone(
        before: &Queue,
        change: impl FnOnce(&mut Queue),
        heard: &[u16],
        plays: bool,
    ) -> (Vec<u16>, u16, Vec<u16>) {
        let mut q = before.clone();
        change(&mut q);
        for no in heard {
            let place = q.entries.iter().position(|entry| entry.song.no == *no);
            q.jump(place.unwrap());
        }
        q.restore_around(before.clone(), plays);
        (order(&q), q.current().unwrap().no, added(&q))
    }

    #[test]
    fn the_song_that_plays_goes_on_in_an_earlier_queue() {
        let list = records();
        let add = |q: &mut Queue| {
            q.add([song(7), song(8)], false, false);
        };
        // It was there before too.
        let was = undone(&list, add, &[7, 8, 2], true);
        assert_eq!(was, (vec![1, 2, 3, 4, 5, 6], 2, vec![]));
        // It is one that was added.
        let was = undone(&list, add, &[7, 8], true);
        assert_eq!(was, (vec![1, 8, 2, 3, 4, 5, 6], 8, vec![]));
        // The music has run out on it.
        let was = undone(&list, add, &[7, 8], false);
        assert_eq!(was, (vec![1, 2, 3, 4, 5, 6], 1, vec![]));
    }

    #[test]
    fn only_what_was_heard_does_not_come_again() {
        // Songs that were added earlier.
        let mut waiting = records();
        waiting.add([song(7), song(8), song(9)], false, false);
        let remove = |q: &mut Queue| drop(q.take_out(&[on("c", 6)], false));
        let was = undone(&waiting, remove, &[7], true);
        assert_eq!(was, (vec![1, 7, 8, 9, 2, 3, 4, 5, 6], 7, vec![8, 9]));
        let was = undone(&waiting, remove, &[7, 8, 9, 2], true);
        assert_eq!(was, (vec![1, 7, 8, 9, 2, 3, 4, 5, 6], 2, vec![]));
        // The last of the list was moved ahead and heard: the others still come.
        let list = queue(6, 0);
        let last = |q: &mut Queue| {
            q.gather(&[song(5)], true);
        };
        let was = undone(&list, last, &[5], true);
        assert_eq!(was, (vec![0, 5, 1, 2, 3, 4], 5, vec![]));
        let was = undone(&list, last, &[5, 1], true);
        assert_eq!(was, (vec![0, 5, 1, 2, 3, 4], 1, vec![]));
        // Gone back to where the change was made, nothing has been heard.
        let was = undone(&list, last, &[5, 0], true);
        assert_eq!(was, (vec![0, 1, 2, 3, 4, 5], 0, vec![]));
    }

    #[test]
    fn whatever_is_done_no_song_is_lost_or_doubled() {
        let mut seed = 5u64;
        let mut roll = |sides: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % sides
        };
        for _ in 0..300 {
            let mut q = records();
            let mut undo: Vec<Queue> = Vec::new();
            for step in 0..40 {
                let before = q.clone();
                let coming = q.coming().to_vec();
                match (roll(8), coming.len()) {
                    (0, _) => drop(q.add([song(10 + step)], roll(2) == 0, false)),
                    (1, _) => q.jump(roll(q.len())),
                    (2, 1..) => q.carry(coming[roll(coming.len())].songs.start, Step::Previous),
                    (3, 1..) => drop(q.bring(coming[roll(coming.len())].clone(), roll(2) == 0)),
                    (4, 1..) => drop(q.remove(coming[roll(coming.len())].songs.clone())),
                    (5, _) => drop(q.gather(&[on("a", 2), on("b", 5), on("b", 4)], roll(2) == 0)),
                    (6, _) => q.toggle_shuffle(),
                    _ => {
                        if let Some(before) = undo.pop() {
                            let on = q.at.and_then(|at| q.id(at));
                            q.restore_around(before, true);
                            assert_eq!(q.at.and_then(|at| q.id(at)), on);
                        }
                        continue;
                    }
                }
                // A jump is not a change that is taken back.
                let on = |q: &Queue| q.at.and_then(|at| q.id(at));
                if on(&q) == on(&before) && !q.is_like(&before) {
                    undo.push(before);
                }
                let ids: HashSet<u32> = q.entries.iter().map(|entry| entry.id).collect();
                assert_eq!(ids.len(), q.len());
                let waiting = q.entries.iter().filter(|entry| entry.is_added).count();
                assert_eq!(waiting, q.added().len(), "added songs that do not come next");
            }
        }
    }

    #[test]
    fn marked_songs_of_the_queue_move_among_the_added_ones() {
        let mut q = records();
        q.add([song(7)], false, false);
        assert_eq!(q.gather(&[on("b", 4), on("a", 3), song(9)], false), 2);
        assert_eq!((order(&q), added(&q)), (vec![1, 7, 4, 3, 9, 2, 5, 6], vec![7, 4, 3, 9]));
        assert_eq!(q.gather(&[on("a", 3)], true), 1);
        assert_eq!(added(&q), [3, 7, 4, 9]);
        // A record that goes as a whole stays one, and one that does not falls apart.
        let mut whole = records();
        whole.gather(&[on("b", 4), on("b", 5), on("a", 3)], true);
        let parts = |q: &Queue| q.coming().iter().map(|part| part.songs.len()).collect::<Vec<_>>();
        assert_eq!(
            (order(&whole), parts(&whole)),
            (vec![1, 4, 5, 3, 2, 6], vec![2, 1, 1, 1])
        );
        let before = whole.clone();
        whole.gather(&[on("b", 4), on("b", 5)], true);
        assert!(whole.is_like(&before));
        whole.gather(&[on("b", 5)], true);
        assert_eq!(
            (order(&whole), parts(&whole)[..2].to_vec()),
            (vec![1, 5, 4, 3, 2, 6], vec![1, 1])
        );
        let which = |no: u16| q.which_added(&song(no).path);
        assert_eq!([which(3), which(4), which(5)], [Some(1), Some(3), None]);
        assert_eq!(q.added_on(&on("a", 1).record()), 1);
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
        q.add([song(1), song(2)], false, false);
        assert_eq!(
            (q.at(), q.beside(Step::Next), q.beside(Step::Previous)),
            (None, Some(0), None)
        );
    }

    #[test]
    fn what_follows_depends_on_repeat() {
        let mut q = queue(2, 1);
        assert_eq!(q.upcoming(), None);
        assert_eq!(q.ahead_places(3), Vec::<usize>::new());
        q.repeat = Repeat::All;
        assert_eq!(q.upcoming(), Some(0));
        assert_eq!(q.ahead_places(3), vec![0]);
        q.repeat = Repeat::One;
        assert_eq!((q.upcoming(), q.beside(Step::Next)), (Some(1), Some(0)));
        assert_eq!(q.ahead_places(3), Vec::<usize>::new());

        let mut q = queue(5, 3);
        assert_eq!(q.ahead_places(3), vec![4]);
        q.repeat = Repeat::All;
        assert_eq!(q.ahead_places(3), vec![4, 0, 1]);
    }
}
