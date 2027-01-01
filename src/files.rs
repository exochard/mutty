//! What mutty changes on the disk: the tags of songs, and which songs are there.
//! Every change that was made tells the one that takes it back.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, fchown};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{Access, CWD, RenameFlags, XattrFlags};
use rustix::io::Errno;

use crate::library::{self, Scanner, Song, UNKNOWN};
use crate::tags::{self, Rendered, Say, Swap, Tagged};
use crate::term::contain;
use crate::text::{clean, fold_artist, quoted};

/// What can be changed about a song.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fact {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Number,
    Date,
    Genre,
}

/// What becomes of a fact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum To {
    /// This, or nothing when it is empty.
    Be(String),
    /// Another name for this one. Those that stand beside it stay.
    Instead { of: String, with: String },
    /// As it is now, even if the fact it goes by becomes another.
    Stay,
}

pub enum Change {
    Playlist(crate::playlist::Revision),
    /// Give a song other facts than it is shown with.
    Tell(Arc<Song>, Vec<(Fact, To)>),
    /// Put back what the tags said.
    Retell(PathBuf, Told),
    Trash(PathBuf, Expected),
    Fetch(Trashed),
}

/// What a file has to be to go to the trash.
pub enum Expected {
    /// The song that was shown, by its size.
    Song(u64),
    /// A playlist that says this.
    Playlist(Arc<[u8]>),
    /// What came from there.
    Any,
}

/// What takes back a change to the tags, and what tells the song by.
#[derive(Clone, Debug)]
pub struct Told {
    swaps: Vec<Swap>,
    sound: u64,
}

/// A file in the trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trashed {
    /// Where it was.
    pub from: PathBuf,
    file: PathBuf,
    /// Says where it was, for whatever else shows the trash, and what it says.
    note: PathBuf,
    text: String,
}

/// News of the files that are being changed.
pub enum Filed {
    /// So many are done.
    Reached(usize),
    Done {
        /// What takes back what was done.
        back: Vec<Change>,
        /// What could not be done, and why.
        failed: Vec<(Change, String)>,
        /// The songs among them that no folder of the library has.
        read: Vec<Arc<Song>>,
    },
}

/// Make changes one after the other, and tell of each.
pub fn make(changes: Vec<Change>, folders: &[Scanner], tell: impl Fn(Filed)) {
    let paths: Vec<PathBuf> = changes
        .iter()
        .map(Change::path)
        .filter(|p| !crate::playlist::is_playlist(p))
        .map(Path::to_owned)
        .collect();
    let (mut back, mut failed) = (Vec::new(), Vec::new());
    let writers = if changes
        .iter()
        .any(|change| matches!(change, Change::Tell(..) | Change::Retell(..) | Change::Playlist(..)))
    {
        Writers::scan()
    } else {
        Writers::default()
    };
    for (count, change) in (1..).zip(changes) {
        match change.apply(&writers) {
            Ok(change) => back.push(change),
            Err(why) => failed.push((change, format!("{why:#}"))),
        }
        tell(Filed::Reached(count));
    }
    // They are taken back from the last on.
    back.reverse();
    for folder in folders {
        // The scan that comes next finds out by itself.
        let _ = folder.amend(&paths);
    }
    let is_apart = |path: &&PathBuf| path.exists() && !folders.iter().any(|f| path.starts_with(&f.folder));
    let read = paths
        .iter()
        .filter(is_apart)
        .map(|path| library::read_alone(path).into());
    let read = read.collect();
    tell(Filed::Done { back, failed, read });
}

impl Change {
    /// The file it is about, where it belongs.
    pub fn path(&self) -> &Path {
        match self {
            Change::Playlist(edit) => &edit.path,
            Change::Tell(song, _) => &song.path,
            Change::Retell(path, _) | Change::Trash(path, _) => path,
            Change::Fetch(trashed) => &trashed.from,
        }
    }

    /// Make it, and tell what takes it back. When it fails, the file is as it was.
    #[cfg(test)]
    fn make(&self) -> Result<Change> {
        self.apply(&Writers::scan())
    }

    fn apply(&self, writers: &Writers) -> Result<Change> {
        Ok(match self {
            Change::Playlist(edit) => {
                ensure!(
                    fs::symlink_metadata(&edit.path)?.is_file(),
                    "playlist is no longer a regular file"
                );
                rewrite(&edit.path, writers, |bytes| {
                    ensure!(bytes == &*edit.before, "playlist changed since the last scan");
                    Ok((Rendered::new(edit.after.to_vec(), &[]), ()))
                })?;
                Change::Playlist(crate::playlist::Revision {
                    path: edit.path.clone(),
                    before: edit.after.clone(),
                    after: edit.before.clone(),
                    moved: edit.moved.map(|(from, to)| (to, from)),
                })
            }
            Change::Tell(song, facts) => Change::Retell(
                song.path.clone(),
                rewrite(&song.path, writers, |bytes| {
                    ensure!(bytes.len() as u64 == song.size, tags::CHANGED);
                    tell(song, bytes, facts)
                })?,
            ),
            Change::Retell(path, told) => {
                Change::Retell(path.clone(), rewrite(path, writers, |bytes| retell(bytes, told))?)
            }
            Change::Trash(path, expected) => {
                match expected {
                    Expected::Playlist(snapshot) => {
                        ensure!(
                            fs::symlink_metadata(path)?.is_file(),
                            "playlist is no longer a regular file"
                        );
                        ensure!(fs::read(path)? == **snapshot, "playlist changed since the last scan");
                    }
                    Expected::Song(size) => {
                        let meta = fs::metadata(path)?;
                        ensure!(meta.is_file() && meta.len() == *size, tags::CHANGED);
                    }
                    Expected::Any => {}
                }
                Change::Fetch(trash(path)?)
            }
            Change::Fetch(trashed) => {
                fetch(trashed)?;
                Change::Trash(trashed.from.clone(), Expected::Any)
            }
        })
    }
}

// ── Tags ───────────────────────────────────────────────────────────────────

/// The formats with tags that mutty can write.
const WRITTEN: [&str; 4] = ["Opus", "Vorbis", "FLAC", "MP3"];

/// Whether the tags of a song can be written, as far as one can tell by what is
/// known about it.
pub fn is_written(song: &Song) -> bool {
    song.format.is_empty() || WRITTEN.contains(&song.format.as_str())
}

impl Fact {
    const ALL: [Fact; 7] = [
        Fact::Title,
        Fact::Artist,
        Fact::Album,
        Fact::AlbumArtist,
        Fact::Number,
        Fact::Date,
        Fact::Genre,
    ];

    /// The fact as it is typed; empty when it is not known.
    pub fn of(self, song: &Song) -> String {
        match self {
            Fact::Title => song.title.clone(),
            Fact::Artist => song.artist.clone(),
            Fact::Album => song.album.clone(),
            Fact::AlbumArtist => song.album_artist.clone(),
            Fact::Number if song.no == 0 => String::new(),
            Fact::Number => song.no.to_string(),
            Fact::Date => song.date.map(|date| date.written()).unwrap_or_default(),
            Fact::Genre => song.genre.clone(),
        }
    }

    /// The names it goes by in comments or in a version of ID3v2, the usual one
    /// first.
    fn names(self, id3: Option<u8>) -> &'static [&'static str] {
        match (self, id3) {
            (Fact::Title, None) => &["TITLE"],
            (Fact::Title, Some(_)) => &["TIT2"],
            (Fact::Artist, None) => &["ARTIST"],
            (Fact::Artist, Some(_)) => &["TPE1"],
            (Fact::Album, None) => &["ALBUM"],
            (Fact::Album, Some(_)) => &["TALB"],
            (Fact::AlbumArtist, None) => &["ALBUMARTIST", "ALBUM ARTIST"],
            (Fact::AlbumArtist, Some(_)) => &["TPE2"],
            (Fact::Number, None) => &["TRACKNUMBER"],
            (Fact::Number, Some(_)) => &["TRCK"],
            (Fact::Genre, None) => &["GENRE"],
            (Fact::Genre, Some(_)) => &["TCON"],
            (Fact::Date, None) => &["ORIGINALDATE", "ORIGINALYEAR", "DATE", "YEAR"],
            (Fact::Date, Some(3)) => &["TORY", "TYER", "TDAT", "TIME"],
            (Fact::Date, Some(_)) => &["TDOR", "TDRC"],
        }
    }

    fn is_in(self, file: &Tagged) -> bool {
        self.names(file.id3()).iter().any(|name| file.has(name))
    }
}

/// Give a file other facts. Tells what it is then and what takes that back.
fn tell<'a>(shown: &Song, bytes: &'a [u8], facts: &[(Fact, To)]) -> Result<(Rendered<'a>, Told)> {
    // Its folders say what its tags leave out, and from where on is shown.
    let place = Song {
        artist: shown.artist.clone(),
        album: shown.album.clone(),
        ..library::by_place(&shown.path, &shown.path)
    };
    let read = |bytes: &[u8]| library::read_bytes(place.clone(), bytes).context("its tags cannot be read");
    let (before, is_first) = read(bytes)?;
    let old = Tagged::read(bytes)?;
    let (mut file, mut back) = (old.clone(), Vec::new());
    let mut todo = facts.to_vec();
    // What nobody changed can read otherwise now: from another tag, or a title
    // without the name of its artist in front. It is written as it was, which
    // has to do.
    for _ in 0..3 {
        for (fact, to) in &todo {
            let more = say(&mut file, *fact, to, &before, is_first)?;
            // What was done last is taken back first.
            back.splice(0..0, more);
        }
        let mut new = file.render()?;
        new.check(&old)?;
        let (after, _) = library::read_from(place.clone(), &mut new).context("its tags cannot be read")?;
        new.rewind()?;
        let told = |fact| facts.iter().any(|(told, _)| *told == fact);
        let is_other = |fact: &Fact| {
            let follows = *fact == Fact::AlbumArtist && told(Fact::Artist);
            !told(*fact) && !follows && fact.of(&after) != fact.of(&before) && fact.of(&before) != UNKNOWN
        };
        let to = |fact: Fact| (fact, To::Be(fact.of(&before)));
        todo = Fact::ALL.into_iter().filter(is_other).map(to).collect();
        if todo.is_empty() {
            let is_told = |(fact, to): &(Fact, To)| reads_as(*fact, to, &before, &after);
            ensure!(facts.iter().all(is_told), "its tags have no place for that");
            let sound = |song: &Song| (song.disc, song.hertz, song.format.clone());
            ensure!(sound(&before) == sound(&after), "it would lose something");
            ensure!(!back.is_empty(), "its tags do not say that");
            let (swaps, sound) = (back, old.sound());
            return Ok((new, Told { swaps, sound }));
        }
    }
    bail!("it would lose something")
}

/// Whether a fact reads as it was told.
fn reads_as(fact: Fact, to: &To, before: &Song, after: &Song) -> bool {
    let (was, now) = (fact.of(before), fact.of(after));
    match to {
        // Its place can still say something.
        To::Be(text) if text.is_empty() => fact != Fact::Date || now.is_empty(),
        // The name of the artist in front of a title does not show.
        To::Be(text) => now == clean(text) || fact == Fact::Title && clean(text).ends_with(&now),
        // Who has another name keeps it. Where no tag says one, the place does,
        // and that is not for certain.
        To::Instead { of, with } => now == clean(with) || now == was && fold_artist(&was) != fold_artist(of),
        To::Stay => now == was || was == UNKNOWN,
    }
}

/// Say one fact in a tag, and tell what takes it back.
fn say(file: &mut Tagged, fact: Fact, to: &To, before: &Song, is_first: bool) -> Result<Vec<Swap>> {
    let names = fact.names(file.id3());
    let mut said: Vec<(&str, Say)> = Vec::new();
    match to {
        To::Be(text) if text.is_empty() => said.extend(names.iter().map(|name| (*name, Say::Nothing))),
        To::Be(text) => match fact {
            Fact::Date => said = date(file, text, is_first),
            Fact::Number => said.push((names[0], Say::Number(text.clone()))),
            Fact::Title | Fact::Artist | Fact::Album | Fact::AlbumArtist | Fact::Genre => {
                let there = names.iter().filter(|name| file.has(name));
                said.extend(there.map(|name| (*name, Say::First(text.clone()))));
                if said.is_empty() {
                    said.push((names[0], Say::First(text.clone())));
                }
            }
        },
        // Without a tag for the one or the other both go by the place.
        To::Instead { with, .. } if fact == Fact::Artist && !fact.is_in(file) && !Fact::AlbumArtist.is_in(file) => {
            said.push((names[0], Say::First(with.clone())));
        }
        To::Instead { of, with } => said.extend(names.iter().map(|name| {
            let (of, with) = (of.clone(), with.clone());
            (*name, Say::Instead { of, with })
        })),
        // The artist of a record goes by that of the song where nothing says
        // it, so that has to be written before the other changes.
        To::Stay if !fact.is_in(file) && fact.of(before) != UNKNOWN => {
            said.push((names[0], Say::First(fact.of(before))));
        }
        To::Stay => {}
    }
    let mut back = Vec::new();
    for (name, say) in said {
        back.splice(0..0, file.say(name, &say)?);
    }
    Ok(back)
}

/// A date goes where it is read from. Some tags have a second place for the
/// year, and that of ID3v2.3 has the day apart.
fn date(file: &Tagged, text: &str, is_first: bool) -> Vec<(&'static str, Say)> {
    let year = text.get(..4).unwrap_or(text);
    let day = match text.split('-').collect::<Vec<_>>()[..] {
        [_, month, day] => Say::First(format!("{day}{month}")),
        _ => Say::Nothing,
    };
    let (whole, short) = match (file.id3(), is_first) {
        (None, true) => ("ORIGINALDATE", Some("ORIGINALYEAR")),
        (None, false) => ("DATE", Some("YEAR")),
        (Some(3), true) => return vec![("TORY", Say::First(year.into()))],
        (Some(3), false) => {
            let year = ("TYER", Say::First(year.into()));
            return vec![year, ("TDAT", day), ("TIME", Say::Nothing)];
        }
        (Some(_), true) => ("TDOR", None),
        (Some(_), false) => ("TDRC", None),
    };
    // It has to stand in front of the year to be the one that is read.
    let mut said = vec![(whole, Say::Nothing), (whole, Say::First(text.into()))];
    let short = short.filter(|name| file.has(name));
    said.extend(short.map(|name| (name, Say::First(year.into()))));
    said
}

/// Put back the items of a tag.
fn retell<'a>(bytes: &'a [u8], told: &Told) -> Result<(Rendered<'a>, Told)> {
    let old = Tagged::read(bytes)?;
    let (mut file, sound) = (old.clone(), old.sound());
    ensure!(sound == told.sound, tags::CHANGED);
    let swaps = file.swap(&told.swaps)?;
    let new = file.render()?;
    new.check(&old)?;
    Ok((new, Told { swaps, sound }))
}

/// Verify the new tags before writing the file beside the old one.
fn rewrite<T>(path: &Path, writers: &Writers, work: impl FnOnce(&[u8]) -> Result<(Rendered<'_>, T)>) -> Result<T> {
    // A link stays one: the file behind it is what changes.
    let path = &fs::canonicalize(path)?;
    let mut file = File::open(path)?;
    let was = file.metadata()?;
    ensure!(was.is_file(), "it is not a file");
    // To be replaced a file need not be writable, but it was protected by hand.
    rustix::fs::access(path, Access::WRITE_OK)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let (new, told) = contain(|| work(&bytes)).context("its tags cannot be read")??;
    put(path, (&file, &was), new, writers)?;
    Ok(told)
}

/// Put a file in the place of another, so that there is always a whole one.
fn put(path: &Path, (old, was): (&File, &Metadata), mut bytes: impl Read, writers: &Writers) -> Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let part = path.with_file_name(format!(".mutty-{}-{count}.part", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&part)?;
    let mut write = || {
        io::copy(&mut bytes, &mut file)?;
        dress(&file, old, was);
        file.sync_all()?;
        // Whoever has it open would go on writing in a file that nobody sees.
        let is_open = writers.0.contains(&(was.dev(), was.ino()));
        // Nothing that takes long may come between this and the end.
        let now = fs::metadata(path)?;
        let stamp = |meta: &Metadata| {
            let changed = (meta.ctime(), meta.ctime_nsec());
            (meta.dev(), meta.ino(), meta.len(), meta.modified().ok(), changed)
        };
        ensure!(stamp(&now) == stamp(was) && !is_open, "another program is writing it");
        anyhow::Ok(())
    };
    if let Err(why) = write() {
        // It is hidden and of no use, and the first trouble is the one to tell.
        let _ = fs::remove_file(&part);
        return Err(why);
    }
    let Err(why) = fs::rename(&part, path) else {
        return Ok(());
    };
    if fs::symlink_metadata(path).is_err() {
        // Some servers take the old one away before they fail to replace it.
        return shift(&part, path).with_context(|| format!("{why}; it is now {}", part.display()));
    }
    match fs::remove_file(&part) {
        // It went well, but the server's answer was lost.
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        _ => Err(why.into()),
    }
}

/// Give a new file what the old one had besides its bytes. Not every disk knows
/// all of it and only an administrator can give files away, so it is as much as
/// can be done.
fn dress(new: &File, old: &File, was: &Metadata) {
    let _ = fchown(new, None, Some(was.gid()));
    let _ = fchown(new, Some(was.uid()), None);
    let _ = new.set_permissions(was.permissions());
    let mut names = vec![0; 1 << 16];
    let size = rustix::fs::flistxattr(old, &mut names[..]).unwrap_or(0);
    for name in names[..size].split(|byte| *byte == 0).filter(|name| !name.is_empty()) {
        let mut value = vec![0; 1 << 16];
        if let Ok(size) = rustix::fs::fgetxattr(old, name, &mut value[..]) {
            let _ = rustix::fs::fsetxattr(new, name, &value[..size], XattrFlags::empty());
        }
    }
}

/// Open writers at the start of a batch, including through other hard links.
/// The metadata check at publication also catches changes during the batch.
#[derive(Default)]
struct Writers(HashSet<(u64, u64)>);

impl Writers {
    fn scan() -> Self {
        let below = |folder: PathBuf| fs::read_dir(folder).into_iter().flatten().flatten();
        let mut open = HashSet::new();
        for program in below("/proc".into()) {
            let folder = program.path();
            for fd in below(folder.join("fd")) {
                let info = folder.join("fdinfo").join(fd.file_name());
                if fs::read_to_string(info).is_ok_and(|info| can_write(&info))
                    && let Ok(meta) = fs::metadata(fd.path())
                    && meta.is_file()
                {
                    open.insert((meta.dev(), meta.ino()));
                }
            }
        }
        Self(open)
    }
}

/// Whether what the system tells of an open file lets one write in it.
fn can_write(info: &str) -> bool {
    let flags = info.lines().find_map(|line| line.strip_prefix("flags:"));
    let flags = flags.and_then(|flags| u32::from_str_radix(flags.trim(), 8).ok());
    flags.is_some_and(|flags| flags & 3 != 0)
}

// ── Trash ──────────────────────────────────────────────────────────────────

/// Put a file in the trash of its disk, as other programs do:
/// <https://specifications.freedesktop.org/trash-spec/latest>.
fn trash(path: &Path) -> Result<Trashed> {
    let from = std::path::absolute(path)?;
    let name = from.file_name().context("it has no name")?;
    // Where it is without any links on the way.
    let real = fs::canonicalize(from.parent().context("it has no folder")?)?.join(name);
    let disk = fs::symlink_metadata(&real)?.dev();
    let (bin, told) = bin(&real, disk).context("its disk has no trash")?;
    for count in 1.. {
        let mut name = trash_name(name, count);
        let file = bin.join("files").join(&name);
        name.push(".trashinfo");
        let note = bin.join("info").join(name);
        // The note takes the name for it.
        let mut written = match OpenOptions::new().write(true).create_new(true).open(&note) {
            Ok(written) => written,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("its disk has no trash"),
        };
        let text = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", quoted(&told), now());
        let moved = written.write_all(text.as_bytes()).and_then(|()| shift(&real, &file));
        let Err(why) = moved else {
            return Ok(Trashed { from, file, note, text });
        };
        // A note alone shows nowhere, but it has to stay with its file.
        if fs::symlink_metadata(&real).is_ok() {
            let _ = fs::remove_file(&note);
        }
        // A file without a note has the name.
        if why.kind() != ErrorKind::AlreadyExists {
            return Err(why.into());
        }
    }
    bail!("the trash is full")
}

/// What a file is called in the trash, where its name takes some more.
fn trash_name(name: &OsStr, count: u32) -> OsString {
    /// Bytes that a name can have on most disks.
    const LONGEST: usize = 255;
    let more = match count {
        1 => String::new(),
        _ => format!(".{count}"),
    };
    let room = LONGEST - ".trashinfo".len() - more.len();
    let mut name = name.as_bytes();
    if name.len() > room {
        // Not in the middle of a letter.
        let is_letter = |at: &usize| name[*at] & 0xc0 != 0x80;
        name = &name[..(0..=room).rev().find(is_letter).unwrap_or(room)];
    }
    OsString::from_vec([name, more.as_bytes()].concat())
}

/// The trash for files on this disk, and how it tells where this one was.
fn bin(from: &Path, disk: u64) -> Option<(PathBuf, PathBuf)> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let home = data
        .or_else(|| Some(std::env::home_dir()?.join(".local/share")))?
        .join("Trash");
    let there = home.ancestors().find(|folder| folder.exists())?;
    if fs::metadata(there).ok()?.dev() == disk {
        DirBuilder::new().recursive(true).mode(0o700).create(&home).ok()?;
        let home = fs::canonicalize(home).ok()?;
        return is_bin(&home).then(|| (home, from.to_path_buf()));
    }
    let is_here = |folder: &Path| fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir() && meta.dev() == disk);
    let above = from.ancestors().skip(1);
    let top = above.take_while(|folder| is_here(folder)).last()?;
    let told = from.strip_prefix(top).ok()?.to_path_buf();
    let user = rustix::process::getuid().as_raw();
    // One for everyone has to keep them from each other's files.
    let shared = top.join(".Trash");
    let is_sticky = fs::symlink_metadata(&shared).is_ok_and(|meta| meta.is_dir() && meta.mode() & 0o1000 != 0);
    let shared = is_sticky.then(|| shared.join(user.to_string()));
    let own = top.join(format!(".Trash-{user}"));
    let mut bins = shared.into_iter().chain([own]);
    let bin = bins.find(|bin| is_private(bin, top) && is_bin(bin))?;
    Some((bin, told))
}

fn is_bin(folder: &Path) -> bool {
    ["files", "info"]
        .iter()
        .all(|name| is_private(&folder.join(name), folder))
}

/// Make a folder that is nobody else's, unless it is there, and tell whether it
/// is one. A link could lead anywhere.
fn is_private(folder: &Path, above: &Path) -> bool {
    // Whether it is there now is what counts.
    let _ = DirBuilder::new().mode(0o700).create(folder);
    let metas = fs::symlink_metadata(folder).and_then(|meta| Ok((meta, fs::metadata(above)?)));
    metas.is_ok_and(|(meta, above)| {
        let is_ours = meta.uid() == rustix::process::getuid().as_raw() || meta.uid() == above.uid();
        meta.is_dir() && meta.dev() == above.dev() && is_ours
    })
}

/// Bring a file back from the trash, if it is still the one that went there.
fn fetch(trashed: &Trashed) -> Result<()> {
    const GONE: &str = "it is no longer in the trash";
    let explained = |e: io::Error| match e.kind() {
        ErrorKind::NotFound => anyhow::anyhow!(GONE),
        ErrorKind::AlreadyExists => anyhow::anyhow!("another file has its place"),
        _ => e.into(),
    };
    let text = fs::read(&trashed.note).map_err(explained)?;
    ensure!(text == trashed.text.as_bytes(), GONE);
    if let Some(folder) = trashed.from.parent() {
        fs::create_dir_all(folder)?;
    }
    shift(&trashed.file, &trashed.from).map_err(explained)?;
    // Without its file nothing shows it.
    let _ = fs::remove_file(&trashed.note);
    Ok(())
}

pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    rename_new_at(CWD, from, to)
}

pub fn rename_new_at(parent: impl std::os::fd::AsFd + Copy, from: &Path, to: &Path) -> io::Result<()> {
    let result = rustix::fs::renameat_with(parent, from, parent, to, RenameFlags::NOREPLACE);
    match result {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => rename_fallback(parent, from, to),
        moved => moved.map_err(io::Error::from),
    }
}

fn rename_fallback(parent: impl std::os::fd::AsFd + Copy, from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{AtFlags, linkat, renameat, statat, unlinkat};
    // A hard link still claims a free name atomically on filesystems that support it.
    match linkat(parent, from, parent, to, AtFlags::empty()) {
        Ok(()) => {
            // The new name is already published. A failed cleanup leaves the old name too.
            let _ = unlinkat(parent, from, AtFlags::empty());
            return Ok(());
        }
        // Android refuses every link with ACCESS.
        Err(Errno::PERM | Errno::ACCESS | Errno::OPNOTSUPP | Errno::NOSYS | Errno::INVAL) => {}
        Err(error) => return Err(error.into()),
    }
    // Directories and disks without hard links cannot offer atomic exclusion here.
    match statat(parent, to, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Err(ErrorKind::AlreadyExists.into()),
        Err(Errno::NOENT) => renameat(parent, from, parent, to).map_err(Into::into),
        Err(error) => Err(error.into()),
    }
}

/// Move a file to where there is none yet.
fn shift(from: &Path, to: &Path) -> io::Result<()> {
    let was = fs::symlink_metadata(from)?;
    let moved = rename_new(from, to);
    // The answer of a server can get lost after it has done it.
    let is_done = || {
        let is_gone = fs::symlink_metadata(from).is_err_and(|e| e.kind() == ErrorKind::NotFound);
        let stamp = |meta: &Metadata| (meta.len(), meta.modified().ok());
        is_gone && fs::symlink_metadata(to).is_ok_and(|now| stamp(&now) == stamp(&was))
    };
    moved.or_else(|e| if is_done() { Ok(()) } else { Err(e) })
}

/// The time on the clock here.
fn now() -> String {
    // SAFETY: the time is plain data, which localtime_r fills in.
    let now = unsafe {
        let mut now = std::mem::zeroed();
        libc::localtime_r(&libc::time(std::ptr::null_mut()), &mut now);
        now
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        now.tm_year + 1900,
        now.tm_mon + 1,
        now.tm_mday,
        now.tm_hour,
        now.tm_min,
        now.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::Folder;
    use crate::tags::tests::{flac, is_same_file, mp3, opus};

    fn be(text: &str) -> To {
        To::Be(text.to_string())
    }

    fn instead(of: &str, with: &str) -> To {
        let (of, with) = (of.to_string(), with.to_string());
        To::Instead { of, with }
    }

    /// Give a file other facts, and see that they are there and that it is as it
    /// was once they are taken back.
    fn told(file: &[u8], facts: &[(Fact, To)]) -> Result<(Vec<u8>, Song)> {
        // No folder says anything about it.
        let shown = library::by_place(Path::new("/x.audio"), Path::new("/"));
        let (mut rendered, back) = tell(&shown, file, facts)?;
        let mut new = Vec::new();
        rendered.read_to_end(&mut new)?;
        let (mut rendered, _) = retell(&new, &back)?;
        let mut old = Vec::new();
        rendered.read_to_end(&mut old)?;
        assert!(is_same_file(&old, file), "it was not taken back");
        let (song, _) = library::read_bytes(shown, &new).unwrap();
        Ok((new, song))
    }

    fn has(file: &[u8], item: &str) -> bool {
        file.windows(item.len()).any(|part| part == item.as_bytes())
    }

    #[test]
    fn a_song_gets_other_facts() {
        let said = ["TITLE=Run", "ARTIST=Mina", "ARTIST=Otto", "ORGANIZATION=A label"];
        let facts = [
            (Fact::Title, be("Hide")),
            (Fact::Artist, be("Ada")),
            (Fact::Album, be("Tides")),
            (Fact::AlbumArtist, be("Mina")),
            (Fact::Number, be("4")),
            (Fact::Date, be("1971-02-03")),
            (Fact::Genre, be("Dub")),
        ];
        let frames: [(&str, &[u8]); 2] = [("TIT2", b"\0Run"), ("TPE1", b"\0Mina")];
        for file in [flac(&said), opus(&said), mp3(3, &frames), mp3(4, &frames)] {
            let (new, song) = told(&file, &facts).unwrap();
            for (fact, to) in &facts {
                assert_eq!(be(&fact.of(&song)), *to);
            }
            assert_eq!(has(&new, "ARTIST=Otto"), has(&file, "ARTIST=Otto"));
            assert_eq!(has(&new, "ORGANIZATION=A label"), has(&file, "ORGANIZATION=A label"));
        }
    }

    #[test]
    fn a_new_name_leaves_guests_and_other_records_alone() {
        let by = |said: &[&str]| {
            let facts = [Fact::Artist, Fact::AlbumArtist].map(|fact| (fact, instead("Mina", "Mína B.")));
            let (_, song) = told(&opus(said), &facts).unwrap();
            [song.artist, song.album_artist]
        };
        let new = "Mína B.";
        assert_eq!(by(&["ARTIST=Mina"]), [new, new]);
        assert_eq!(by(&["ARTIST=mina", "album artist=Mina"]), [new, new]);
        assert_eq!(by(&["ARTIST=Otto", "ARTIST=Mina", "ALBUMARTIST=Mina"]), ["Otto", new]);
        assert_eq!(by(&["ARTIST=The Mina", "ALBUMARTIST=mina"]), [new, new]);
        assert_eq!(by(&["ALBUMARTIST=Mina"]), [new, new]);
        assert_eq!(by(&["TITLE=Run"]), [new, new]);
    }

    #[test]
    fn what_nobody_changed_reads_as_before() {
        // The name of the artist in front of a title does not show.
        let file = flac(&["TITLE=Mina - Run", "ARTIST=Mina"]);
        let (_, song) = told(&file, &[(Fact::Artist, be("Ada"))]).unwrap();
        assert_eq!((&song.title[..], &song.album_artist[..]), ("Run", "Ada"));
        let stays = [(Fact::AlbumArtist, To::Stay), (Fact::Artist, be("Ada"))];
        let (_, song) = told(&file, &stays).unwrap();
        assert_eq!((&song.artist[..], &song.album_artist[..]), ("Ada", "Mina"));
        // Another kind of tag is not read once there is a better one.
        let file = mp3(4, &[]);
        let bare = &file[10 + 9..];
        let (new, song) = told(bare, &[(Fact::Artist, be("Ada"))]).unwrap();
        assert_eq!((&song.title[..], &song.artist[..]), ("Old", "Ada"));
        assert!(new.starts_with(b"ID3") && new.ends_with(bare));
        // Nobody is called that.
        let (new, song) = told(&flac(&[]), &[(Fact::AlbumArtist, be("Ada"))]).unwrap();
        assert!(song.album_artist == "Ada" && !has(&new, UNKNOWN));
    }

    #[test]
    fn a_date_goes_where_it_is_read_from() {
        let check = |file: Vec<u8>, date: &str, items: &[&str]| {
            let (new, song) = told(&file, &[(Fact::Date, be(date))]).unwrap();
            assert_eq!(Fact::Date.of(&song), date);
            for item in items {
                assert!(has(&new, item), "{item} is not there");
            }
        };
        check(
            opus(&["DATE=1999", "YEAR=1999"]),
            "1971-02-03",
            &["DATE=1971-02-03", "YEAR=1971"],
        );
        let first = ["ORIGINALYEAR=1970", "ORIGINALDATE=1970-01-01", "DATE=1999"];
        check(
            opus(&first),
            "1971-02",
            &["ORIGINALYEAR=1971", "ORIGINALDATE=1971-02", "DATE=1999"],
        );
        // The date is that of the upload.
        let upload = ["DATE=20240101", "COMMENT=https://www.youtube.com/watch?v=1"];
        check(opus(&upload), "1971", &["ORIGINALDATE=1971", "DATE=20240101"]);
        check(opus(&["DATE=1999", "ORIGINALYEAR=1970"]), "", &[]);
        let days: [(&str, &[u8]); 2] = [("TYER", b"\x001999"), ("TDAT", b"\x000405")];
        check(mp3(3, &days), "1971-02-03", &["1971", "0302"]);
        check(mp3(3, &days), "1971", &["1971"]);
        // This one takes a year only.
        let first = mp3(3, &[("TORY", b"\x001970")]);
        check(first.clone(), "1971", &["1971"]);
        let why = told(&first, &[(Fact::Date, be("1971-02-03"))]).unwrap_err();
        assert_eq!(why.to_string(), "its tags have no place for that");
    }

    #[test]
    fn a_song_without_tags_goes_by_its_place() {
        let path = Path::new("/m/Mina/Tides/02 Run.flac");
        let shown = library::by_place(path, Path::new("/m"));
        let after = |file: &[u8], facts: &[(Fact, To)]| {
            let (new, _) = tell(&shown, file, facts).unwrap();
            let (song, _) = library::read_from(shown.clone(), new).unwrap();
            [song.title, song.artist, song.album_artist]
        };
        let bare = flac(&[]);
        let ada = [(Fact::AlbumArtist, To::Stay), (Fact::Artist, be("Ada"))];
        assert_eq!(after(&bare, &ada), ["Run", "Ada", "Mina"]);
        assert_eq!(after(&bare, &[(Fact::AlbumArtist, be("Ada"))]), ["Run", "Mina", "Ada"]);
        // The name of the artist in front of a title does not show.
        let file = flac(&["TITLE=Mina - Run"]);
        assert_eq!(after(&file, &[(Fact::Artist, be("Ada"))]), ["Run", "Ada", "Ada"]);
        // It has none that could be taken out.
        let why = tell(&shown, &bare, &[(Fact::Title, be(""))]).unwrap_err();
        assert_eq!(why.to_string(), "its tags do not say that");
    }

    #[test]
    fn a_legacy_playlist_keeps_its_bytes_through_edit_and_undo() {
        let folder = Folder::new("mutty-legacy-list");
        let path = folder.join("set.m3u");
        let original = b"\xef\xbb\xbf#EXTM3U\r\n#EXTINF:42,\xff\r\nold\xfe.mp3\r\nkeep\xff.flac\r\n";
        fs::write(&path, original).unwrap();
        let list = crate::playlist::parse(&path).unwrap();
        let edit = list.edit(crate::playlist::Edit::Remove(0)).unwrap();
        let back = Change::Playlist(edit).make().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"\xef\xbb\xbf#EXTM3U\r\nkeep\xff.flac\r\n");
        assert_eq!(list.tracks[1], folder.join(OsStr::from_bytes(b"keep\xff.flac")));
        back.make().unwrap();
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[test]
    fn a_flac_with_a_legacy_id3_header_keeps_its_vorbis_comments_editable() {
        let legacy = b"ID3\x04\0\x10\0\0\0\x0eTIT2\0\0\0\x04\0\0\0Old3DI\x04\0\x10\0\0\0\x0e";
        let file = [&legacy[..], &flac(&["TITLE=Run"])].concat();
        let (new, song) = told(&file, &[(Fact::Title, be("Hide"))]).unwrap();
        assert_eq!(song.title, "Hide");
        assert!(new.starts_with(legacy));
    }

    #[test]
    fn a_file_that_was_saved_meanwhile_stays() {
        let folder = Folder::new("mutty-saved");
        let path = folder.join("run.flac");
        fs::write(&path, "one").unwrap();
        let file = File::open(&path).unwrap();
        let was = file.metadata().unwrap();
        fs::write(folder.join("part"), "two").unwrap();
        fs::rename(folder.join("part"), &path).unwrap();
        assert!(put(&path, (&file, &was), &b"three"[..], &Writers::default()).is_err());
        assert_eq!((fs::read(&path).unwrap(), names(&folder).len()), (b"two".to_vec(), 1));
    }

    #[test]
    fn another_song_in_its_place_is_left_alone() {
        let folder = Folder::new("mutty-other");
        let path = folder.join("run.flac");
        fs::write(&path, flac(&["TITLE=Run", "GENRE=Dub"])).unwrap();
        let song = library::read_alone(&path).into();
        let back = Change::Tell(song, vec![(Fact::Genre, be(""))]).make().unwrap();
        let mut other = flac(&["TITLE=Hide"]);
        other.extend(b"other sound");
        fs::write(&path, &other).unwrap();
        let Err(why) = back.make() else {
            panic!("it was written")
        };
        assert_eq!(why.to_string(), tags::CHANGED);
        assert!(fs::read(&path).unwrap() == other);
    }

    #[test]
    fn only_the_song_that_was_shown_is_changed() {
        let folder = Folder::new("mutty-shown");
        let path = folder.join("run.flac");
        fs::write(&path, flac(&["TITLE=Run"])).unwrap();
        let song: Arc<Song> = library::read_alone(&path).into();
        let other = flac(&["TITLE=Another song"]);
        fs::write(&path, &other).unwrap();
        let tell = Change::Tell(song.clone(), vec![(Fact::Genre, be("Dub"))]);
        let trash = Change::Trash(song.path.clone(), Expected::Song(song.size));
        for change in [&tell, &trash] {
            let why = change.make().err().expect("another song was changed");
            assert_eq!(why.to_string(), tags::CHANGED);
        }
        assert!(fs::read(&path).unwrap() == other);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(trash.make().is_err() && path.is_dir());
    }

    fn names(folder: &Path) -> Vec<OsString> {
        let files = fs::read_dir(folder).unwrap();
        files.map(|file| file.unwrap().file_name()).collect()
    }

    #[test]
    fn a_file_keeps_what_it_has_besides_its_bytes() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new("mutty-dress");
        let file = folder.join("run.flac");
        fs::write(&file, flac(&["TITLE=Run"])).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        // Not every disk has these.
        let is_noted = rustix::fs::setxattr(&file, "user.from", b"Mina", XattrFlags::empty()).is_ok();
        let link = folder.join("link.flac");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let song = library::read_alone(&link).into();
        let change = Change::Tell(song, vec![(Fact::Title, be("Hide"))]);
        let back = change.make().unwrap();
        assert!(has(&fs::read(&file).unwrap(), "TITLE=Hide") && link.is_symlink());
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o640);
        let mut value = [0; 8];
        let noted = rustix::fs::getxattr(&file, "user.from", &mut value[..]);
        assert!(!is_noted || noted == Ok(4) && value.starts_with(b"Mina"));
        back.make().unwrap();
        assert!(fs::read(&file).unwrap() == flac(&["TITLE=Run"]));
        assert_eq!(names(&folder).len(), 2);
    }

    #[test]
    fn a_file_that_is_being_written_is_left_alone() {
        let folder = Folder::new("mutty-open");
        let file = folder.join("run.flac");
        fs::write(&file, flac(&["TITLE=Run"])).unwrap();
        let song = library::read_alone(&file).into();
        let change = Change::Tell(song, vec![(Fact::Title, be("Hide"))]);
        let open = OpenOptions::new().append(true).open(&file).unwrap();
        let Err(why) = change.make() else {
            panic!("it was written")
        };
        assert_eq!(why.to_string(), "another program is writing it");
        assert_eq!(names(&folder), ["run.flac"]);
        drop(open);
        // One that is only read is not.
        let _open = File::open(&file).unwrap();
        change.make().unwrap();
    }

    #[test]
    #[cfg_attr(target_os = "android", ignore = "Android allows no second name")]
    fn a_batch_detects_an_open_writer_through_a_second_name() {
        let folder = Folder::new("mutty-batch-alias");
        let [first, second, alias] = ["first.flac", "second.flac", "alias.flac"].map(|name| folder.join(name));
        let original = flac(&["TITLE=Run"]);
        fs::write(&first, &original).unwrap();
        fs::write(&second, &original).unwrap();
        fs::hard_link(&second, &alias).unwrap();
        let _writer = OpenOptions::new().append(true).open(alias).unwrap();
        let changes = [&first, &second]
            .into_iter()
            .map(|path| Change::Tell(library::read_alone(path).into(), vec![(Fact::Title, be("Hide"))]))
            .collect();
        make(changes, &[], |event| {
            if let Filed::Done { back, failed, .. } = event {
                assert_eq!((back.len(), failed.len()), (1, 1));
                assert_eq!(failed[0].0.path(), second);
            }
        });
        assert_eq!(fs::read(second).unwrap(), original);
        assert!(has(&fs::read(first).unwrap(), "TITLE=Hide"));
    }

    #[test]
    fn unsupported_rename_flags_still_preserve_an_existing_destination() {
        let folder = Folder::new("mutty-fallback");
        let [from, to] = ["a", "b"].map(|name| folder.join(name));
        fs::write(&from, "a").unwrap();
        fs::write(&to, "b").unwrap();
        assert_eq!(
            rename_fallback(CWD, &from, &to).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&to).unwrap(), b"b");
        fs::remove_file(&to).unwrap();
        rename_fallback(CWD, &from, &to).unwrap();
        assert_eq!(names(&folder), ["b"]);
        fs::create_dir(&from).unwrap();
        fs::remove_file(&to).unwrap();
        rename_fallback(CWD, &from, &to).unwrap();
        assert!(to.is_dir());
    }

    #[test]
    fn a_file_moves_only_to_a_free_place() {
        let folder = Folder::new("mutty-shift");
        let [from, to] = ["a", "b"].map(|name| folder.join(name));
        fs::write(&from, "a").unwrap();
        fs::write(&to, "b").unwrap();
        assert_eq!(shift(&from, &to).unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"b");
        fs::remove_file(&to).unwrap();
        shift(&from, &to).unwrap();
        assert_eq!(names(&folder), ["b"]);
        assert_eq!(shift(&from, &to).unwrap_err().kind(), ErrorKind::NotFound);
    }

    #[test]
    fn a_long_name_still_fits_in_the_trash() {
        assert_eq!(trash_name(OsStr::new("run.flac"), 2), "run.flac.2");
        let long = "é".repeat(127);
        let name = trash_name(OsStr::new(&long), 12);
        assert_eq!(name.to_str(), Some(&format!("{}.12", "é".repeat(121))[..]));
    }

    #[test]
    fn the_time_is_written_as_the_trash_wants_it() {
        let now = now();
        let is_date = now.starts_with("20") && now.as_bytes()[10] == b'T';
        assert!(now.len() == 19 && is_date, "{now}");
    }
}
