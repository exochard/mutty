//! Songs: finding them in folders, reading their tags, and keeping what was read
//! so the next start does not read it again.

use std::collections::HashMap;
use std::fs::{self, DirEntry, Metadata};
use std::io::{Cursor, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use lofty::config::ParseOptions;
use lofty::file::{FileType, TaggedFile};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag};
use serde::de::DeserializeOwned;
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
}

impl Song {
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

    /// Whose record it is, without case, accents or a leading "the".
    pub fn owner(&self) -> String {
        let name = fold(&self.album_artist);
        name.strip_prefix("the ").unwrap_or(&name).to_string()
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

/// So many songs tell which cover is that of their record.
const SAMPLES: usize = 5;

/// Sorted by artist, year, album, disc and number.
#[derive(Debug, Default)]
pub struct Library(pub Vec<Listed>);

impl Library {
    /// The first song of every record and some more of them, by what
    /// `Song::record` calls it.
    pub fn samples(&self) -> HashMap<String, Vec<PathBuf>> {
        let records = self.0.chunk_by(Listed::same_record);
        let some = |songs: &[Listed]| {
            let count = songs.len().min(SAMPLES);
            let at = |i: usize| i * (songs.len() - 1) / (count - 1).max(1);
            (
                record_name(&songs[0].owner, &songs[0].record),
                (0..count).map(|i| songs[at(i)].song.path.clone()).collect(),
            )
        };
        records.map(some).collect()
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
    Songs(Vec<Arc<Song>>),
    Failed(String),
}

const FORMATS: [&str; 14] = [
    "mp3", "flac", "ogg", "opus", "oga", "m4a", "m4b", "aac", "wav", "aiff", "aif", "wv", "ape", "mpc",
];

/// Reading that takes longer than this shows what there is so far, and then
/// again at every `PACE`.
const PATIENCE: Duration = Duration::from_millis(150);
const PACE: Duration = Duration::from_millis(400);
/// When to save for the first time while still reading; then at twice that, and so on.
const SAVE: Duration = Duration::from_secs(2);
/// How long to look for a first song when mutty starts inside a folder.
const GLANCE: Duration = Duration::from_millis(150);

/// Stands for the time of change of a file that has not been read.
const UNREAD: i64 = i64::MIN;
/// The cache is thrown away when its version differs.
pub const CACHE_VERSION: u32 = 7;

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
    /// Where to keep what was read.
    pub cache: PathBuf,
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
        let mut files = Vec::new();
        self.walk(&self.folder, disk, &mut files);
        let before = known.len();
        let (songs, fresh) = self.read_all(files, known, is_disk, tell);
        if self.stopped() {
            return Ok(());
        }
        // A disk that is not there today leaves an empty folder behind. Any other
        // has been emptied by hand.
        ensure!(is_disk || !was_disk || !songs.is_empty(), "the disk is not there");
        // The songs go first: they are worth more than saving them.
        tell(ScanNews::Songs(songs.iter().map(|c| c.song.clone()).collect()));
        if fresh > 0 || songs.len() != before || is_disk != was_disk {
            self.remember(is_disk, &songs)
                .context("what was read could not be saved")?;
        }
        Ok(())
    }

    /// Read again what mutty itself has changed, so that nothing shows as it was
    /// until the folder is read.
    pub fn amend(&self, changed: &[PathBuf]) -> Result<()> {
        let (is_disk, mut known) = self.remembered();
        let ours: Vec<&PathBuf> = changed.iter().filter(|path| path.starts_with(&self.folder)).collect();
        // Without anything kept all of it is read anyway.
        if known.is_empty() || ours.is_empty() {
            return Ok(());
        }
        for path in ours {
            known.remove(path);
            if let Ok(meta) = fs::symlink_metadata(path)
                && let Some(song) = read_song(path, &self.folder)
            {
                let (changed, size, song) = (meta.ctime(), meta.size(), Arc::new(song));
                known.insert(path.clone(), Cached { changed, size, song });
            }
        }
        self.remember(is_disk, &known.into_values().collect::<Vec<_>>())
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Whether the folder was where a disk begins, and the songs in it.
    fn remembered(&self) -> (bool, HashMap<PathBuf, Cached>) {
        let kept: (bool, Vec<Cached>) = read_kept(&self.cache, CACHE_VERSION).unwrap_or_default();
        let songs = kept.1.into_iter().map(|c| (c.song.path.clone(), c));
        (kept.0, songs.collect())
    }

    fn remember(&self, is_disk: bool, songs: &[Cached]) -> Result<()> {
        write_whole(&self.cache, &pack(CACHE_VERSION, &(is_disk, songs))?)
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
    /// only, on every core. When that takes a while, those still to come are
    /// told by their names.
    fn read_all(
        &self,
        files: Vec<(PathBuf, Metadata)>,
        mut known: HashMap<PathBuf, Cached>,
        is_disk: bool,
        tell: &impl Fn(ScanNews) -> bool,
    ) -> (Vec<Cached>, usize) {
        let mut songs = Vec::with_capacity(files.len());
        let mut unread = Vec::new();
        for (path, meta) in files {
            let (changed, size) = (meta.ctime(), meta.size());
            match known.remove(&path) {
                Some(c) if c.changed == changed && c.size == size => songs.push(c),
                _ => {
                    let song = Arc::new(by_place(&path, &self.folder));
                    unread.push((songs.len(), path, changed));
                    songs.push(Cached {
                        changed: UNREAD,
                        size,
                        song,
                    });
                }
            }
        }
        let next = AtomicUsize::new(0);
        let so_far = Mutex::new((songs, 0));
        let workers = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(unread.len());
        let work = || {
            while let Some((place, path, changed)) = unread.get(next.fetch_add(1, Ordering::Relaxed)) {
                if self.stopped() {
                    return;
                }
                let song = read_song(path, &self.folder);
                let (songs, read) = &mut *so_far.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(song) = song {
                    songs[*place].changed = *changed;
                    songs[*place].song = Arc::new(song);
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
                // Leaving early costs at most half of what has been read. The
                // last save tells when it goes wrong.
                if start.elapsed() >= save && !self.stopped() {
                    let _ = self.remember(is_disk, songs);
                    save *= 2;
                }
            }
        });
        let (songs, ..) = so_far.into_inner().unwrap_or_else(PoisonError::into_inner);
        (songs, unread.len())
    }
}

/// What an earlier run kept, if it was written in the same form.
pub fn read_kept<T: DeserializeOwned>(path: &Path, version: u32) -> Option<T> {
    let bytes = fs::read(path).ok()?;
    let (written, rest) = postcard::take_from_bytes::<u32>(&bytes).ok()?;
    (written == version).then(|| postcard::from_bytes(rest).ok())?
}

/// What `read_kept` reads.
pub fn pack(version: u32, what: &(impl Serialize + ?Sized)) -> Result<Vec<u8>> {
    let mut bytes = postcard::to_stdvec(&version)?;
    bytes.extend(postcard::to_stdvec(what)?);
    Ok(bytes)
}

/// Write beside the file and rename, so a crash leaves the old one.
pub fn write_whole(path: &Path, bytes: &[u8]) -> Result<()> {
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
/// `None` when the file cannot be read at all.
pub fn read_song(path: &Path, within: &Path) -> Option<Song> {
    let place = by_place(path, within);
    let Some(file) = tags(path, false) else {
        let read = fs::File::open(path).and_then(|mut f| f.read(&mut [0]).and(f.metadata()));
        let size = read.ok()?.len();
        return Some(Song { size, ..place });
    };
    let size = path.metadata().map_or(0, |m| m.len());
    Some(Song {
        size,
        ..song(&file, place)
    })
}

/// The same for a file that is in memory, and whether its date is that of the
/// first release. `None` when it cannot be read.
pub fn read_bytes(place: Song, bytes: &[u8]) -> Option<(Song, bool)> {
    let options = ParseOptions::new().read_cover_art(false);
    let read = || {
        let file = Probe::new(Cursor::new(bytes)).options(options).guess_file_type();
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
        path: place.path,
    }
}

/// A song by itself, as when it was named on the command line. One that cannot
/// be read goes by its place.
pub fn read_alone(file: &Path) -> Song {
    let within = above(file);
    read_song(file, within).unwrap_or_else(|| by_place(file, within))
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
        assert_eq!(
            library.samples().get(&second.record()),
            Some(&library.0[2..4].iter().map(|l| l.song.path.clone()).collect())
        );
        // Of a long one some from all of it.
        let long = Library::new((1..=30).map(|no| Arc::new(song("Zed", 1990, "Z", no))));
        let some = &long.samples()[&long.0[0].song.record()];
        let whole = [0, 7, 14, 21, 29].map(|i| long.0[i].song.path.clone());
        assert_eq!(some[..], whole);
    }

    #[test]
    fn what_was_read_is_there_the_next_time() {
        use std::os::unix::ffi::OsStrExt;

        let folder = std::env::temp_dir().join(format!("mutty-cache-{}", std::process::id()));
        let mut odd = song("x", 2000, "y", 1);
        odd.path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/not \xff text.mp3"));
        let scanner = Scanner {
            folder: PathBuf::from("/"),
            cache: folder.join("deep/enough"),
            stop: Arc::default(),
        };
        let cached = Cached {
            changed: 5,
            size: 6,
            song: Arc::new(odd.clone()),
        };
        scanner.remember(true, &[cached]).unwrap();
        let (was_disk, songs) = scanner.remembered();
        assert!(was_disk);
        assert_eq!(*songs[&odd.path].song, odd);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_folder_emptied_by_hand_is_no_disk_that_is_away() {
        let folder = std::env::temp_dir().join(format!("mutty-emptied-{}", std::process::id()));
        fs::create_dir_all(folder.join("music")).unwrap();
        let scanner = Scanner {
            folder: folder.join("music"),
            cache: folder.join("cache"),
            stop: Arc::default(),
        };
        // What is told at the end, with one song known from before.
        let told = |was_disk: bool| {
            let song = Arc::new(song("x", 2000, "y", 1));
            let known = Cached {
                changed: 5,
                size: 6,
                song,
            };
            scanner.remember(was_disk, &[known]).unwrap();
            let (tx, rx) = std::sync::mpsc::channel::<Scanned>();
            scanner.run(&tx);
            match rx.try_iter().last().unwrap().news {
                ScanNews::Songs(songs) => Ok(songs.len()),
                ScanNews::Failed(why) => Err(why),
                ScanNews::Reading(..) => panic!("it is still reading"),
            }
        };
        assert!(told(true).unwrap_err().starts_with("the disk is not there"));
        // One that may come back is not forgotten.
        assert_eq!(scanner.remembered().1.len(), 1);
        assert_eq!(told(false), Ok(0));
        assert_eq!(scanner.remembered().1.len(), 0);
        fs::remove_dir_all(folder).unwrap();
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
