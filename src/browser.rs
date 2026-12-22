//! Finding a way through the songs: a place they come from, its artists, their
//! albums, and a search that narrows all of it.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::library::{Library, Listed, Song};
use crate::text::{clean, fold};

/// A cursor in a list and the first row that shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub at: usize,
    pub top: usize,
}

impl Cursor {
    pub fn step(&mut self, by: i32, len: usize) {
        self.at = self.at.saturating_add_signed(by as isize).min(len.saturating_sub(1));
    }

    /// Scroll as little as needed, with a few rows in view around the cursor.
    pub fn show(&mut self, height: usize, len: usize) {
        self.at = self.at.min(len.saturating_sub(1));
        let margin = 3.min(height.saturating_sub(1) / 2);
        let lowest = (self.at + margin + 1).saturating_sub(height);
        self.top = self
            .top
            .clamp(lowest, self.at.saturating_sub(margin).max(lowest))
            .min(len.saturating_sub(height));
    }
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
            return "Everything".into();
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

#[derive(Default)]
pub struct Browser {
    library: Library,
    places: Vec<PlaceRow>,
    search: String,
    /// Library places that match the search, in order.
    shown: Vec<usize>,
    /// Stretches of `shown`, one per artist, and one per album of the artist
    /// under the cursor.
    artists: Vec<Range<usize>>,
    albums: Vec<Range<usize>>,
    pub place: Cursor,
    pub artist: Cursor,
    pub album: Cursor,
    pub song: Cursor,
}

/// A row of the artist and album lists.
pub enum Row<'a> {
    /// Everything below it in one, when there is more than one.
    All,
    Of(&'a Song),
}

impl Browser {
    /// The places to choose from, opened on one of them.
    pub fn new(places: Vec<Place>, open: &Place) -> Self {
        let at = places.iter().position(|p| p == open).unwrap_or(0);
        Browser {
            places: place_rows(places),
            place: Cursor { at, top: 0 },
            ..Browser::default()
        }
    }

    /// Choose from other places, and stay in the open one if it is still there.
    pub fn set_places(&mut self, places: Vec<Place>) {
        let open = self.open_place_row().map(|row| row.place.clone());
        self.place.at = places.iter().position(|p| Some(p) == open.as_ref()).unwrap_or(0);
        self.places = place_rows(places);
    }

    pub fn places(&self) -> &[PlaceRow] {
        &self.places
    }

    fn open_place_row(&self) -> Option<&PlaceRow> {
        self.places.get(self.place.at)
    }

    /// The folders that the open place stands for.
    pub fn open_folders(&self) -> impl Iterator<Item = &Path> {
        let all = self.place.at == 0;
        let open = self
            .places
            .iter()
            .enumerate()
            .filter(move |(i, _)| all || *i == self.place.at);
        open.filter_map(|(_, row)| match &row.place {
            Place::Folder(folder) => Some(folder.as_path()),
            Place::Everywhere => None,
        })
    }

    pub fn search(&self) -> &str {
        &self.search
    }

    /// Show another library and keep the cursors on what they were on.
    pub fn set_library(&mut self, library: Library) {
        let kept = self.selected().map(|s| s.path.clone());
        let (artist, album, song) = (self.artist, self.album, self.song);
        self.library = library;
        for row in &mut self.places {
            row.songs = self.library.0.iter().filter(|l| row.place.holds(&l.song)).count();
        }
        self.narrow();
        if let Some(path) = kept
            && self.go_to(&path, artist.at == 0, album.at == 0)
        {
            (self.artist.top, self.album.top, self.song.top) = (artist.top, album.top, song.top);
        }
    }

    /// Narrow the lists. Ending a search keeps the song it led to.
    pub fn set_search(&mut self, text: &str) {
        let ends = text.is_empty() && !self.search.is_empty();
        let found = self.selected().filter(|_| ends).map(|s| s.path.clone());
        let (whole_artists, whole_albums) = (self.artist.at == 0, self.album.at == 0);
        self.search = text.to_string();
        self.narrow();
        if let Some(path) = found {
            self.go_to(&path, whole_artists, whole_albums);
        }
    }

    /// The place cursor moved: list what is there.
    pub fn open_place(&mut self) {
        self.narrow();
    }

    fn narrow(&mut self) {
        let words: Vec<String> = self.search.split_whitespace().map(fold).collect();
        let place = self.open_place_row().map_or(&Place::Everywhere, |row| &row.place);
        let wanted = |l: &Listed| place.holds(&l.song) && l.matches(&words);
        self.shown = (0..self.library.0.len())
            .filter(|&i| wanted(&self.library.0[i]))
            .collect();
        self.artists = self.stretches(0..self.shown.len(), Listed::same_owner);
        self.artist = Cursor::default();
        self.open_artist();
    }

    /// Cut a stretch where the songs stop being alike.
    fn stretches(&self, within: Range<usize>, alike: fn(&Listed, &Listed) -> bool) -> Vec<Range<usize>> {
        let start = within.start;
        self.shown[within]
            .chunk_by(|a, b| alike(&self.library.0[*a], &self.library.0[*b]))
            .scan(start, |at, chunk| {
                let from = *at;
                *at += chunk.len();
                Some(from..*at)
            })
            .collect()
    }

    fn pick(list: &[Range<usize>], at: usize) -> Range<usize> {
        let whole = list.first().map_or(0, |r| r.start)..list.last().map_or(0, |r| r.end);
        match (list.len(), at) {
            (1, _) | (_, 0) => whole,
            _ => list.get(at - 1).cloned().unwrap_or(whole),
        }
    }

    /// Rows of a list of stretches, with the one for all of them.
    fn rows(list: &[Range<usize>]) -> usize {
        list.len() + usize::from(list.len() > 1)
    }

    fn row(&self, list: &[Range<usize>], at: usize) -> Row<'_> {
        if list.len() > 1 && at == 0 {
            return Row::All;
        }
        Row::Of(&self.library.0[self.shown[Self::pick(list, at).start]].song)
    }

    /// The artist cursor moved: list that artist's albums.
    pub fn open_artist(&mut self) {
        self.albums = self.stretches(Self::pick(&self.artists, self.artist.at), Listed::same_record);
        self.album = Cursor::default();
        self.open_album();
    }

    /// The album cursor moved: start at its first song.
    pub fn open_album(&mut self) {
        self.song = Cursor::default();
    }

    pub fn artist_count(&self) -> usize {
        self.artists.len()
    }

    pub fn album_count(&self) -> usize {
        self.albums.len()
    }

    pub fn artist_rows(&self) -> usize {
        Self::rows(&self.artists)
    }

    pub fn artist_row(&self, at: usize) -> Row<'_> {
        self.row(&self.artists, at)
    }

    pub fn album_rows(&self) -> usize {
        Self::rows(&self.albums)
    }

    pub fn album_row(&self, at: usize) -> Row<'_> {
        self.row(&self.albums, at)
    }

    fn song_stretch(&self) -> Range<usize> {
        Self::pick(&self.albums, self.album.at)
    }

    /// Whether there is no song in any place.
    pub fn is_empty(&self) -> bool {
        self.library.0.is_empty()
    }

    /// Songs in the open place, whatever the search leaves of them.
    pub fn songs_here(&self) -> usize {
        self.open_place_row().map_or(0, |row| row.songs)
    }

    pub fn song_rows(&self) -> usize {
        self.song_stretch().len()
    }

    /// The songs of the open album, artist or search.
    pub fn songs(&self) -> impl ExactSizeIterator<Item = &Arc<Song>> + Clone {
        self.shown[self.song_stretch()].iter().map(|&i| &self.library.0[i].song)
    }

    pub fn selected(&self) -> Option<&Arc<Song>> {
        self.songs().nth(self.song.at)
    }

    /// Put the cursors on a song, inside its own album.
    pub fn locate(&mut self, path: &Path) -> bool {
        self.go_to(path, false, false)
    }

    fn go_to(&mut self, path: &Path, whole_artists: bool, whole_albums: bool) -> bool {
        let Some(place) = self.shown.iter().position(|&i| self.library.0[i].song.path == path) else {
            return false;
        };
        let row = |list: &[Range<usize>], whole: bool| match list.iter().position(|r| r.contains(&place)) {
            Some(at) if list.len() > 1 && !whole => at + 1,
            _ => 0,
        };
        self.artist.at = row(&self.artists, whole_artists);
        self.open_artist();
        self.album.at = row(&self.albums, whole_albums);
        self.open_album();
        self.song.at = place - self.song_stretch().start;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser(songs: &[(&str, &str, &str)]) -> Browser {
        let song = |(i, (folder, artist, album)): (usize, &(&str, &str, &str))| {
            Arc::new(Song {
                path: format!("/{folder}/{i}.mp3").into(),
                title: format!("t{i}"),
                artist: artist.to_string(),
                album_artist: artist.to_string(),
                album: album.to_string(),
                year: None,
                disc: 1,
                no: i as u16,
                secs: 1.0,
            })
        };
        let places = vec![Place::Everywhere, Place::Folder("/a".into())];
        let mut browser = Browser::new(places, &Place::Everywhere);
        browser.set_library(Library::new(songs.iter().enumerate().map(song)));
        browser
    }

    fn titles(b: &Browser) -> Vec<&str> {
        b.songs().map(|s| s.title.as_str()).collect()
    }

    #[test]
    fn cursors_narrow_what_is_below_them() {
        let mut b = browser(&[("a", "x", "one"), ("a", "x", "two"), ("b", "y", "three")]);
        assert_eq!((b.artist_rows(), b.album_rows(), b.song_rows()), (3, 4, 3));
        b.artist.at = 1;
        b.open_artist();
        assert_eq!((b.album_rows(), titles(&b)), (3, vec!["t0", "t1"]));
        b.album.at = 2;
        b.open_album();
        assert_eq!(titles(&b), ["t1"]);
        b.place.at = 1;
        b.open_place();
        // One artist needs no row for all of them.
        assert_eq!((b.artist_rows(), titles(&b)), (1, vec!["t0", "t1"]));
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
        assert_eq!(labels, ["Everything", "me/Music", "usb/music", "live"]);
    }

    #[test]
    fn a_new_library_keeps_the_cursor_on_its_song() {
        let mut b = browser(&[("a", "m", "one"), ("a", "n", "two")]);
        assert!(b.locate(Path::new("/a/1.mp3")));
        let songs = b.library.0.iter().map(|l| l.song.clone());
        let mut more: Vec<_> = songs.collect();
        more.push(Arc::new(Song {
            artist: "a".into(),
            album_artist: "a".into(),
            path: "/a/9.mp3".into(),
            ..(*more[0]).clone()
        }));
        b.set_library(Library::new(more));
        assert_eq!(b.selected().unwrap().title, "t1");
        assert_eq!((b.artist.at, b.song_rows()), (3, 1));
    }

    #[test]
    fn a_search_leads_to_a_song_and_leaves_it_there() {
        let mut b = browser(&[("a", "x", "one"), ("a", "x", "two"), ("b", "y", "three")]);
        b.set_search("three");
        assert_eq!(titles(&b), ["t2"]);
        b.set_search("");
        assert_eq!((b.song_rows(), b.selected().unwrap().title.as_str()), (3, "t2"));
    }

    #[test]
    fn nothing_found_is_not_a_crash() {
        let mut b = browser(&[("a", "x", "one")]);
        b.set_search("zzz");
        assert_eq!((b.artist_rows(), b.album_rows(), b.song_rows()), (0, 0, 0));
        assert!(b.selected().is_none());
        b.set_search("");
        assert_eq!(b.song_rows(), 1);
    }

    #[test]
    fn the_cursor_stays_in_view() {
        let mut c = Cursor { at: 50, top: 0 };
        c.show(10, 100);
        assert_eq!(c.top, 44);
        c.at = 99;
        c.show(10, 100);
        assert_eq!(c.top, 90);
        c.at = 0;
        c.show(10, 100);
        assert_eq!(c.top, 0);
        c.show(0, 0);
        c.show(1, 1);
    }
}
