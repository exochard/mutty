//! Finding a way through the songs: a place they come from, its records one
//! after the other, and a search through all of them.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::command::{Scope, Step};
use crate::library::{Library, Listed, Song, raw_path};
use crate::listening::{Collection, Listening};
use crate::playlist::Playlist;
use crate::text::{clean, fold};

/// A row of a list by how many there are; negative steps go up.
pub fn step(at: usize, by: i32, len: usize) -> usize {
    at.saturating_add_signed(by as isize).min(len.saturating_sub(1))
}

/// Somewhere songs come from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Place {
    Everywhere,
    Folder(#[serde(with = "raw_path")] PathBuf),
    Playlist(#[serde(with = "raw_path")] PathBuf),
    Phone,
    Collection(Collection),
}

impl Place {
    pub fn holds(&self, song: &Song) -> bool {
        match self {
            Place::Everywhere => true,
            Place::Phone => song.on_phone(),
            Place::Folder(folder) => song.path.starts_with(folder),
            Place::Playlist(_) | Place::Collection(_) => false,
        }
    }

    pub fn is_playlist(&self) -> bool {
        matches!(self, Place::Playlist(_))
    }

    pub fn saved(&self) -> &Path {
        match self {
            Self::Folder(path) | Self::Playlist(path) => path,
            // Folder and playlist paths are absolute.
            Self::Collection(kind) => Path::new(kind.label()),
            Self::Everywhere | Self::Phone => Path::new(""),
        }
    }

    /// Its name, with this many of the folders above it.
    fn label(&self, above: usize, playlists: &HashMap<PathBuf, Playlist>) -> String {
        match self {
            Place::Everywhere => "All songs".into(),
            Place::Phone => "Phone music".into(),
            Place::Collection(kind) => kind.label().into(),
            Place::Folder(folder) => {
                let parts: Vec<_> = folder.iter().collect();
                let from = parts.len().saturating_sub(above + 1);
                clean(&parts[from..].iter().collect::<PathBuf>().to_string_lossy())
            }
            Place::Playlist(path) => {
                let name = playlists
                    .get(path)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| clean(&path.file_stem().unwrap_or_default().to_string_lossy()));
                if above == 0 {
                    name
                } else {
                    let parent = path
                        .parent()
                        .and_then(Path::file_name)
                        .map(|n| clean(&n.to_string_lossy()))
                        .unwrap_or_default();
                    if parent.is_empty() {
                        name
                    } else {
                        format!("{parent}/{name}")
                    }
                }
            }
        }
    }
}

/// A row of the place list.
#[derive(Debug)]
pub struct PlaceRow {
    pub place: Place,
    pub label: String,
    pub songs: usize,
}

fn place_rows(places: Vec<Place>, playlists: &HashMap<PathBuf, Playlist>) -> Vec<PlaceRow> {
    let mut counts = HashMap::new();
    let key = |p: &Place| (p.is_playlist(), fold(&p.label(0, playlists)));
    for place in &places {
        *counts.entry(key(place)).or_insert(0) += 1;
    }
    // Two folders or playlists of one name are told apart by the folder they are in.
    let labels: Vec<String> = places
        .iter()
        .map(|p| p.label(usize::from(counts[&key(p)] > 1), playlists))
        .collect();
    let row = |(place, label)| PlaceRow { place, label, songs: 0 };
    places.into_iter().zip(labels).map(row).collect()
}

/// What is being looked for, and the songs that have it.
#[derive(Default)]
pub struct Search {
    text: String,
    /// Songs of the open place, counted from its first. Those in front stand
    /// for an artist each, by their first song there.
    pub found: Vec<usize>,
    /// How many records and songs each of those artists has there.
    pub artists: Vec<(usize, usize)>,
    pub at: usize,
}

impl Search {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Word by word and folded.
    pub fn words(&self) -> Vec<String> {
        self.text.split_whitespace().map(fold).collect()
    }

    /// The song under the cursor.
    pub fn hit(&self) -> Option<usize> {
        self.found.get(self.at).copied()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scroll {
    pub top: i32,
    pub open: Option<usize>,
    pub height: u16,
    /// The first song that shows of an open record with more than stand beside
    /// its sleeve.
    #[serde(skip)]
    pub list: usize,
    /// The record that was open before, and the same of it: it stays as it was left.
    #[serde(skip)]
    pub left: Option<(usize, usize)>,
    /// When set, touch scrolling moves `top` directly without cursor clamping.
    #[serde(skip)]
    pub free: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Bookmark {
    #[serde(with = "raw_path")]
    song: PathBuf,
    row: usize,
    scroll: Scroll,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Browsing {
    /// Also distinguishes repeated entries in a playlist.
    row: usize,
    pub scroll: Scroll,
    others: Arc<HashMap<Place, Bookmark>>,
}

#[derive(Default)]
pub struct Browser {
    library: Library,
    by_path: HashMap<PathBuf, usize>,
    pub listening: Listening,
    playlists: HashMap<PathBuf, Playlist>,
    places: Vec<PlaceRow>,
    open: usize,
    /// Library places of the songs in the open place, in order.
    shown: Vec<usize>,
    /// Stretches of `shown`, one per record. There is none without a song.
    records: Vec<Range<usize>>,
    pub browsing: Browsing,
    /// The song the cursor goes to as soon as it has been read.
    awaited: Option<Bookmark>,
    pub search: Option<Search>,
}

impl Browser {
    /// The places to choose from, opened on one of them.
    pub fn new(places: Vec<Place>, open: &Place) -> Self {
        let playlists = HashMap::new();
        Browser {
            open: places.iter().position(|p| p == open).unwrap_or(0),
            places: place_rows(places, &playlists),
            playlists,
            ..Browser::default()
        }
    }

    /// Replace known playlist definitions.
    pub fn set_playlists(&mut self, playlists: impl IntoIterator<Item = Playlist>) {
        self.playlists = playlists.into_iter().map(|p| (p.path.clone(), p)).collect();
    }

    /// The open playlist, when the open place is a playlist.
    pub fn open_playlist(&self) -> Option<&Playlist> {
        match &self.places.get(self.open)?.place {
            Place::Playlist(path) => self.playlists.get(path),
            _ => None,
        }
    }

    pub fn playlist_named(&self, name: &str) -> Option<&Playlist> {
        let want = fold(name);
        let mut matches = self.places.iter().filter_map(|row| match &row.place {
            Place::Playlist(path) if fold(&row.label) == want => self.playlists.get(path),
            _ => None,
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    /// Invisible files still occupy a slot in the M3U. Count occurrences,
    /// since the same file can appear at several different positions.
    pub fn playlist_slot(&self, row: usize) -> Option<usize> {
        self.open_playlist()?
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, path)| self.by_path.contains_key(*path))
            .nth(row)
            .map(|(slot, _)| slot)
    }

    pub fn collection(&self) -> Option<Collection> {
        match self.places.get(self.open)?.place {
            Place::Collection(kind) => Some(kind),
            _ => None,
        }
    }

    pub fn list_name(&self) -> Option<&str> {
        self.collection()
            .map(Collection::label)
            .or_else(|| self.open_playlist().map(|pl| pl.name.as_str()))
    }

    pub fn refresh_collections(&mut self) {
        for row in &mut self.places {
            if let Place::Collection(kind) = row.place {
                row.songs = self.listening.rows(kind, &self.by_path).len();
            }
        }
        if self.collection().is_some() {
            self.list(&self.kept());
        }
    }

    /// Choose from other places, and stay in the open one if it is still there.
    /// A single folder was all there is, and all there is stays open when a
    /// second folder joins it.
    pub fn set_places(&mut self, places: Vec<Place>) {
        let kept = self.kept();
        let folder_count = self
            .places
            .iter()
            .filter(|r| matches!(r.place, Place::Folder(_)))
            .count();
        let open = self.places.get(self.open).map(|row| row.place.clone());
        let all = (folder_count == 1
            && matches!(open, Some(Place::Folder(_)))
            && places.iter().filter(|p| matches!(p, Place::Folder(_))).count() > 1)
            .then_some(Place::Everywhere);
        let mut wanted = all.into_iter().chain(open);
        let at = wanted.find_map(|place| places.iter().position(|p| *p == place));
        self.open = at.unwrap_or(0);
        self.places = place_rows(places, &self.playlists);
        self.count_places();
        self.list(&kept);
    }

    pub fn places(&self) -> &[PlaceRow] {
        &self.places
    }

    /// Which of the places is open.
    pub fn open_place(&self) -> usize {
        self.open
    }

    /// The folders that the open place stands for.
    pub fn open_folders(&self) -> impl Iterator<Item = &Path> {
        let open = self.places.get(self.open).map(|row| &row.place);
        self.places.iter().filter_map(move |row| match &row.place {
            Place::Folder(folder)
                if open == Some(&Place::Everywhere)
                    || open == Some(&row.place)
                    || matches!(open, Some(Place::Collection(_)))
                    || open.is_some_and(Place::is_playlist) =>
            {
                Some(folder.as_path())
            }
            _ => None,
        })
    }

    /// Show another library and keep the cursors on their songs, or on what came
    /// after one that is gone.
    pub fn set_library(&mut self, library: Library) {
        let there: HashSet<&Path> = library.0.iter().map(|l| l.song.path.as_path()).collect();
        let is_there = |song: &&Arc<Song>| there.contains(song.path.as_path());
        let near = (self.browsing.row..self.shown.len()).chain((0..self.browsing.row).rev());
        let near = near.filter_map(|at| self.song(at)).find(is_there);
        let kept = [near.map(|song| song.path.clone()), self.kept()[1].take()];
        self.library = library;
        self.by_path = self
            .library
            .0
            .iter()
            .enumerate()
            .map(|(i, l)| (l.song.path.clone(), i))
            .collect();
        self.count_places();
        self.list(&kept);
    }

    fn count_places(&mut self) {
        for row in &mut self.places {
            row.songs = match &row.place {
                Place::Collection(kind) => self.listening.rows(*kind, &self.by_path).len(),
                Place::Playlist(path) => self.playlists.get(path).map_or(0, |pl| {
                    pl.tracks
                        .iter()
                        .filter(|t| self.by_path.contains_key(t.as_path()))
                        .count()
                }),
                other => self.library.0.iter().filter(|l| other.holds(&l.song)).count(),
            };
        }
    }

    /// A first visit follows the current song if present. A return visit
    /// restores this place's own row and the part of the list around it.
    pub fn go_to_place(&mut self, place: usize) {
        let place = place.min(self.places.len().saturating_sub(1));
        if self.open == place {
            return;
        }
        let kept = self.kept();
        if let (Some(row), Some(song)) = (
            self.places.get(self.open),
            self.cursor().filter(|p| p.is_absolute()).map(Path::to_owned),
        ) {
            let bookmark = self.awaited.take().unwrap_or_else(|| Bookmark {
                song,
                row: self.at(),
                scroll: self.browsing.scroll,
            });
            Arc::make_mut(&mut self.browsing.others).insert(row.place.clone(), bookmark);
        }
        self.open = place;
        self.browsing.scroll = Scroll::default();
        self.awaited = self.take_bookmark();
        self.list(&kept);
    }

    fn take_bookmark(&mut self) -> Option<Bookmark> {
        let target = &self.places.get(self.open)?.place;
        Arc::make_mut(&mut self.browsing.others).remove(target)
    }

    /// A playlist may be discovered after the first batch of songs.
    pub fn resume(&mut self, browsing: Browsing, song: PathBuf, pending: Option<&Path>) {
        self.browsing.others = browsing.others;
        if !song.as_os_str().is_empty() {
            let bookmark = Bookmark {
                song,
                row: browsing.row,
                scroll: browsing.scroll,
            };
            if let Some(path) = pending {
                Arc::make_mut(&mut self.browsing.others).insert(Place::Playlist(path.to_owned()), bookmark);
                // The folder on screen until then still has its own cursor.
                self.awaited = self.take_bookmark();
            } else {
                self.awaited = Some(bookmark);
            }
        } else {
            self.awaited = self.take_bookmark();
        }
    }

    pub fn positions(&self) -> Browsing {
        let mut positions = self.browsing.clone();
        if let Some(bookmark) = &self.awaited {
            positions.row = bookmark.row;
            positions.scroll = bookmark.scroll;
        }
        positions
    }

    /// The song that the cursor of the records is on, or will be.
    pub fn cursor(&self) -> Option<&Path> {
        let here = || Some(self.song(self.browsing.row)?.path.as_path());
        self.awaited.as_ref().map(|b| b.song.as_path()).or_else(here)
    }

    /// The songs that the two cursors are on: that of the records and that of
    /// the search.
    fn kept(&self) -> [Option<PathBuf>; 2] {
        let found = self.search.as_ref().and_then(Search::hit);
        [Some(self.browsing.row), found].map(|at| Some(self.song(at?)?.path.clone()))
    }

    fn list(&mut self, [kept, found]: &[Option<PathBuf>; 2]) {
        let everywhere = &Place::Everywhere;
        let place = self.places.get(self.open).map_or(everywhere, |row| &row.place);
        let ordered = match place {
            Place::Playlist(path) => Some(
                self.playlists
                    .get(path)
                    .into_iter()
                    .flat_map(|pl| &pl.tracks)
                    .filter_map(|track| self.by_path.get(track).copied())
                    .collect(),
            ),
            Place::Collection(kind) => Some(self.listening.rows(*kind, &self.by_path)),
            _ => None,
        };
        self.shown = ordered.unwrap_or_else(|| {
            let all = 0..self.library.0.len();
            all.filter(|&i| place.holds(&self.library.0[i].song)).collect()
        });
        let mut start = 0;
        let alike = |a: &usize, b: &usize| self.library.0[*a].same_record(&self.library.0[*b]);
        let stretch = |songs: &[usize]| {
            start += songs.len();
            start - songs.len()..start
        };
        self.records = self.shown.chunk_by(alike).map(stretch).collect();
        let place_of = |song: &PathBuf, row: usize| {
            if self.song(row).is_some_and(|s| s.path == *song) {
                Some(row)
            } else {
                self.place_of(song)
            }
        };
        let awaited = self.awaited.as_ref().and_then(|b| place_of(&b.song, b.row));
        self.browsing.row = awaited
            .or_else(|| kept.as_ref().and_then(|song| place_of(song, self.at())))
            .unwrap_or(0);
        if let Some(bookmark) = self.awaited.take_if(|_| awaited.is_some()) {
            self.browsing.scroll = bookmark.scroll;
        }
        if let Some(before) = self.search.take() {
            let mut search = self.search_for(&before.text);
            let is_kept = |at: &usize| self.song(*at).map(|song| &song.path) == found.as_ref();
            let there = || before.at.min(search.found.len().saturating_sub(1));
            // An artist stays one even when another song stands for it now, and
            // a song does not turn into its artist.
            let artists = search.artists.len();
            let kept = if before.at < before.artists.len() {
                let owner = |at: usize| self.library.0[self.shown[at]].owner();
                let theirs = found.as_ref().and_then(|song| self.place_of(song)).map(owner);
                search.found[..artists].iter().position(|&at| Some(owner(at)) == theirs)
            } else {
                let songs = search.found[artists..].iter().position(is_kept);
                songs.map(|at| artists + at)
            };
            search.at = kept.unwrap_or_else(there);
            self.search = Some(search);
        }
    }

    /// Whether there is no song in any place.
    pub fn is_empty(&self) -> bool {
        self.library.0.is_empty()
    }

    /// The songs of the open place, record by record.
    pub fn songs(&self) -> impl ExactSizeIterator<Item = &Arc<Song>> + Clone {
        self.shown.iter().map(|&i| &self.library.0[i].song)
    }

    pub fn song(&self, at: usize) -> Option<&Arc<Song>> {
        Some(&self.library.0[*self.shown.get(at)?].song)
    }

    pub fn records(&self) -> &[Range<usize>] {
        &self.records
    }

    /// Which record the cursor is on.
    pub fn open_record(&self) -> usize {
        self.record_of(self.browsing.row)
    }

    pub fn record_of(&self, song: usize) -> usize {
        self.records.partition_point(|songs| songs.end <= song)
    }

    /// The songs of the record under the cursor.
    pub fn open_songs(&self) -> Range<usize> {
        self.records.get(self.open_record()).cloned().unwrap_or(0..0)
    }

    pub fn at(&self) -> usize {
        self.browsing.row
    }

    pub fn go_to(&mut self, song: usize) {
        self.awaited = None;
        self.browsing.row = song.min(self.shown.len().saturating_sub(1));
    }

    pub fn selected(&self) -> Option<&Arc<Song>> {
        self.song(self.browsing.row)
    }

    pub fn starts_artist(&self, row: usize) -> bool {
        row == 0 || !self.library.0[self.shown[row]].same_owner(&self.library.0[self.shown[row - 1]])
    }

    /// Whether the cursor of a search is on an artist.
    pub fn is_on_artist(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.at < search.artists.len())
    }

    pub fn artists(&self) -> usize {
        let owners = self
            .records
            .iter()
            .map(|songs| self.library.0[self.shown[songs.start]].owner());
        owners.collect::<HashSet<_>>().len()
    }

    /// Also works in a playlist, where adjacent songs may belong to different
    /// albums even though the view has only one heading.
    pub fn jump(&mut self, step: Step, artist: bool) {
        let at = self.at();
        let same = |a: usize, b: usize| {
            let song = &self.library.0[self.shown[a]];
            let other = &self.library.0[self.shown[b]];
            if artist {
                song.same_owner(other)
            } else {
                song.same_record(other)
            }
        };
        let first = |at: usize| (0..at).rev().find(|&i| !same(i, at)).map_or(0, |i| i + 1);
        let to = match step {
            Step::Next => (at + 1..self.shown.len()).find(|&i| !same(i, at)),
            Step::Previous => first(at).checked_sub(1).map(first),
        };
        if let Some(to) = to {
            self.go_to(to);
        }
    }

    fn place_of(&self, path: &Path) -> Option<usize> {
        self.songs().position(|song| song.path == path)
    }

    /// Whether the song is in the open place, with the cursor on it then.
    fn go_to_song(&mut self, path: &Path) -> bool {
        let at = self.place_of(path);
        if let Some(at) = at {
            self.go_to(at);
        }
        at.is_some()
    }

    /// Put the cursor on a song, in the open place or else in the first that
    /// has it.
    pub fn locate(&mut self, song: &Song) {
        if !self.go_to_song(&song.path)
            && let Some(place) = self.places.iter().position(|row| row.place.holds(song))
        {
            self.go_to_place(place);
            self.go_to_song(&song.path);
        }
    }

    /// The songs of the open place that are like this one, or all there are where
    /// it is not from there.
    pub fn alike(&self, song: &Arc<Song>, scope: Scope) -> Vec<Arc<Song>> {
        let one = Listed::new(song.clone());
        let is_like = |other: &&Listed| match scope {
            Scope::Chosen => other.song.path == song.path,
            Scope::Album => one.same_record(other),
            Scope::Artist => one.same_owner(other),
        };
        let songs = |listed: &mut dyn Iterator<Item = &Listed>| -> Vec<Arc<Song>> {
            listed.filter(is_like).map(|other| other.song.clone()).collect()
        };
        let here = songs(&mut self.shown.iter().map(|&i| &self.library.0[i]));
        match here.iter().any(|other| other.path == song.path) {
            true => here,
            false => songs(&mut self.library.0.iter()),
        }
    }

    /// Whether there are more songs of its record, also where the open place shows
    /// none of them.
    pub fn has_others(&self, song: &Arc<Song>) -> bool {
        let one = Listed::new(song.clone());
        let mut all = self.library.0.iter();
        all.any(|other| other.song.path != song.path && one.same_record(other))
    }

    /// Search the open place.
    pub fn look_for(&mut self, text: &str) {
        if let Some(search) = &mut self.search
            && !search.text.trim().is_empty()
            && text.starts_with(&search.text)
        {
            search.text = text.to_owned();
            let words = search.words();
            // An artist can be written in two ways, so they are looked up
            // again. Songs only ever drop out.
            let mut songs = search.found.split_off(search.artists.len());
            songs.retain(|&i| self.library.0[self.shown[i]].matches(&words));
            (search.found, search.artists) = artists_in(&self.library, &self.shown, &words);
            search.found.append(&mut songs);
            search.at = 0;
            return;
        }
        self.search = Some(self.search_for(text));
    }

    fn search_for(&self, text: &str) -> Search {
        let mut search = Search {
            text: text.to_string(),
            ..Search::default()
        };
        let words = search.words();
        if !words.is_empty() {
            let all = 0..self.shown.len();
            (search.found, search.artists) = artists_in(&self.library, &self.shown, &words);
            let has = |&i: &usize| self.library.0[self.shown[i]].matches(&words);
            search.found.extend(all.filter(has));
        }
        search
    }
}

/// The first song of each artist whose name has these words, and how much each
/// has.
fn artists_in(library: &Library, shown: &[usize], words: &[String]) -> (Vec<usize>, Vec<(usize, usize)>) {
    // In a playlist an artist and a record can come up more than once.
    let mut all: HashMap<&str, (Option<usize>, HashSet<&str>, usize)> = HashMap::new();
    for (i, &at) in shown.iter().enumerate() {
        let song = &library.0[at];
        let (first, records, songs) = all.entry(song.owner()).or_default();
        if first.is_none() && song.is_by(words) {
            *first = Some(i);
        }
        records.insert(song.record());
        *songs += 1;
    }
    let found = all.into_values();
    let found = found.filter_map(|(first, records, songs)| Some((first?, (records.len(), songs))));
    let mut found: Vec<_> = found.collect();
    found.sort_unstable();
    found.into_iter().unzip()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::by_place;

    #[test]
    fn a_second_folder_opens_both() {
        let [a, b] = ["/a", "/b"].map(|f| Place::Folder(f.into()));
        let mut browser = Browser::new(vec![a.clone()], &a);
        browser.set_places(vec![Place::Everywhere, a.clone(), b.clone()]);
        assert_eq!(browser.open_place(), 0);
        browser.go_to_place(2);
        browser.set_places(vec![Place::Everywhere, b.clone()]);
        assert_eq!(browser.open_place(), 1);
        browser.set_places(vec![a]);
        assert_eq!(browser.open_place(), 0);
    }

    fn browser(songs: &[(&str, &str, &str)]) -> Browser {
        let song = |(i, (folder, artist, album)): (usize, &(&str, &str, &str))| {
            Arc::new(Song {
                title: format!("t{i}"),
                artist: artist.to_string(),
                album_artist: artist.to_string(),
                album: album.to_string(),
                no: i as u16,
                ..by_place(Path::new(&format!("/{folder}/{i}.mp3")), Path::new("/"))
            })
        };
        let places = vec![Place::Everywhere, Place::Folder("/a".into())];
        let mut browser = Browser::new(places, &Place::Everywhere);
        browser.set_library(Library::new(songs.iter().enumerate().map(song)));
        browser
    }

    #[test]
    fn narrowing_a_large_search_and_going_back() {
        let mut b = browser(&vec![("a", "artist", "record"); 25_000]);
        for text in ["t", "t2", "t24", "t249", "t2499", "t24999"] {
            b.look_for(text);
        }
        assert_eq!(b.search.as_ref().unwrap().found, [24999]);
        b.look_for("t24");
        assert_eq!(b.search.as_ref().unwrap().found.len(), 1111);
    }

    #[test]
    fn records_follow_each_other() {
        let mut b = browser(&[
            ("a", "x", "one"),
            ("a", "x", "one"),
            ("a", "x", "two"),
            ("b", "y", "three"),
        ]);
        assert_eq!(b.records(), [0..2, 2..3, 3..4]);
        b.jump(Step::Next, true);
        assert_eq!(b.at(), 3);
        b.jump(Step::Previous, false);
        assert_eq!(b.at(), 2);
        b.jump(Step::Previous, false);
        assert_eq!(b.at(), 0);
        b.go_to(2);
        assert_eq!((b.open_record(), b.open_songs()), (1, 2..3));
        // A song that is there too stays under the cursor.
        b.go_to_place(1);
        assert_eq!((b.records().len(), b.selected().unwrap().title.as_str()), (2, "t2"));
        // One that is not opens the place that has it.
        let elsewhere = b.library.0[3].song.clone();
        b.locate(&elsewhere);
        assert_eq!((b.open_place(), b.at()), (0, 3));
        b.go_to(99);
        assert_eq!(b.at(), 3);
    }

    #[test]
    fn folders_of_one_name_show_where_they_are() {
        let folder = |p: &str| Place::Folder(p.into());
        let rows = place_rows(
            vec![
                Place::Everywhere,
                folder("/home/me/Music"),
                folder("/usb/music"),
                folder("/usb/live"),
            ],
            &HashMap::new(),
        );
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["All songs", "me/Music", "usb/music", "live"]);
    }

    #[test]
    fn playlists_keep_track_order_and_skip_missing_files() {
        let mut b = browser(&[("a", "x", "one"), ("a", "y", "two"), ("a", "z", "three")]);
        let pl = crate::playlist::parse_text(
            Path::new("/a/Playlists/Mix.m3u8"),
            "#PLAYLIST:Late Mix\n/a/2.mp3\n/a/missing.mp3\n/a/0.mp3\n/a/2.mp3\n",
        );
        b.set_playlists([pl.clone()]);
        b.set_places(vec![
            Place::Everywhere,
            Place::Folder("/a".into()),
            Place::Playlist(pl.path.clone()),
        ]);
        assert_eq!(b.places()[2].label, "Late Mix");
        assert_eq!(b.places()[2].songs, 3);
        b.go_to_place(2);
        let titles: Vec<&str> = b.songs().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["t2", "t0", "t2"]);
        assert_eq!(b.playlist_slot(2), Some(3));
        assert_eq!(b.records(), [0..1, 1..2, 2..3]);
        assert_eq!(b.open_playlist().map(|p| p.name.as_str()), Some("Late Mix"));
        b.go_to(2);
        b.go_to_place(0);
        b.go_to(1);
        b.go_to_place(2);
        assert_eq!(b.at(), 2, "return to the second occurrence of the track");
        b.go_to_place(0);
        assert_eq!(b.at(), 1);
    }

    #[test]
    fn a_new_library_keeps_the_cursor_on_its_song() {
        let mut b = browser(&[("a", "m", "one"), ("a", "n", "two")]);
        b.go_to(1);
        let mut more: Vec<_> = b.library.0.iter().map(|l| l.song.clone()).collect();
        more.push(Arc::new(Song {
            artist: "a".into(),
            album_artist: "a".into(),
            path: "/a/9.mp3".into(),
            ..(*more[0]).clone()
        }));
        // So does that of a search.
        b.look_for("t");
        b.search.as_mut().unwrap().at = 1;
        b.set_library(Library::new(more));
        assert_eq!((b.selected().unwrap().title.as_str(), b.at()), ("t1", 2));
        let search = b.search.as_ref().unwrap();
        assert_eq!((search.found.len(), search.hit()), (3, Some(2)));
    }

    #[test]
    fn a_song_that_goes_leaves_the_cursor_to_the_next() {
        let mut b = browser(&[
            ("a", "m", "one"),
            ("a", "m", "one"),
            ("a", "n", "two"),
            ("a", "o", "six"),
        ]);
        let go = |b: &mut Browser, title: &str| {
            let left = b.library.0.iter().filter(|l| l.song.title != title);
            b.set_library(Library::new(left.map(|l| l.song.clone()).collect::<Vec<_>>()));
            b.selected().map(|song| song.title.clone())
        };
        b.go_to(1);
        b.look_for("t");
        b.search.as_mut().unwrap().at = 1;
        assert_eq!(go(&mut b, "t1").as_deref(), Some("t2"));
        assert_eq!(b.search.as_ref().unwrap().at, 1);
        b.go_to(2);
        assert_eq!(go(&mut b, "t3").as_deref(), Some("t2"));
        assert_eq!((go(&mut b, "t2").as_deref(), go(&mut b, "t0")), (Some("t0"), None));
    }

    #[test]
    fn a_search_finds_songs_and_leaves_the_records_alone() {
        let mut b = browser(&[("a", "x", "one"), ("a", "x", "two"), ("b", "y", "three")]);
        b.look_for("t");
        assert_eq!(b.search.as_ref().unwrap().found, [0, 1, 2]);
        b.look_for("x two");
        let search = b.search.as_ref().unwrap();
        assert_eq!((search.found.as_slice(), search.hit()), ([1].as_slice(), Some(1)));
        // The folder it is in is searched, and no other.
        b.look_for("three");
        b.go_to_place(1);
        assert_eq!(b.search.as_ref().unwrap().hit(), None);
        // Nothing to look for is nothing found.
        b.look_for(" ");
        assert!(b.search.as_ref().unwrap().found.is_empty() && b.songs().len() == 2);
    }

    #[test]
    fn a_search_finds_artists_before_songs() {
        let mut b = browser(&[
            ("a", "Antique", "one"),
            ("a", "The Queen", "two"),
            ("a", "The Queen", "three"),
            ("a", "Queens of Noise", "four"),
        ]);
        let found = |b: &Browser| {
            let search = b.search.as_ref().unwrap();
            (search.artists.len(), search.found.clone())
        };
        // Only a name that has a word beginning so, each once.
        b.look_for("que");
        assert_eq!(found(&b), (2, vec![1, 3, 0, 1, 2, 3]));
        assert_eq!(b.search.as_ref().unwrap().artists, [(2, 2), (1, 1)]);
        b.look_for("queens");
        assert_eq!(found(&b), (1, vec![3, 3]));
        b.look_for("the queen");
        assert_eq!(found(&b), (1, vec![1, 1, 2]));
        assert_eq!(b.artists(), 3);
    }

    #[test]
    fn nothing_there_is_not_a_crash() {
        let mut b = browser(&[]);
        b.go_to(3);
        assert_eq!((b.at(), b.open_record(), b.open_songs()), (0, 0, 0..0));
        assert!(b.selected().is_none());
        assert_eq!((step(0, -1, 0), step(3, 9, 5), step(3, i32::MIN, 5)), (0, 4, 0));
    }
}
