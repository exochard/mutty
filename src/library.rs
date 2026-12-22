//! Songs: finding them in folders, reading their tags, and keeping what was read
//! so the next start does not read it again.

use std::collections::HashMap;
use std::fs::{self, DirEntry, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use lofty::config::ParseOptions;
use lofty::file::TaggedFile;
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag};
use serde::{Deserialize, Serialize};

use crate::term::contain;
use crate::text::{clean, fold};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Song {
    #[serde(with = "raw_path")]
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    /// Whose record it is, when that differs from who plays the song.
    pub album_artist: String,
    pub album: String,
    pub year: Option<u16>,
    pub disc: u16,
    pub no: u16,
    pub secs: f64,
}

/// Paths as the bytes they are: a file name need not be valid text.
mod raw_path {
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(path: &Path, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_bytes(path.as_os_str().as_bytes())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<PathBuf, D::Error> {
        Ok(OsString::from_vec(Vec::deserialize(from)?).into())
    }
}

/// A song with what sorting and searching need, worked out once.
#[derive(Debug)]
pub struct Listed {
    pub song: Arc<Song>,
    /// Title, artists and album, folded.
    haystack: String,
    /// Record owner, without case, accents or a leading "the".
    owner: String,
    record: String,
}

impl Listed {
    fn new(song: Arc<Song>) -> Self {
        let owner = fold(&song.album_artist);
        Listed {
            haystack: fold(&format!(
                "{} {} {} {}",
                song.title, song.artist, song.album_artist, song.album
            )),
            owner: owner.strip_prefix("the ").unwrap_or(&owner).to_string(),
            record: fold(&song.album),
            song,
        }
    }

    pub fn same_owner(&self, other: &Listed) -> bool {
        self.owner == other.owner
    }

    pub fn same_record(&self, other: &Listed) -> bool {
        self.same_owner(other) && self.record == other.record
    }

    /// Whether every folded word appears somewhere.
    pub fn matches(&self, words: &[String]) -> bool {
        words.iter().all(|w| self.haystack.contains(w.as_str()))
    }
}

/// Sorted by artist, year, album, disc and number.
#[derive(Debug, Default)]
pub struct Library(pub Vec<Listed>);

impl Library {
    pub fn new(songs: impl IntoIterator<Item = Arc<Song>>) -> Self {
        fn place(song: &Song) -> (u16, u16, &Path) {
            (song.disc, song.no, &song.path)
        }
        fn rank((year, l): &(u16, Listed)) -> impl Ord {
            (&l.owner, *year, &l.record, place(&l.song))
        }
        let listed: Vec<Listed> = songs.into_iter().map(Listed::new).collect();
        // Songs of one record may carry different years. Its first song speaks
        // for all of them, as it does in the list of albums.
        let mut firsts: HashMap<(&str, &str), &Song> = HashMap::new();
        for l in &listed {
            let first = firsts.entry((&l.owner, &l.record)).or_insert(&l.song);
            if place(&l.song) < place(first) {
                *first = &l.song;
            }
        }
        let year = |l: &Listed| firsts[&(l.owner.as_str(), l.record.as_str())].year;
        let years: Vec<u16> = listed.iter().map(|l| year(l).unwrap_or(u16::MAX)).collect();
        let mut ranked: Vec<(u16, Listed)> = years.into_iter().zip(listed).collect();
        ranked.sort_by(|a, b| rank(a).cmp(&rank(b)));
        // A folder opened inside a music folder brings its songs twice.
        ranked.dedup_by(|(_, a), (_, b)| a.song.path == b.song.path);
        Library(ranked.into_iter().map(|(_, l)| l).collect())
    }
}

/// News from the scan of one folder.
pub struct Scanned {
    pub folder: PathBuf,
    pub news: ScanNews,
}

pub enum ScanNews {
    /// Songs read so far.
    Reading(usize),
    /// The songs as they were last time.
    Remembered(Vec<Arc<Song>>),
    Songs(Vec<Arc<Song>>),
    Failed(String),
}

const FORMATS: [&str; 14] = [
    "mp3", "flac", "ogg", "opus", "oga", "m4a", "m4b", "aac", "wav", "aiff", "aif", "wv", "ape", "mpc",
];

/// The cache is thrown away when its version differs.
const CACHE_VERSION: u32 = 3;

#[derive(Serialize, Deserialize)]
struct Cached {
    /// When the file, its tags or its permissions last changed.
    changed: i64,
    size: u64,
    song: Arc<Song>,
}

/// Reads one folder and everything below it.
pub struct Scanner {
    pub folder: PathBuf,
    /// Where to keep what was read; `None` for a folder opened in passing.
    pub cache: Option<PathBuf>,
    /// Set when nobody wants the songs any more.
    pub stop: Arc<AtomicBool>,
}

impl Scanner {
    /// Report the songs as they were last time, then as they are now.
    pub fn run<T: From<Scanned> + Send>(&self, tx: &Sender<T>) {
        let tell = |news| {
            tx.send(
                Scanned {
                    folder: self.folder.clone(),
                    news,
                }
                .into(),
            )
            .is_ok()
        };
        if let Err(e) = self.scan(&tell) {
            tell(ScanNews::Failed(format!("{}: {e:#}", self.folder.display())));
        }
    }

    fn scan(&self, tell: &(impl Fn(ScanNews) -> bool + Sync)) -> Result<()> {
        if self.stopped() {
            return Ok(());
        }
        let known = self.remembered();
        if !known.is_empty() {
            tell(ScanNews::Remembered(known.values().map(|c| c.song.clone()).collect()));
        }
        let disk = fs::metadata(&self.folder)?.dev();
        fs::read_dir(&self.folder)?;
        let mut files = Vec::new();
        self.walk(&self.folder, disk, &mut files);
        let before = known.len();
        let (songs, fresh) = self.read_all(files, known, tell);
        if self.stopped() {
            return Ok(());
        }
        // The songs go first: they are worth more than saving them.
        tell(ScanNews::Songs(songs.iter().map(|c| c.song.clone()).collect()));
        if fresh > 0 || songs.len() != before {
            self.remember(&songs).context("what was read could not be saved")?;
        }
        Ok(())
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn remembered(&self) -> HashMap<PathBuf, Cached> {
        let read = || -> Option<Vec<Cached>> {
            let bytes = fs::read(self.cache.as_ref()?).ok()?;
            let (version, rest) = postcard::take_from_bytes::<u32>(&bytes).ok()?;
            (version == CACHE_VERSION).then(|| postcard::from_bytes(rest).ok())?
        };
        read()
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.song.path.clone(), c))
            .collect()
    }

    fn remember(&self, songs: &[Cached]) -> Result<()> {
        let Some(cache) = &self.cache else { return Ok(()) };
        let mut bytes = postcard::to_stdvec(&CACHE_VERSION)?;
        bytes.extend(postcard::to_stdvec(songs)?);
        write_whole(cache, &bytes)
    }

    /// Audio files below a folder. Hidden folders, links and other disks stay out.
    fn walk(&self, folder: &Path, disk: u64, out: &mut Vec<(PathBuf, Metadata)>) {
        for entry in entries(folder) {
            if self.stopped() {
                return;
            }
            // Of the entry itself, so a link is seen as a link. A file that went
            // away in the meantime has none.
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            if meta.is_dir() && meta.dev() == disk {
                self.walk(&path, disk, out);
            } else if meta.is_file() && is_audio(&path) {
                out.push((path, meta));
            }
        }
    }

    /// Every song, and how many of them had to be read: new and changed files
    /// only, on every core.
    fn read_all(
        &self,
        files: Vec<(PathBuf, Metadata)>,
        mut known: HashMap<PathBuf, Cached>,
        tell: &(impl Fn(ScanNews) -> bool + Sync),
    ) -> (Vec<Cached>, usize) {
        let mut done = Vec::with_capacity(files.len());
        let mut unread = Vec::new();
        for (path, meta) in files {
            match known.remove(&path) {
                Some(c) if c.changed == meta.ctime() && c.size == meta.size() => done.push(c),
                _ => unread.push((path, meta)),
            }
        }
        let next = AtomicUsize::new(0);
        let fresh = Mutex::new(Vec::with_capacity(unread.len()));
        let workers = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(unread.len());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    while let Some((path, meta)) = unread.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if self.stopped() {
                            return;
                        }
                        let song = Arc::new(read_song(path));
                        let read = {
                            let mut fresh = fresh.lock().unwrap_or_else(PoisonError::into_inner);
                            fresh.push(Cached {
                                changed: meta.ctime(),
                                size: meta.size(),
                                song,
                            });
                            fresh.len()
                        };
                        if read % 100 == 0 {
                            tell(ScanNews::Reading(read));
                        }
                    }
                });
            }
        });
        let count = unread.len();
        done.extend(fresh.into_inner().unwrap_or_else(PoisonError::into_inner));
        (done, count)
    }
}

/// Write beside the file and rename, so a crash leaves the old one.
fn write_whole(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(path.parent().context("no parent folder")?)?;
    let mut part = path.as_os_str().to_owned();
    part.push(format!(".part{}", std::process::id()));
    fs::write(&part, bytes)?;
    fs::rename(&part, path)?;
    Ok(())
}

/// What is in a folder, without the hidden. One that cannot be read is as good
/// as empty.
fn entries(folder: &Path) -> impl Iterator<Item = DirEntry> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter(|e| !e.file_name().as_encoded_bytes().starts_with(b"."))
}

fn is_audio(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    FORMATS.iter().any(|f| f.eq_ignore_ascii_case(extension))
}

/// Whether a folder, or a folder directly in it, holds songs.
pub fn holds_songs(folder: &Path) -> bool {
    let Ok(disk) = fs::metadata(folder).map(|m| m.dev()) else {
        return false;
    };
    let song = |e: &DirEntry| e.file_type().is_ok_and(|t| t.is_file()) && is_audio(&e.path());
    let below = |e: &DirEntry| e.metadata().is_ok_and(|m| m.is_dir() && m.dev() == disk);
    entries(folder).any(|e| song(&e) || below(&e) && entries(&e.path()).any(|e| song(&e)))
}

/// A file's tags; `None` when it has none that can be read.
pub fn tags(path: &Path, pictures: bool) -> Option<TaggedFile> {
    let options = ParseOptions::new().read_cover_art(pictures);
    contain(|| {
        Probe::open(path)
            .ok()?
            .options(options)
            .guess_file_type()
            .ok()?
            .read()
            .ok()
    })?
}

/// A song from its tags; what they leave out comes from the file's place.
pub fn read_song(path: &Path) -> Song {
    let file = tags(path, false);
    let secs = file.as_ref().map_or(0.0, |f| f.properties().duration().as_secs_f64());
    let tag = file.as_ref().and_then(|f| f.primary_tag().or_else(|| f.first_tag()));
    let text = |key: ItemKey| tag.and_then(|t| t.get_string(key)).map(clean).filter(|s| !s.is_empty());
    let folder = path
        .parent()
        .and_then(Path::file_name)
        .map(|n| clean(&n.to_string_lossy()));
    let stem = path
        .file_stem()
        .map(|n| clean(&n.to_string_lossy()))
        .unwrap_or_default();

    let (artist, album_artist) = (text(ItemKey::TrackArtist), text(ItemKey::AlbumArtist));
    let (artist, album_artist) = (artist.clone().or(album_artist.clone()), album_artist.or(artist));
    let artist = artist.unwrap_or_else(|| "Unknown artist".to_string());
    let album = text(ItemKey::AlbumTitle).or(folder).unwrap_or_default();
    let title = text(ItemKey::TrackTitle).unwrap_or(stem);
    let no = number(tag.and_then(Tag::track));
    Song {
        path: path.to_path_buf(),
        title: bare_title(&title, &artist, &album, no).to_string(),
        album_artist: album_artist.unwrap_or_else(|| artist.clone()),
        artist,
        album,
        year: tag.and_then(year),
        disc: number(tag.and_then(Tag::disk)).max(1),
        no,
        secs,
    }
}

/// "Artist - Album - 07 Title" is a file name that ended up as a title: the
/// parts that have a place of their own go. A number is one of them where it is
/// the song's own, and part of the name in "Nena - 99 Luftballons".
fn bare_title<'a>(title: &'a str, artist: &str, album: &str, no: u16) -> &'a str {
    let after = |text: &'a str, part: &str| text.strip_prefix(part)?.strip_prefix(" - ");
    let Some(rest) = after(title, artist) else { return title };
    let (rest, had_album) = after(rest, album).map_or((rest, false), |rest| (rest, true));
    let name = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let number = rest[..rest.len() - name.len()].parse::<u16>();
    let name = name.trim_start_matches(['.', '-', ' ']);
    if !name.is_empty() && (number == Ok(no) || had_album && no == 0) {
        name
    } else {
        rest
    }
}

fn number(n: Option<u32>) -> u16 {
    n.and_then(|n| u16::try_from(n).ok()).unwrap_or(0)
}

/// Dates come as "2008", "2008-05-05" and worse; the year is the first part.
fn year(tag: &Tag) -> Option<u16> {
    let date = tag
        .get_string(ItemKey::RecordingDate)
        .or_else(|| tag.get_string(ItemKey::Year))?;
    date.trim().get(..4)?.parse().ok().filter(|y| *y > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(artist: &str, year: u16, album: &str, no: u16) -> Song {
        Song {
            path: PathBuf::from(format!("/{artist}/{album}/{no}")),
            title: format!("Song {no}"),
            artist: artist.into(),
            album_artist: artist.into(),
            album: album.into(),
            year: (year > 0).then_some(year),
            disc: 1,
            no,
            secs: 60.0,
        }
    }

    #[test]
    fn records_stay_whole_and_in_order() {
        let mut stray = song("The Beta Band", 1999, "Second", 2);
        stray.year = Some(1997);
        let songs = [
            song("Zed", 1990, "Z", 1),
            song("The Beta Band", 1999, "Second", 1),
            stray,
            song("beta band", 1998, "First", 1),
            song("Álamo", 0, "A", 1),
        ];
        let library = Library::new(songs.map(Arc::new));
        let order: Vec<String> = library
            .0
            .iter()
            .map(|l| format!("{} {}", l.song.album, l.song.no))
            .collect();
        assert_eq!(order, ["A 1", "First 1", "Second 1", "Second 2", "Z 1"]);
    }

    #[test]
    fn what_was_read_is_there_the_next_time() {
        use std::os::unix::ffi::OsStrExt;

        let folder = std::env::temp_dir().join(format!("mutty-cache-{}", std::process::id()));
        let mut odd = song("x", 2000, "y", 1);
        odd.path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/not \xff text.mp3"));
        let scanner = Scanner {
            folder: PathBuf::from("/"),
            cache: Some(folder.join("deep/enough")),
            stop: Arc::default(),
        };
        let cached = Cached {
            changed: 5,
            size: 6,
            song: Arc::new(odd.clone()),
        };
        scanner.remember(&[cached]).unwrap();
        assert_eq!(*scanner.remembered()[&odd.path].song, odd);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_title_does_not_repeat_the_artist() {
        let bare = |title| bare_title(title, "Broke For Free", "Layers", 7);
        assert_eq!(bare("Broke For Free - Layers - 07 Spellbound"), "Spellbound");
        assert_eq!(bare("Broke For Free - If"), "If");
        assert_eq!(bare("Broke For Free - 07. Spellbound"), "Spellbound");
        assert_eq!(bare("Broke For Free - 1999"), "1999");
        assert_eq!(bare("Broke For Free - 21 Questions"), "21 Questions");
        assert_eq!(bare("Broke For Free - Layers - 21 Questions"), "21 Questions");
        assert_eq!(bare("99 Balloons"), "99 Balloons");
        assert_eq!(bare("Layers - Reprise"), "Layers - Reprise");
    }

    #[test]
    fn a_search_needs_every_word_somewhere() {
        let listed = Listed::new(Arc::new(song("Franco Battiato", 1981, "La voce del padrone", 6)));
        let matches = |text: &str| listed.matches(&text.split(' ').map(fold).collect::<Vec<_>>());
        assert!(matches("batti VOCE"));
        assert!(!matches("batti money"));
    }
}
