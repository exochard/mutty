//! Songs: finding them in folders, reading their tags, and keeping what was read
//! so the next start does not read it again.

use std::collections::HashMap;
use std::error::Error;
use std::fs::{self, DirEntry, Metadata};
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use lofty::config::ParseOptions;
use lofty::file::{FileType, TaggedFile};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::art::{self, Art, Store};
use crate::disk::Disk;
use crate::playlist::{self, Playlist};
use crate::term::contain;
use crate::text::{clean, fold, fold_artist};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Song {
    #[serde(with = "raw_path")]
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    /// Whose record it is, when that differs from who plays the song.
    pub album_artist: String,
    pub album: String,
    pub date: Option<Date>,
    pub genre: String,
    pub disc: u16,
    pub no: u16,
    pub secs: f64,
    pub format: String,
    pub kbps: u32,
    pub hertz: u32,
    /// Bytes on the disk.
    pub size: u64,
    /// The cover it carries, or the one beside it. `None` while that is not known.
    /// The cache keeps it apart, and what goes on next time does without.
    #[serde(skip)]
    pub art: Option<Art>,
}

pub fn phone_path(file: &Path) -> bool {
    file.as_os_str().as_encoded_bytes().starts_with(b"mutty-phone://")
}

impl Song {
    pub fn on_phone(&self) -> bool {
        phone_path(&self.path)
    }

    pub fn year(&self) -> Option<u16> {
        self.date.map(|d| d.year)
    }

    /// What all songs of its record have in common.
    pub fn record(&self) -> String {
        record_name(&self.owner(), &fold(&self.album))
    }

    /// The name of its record, which not every song tells.
    pub fn album_name(&self) -> &str {
        if self.album.is_empty() { "No album" } else { &self.album }
    }

    /// Whose record it is, in every spelling the same.
    pub fn owner(&self) -> String {
        fold_artist(&self.album_artist)
    }

    pub fn shares_record(&self, other: &Song) -> bool {
        let is_written_alike = self.album == other.album && self.album_artist == other.album_artist;
        is_written_alike || self.record() == other.record()
    }
}

fn record_name(owner: &str, album: &str) -> String {
    format!("{owner}\n{album}")
}

/// When a song came out. A month or day that is not known is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Date {
    pub year: u16,
    month: u8,
    day: u8,
}

impl Date {
    /// "2008", "2008-05-05", "20080505" and worse: the year is the first part.
    pub fn parse(text: &str) -> Option<Self> {
        /// Two digits and what follows them.
        fn part(text: &str, most: u8) -> Option<(u8, &str)> {
            let text = text.strip_prefix('-').unwrap_or(text);
            let number = text.get(..2)?.parse().ok()?;
            (1..=most).contains(&number).then(|| (number, &text[2..]))
        }
        let text = text.trim();
        let year = text.get(..4)?.parse().ok().filter(|y| *y > 0)?;
        let (month, rest) = part(&text[4..], 12).unwrap_or_default();
        let (day, _) = part(rest, 31).unwrap_or_default();
        Some(Date { year, month, day })
    }

    /// As tags have it: "2008-05-05", or "2008" when no more is known.
    pub fn written(self) -> String {
        let Date { year, month, day } = self;
        match (month, day) {
            (0, _) => format!("{year:04}"),
            (_, 0) => format!("{year:04}-{month:02}"),
            _ => format!("{year:04}-{month:02}-{day:02}"),
        }
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let Date { year, month, day } = self;
        let month = usize::from(*month).checked_sub(1).and_then(|m| MONTHS.get(m));
        match (month, day) {
            (None, _) => write!(f, "{year}"),
            (Some(month), 0) => write!(f, "{month} {year}"),
            (Some(month), day) => write!(f, "{day} {month} {year}"),
        }
    }
}

/// Paths as the bytes they are: a file name need not be valid text.
pub mod raw_path {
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
    owner: String,
    /// Whose it is, folded and with any article, for a search.
    artist: String,
    record: String,
}

impl Listed {
    pub fn new(song: Arc<Song>) -> Self {
        Listed {
            haystack: fold(&format!(
                "{} {} {} {}",
                song.title, song.artist, song.album_artist, song.album
            )),
            owner: song.owner(),
            artist: fold(&song.album_artist),
            record: fold(&song.album),
            song,
        }
    }

    pub fn same_owner(&self, other: &Listed) -> bool {
        self.owner == other.owner
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn record(&self) -> &str {
        &self.record
    }

    /// Whether every folded word begins a word of whose it is.
    pub fn is_by(&self, words: &[String]) -> bool {
        let begins = |at: usize| !self.artist[..at].ends_with(char::is_alphanumeric);
        words
            .iter()
            .all(|word| self.artist.match_indices(word.as_str()).any(|(at, _)| begins(at)))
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
    /// The cover of every record of which a song has been read, by what
    /// `Song::record` calls it.
    pub fn arts(&self) -> HashMap<String, Art> {
        let records = self.0.chunk_by(Listed::same_record);
        let art = |songs: &[Listed]| {
            let art = art::of_most(songs.iter().filter_map(|l| l.song.art))?;
            Some((record_name(&songs[0].owner, &songs[0].record), art))
        };
        records.filter_map(art).collect()
    }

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
        let year = |l: &Listed| firsts[&(l.owner.as_str(), l.record.as_str())].year();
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
    /// The songs as far as they are known, and how many files have been read
    /// for them. The others go by their names, or by what they were last time.
    Reading(Vec<Arc<Song>>, usize),
    Playlists(Vec<Playlist>),
    /// Files that may hold another recording of exactly the same size now.
    Replaced(Vec<PathBuf>),
    Songs(Vec<Arc<Song>>),
    Failed(String),
}

const FORMATS: [&str; 14] = [
    "mp3", "flac", "ogg", "opus", "oga", "m4a", "m4b", "aac", "wav", "aiff", "aif", "wv", "ape", "mpc",
];

/// Whether any recording of the same length makes a file of the same size.
pub fn is_raw(file: &Path) -> bool {
    let end = file.extension().unwrap_or_default();
    ["wav", "aiff", "aif"].iter().any(|raw| end.eq_ignore_ascii_case(raw))
}

/// Reading that takes longer than this shows what there is so far, and then
/// again at every `PACE`.
const PATIENCE: Duration = Duration::from_millis(150);
const PACE: Duration = Duration::from_millis(400);
/// How often to save while still reading, or after an eighth of the time it has
/// taken so far when that is longer. Leaving early costs no more than this.
const SAVE: Duration = Duration::from_secs(2);
/// How long to look for a first song when mutty starts inside a folder.
const GLANCE: Duration = Duration::from_millis(150);

/// Stands for the time of change of a file that has not been read.
const UNREAD: i64 = i64::MIN;
/// Goes up when a song is kept in another form.
pub const SONG_VERSION: u32 = 7;
/// The cache is thrown away when its version differs.
const CACHE_VERSION: u32 = SONG_VERSION + 2;

#[derive(Serialize, Deserialize)]
struct Cached {
    /// When the file, its tags or its permissions last changed.
    changed: i64,
    size: u64,
    /// The same of the cover beside it, with its inode so another file of the
    /// same size and timestamp is still noticed.
    beside: Option<(i64, u64, u64)>,
    art: Option<Art>,
    song: Arc<Song>,
}

impl Cached {
    fn new(song: Song, (changed, size): (i64, u64), beside: Option<&Beside>) -> Self {
        Cached {
            changed,
            size,
            beside: beside.map(|b| b.stamp),
            art: song.art,
            song: Arc::new(song),
        }
    }

    /// What there is to show of a song that has to be read.
    fn unread(song: Arc<Song>) -> Self {
        Cached {
            changed: UNREAD,
            size: song.size,
            beside: None,
            art: song.art,
            song,
        }
    }

    /// Whether nothing has changed since. A cover that could not be read is tried
    /// again.
    fn is_fresh(&self, found: &Found) -> bool {
        let beside = found.beside.as_ref().map(|b| b.stamp);
        self.changed != UNREAD
            && !beside.is_some_and(|(stamp, _, _)| stamp == UNREAD)
            && self.art.is_some()
            && (self.changed, self.size) == found.stamp
            && self.beside == beside
    }

    /// Whether it changed and kept its size, where that says nothing. Elsewhere it is
    /// the same one with other tags.
    fn may_be_another(&self, found: &Found) -> bool {
        self.changed != UNREAD && self.changed != found.stamp.0 && self.size == found.stamp.1 && is_raw(&found.path)
    }
}

/// When a file last changed, in nanoseconds, and its size.
fn stamp(meta: &Metadata) -> (i64, u64) {
    (changed_at(meta.ctime(), meta.ctime_nsec()), meta.size())
}

fn changed_at(seconds: i64, nanos: i64) -> i64 {
    let total = i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
    i64::try_from(total).unwrap_or(UNREAD)
}

/// The cover that lies in a folder, for all songs in it that carry none.
struct Beside {
    file: PathBuf,
    stamp: (i64, u64, u64),
    art: OnceLock<Option<Art>>,
}

impl Beside {
    fn new(file: PathBuf) -> Option<Self> {
        // It may be a link to one for several folders.
        let meta = fs::metadata(&file).ok().filter(Metadata::is_file)?;
        let (changed, size) = stamp(&meta);
        Some(Beside {
            stamp: (changed, size, meta.ino()),
            file,
            art: OnceLock::new(),
        })
    }

    /// Read for the first song that needs it, and `None` if the disk failed.
    fn art(&self, covers: &Store, song: &Path, disk: &Disk) -> Option<Art> {
        let read = || match disk.read(&self.file, song) {
            Ok(picture) => Some(covers.keep(&picture, song)),
            // Once that is allowed, the file has changed.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Some(Art::NONE),
            Err(_) => None,
        };
        *self.art.get_or_init(read)
    }
}

/// A song that the scan has come across.
struct Found {
    path: PathBuf,
    stamp: (i64, u64),
    beside: Option<Arc<Beside>>,
}

impl Found {
    /// The song as far as it is known without reading it.
    fn by_place(&self, within: &Path) -> Song {
        Song {
            size: self.stamp.1,
            ..by_place(&self.path, within)
        }
    }
}

/// Reads one folder and everything below it.
pub struct Scanner {
    pub folder: PathBuf,
    /// Where to keep what was read.
    pub cache: PathBuf,
    pub covers: Arc<Store>,
    /// Set when nobody wants the songs any more.
    pub stop: Arc<AtomicBool>,
    pub disk: Arc<Disk>,
}

impl Scanner {
    /// Report the songs as they were last time, then as they are now.
    pub fn run<T: From<Scanned> + Send>(&self, tx: &Sender<T>) {
        self.run_with(tx, |_| {});
    }

    pub fn run_with<T: From<Scanned> + Send>(&self, tx: &Sender<T>, inspect: impl Fn(&ScanNews)) {
        let tell = |news| {
            inspect(&news);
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
            tell(ScanNews::Failed(format!("{e:#}: {}", self.folder.display())));
        }
    }

    fn scan(&self, tell: &impl Fn(ScanNews) -> bool) -> Result<()> {
        if self.stopped() {
            return Ok(());
        }
        let (was_disk, known) = self.remembered();
        if !known.is_empty() {
            tell(ScanNews::Reading(known.values().map(|c| c.song.clone()).collect(), 0));
        }
        let disk = fs::metadata(&self.folder)?.dev();
        fs::read_dir(&self.folder)?;
        let is_disk = is_disk(&self.folder, disk);
        let (mut files, mut playlist_files, start, mut next) = (Vec::new(), Vec::new(), Instant::now(), PATIENCE);
        self.walk(&self.folder, disk, &mut files, &mut playlist_files, &mut |files| {
            // With nothing to show from before, names are better than nothing.
            if known.is_empty() && start.elapsed() >= next {
                let songs = files.iter().map(|found| found.by_place(&self.folder).into());
                tell(ScanNews::Reading(songs.collect(), 0));
                next = start.elapsed() + PACE;
            }
        });
        let before = known.len();
        let (songs, fresh) = self.read_all(files, known, is_disk, tell);
        // Of the songs known from before some may be gone.
        self.meet(&songs);
        if self.stopped() {
            return Ok(());
        }
        // A disk that is not there today leaves an empty folder behind. Any other
        // has been emptied by hand.
        ensure!(is_disk || !was_disk || !songs.is_empty(), "the disk is not there");
        let mut playlists = Vec::new();
        let mut unreadable = Vec::new();
        for path in playlist_files {
            match playlist::parse(&path) {
                Ok(list) => playlists.push(list),
                Err(error) => unreadable.push(error),
            }
        }
        playlists.sort_by(|a, b| fold(&a.name).cmp(&fold(&b.name)).then_with(|| a.path.cmp(&b.path)));
        tell(ScanNews::Playlists(playlists));
        // The songs go first: they are worth more than saving them.
        tell(ScanNews::Songs(songs.iter().map(|c| c.song.clone()).collect()));
        // A bad playlist does not make the disk or its songs unavailable.
        for error in unreadable {
            tell(ScanNews::Failed(format!("{error:#}")));
        }
        if fresh > 0 || songs.len() != before || is_disk != was_disk {
            self.remember(is_disk, &songs)
                .context("what was read could not be saved")?;
        }
        Ok(())
    }

    /// Read again what mutty itself has changed, so that nothing shows as it was
    /// until the folder is read. Tells those songs as they are now.
    pub fn amend(&self, changed: &[PathBuf]) -> Vec<Arc<Song>> {
        let ours: Vec<&PathBuf> = changed.iter().filter(|path| path.starts_with(&self.folder)).collect();
        if ours.is_empty() {
            return Vec::new();
        }
        let (is_disk, mut known) = self.remembered();
        // Without anything kept all of it is read anyway.
        let is_kept = !known.is_empty();
        let mut read = Vec::new();
        let mut covers = HashMap::new();
        for path in ours {
            known.remove(path);
            let folder = path.parent().unwrap_or(&self.folder);
            let beside = covers
                .entry(folder)
                .or_insert_with(|| art::beside(folder).and_then(Beside::new));
            if let Ok(meta) = fs::symlink_metadata(path)
                && let Ok(song) = self.read(path, beside.as_ref())
            {
                read.push(Arc::new(song.clone()));
                known.insert(path.clone(), Cached::new(song, stamp(&meta), beside.as_ref()));
            }
        }
        if is_kept {
            // The scan that comes next finds out by itself.
            let _ = self.remember(is_disk, &known.into_values().collect::<Vec<_>>());
        }
        read
    }

    /// A song and its cover, for which its file is opened once if all is well.
    /// An error is the disk's, and the song is tried again the next time.
    fn read(&self, path: &Path, beside: Option<&Beside>) -> io::Result<Song> {
        let (file, own) = match tags(path, ParseOptions::new(), &self.disk)? {
            Some(file) => {
                let own = art::own_picture(&file).map(|picture| self.covers.keep(picture, path));
                (Some(file), own)
            }
            // A damaged picture is no reason to do without the tags.
            None => {
                let without = ParseOptions::new().read_cover_art(false);
                (tags(path, without, &self.disk)?, None)
            }
        };
        let beside = || beside.map_or(Some(Art::NONE), |beside| beside.art(&self.covers, path, &self.disk));
        let art = own.filter(|art| !art.is_none()).or_else(beside);
        Ok(Song {
            art,
            ..read_song(path, &self.folder, file)
        })
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Whether the folder was where a disk begins, and the songs in it.
    fn remembered(&self) -> (bool, HashMap<PathBuf, Cached>) {
        let kept: (bool, Vec<Cached>) = read_kept(&self.cache, CACHE_VERSION).unwrap_or_default();
        let songs = kept.1.into_iter().map(|mut c| {
            Arc::make_mut(&mut c.song).art = c.art;
            (c.song.path.clone(), c)
        });
        let songs: HashMap<PathBuf, Cached> = songs.collect();
        self.meet(songs.values());
        (kept.0, songs)
    }

    fn meet<'a>(&self, songs: impl IntoIterator<Item = &'a Cached>) {
        let known = |c: &Cached| Some((c.art?, c.song.path.clone()));
        self.covers.meet(songs.into_iter().filter_map(known));
    }

    fn remember(&self, is_disk: bool, songs: &[Cached]) -> Result<()> {
        write_whole(&self.cache, &pack(CACHE_VERSION, &(is_disk, songs))?)
    }

    /// Audio files below a folder, in the order of their names, and those `so_far`
    /// after each folder. Hidden folders, links, other disks and copies set aside
    /// by syncing stay out.
    fn walk(
        &self,
        folder: &Path,
        disk: u64,
        out: &mut Vec<Found>,
        playlists: &mut Vec<PathBuf>,
        so_far: &mut impl FnMut(&[Found]),
    ) {
        let (mut songs, mut folders, mut others) = (Vec::new(), Vec::new(), Vec::new());
        for entry in entries(folder) {
            if self.stopped() {
                return;
            }
            // Of the entry itself, so a link is seen as a link. A file that went
            // away in the meantime has none.
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            if meta.is_file() && is_set_aside(&path) {
                continue;
            }
            if meta.is_dir() && meta.dev() == disk {
                folders.push(path);
            } else if meta.is_file() && is_audio(&path) {
                songs.push((path, stamp(&meta)));
            } else if meta.is_file() && playlist::is_playlist(&path) {
                playlists.push(path);
            } else {
                others.push(path);
            }
        }
        let beside = art::best(others).and_then(Beside::new).map(Arc::new);
        songs.sort_unstable();
        folders.sort_unstable();
        out.extend(songs.into_iter().map(|(path, stamp)| Found {
            path,
            stamp,
            beside: beside.clone(),
        }));
        so_far(out);
        for folder in folders {
            self.walk(&folder, disk, out, playlists, so_far);
        }
    }

    /// Every song, and how many of them had to be read: new and changed files
    /// only, on every core. When that takes a while, those still to come are told
    /// by their names or as they were.
    fn read_all(
        &self,
        files: Vec<Found>,
        mut known: HashMap<PathBuf, Cached>,
        is_disk: bool,
        tell: &impl Fn(ScanNews) -> bool,
    ) -> (Vec<Cached>, usize) {
        let mut songs = Vec::with_capacity(files.len());
        let (mut unread, mut replaced) = (Vec::new(), Vec::new());
        for found in files {
            let mut before = known.remove(&found.path);
            if let Some(c) = before.take_if(|c| c.is_fresh(&found)) {
                songs.push(c);
                continue;
            }
            if before.as_ref().is_some_and(|c| c.may_be_another(&found)) {
                replaced.push(found.path.clone());
            }
            let song = before.map_or_else(|| found.by_place(&self.folder).into(), |c| c.song);
            songs.push(Cached::unread(song));
            unread.push((songs.len() - 1, found));
        }
        if !replaced.is_empty() {
            tell(ScanNews::Replaced(replaced));
        }
        let jobs = in_turn(&unread);
        let next = AtomicUsize::new(0);
        let so_far = Mutex::new((songs, 0));
        let workers = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(unread.len());
        let work = || {
            while let Some((place, found)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                if self.stopped() {
                    return;
                }
                let beside = found.beside.as_deref();
                let song = self.read(&found.path, beside);
                let (songs, read) = &mut *so_far.lock().unwrap_or_else(PoisonError::into_inner);
                if let Ok(song) = song {
                    songs[*place] = Cached::new(song, found.stamp, beside);
                }
                *read += 1;
            }
        };
        std::thread::scope(|scope| {
            let (at_work, all_done) = mpsc::channel::<()>();
            for _ in 0..workers {
                let at_work = at_work.clone();
                scope.spawn(move || {
                    work();
                    drop(at_work);
                });
            }
            drop(at_work);
            let (start, mut wait, mut save) = (Instant::now(), PATIENCE, SAVE);
            while all_done.recv_timeout(wait) == Err(RecvTimeoutError::Timeout) {
                let (songs, read) = &*so_far.lock().unwrap_or_else(PoisonError::into_inner);
                tell(ScanNews::Reading(songs.iter().map(|c| c.song.clone()).collect(), *read));
                wait = PACE;
                // The last save tells when it goes wrong.
                if start.elapsed() >= save && !self.stopped() {
                    let _ = self.remember(is_disk, songs);
                    save = start.elapsed() + SAVE.max(start.elapsed() / 8);
                }
            }
        });
        let (songs, ..) = so_far.into_inner().unwrap_or_else(PoisonError::into_inner);
        (songs, unread.len())
    }
}

/// The order in which to read songs: one of each folder, so that every record
/// soon has its name and its cover, and then the others.
fn in_turn(unread: &[(usize, Found)]) -> Vec<&(usize, Found)> {
    let folders = || unread.chunk_by(|(_, a), (_, b)| a.path.parent() == b.path.parent());
    let firsts = folders().map(|songs| &songs[0]);
    firsts.chain(folders().flat_map(|songs| &songs[1..])).collect()
}

/// What an earlier run kept, if it was written in the same form.
pub fn read_kept<T: DeserializeOwned>(path: &Path, version: u32) -> Option<T> {
    unpack(version, &fs::read(path).ok()?)
}

pub fn unpack<T: DeserializeOwned>(version: u32, bytes: &[u8]) -> Option<T> {
    let (written, rest) = postcard::take_from_bytes::<u32>(bytes).ok()?;
    (written == version).then(|| postcard::from_bytes(rest).ok())?
}

/// What `read_kept` and `unpack` read.
pub fn pack(version: u32, what: &(impl Serialize + ?Sized)) -> Result<Vec<u8>> {
    let mut bytes = postcard::to_stdvec(&version)?;
    bytes.extend(postcard::to_stdvec(what)?);
    Ok(bytes)
}

/// Wait until no other player has this file locked. It stays locked for as long
/// as what is returned is kept. Rust's own lock is refused on Android by the
/// version that Termux has.
pub fn lock(path: &Path) -> io::Result<fs::File> {
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)?;
    Ok(file)
}

/// Write beside the file and rename, so a crash leaves the old one.
pub fn write_whole(path: &Path, bytes: &[u8]) -> Result<()> {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let parent = path.parent().context("no parent folder")?;
    fs::create_dir_all(parent)?;
    let (part, mut file) = loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let part = parent.join(format!(".mutty-{}-{count}.part", std::process::id()));
        match fs::File::create_new(&part) {
            Ok(file) => break (part, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };
    file.write_all(bytes)
        .and_then(|()| fs::rename(&part, path))
        .inspect_err(|_| {
            // The original write error is more useful than a cleanup failure.
            let _ = fs::remove_file(&part);
        })?;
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

/// Whether this is a version that Syncthing set aside, as
/// `name.sync-conflict-DATE-TIME-DEVICE.ext`, beside the `name.ext` it kept.
/// When that one is gone, the copy is all there is and counts as any file.
fn is_set_aside(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some((stem, mark)) = name.rsplit_once(".sync-conflict-") else {
        return false;
    };
    let Some((mark, extension)) = mark.rsplit_once('.') else {
        return false;
    };
    let mut parts = mark.split('-');
    let mut is_number = |digits| {
        let part = parts.next().unwrap_or_default();
        part.len() == digits && part.bytes().all(|b| b.is_ascii_digit())
    };
    if !is_number(8) || !is_number(6) {
        return false;
    }
    // The beginning of the device's name, empty if unknown. Older versions leave
    // it out.
    let is_device =
        |part: &str| matches!(part.len(), 0 | 7) && part.bytes().all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7'));
    if !parts.next().is_none_or(is_device) || parts.next().is_some() {
        return false;
    }
    // A link is not read as a song, so it cannot stand for the copy.
    let kept = path.with_file_name(format!("{stem}.{extension}"));
    fs::symlink_metadata(kept).is_ok_and(|meta| meta.is_file())
}

/// Whether a disk begins at a folder that is on this one.
fn is_disk(folder: &Path, disk: u64) -> bool {
    let above = folder.parent().and_then(|above| fs::metadata(above).ok());
    above.is_some_and(|above| above.dev() != disk)
}

/// Whether there are songs in a folder or anywhere below it, as far as one can
/// see at a glance.
pub fn holds_songs(folder: &Path) -> bool {
    fn look(folder: &Path, disk: u64, until: Instant) -> bool {
        let mut below = Vec::new();
        for entry in entries(folder) {
            if Instant::now() >= until {
                return false;
            }
            match entry.metadata() {
                Ok(meta) if meta.is_file() && is_audio(&entry.path()) => return true,
                Ok(meta) if meta.is_dir() && meta.dev() == disk => below.push(entry.path()),
                _ => {}
            }
        }
        below.iter().any(|folder| look(folder, disk, until))
    }
    fs::metadata(folder).is_ok_and(|meta| look(folder, meta.dev(), Instant::now() + GLANCE))
}

/// A file's tags, or `None` when it has none that can be made out. An error is
/// the disk's.
pub fn tags(path: &Path, options: ParseOptions, disk: &Disk) -> io::Result<Option<TaggedFile>> {
    let read = || {
        let mut probe = probe(BufReader::new(disk.open(path)?))?;
        if let Some(kind) = FileType::from_path(path) {
            probe = probe.set_file_type(kind);
        }
        probe.options(options).guess_file_type()?.read()
    };
    let why = match contain(read) {
        Some(Ok(file)) => return Ok(Some(file)),
        Some(Err(why)) => why,
        None => return Ok(None),
    };
    let mut cause: Option<&(dyn Error + 'static)> = Some(&why);
    while let Some(why) = cause {
        // One without a number is that a file ended too early, or the like.
        if let Some(number) = why.downcast_ref().and_then(io::Error::raw_os_error) {
            return Err(io::Error::from_raw_os_error(number));
        }
        cause = why.source();
    }
    Ok(None)
}

/// A song from its tags; what they leave out comes from the file's place.
fn read_song(path: &Path, within: &Path, file: Option<TaggedFile>) -> Song {
    let place = by_place(path, within);
    let size = path.metadata().map_or(0, |m| m.len());
    let song = match file {
        Some(file) => song(&file, place),
        None => place,
    };
    Song { size, ..song }
}

/// A FLAC can have a legacy ID3 tag ahead of its own comments. A v2.4 footer
/// puts the FLAC signature ten bytes beyond the position the probe expects.
fn probe<R: Read + Seek>(mut reader: R) -> io::Result<Probe<R>> {
    let mut header = [0; 10];
    let len = reader.read(&mut header)?;
    if len == header.len()
        && header[3] == 4
        && header[5] & 0x10 != 0
        && let Some(span) = crate::tags::id3_span(&header)
        && span > 0
    {
        reader.seek(SeekFrom::Start(span as u64))?;
        let mut signature = [0; 4];
        if reader.read(&mut signature)? == 4 && &signature == b"fLaC" {
            reader.seek(SeekFrom::Start(span as u64))?;
            return Ok(Probe::with_file_type(reader, FileType::Flac));
        }
    }
    reader.rewind()?;
    Ok(Probe::new(reader))
}

/// A song from a file that is in memory, and whether its date is that of the
/// first release. `None` when it cannot be read.
pub fn read_bytes(place: Song, bytes: &[u8]) -> Option<(Song, bool)> {
    read_from(place, Cursor::new(bytes))
}

pub fn read_from(place: Song, reader: impl io::Read + io::Seek) -> Option<(Song, bool)> {
    let options = ParseOptions::new().read_cover_art(false);
    let read = || {
        let file = probe(reader).ok()?.options(options).guess_file_type();
        file.ok()?.read().ok()
    };
    let file = contain(read)??;
    let is_first = main_tag(&file).is_some_and(has_first_date);
    Some((song(&file, place), is_first))
}

fn main_tag(file: &TaggedFile) -> Option<&Tag> {
    file.primary_tag().or_else(|| file.first_tag())
}

fn song(file: &TaggedFile, place: Song) -> Song {
    let tag = main_tag(file);
    let text = |key: ItemKey| tag.and_then(|t| t.get_string(key)).map(clean).filter(|s| !s.is_empty());
    let (artist, album_artist) = (text(ItemKey::TrackArtist), text(ItemKey::AlbumArtist));
    let (artist, album_artist) = (artist.clone().or(album_artist.clone()), album_artist.or(artist));
    let artist = artist.unwrap_or(place.artist);
    let album = text(ItemKey::AlbumTitle).unwrap_or(place.album);
    let no = tag.and_then(Tag::track).map_or(place.no, |no| number(Some(no)));
    let sound = file.properties();
    let title = text(ItemKey::TrackTitle).map(|title| bare_title(&title, &artist, &album, no).to_string());
    Song {
        title: title.unwrap_or(place.title),
        album_artist: album_artist.unwrap_or_else(|| artist.clone()),
        artist,
        album,
        date: tag.and_then(date),
        genre: text(ItemKey::Genre).unwrap_or_default(),
        disc: number(tag.and_then(Tag::disk)).max(1),
        no,
        secs: sound.duration().as_secs_f64(),
        format: format(file.file_type()).to_string(),
        kbps: sound.audio_bitrate().or(sound.overall_bitrate()).unwrap_or(0),
        hertz: sound.sample_rate().unwrap_or(0),
        size: 0,
        art: place.art,
        path: place.path,
    }
}

/// A song by itself, as when it was named on the command line, without its cover.
/// One that cannot be read goes by its place.
pub fn read_alone(file: &Path) -> Song {
    let within = above(file);
    let found = tags(file, ParseOptions::new().read_cover_art(false), &Disk::default());
    read_song(file, within, found.ok().flatten())
}

/// Where the music begins for a file of which that is not known.
fn above(file: &Path) -> &Path {
    file.ancestors().nth(2).unwrap_or(file)
}

fn format(kind: FileType) -> &'static str {
    match kind {
        FileType::Aac => "AAC",
        FileType::Aiff => "AIFF",
        FileType::Ape => "APE",
        FileType::Flac => "FLAC",
        FileType::Mpeg => "MP3",
        // What is inside, AAC or ALAC, shows once it plays.
        FileType::Mp4 => "M4A",
        FileType::Mpc => "MPC",
        FileType::Opus => "Opus",
        FileType::Vorbis => "Vorbis",
        FileType::Wav => "WAV",
        FileType::WavPack => "WV",
        _ => "",
    }
}

/// Who a song is by when nothing says it.
pub const UNKNOWN: &str = "Unknown artist";

/// What a file's place says about it: "Artist/Album/07 - Title.opus".
pub fn by_place(path: &Path, within: &Path) -> Song {
    let mut above = path.ancestors().skip(1).take_while(|folder| *folder != within);
    let mut name = || Some(clean(&above.next()?.file_name()?.to_string_lossy()));
    let album = name().unwrap_or_default();
    let artist = name().unwrap_or_else(|| UNKNOWN.to_string());
    let stem = clean(&path.file_stem().unwrap_or_default().to_string_lossy());
    let (no, title) = numbered(&stem);
    Song {
        path: path.to_path_buf(),
        title: title.to_string(),
        album_artist: artist.clone(),
        artist,
        album,
        date: None,
        genre: String::new(),
        disc: 1,
        no,
        secs: 0.0,
        format: String::new(),
        kbps: 0,
        hertz: 0,
        size: 0,
        art: None,
    }
}

/// "07 Title", "7. Title" and "7 - Title" are numbered; "99 Luftballons" is not.
fn numbered(stem: &str) -> (u16, &str) {
    let rest = stem.trim_start_matches(|c: char| c.is_ascii_digit());
    let title = rest.trim_start_matches([' ', '.', '-', '_']);
    let (digits, between) = (&stem[..stem.len() - rest.len()], &rest[..rest.len() - title.len()]);
    let loose = between.is_empty() || between == " " && !digits.starts_with('0');
    match digits.parse() {
        Ok(no) if !loose && !title.is_empty() && digits.len() <= 3 => (no, title),
        _ => (0, stem),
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

/// The day a song came out. What yt-dlp saves carries the day of the upload as
/// its date; the release, where it is known, stands among the notes.
fn date(tag: &Tag) -> Option<Date> {
    let text = |key: ItemKey| tag.get_string(key);
    let (released, is_upload) = noted(tag);
    let tagged = text(ItemKey::RecordingDate)
        .or_else(|| text(ItemKey::Year))
        .filter(|_| !is_upload);
    let dates = [text(ItemKey::OriginalReleaseDate), released, tagged];
    dates.into_iter().flatten().find_map(Date::parse)
}

/// What the notes of yt-dlp tell: the release, and whether the date is that of
/// the upload.
fn noted(tag: &Tag) -> (Option<&str>, bool) {
    let notes = || {
        tag.get_strings(ItemKey::Comment)
            .chain(tag.get_strings(ItemKey::Description))
    };
    let released = notes()
        .flat_map(str::lines)
        .find_map(|line| line.strip_prefix("Released on: "))
        // Written so when only the year is known.
        .map(|day| day.strip_suffix("-01-01").unwrap_or(day));
    (released, notes().any(|note| note.contains("youtube.com/watch")))
}

/// Whether `date` goes by the first release, or would if there was one.
fn has_first_date(tag: &Tag) -> bool {
    let (released, is_upload) = noted(tag);
    tag.get(ItemKey::OriginalReleaseDate).is_some() || released.is_some() || is_upload
}

#[cfg(test)]
mod tests {
    use lofty::tag::TagType;

    use super::*;
    use crate::art::tests::png;
    use crate::folder::Folder;
    use crate::tags::tests::flac;

    fn song(artist: &str, year: u16, album: &str, no: u16) -> Song {
        let path = PathBuf::from(format!("/{artist}/{album}/{no}"));
        Song {
            title: format!("Song {no}"),
            artist: artist.into(),
            album_artist: artist.into(),
            album: album.into(),
            date: Date::parse(&year.to_string()),
            no,
            secs: 60.0,
            ..by_place(&path, Path::new("/"))
        }
    }

    #[test]
    fn dates_are_read_as_far_as_they_make_sense() {
        let told = |text: &str| Date::parse(text).map(|d| d.to_string()).unwrap_or_default();
        assert_eq!(told("20221115"), "15 Nov 2022");
        assert_eq!(told("2008-05-05T00:00:00Z"), "5 May 2008");
        assert_eq!(told("1981-09"), "Sep 1981");
        assert_eq!(told("1973"), "1973");
        assert_eq!(told("1973-00-00"), "1973");
        assert_eq!(told("1973, remastered"), "1973");
        let written = |text: &str| Date::parse(text).unwrap().written();
        assert_eq!(
            ["20080505", "1981-09", "1973-00-00"].map(written),
            ["2008-05-05", "1981-09", "1973"]
        );
        assert_eq!(told("May 1973"), "");
        assert_eq!(told("197é"), "");
        assert_eq!(told("1973é"), "1973");
    }

    #[test]
    fn the_day_of_an_upload_is_not_a_release() {
        let told = |items: &[(ItemKey, &str)]| {
            let mut tag = Tag::new(TagType::VorbisComments);
            for (key, text) in items {
                tag.insert_text(*key, text.to_string());
            }
            date(&tag).map(|d| d.to_string()).unwrap_or_default()
        };
        let day = (ItemKey::RecordingDate, "20160406");
        let link = "https://www.youtube.com/watch?v=x";
        let notes = format!("OK Computer\n\nReleased on: 1997-05-28\n\nAuto-generated;{link}");
        assert_eq!(told(&[day]), "6 Apr 2016");
        assert_eq!(told(&[day, (ItemKey::Comment, &notes)]), "28 May 1997");
        assert_eq!(told(&[day, (ItemKey::Comment, "Released on: 1981-01-01")]), "1981");
        assert_eq!(told(&[day, (ItemKey::Comment, link)]), "");
        assert_eq!(told(&[day, (ItemKey::OriginalReleaseDate, "1997")]), "1997");
    }

    #[test]
    fn records_stay_whole_and_in_order() {
        let mut stray = song("The Beta Band", 1999, "Second", 2);
        stray.date = Date::parse("1997");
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
        let second = song("The Beta Band", 1999, "Second", 2);
        // Nothing is known of its cover before one of its songs has been read.
        assert_eq!(library.arts().get(&second.record()), None);
        let art = Some(Art::NONE);
        let library = Library::new([Arc::new(Song { art, ..second.clone() })]);
        assert_eq!(library.arts().get(&second.record()), art.as_ref());
    }

    #[test]
    fn a_timestamp_outside_the_cache_range_is_never_fresh() {
        assert_eq!(changed_at(i64::MAX, 0), UNREAD);
        assert_eq!(changed_at(i64::MIN, 0), UNREAD);
        assert_eq!(changed_at(-1, 999_999_999), -1);
        let mut old = song("x", 2000, "y", 1);
        old.art = Some(Art::NONE);
        let cached = Cached::new(old.clone(), (UNREAD, 3), None);
        let found = Found {
            path: old.path,
            stamp: (UNREAD, 3),
            beside: None,
        };
        assert!(!cached.is_fresh(&found));
    }

    #[test]
    fn a_failed_cache_replace_leaves_no_partial_file() {
        let (folder, _) = music("failed-cache", &[("song", b"")]);
        let path = folder.join("music");
        let result = write_whole(&path, b"partial");
        let count = fs::read_dir(&*folder).unwrap().count();
        assert!(result.is_err());
        assert_eq!(count, 1);
    }

    #[test]
    fn what_was_read_is_there_the_next_time() {
        use std::os::unix::ffi::OsStrExt;

        let folder = Folder::new("mutty-cache");
        let mut odd = song("x", 2000, "y", 1);
        odd.path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/not \xff text.mp3"));
        let scanner = Scanner {
            folder: PathBuf::from("/"),
            cache: folder.join("deep/enough"),
            covers: Arc::new(Store::new(folder.join("covers"))),
            stop: Arc::default(),
            disk: Arc::default(),
        };
        odd.art = Some(Art::NONE);
        let cached = Cached::new(odd.clone(), (5, 6), None);
        scanner.remember(true, &[cached]).unwrap();
        let (was_disk, songs) = scanner.remembered();
        assert!(was_disk);
        assert_eq!(*songs[&odd.path].song, odd);
    }

    /// A folder of music with these files in it, and a scanner for it.
    fn music(name: &str, files: &[(&str, &[u8])]) -> (Folder, Scanner) {
        let folder = Folder::new(&format!("mutty-{name}"));
        for (file, bytes) in files {
            let file = folder.join("music").join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, bytes).unwrap();
        }
        let scanner = Scanner {
            folder: folder.join("music"),
            cache: folder.join("cache"),
            covers: Arc::new(Store::new(folder.join("covers"))),
            stop: Arc::default(),
            disk: Arc::default(),
        };
        (folder, scanner)
    }

    /// The songs of a folder once it has been read.
    fn read(scanner: &Scanner) -> Vec<Arc<Song>> {
        let (tx, rx) = mpsc::channel::<Scanned>();
        scanner.run(&tx);
        match rx.try_iter().last().unwrap().news {
            ScanNews::Songs(songs) => songs,
            _ => panic!("not all of it has been read"),
        }
    }

    #[test]
    fn only_a_copy_beside_a_real_file_is_set_aside() {
        let copy = "1.sync-conflict-20261229-213814-K2TKLRR.flac";
        let (_folder, scanner) = music(
            "no-conflict",
            &[
                ("1.flac", b"new"),
                ("1.sync-conflict-remix.flac", b"a song of its own"),
                ("1.sync-conflict-20261229-213814-remix.flac", b"another"),
                ("b/elsewhere.flac", b"far away"),
                (&format!("b/{copy}"), b"all that is read"),
            ],
        );
        let inside = scanner.folder.join("b");
        std::os::unix::fs::symlink(inside.join("elsewhere.flac"), inside.join("1.flac")).unwrap();
        let songs = read(&scanner);
        let mut names: Vec<_> = songs
            .iter()
            .map(|s| s.path.file_name().unwrap().to_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "1.flac",
                copy,
                "1.sync-conflict-20261229-213814-remix.flac",
                "1.sync-conflict-remix.flac",
                "elsewhere.flac"
            ]
        );
    }

    #[test]
    fn a_copy_that_syncing_set_aside_is_left_out_while_the_file_is_there() {
        let (folder, scanner) = music(
            "conflict",
            &[
                ("a/1.flac", b"new"),
                ("a/1.sync-conflict-20261229-213814-K2TKLRR.flac", b"old"),
                ("a/2.sync-conflict-20261229-213814-K2TKLRR.flac", b"all that is left"),
                ("mix.m3u8", b"a/1.flac\n"),
                ("mix.sync-conflict-20261229-213814-K2TKLRR.m3u8", b"a/1.flac\n"),
            ],
        );
        let disk = fs::metadata(folder.join("music")).unwrap().dev();
        let (mut found, mut playlists) = (Vec::new(), Vec::new());
        scanner.walk(&scanner.folder, disk, &mut found, &mut playlists, &mut |_| {});
        let songs: Vec<_> = found.iter().map(|f| f.path.file_name().unwrap()).collect();
        assert_eq!(songs, ["1.flac", "2.sync-conflict-20261229-213814-K2TKLRR.flac"]);
        assert_eq!(playlists, [scanner.folder.join("mix.m3u8")]);
    }

    #[test]
    fn a_song_has_its_size_before_it_is_read() {
        let (_folder, scanner) = music("size", &[("1.flac", b"no sound")]);
        scanner.disk.leave_to(Some(Path::new("/another")));
        let (tx, rx) = mpsc::channel::<Scanned>();
        std::thread::scope(|scope| {
            scope.spawn(|| scanner.run(&tx));
            let early = rx.recv_timeout(Duration::from_secs(10)).map(|scanned| scanned.news);
            scanner.disk.leave_to(None);
            let Ok(ScanNews::Reading(songs, 0)) = early else {
                panic!("it did not wait")
            };
            // What is heard of it meanwhile holds once it is read.
            assert_eq!(songs[0].size, 8);
        });
    }

    #[test]
    fn a_song_with_a_damaged_picture_keeps_its_name() {
        // An MP3 file of a few silent frames.
        let mp3 = |encoding: u8| {
            let frame = |id: &[u8], what: &[u8]| [id, &(what.len() as u32).to_be_bytes(), &[0; 2], what].concat();
            let picture = [&[encoding][..], b"image/png\0\x03\0", &png(8, |_, _| [200, 20, 30])].concat();
            let tag = [frame(b"TIT2", b"\0Run"), frame(b"APIC", &picture)].concat();
            let size = [tag.len() >> 21, tag.len() >> 14, tag.len() >> 7, tag.len()].map(|part| part as u8 & 127);
            let sound = [&[0xff, 0xfb, 0x90, 0][..], &[0; 413]].concat().repeat(9);
            [b"ID3\x03\0\0", &size[..], &tag, &sound].concat()
        };
        let blue = png(8, |_, _| [20, 30, 200]);
        let files = [
            ("a/1.mp3", mp3(0)),
            ("a/2.mp3", mp3(9)),
            ("b/3.mp3", mp3(9)),
            ("a/cover.png", blue),
        ];
        let files = files.each_ref().map(|(name, file)| (*name, &file[..]));
        let (_folder, scanner) = music("damaged", &files);
        let songs = read(&scanner);
        assert!(songs.iter().all(|song| song.title == "Run" && song.secs > 0.0));
        // The one beside it stands in, as for a song that carries none.
        let art = |picture: &[u8]| scanner.covers.keep(picture, Path::new("1"));
        let red = art(&png(8, |_, _| [200, 20, 30]));
        assert_eq!(
            [0, 1, 2].map(|at| songs[at].art.unwrap()),
            [red, art(files[3].1), Art::NONE]
        );
    }

    #[test]
    fn a_cover_that_could_not_be_read_is_tried_again() {
        let red = png(8, |_, _| [200, 20, 30]);
        let song = flac(&["TITLE=Run"]);
        let (_folder, scanner) = music("again", &[("1.flac", &song), ("cover.png", &red)]);
        let art = read(&scanner)[0].art;
        assert!(art.is_some_and(|art| !art.is_none()));
        let (_, known) = scanner.remembered();
        let without = known.into_values().map(|known| Cached { art: None, ..known });
        scanner.remember(false, &without.collect::<Vec<_>>()).unwrap();
        assert_eq!(read(&scanner)[0].art, art);
        // As it is not known when the disk fails.
        let beside = Beside::new(scanner.folder.join("cover.png")).unwrap();
        fs::remove_file(&beside.file).unwrap();
        assert_eq!(beside.art(&scanner.covers, Path::new("1"), &scanner.disk), None);
        // Nor is anything of a song then, unlike one that has no tags.
        fs::write(scanner.folder.join("2.flac"), "no sound").unwrap();
        assert!(scanner.read(&scanner.folder.join("2.flac"), None).is_ok());
        assert!(scanner.read(&scanner.folder.join("3.flac"), None).is_err());
        assert!(scanner.read(&scanner.folder, None).is_err());
    }

    #[test]
    fn a_lost_copy_comes_back_from_a_song_that_is_still_there() {
        let (song, red) = (flac(&["TITLE=Run"]), png(8, |_, _| [200, 20, 30]));
        let files = ["a/1.flac", "b/1.flac"].map(|file| (file, &song[..]));
        let covers = ["a/cover.png", "b/cover.png"].map(|file| (file, &red[..]));
        for gone in ["a", "b"] {
            let (folder, scanner) = music("lost", &[files, covers].concat());
            let art = read(&scanner)[0].art.unwrap();
            fs::remove_dir_all(scanner.folder.join(gone)).unwrap();
            fs::remove_dir_all(folder.join("covers")).unwrap();
            read(&scanner);
            assert!(!scanner.covers.open(art).is_bare(), "without {gone}");
        }
    }

    #[test]
    fn one_song_of_each_folder_is_read_before_the_others() {
        let files = [
            "b/1.mp3",
            "a/2.mp3",
            "a/1.mp3",
            "3.mp3",
            "a/c/4.mp3",
            "a/c/5.mp3",
            ".d/6.mp3",
        ];
        let (folder, scanner) = music("turn", &files.map(|file| (file, &b"no sound"[..])));
        let disk = fs::metadata(&*folder).unwrap().dev();
        let (mut found, mut playlists, mut so_far) = (Vec::new(), Vec::new(), Vec::new());
        scanner.walk(&scanner.folder, disk, &mut found, &mut playlists, &mut |found| {
            so_far.push(found.len())
        });
        assert_eq!(so_far, [1, 3, 5, 6]);
        let unread: Vec<_> = found.into_iter().enumerate().collect();
        let name = |(_, found): &&(usize, Found)| found.path.strip_prefix(&scanner.folder).unwrap().to_path_buf();
        let order: Vec<_> = in_turn(&unread).iter().map(name).collect();
        let wanted = ["3.mp3", "a/1.mp3", "a/c/4.mp3", "b/1.mp3", "a/2.mp3", "a/c/5.mp3"];
        assert_eq!(order, wanted.map(PathBuf::from));
    }

    #[test]
    fn a_changed_song_is_what_it_was_until_it_has_been_read() {
        let [old, new] = ["TITLE=Run", "TITLE=Hide"].map(|title| flac(&[title]));
        let red = png(8, |_, _| [200, 20, 30]);
        let (_folder, mut scanner) = music("until", &[("1.flac", &old), ("cover.png", &red)]);
        let before = read(&scanner);
        let song = scanner.folder.join("1.flac");
        fs::write(&song, new).unwrap();
        // One that was told to stop reads nothing.
        scanner.stop = Arc::new(AtomicBool::new(true));
        let found = Found {
            stamp: stamp(&fs::metadata(&song).unwrap()),
            path: song.clone(),
            beside: None,
        };
        let known = scanner.remembered().1;
        let (songs, fresh) = scanner.read_all(vec![found], known, false, &|_| true);
        assert_eq!((&songs[0].song, songs[0].art, fresh), (&before[0], before[0].art, 1));
        // What mutty has changed itself shows at once, with its cover.
        scanner.amend(std::slice::from_ref(&song));
        let known = &scanner.remembered().1[&song];
        assert_eq!((known.song.title.as_str(), known.art), ("Hide", before[0].art));
    }

    #[test]
    fn another_cover_beside_songs_is_noticed() {
        let song = flac(&["TITLE=Run"]);
        let files = ["1.flac", "2.flac", "inner/3.flac"].map(|file| (file, &song[..]));
        let (folder, scanner) = music("beside", &files);
        let (music, covers) = (&scanner.folder, &scanner.covers);
        let arts = || read(&scanner).iter().map(|song| song.art.unwrap()).collect::<Vec<_>>();
        assert_eq!(arts(), [Art::NONE; 3]);
        let [red, blue] = [[200, 20, 30], [20, 30, 200]].map(|color| png(8, |_, _| color));
        for picture in [&red, &blue] {
            // Both are as large, and only a moment lies between them. The clock of
            // some disks goes by a few thousandths of a second.
            std::thread::sleep(Duration::from_millis(20));
            fs::write(music.join("folder.png"), picture).unwrap();
            let art = covers.keep(picture, music);
            // One folder further down it says nothing.
            assert_eq!(arts(), [art, art, Art::NONE]);
        }
        // A better name goes first, also as a link to a file elsewhere.
        fs::write(folder.join("red.png"), &red).unwrap();
        std::os::unix::fs::symlink(folder.join("red.png"), music.join("cover.png")).unwrap();
        assert_eq!(arts()[0], covers.keep(&red, music));
        for name in ["cover.png", "folder.png"] {
            fs::remove_file(music.join(name)).unwrap();
        }
        assert_eq!(arts(), [Art::NONE; 3]);
    }

    #[test]
    fn a_folder_emptied_by_hand_is_no_disk_that_is_away() {
        let folder = Folder::new("mutty-emptied");
        fs::create_dir(folder.join("music")).unwrap();
        let scanner = Scanner {
            folder: folder.join("music"),
            cache: folder.join("cache"),
            covers: Arc::new(Store::new(folder.join("covers"))),
            stop: Arc::default(),
            disk: Arc::default(),
        };
        // What is told at the end, with one song known from before.
        let told = |was_disk: bool| {
            let known = Cached::new(song("x", 2000, "y", 1), (5, 6), None);
            scanner.remember(was_disk, &[known]).unwrap();
            let (tx, rx) = mpsc::channel::<Scanned>();
            scanner.run(&tx);
            match rx.try_iter().last().unwrap().news {
                ScanNews::Songs(songs) => Ok(songs.len()),
                ScanNews::Failed(why) => Err(why),
                ScanNews::Reading(..) | ScanNews::Playlists(..) | ScanNews::Replaced(..) => {
                    panic!("it is still reading")
                }
            }
        };
        assert!(told(true).unwrap_err().starts_with("the disk is not there"));
        // One that may come back is not forgotten.
        assert_eq!(scanner.remembered().1.len(), 1);
        assert_eq!(told(false), Ok(0));
        assert_eq!(scanner.remembered().1.len(), 0);
    }

    #[test]
    fn a_place_tells_who_and_what() {
        let told = |path: &str| {
            let s = by_place(Path::new(path), Path::new("/music"));
            (s.artist, s.album, s.no, s.title)
        };
        let words = |a: &str, b: &str, no, t: &str| (a.to_string(), b.to_string(), no, t.to_string());
        assert_eq!(
            told("/music/Mina/Tides/07 - Lamp.opus"),
            words("Mina", "Tides", 7, "Lamp")
        );
        assert_eq!(
            told("/music/Tides/07 Lamp.mp3"),
            words("Unknown artist", "Tides", 7, "Lamp")
        );
        assert_eq!(
            told("/music/99 Luftballons.mp3"),
            words("Unknown artist", "", 0, "99 Luftballons")
        );
        assert_eq!(told("/music/1999.mp3"), words("Unknown artist", "", 0, "1999"));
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
