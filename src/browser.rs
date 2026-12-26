//! Finding a way through the songs: a place they come from, its records one
//! after the other, and a search through all of them.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::command::Scope;
use crate::library::{Library, Listed, Song};
use crate::text::{clean, fold};

/// A row of a list by how many there are; negative steps go up.
pub fn step(at: usize, by: i32, len: usize) -> usize {
    at.saturating_add_signed(by as isize).min(len.saturating_sub(1))
}

/// Somewhere songs come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Everywhere,
    Folder(PathBuf),
}

impl Place {
    pub fn holds(&self, song: &Song) -> bool {
        match self {
            Place::Everywhere => true,
            Place::Folder(folder) => song.path.starts_with(folder),
        }
    }

    /// Its name, with this many of the folders above it.
    fn label(&self, above: usize) -> String {
        let Place::Folder(folder) = self else {
            return "All songs".into();
        };
        let parts: Vec<_> = folder.iter().collect();
        let from = parts.len().saturating_sub(above + 1);
        clean(&parts[from..].iter().collect::<PathBuf>().to_string_lossy())
    }
}

/// A row of the place list.
#[derive(Debug)]
pub struct PlaceRow {
    pub place: Place,
    pub label: String,
    pub songs: usize,
}

fn place_rows(places: Vec<Place>) -> Vec<PlaceRow> {
    let alike = |place: &Place| {
        places
            .iter()
            .filter(|p| fold(&p.label(0)) == fold(&place.label(0)))
            .count()
            > 1
    };
    // Two folders of one name are told apart by the folder they are in.
    let labels: Vec<String> = places.iter().map(|p| p.label(usize::from(alike(p)))).collect();
    let row = |(place, label)| PlaceRow { place, label, songs: 0 };
    places.into_iter().zip(labels).map(row).collect()
}

/// What is being looked for, and the songs that have it.
#[derive(Default)]
pub struct Search {
    text: String,
    /// Songs of the open place, counted from its first.
    pub found: Vec<usize>,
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

#[derive(Default)]
pub struct Browser {
    library: Library,
    samples: HashMap<String, Vec<PathBuf>>,
    places: Vec<PlaceRow>,
    open: usize,
    /// Library places of the songs in the open place, in order.
    shown: Vec<usize>,
    /// Stretches of `shown`, one per record. There is none without a song.
    records: Vec<Range<usize>>,
    /// The song under the cursor. Its record is the open one.
    at: usize,
    /// The song the cursor goes to as soon as it has been read.
    awaited: Option<PathBuf>,
    pub search: Option<Search>,
}

impl Browser {
    /// The places to choose from, opened on one of them.
    pub fn new(places: Vec<Place>, open: &Place) -> Self {
        Browser {
            open: places.iter().position(|p| p == open).unwrap_or(0),
            places: place_rows(places),
            ..Browser::default()
        }
    }

    /// Choose from other places, and stay in the open one if it is still there.
    /// A single place was all there is, and all there is stays open.
    pub fn set_places(&mut self, places: Vec<Place>) {
        let all = (self.places.len() == 1).then_some(Place::Everywhere);
        let open = self.places.get(self.open).map(|row| row.place.clone());
        let mut wanted = all.into_iter().chain(open);
        let at = wanted.find_map(|place| places.iter().position(|p| *p == place));
        self.open = at.unwrap_or(0);
        self.places = place_rows(places);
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
            Place::Folder(folder) if open == Some(&Place::Everywhere) || open == Some(&row.place) => {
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
        let near = (self.at..self.shown.len()).chain((0..self.at).rev());
        let near = near.filter_map(|at| self.song(at)).find(is_there);
        let kept = [near.map(|song| song.path.clone()), self.kept()[1].take()];
        self.samples = library.samples();
        self.library = library;
        for row in &mut self.places {
            row.songs = self.library.0.iter().filter(|l| row.place.holds(&l.song)).count();
        }
        self.list(&kept);
    }

    /// Open a place. The cursor stays on its song if that is there too.
    pub fn go_to_place(&mut self, place: usize) {
        let kept = self.kept();
        self.open = place.min(self.places.len().saturating_sub(1));
        self.list(&kept);
    }

    /// Put the cursor on a song that may not have been read yet, unless it is
    /// moved before.
    pub fn wait_for(&mut self, song: PathBuf) {
        self.awaited = Some(song);
    }

    /// The song that the cursor of the records is on, or will be.
    pub fn cursor(&self) -> Option<&Path> {
        let here = || Some(self.song(self.at)?.path.as_path());
        self.awaited.as_deref().or_else(here)
    }

    /// The songs that the two cursors are on: that of the records and that of
    /// the search.
    fn kept(&self) -> [Option<PathBuf>; 2] {
        let found = self.search.as_ref().and_then(Search::hit);
        [Some(self.at), found].map(|at| Some(self.song(at?)?.path.clone()))
    }

    fn list(&mut self, [kept, found]: &[Option<PathBuf>; 2]) {
        let everywhere = &Place::Everywhere;
        let place = self.places.get(self.open).map_or(everywhere, |row| &row.place);
        let all = 0..self.library.0.len();
        self.shown = all.filter(|&i| place.holds(&self.library.0[i].song)).collect();
        let mut start = 0;
        let alike = |a: &usize, b: &usize| self.library.0[*a].same_record(&self.library.0[*b]);
        let stretch = |songs: &[usize]| {
            start += songs.len();
            start - songs.len()..start
        };
        self.records = self.shown.chunk_by(alike).map(stretch).collect();
        let place_of = |song: &PathBuf| self.place_of(song);
        let awaited = self.awaited.as_ref().and_then(place_of);
        self.at = awaited.or(kept.as_ref().and_then(place_of)).unwrap_or(0);
        self.awaited.take_if(|_| awaited.is_some());
        if let Some(before) = self.search.take() {
            let mut search = self.search_for(&before.text);
            let is_kept = |at: &usize| self.song(*at).map(|song| &song.path) == found.as_ref();
            let there = || before.at.min(search.found.len().saturating_sub(1));
            search.at = search.found.iter().position(is_kept).unwrap_or_else(there);
            self.search = Some(search);
        }
    }

    /// The first song of a record and some more, to tell its cover by.
    pub fn samples(&self, record: &str) -> Option<&[PathBuf]> {
        self.samples.get(record).map(Vec::as_slice)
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
        self.record_of(self.at)
    }

    pub fn record_of(&self, song: usize) -> usize {
        self.records.partition_point(|songs| songs.end <= song)
    }

    /// The songs of the record under the cursor.
    pub fn open_songs(&self) -> Range<usize> {
        self.records.get(self.open_record()).cloned().unwrap_or(0..0)
    }

    pub fn at(&self) -> usize {
        self.at
    }

    pub fn go_to(&mut self, song: usize) {
        self.awaited = None;
        self.at = song.min(self.shown.len().saturating_sub(1));
    }

    pub fn selected(&self) -> Option<&Arc<Song>> {
        self.song(self.at)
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

    /// Search the open place.
    pub fn look_for(&mut self, text: &str) {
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
            search.found = all.filter(|&i| self.library.0[self.shown[i]].matches(&words)).collect();
        }
        search
    }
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
    fn records_follow_each_other() {
        let mut b = browser(&[
            ("a", "x", "one"),
            ("a", "x", "one"),
            ("a", "x", "two"),
            ("b", "y", "three"),
        ]);
        assert_eq!(b.records(), [0..2, 2..3, 3..4]);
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
        let rows = place_rows(vec![
            Place::Everywhere,
            folder("/home/me/Music"),
            folder("/usb/music"),
            folder("/usb/live"),
        ]);
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["All songs", "me/Music", "usb/music", "live"]);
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
    fn nothing_there_is_not_a_crash() {
        let mut b = browser(&[]);
        b.go_to(3);
        assert_eq!((b.at(), b.open_record(), b.open_songs()), (0, 0, 0..0));
        assert!(b.selected().is_none());
        assert_eq!((step(0, -1, 0), step(3, 9, 5), step(3, i32::MIN, 5)), (0, 4, 0));
    }
}
