//! Which cover a song has. Each cover is known by what is in it and kept once on
//! this machine, so that a disk that is slow or away need not be asked again.

use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use lofty::config::ParseOptions;
use lofty::file::TaggedFile;
use lofty::prelude::*;
use serde::{Deserialize, Serialize};

use crate::cover::{Cover, Tint};
use crate::disk::Disk;
use crate::library::{Song, tags, write_whole};

/// The cover of a song, and the colour it is remembered by.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Art {
    /// Made from the bytes of the picture.
    id: u64,
    pub tint: Tint,
}

impl Art {
    /// That of a song which has none.
    pub const NONE: Art = Art {
        id: 0,
        tint: Tint::LAMP,
    };

    pub fn id(self) -> u64 {
        self.id
    }

    pub fn is_none(self) -> bool {
        self.id == 0
    }
}

/// Pictures with more bytes than this are kept smaller, with a short side of so
/// many pixels. No sleeve on screen has more dots.
const LARGE: usize = 256 << 10;
const SIDE: u32 = 800;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// A copy stays for so long after a song had it last.
const LONG: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The covers on this machine, a file for each.
pub struct Store {
    folder: PathBuf,
    /// Those that were met in this run, each with a song that has it.
    met: Mutex<HashMap<u64, (Art, PathBuf)>>,
    writing: Mutex<()>,
}

impl Store {
    pub fn new(folder: PathBuf) -> Self {
        Store {
            folder,
            met: Mutex::default(),
            writing: Mutex::default(),
        }
    }

    fn met(&self) -> MutexGuard<'_, HashMap<u64, (Art, PathBuf)>> {
        self.met.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn place(&self, art: Art) -> PathBuf {
        self.folder.join(format!("{:016x}", art.id))
    }

    /// The copy of a cover, if there is one.
    pub fn file(&self, art: Art) -> Option<PathBuf> {
        Some(self.place(art)).filter(|file| file.exists())
    }

    /// The cover that a song carries, or else the one beside it.
    pub fn read(&self, song: &Path, disk: &Disk) -> Art {
        let mut arts = pictures(song, disk).map(|picture| self.keep(&picture, song));
        arts.find(|art| !art.is_none()).unwrap_or(Art::NONE)
    }

    /// An unnamed phone copy has no directory to search for a cover. Its
    /// decoders use positional reads, leaving this cursor to the tag reader.
    pub fn embedded(&self, copy: &fs::File, song: &Path) -> Art {
        let read = || {
            let file = lofty::probe::Probe::new(std::io::BufReader::new(copy))
                .options(ParseOptions::new().read_properties(false))
                .guess_file_type()
                .ok()?
                .read()
                .ok()?;
            Some(self.keep(own_picture(&file)?, song))
        };
        crate::term::contain(read).flatten().unwrap_or(Art::NONE)
    }

    /// Take in the picture of a song. One that cannot be shown is none.
    pub fn keep(&self, picture: &[u8], song: &Path) -> Art {
        let id = name(picture);
        let known = self.met().get(&id).map(|(art, _)| *art);
        let art = known.unwrap_or_else(|| {
            let Some(image) = Cover::decode(picture) else {
                return Art::NONE;
            };
            let tint = Cover::new(&image).tint;
            let art = Art { id, tint };
            if self.file(art).is_none() {
                self.write(art, picture, &image);
            }
            art
        });
        self.met().insert(id, (art, song.to_path_buf()));
        art
    }

    /// Make the copy of a cover. Where that fails it is read from its song each
    /// time.
    fn write(&self, art: Art, picture: &[u8], image: &DynamicImage) {
        // Two songs with one cover may come at the same time.
        let _one = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let small = if picture.len() > LARGE {
            smaller(image).ok()
        } else {
            None
        };
        let _ = write_whole(&self.place(art), small.as_deref().unwrap_or(picture));
    }

    /// A cover to paint. Where the copy is missing or damaged it comes from a song
    /// that has it, and is copied again.
    pub fn open(&self, art: Art) -> Cover {
        if art.is_none() {
            return Cover::BARE;
        }
        let copy = fs::read(self.place(art)).ok();
        let image = copy.and_then(|picture| Cover::decode(&picture)).or_else(|| {
            let song = self.met().get(&art.id)?.1.clone();
            // The song may have got another one since.
            let picture = pictures(&song, &Disk::default()).find(|picture| name(picture) == art.id)?;
            let image = Cover::decode(&picture)?;
            self.write(art, &picture, &image);
            Some(image)
        });
        image.map_or(Cover::BARE, |image| Cover::new(&image))
    }

    /// Songs known from before have these.
    pub fn meet(&self, songs: impl IntoIterator<Item = (Art, PathBuf)>) {
        self.met().extend(songs.into_iter().map(|known| (known.0.id, known)));
    }

    /// Let go of the copies that no song has had for long. The time of a copy
    /// tells when one had it last, give or take a day.
    pub fn tidy(&self) {
        for entry in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            let id = name.to_str().and_then(|name| u64::from_str_radix(name, 16).ok());
            let is_met = id.is_some_and(|id| self.met().contains_key(&id));
            let changed = entry.metadata().and_then(|meta| meta.modified()).ok();
            let age = changed.and_then(|then| then.elapsed().ok()).unwrap_or_default();
            // Neither does harm when it fails: a copy stays longer, or is made
            // again when it is wanted.
            if is_met && age > DAY {
                let _ = fs::File::open(&path).and_then(|file| file.set_modified(SystemTime::now()));
            } else if !is_met && age > LONG {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

/// A picture in the size in which a large one is kept.
fn smaller(image: &DynamicImage) -> image::ImageResult<Vec<u8>> {
    let short = image.width().min(image.height());
    let [wide, high] = [image.width(), image.height()].map(|side| match short > SIDE {
        true => (u64::from(side) * u64::from(SIDE)).div_ceil(u64::from(short)) as u32,
        false => side,
    });
    let mut small = Cursor::new(Vec::new());
    let encoder = JpegEncoder::new_with_quality(&mut small, 90);
    image
        .thumbnail_exact(wide, high)
        .into_rgb8()
        .write_with_encoder(encoder)?;
    Ok(small.into_inner())
}

/// A number for some bytes, the same on every machine and in every version:
/// FNV-1a. None of them is 0.
fn name(bytes: &[u8]) -> u64 {
    let mix = |hash: u64, byte: &u8| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, mix).max(1)
}

/// The pictures a song can be shown with: the one it carries, then the one
/// beside it.
fn pictures(song: &Path, disk: &Disk) -> impl Iterator<Item = Vec<u8>> {
    let carried = move || {
        let file = tags(song, ParseOptions::new().read_properties(false), disk).ok()??;
        Some(own_picture(&file)?.to_vec())
    };
    let beside = move || disk.read(&beside(song.parent()?)?, song).ok();
    std::iter::once_with(carried)
        .chain(std::iter::once_with(beside))
        .flatten()
}

/// The picture in the tags of a song.
pub fn own_picture(file: &TaggedFile) -> Option<&[u8]> {
    let tag = file.primary_tag().or_else(|| file.first_tag())?;
    Some(tag.pictures().first()?.data())
}

/// `cover.jpg` or one of its usual relatives in a folder.
pub fn beside(folder: &Path) -> Option<PathBuf> {
    best(fs::read_dir(folder).ok()?.flatten().map(|entry| entry.path()))
}

/// The one of some files that is the cover of the songs beside it.
pub fn best(files: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    let ranked = files.into_iter().filter_map(|file| Some((rank(&file)?, file)));
    ranked.min().map(|(_, best)| best)
}

/// How well a file does as the cover of the songs beside it: 0 is best.
fn rank(file: &Path) -> Option<usize> {
    const NAMES: [&str; 4] = ["cover", "folder", "front", "album"];
    let extension = file.extension()?.to_str()?.to_ascii_lowercase();
    let stem = file.file_stem()?.to_str()?.to_ascii_lowercase();
    matches!(extension.as_str(), "jpg" | "jpeg" | "png" | "webp").then(|| NAMES.iter().position(|n| *n == stem))?
}

/// What is known by now of the covers of all songs.
#[derive(Default)]
pub struct Arts {
    /// By record, as `Song::record` calls it.
    pub records: HashMap<String, Art>,
    /// Those of songs that were drawn before they had been read.
    pub found: HashMap<PathBuf, Art>,
}

impl Arts {
    /// What a song carries itself, or has beside it. `None` while that is not
    /// known.
    pub fn own(&self, song: &Song) -> Option<Art> {
        song.art
            .or_else(|| self.found.get(&song.path).copied())
            .or_else(|| song.on_phone().then_some(Art::NONE))
    }

    /// The cover of its record.
    pub fn record(&self, song: &Song) -> Option<Art> {
        self.records.get(&song.record()).copied().or_else(|| self.own(song))
    }

    /// The cover a song is shown with: its own, which can be another than that of
    /// its record, as with a single; and that of the record where it has none.
    pub fn shown(&self, song: &Song) -> Option<Art> {
        self.own(song)
            .filter(|art| !art.is_none())
            .or_else(|| self.record(song))
    }
}

/// The cover that most of these songs have, and the first of them where none has
/// more. Now and then a song comes with one of its own, such as a still of its
/// video.
pub fn of_most(songs: impl Iterator<Item = Art>) -> Option<Art> {
    let mut counts: Vec<(Art, usize)> = Vec::new();
    for art in songs {
        match counts.iter_mut().find(|(known, _)| known.id == art.id) {
            Some((_, count)) => *count += 1,
            None => counts.push((art, 1)),
        }
    }
    let most = counts.iter().rev().max_by_key(|(art, count)| (!art.is_none(), *count));
    most.map(|(art, _)| *art)
}

#[cfg(test)]
pub mod tests {
    use image::{Rgb, RgbImage};

    use super::*;

    /// A folder for one test, which goes with it.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            Folder(std::env::temp_dir().join(format!("mutty-art-{name}-{}", std::process::id())))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            // What is left of it does no harm.
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A square picture as a file has it.
    pub fn png(side: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        let image = RgbImage::from_fn(side, side, |x, y| Rgb(pixel(x, y)));
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn a_cover_outlasts_the_disk_it_came_from() {
        let folder = Folder::new("kept");
        let [red, blue] = [[200, 20, 30], [20, 30, 200]].map(|color| png(64, |_, _| color));
        let song = folder.0.join("1.mp3");
        let store = Store::new(folder.0.join("covers"));
        let art = store.keep(&red, &song);
        assert_eq!(store.keep(&red, &song), art);
        assert_eq!(fs::read(store.file(art).unwrap()).unwrap(), red);
        assert_eq!(store.keep(b"this is no picture", &song), Art::NONE);
        // Another run finds it without the song.
        let later = Store::new(folder.0.join("covers"));
        assert_eq!(later.open(art).tint, art.tint);
        // Without the copy, or with a damaged one, it comes from the song again.
        // One that the song has got since is not taken for it.
        let copy = store.file(art).unwrap();
        for damage in [None, Some(&red[..60])] {
            match damage {
                Some(rest) => fs::write(&copy, rest).unwrap(),
                None => fs::remove_file(&copy).unwrap(),
            }
            fs::write(folder.0.join("Cover.PNG"), &blue).unwrap();
            assert!(store.open(art).is_bare());
            fs::write(folder.0.join("Cover.PNG"), &red).unwrap();
            assert_eq!(store.open(art).tint, art.tint);
            assert_eq!(fs::read(&copy).unwrap(), red);
        }
        assert_eq!(store.read(&song, &Disk::default()), art);
    }

    #[test]
    fn a_copy_goes_when_no_song_has_had_it_for_long() {
        let folder = Folder::new("tidy");
        let store = Store::new(folder.0.clone());
        let [had, known, left, late] = [1, 2, 3, 4].map(|shade| store.keep(&png(8, |_, _| [shade; 3]), Path::new("1")));
        let aged = |art: Art, days: u32| {
            let file = fs::File::open(store.place(art)).unwrap();
            file.set_modified(SystemTime::now() - DAY * days).unwrap();
        };
        for (art, days) in [(had, 40), (known, 40), (left, 40), (late, 20)] {
            aged(art, days);
        }
        let there = |store: &Store| [had, known, left, late].map(|art| store.file(art).is_some());
        // One of them is read from a song, another is known from before.
        let next = Store::new(folder.0.clone());
        next.keep(&png(8, |_, _| [1; 3]), Path::new("1"));
        next.meet([(known, PathBuf::from("2"))]);
        next.tidy();
        assert_eq!(there(&next), [true, true, false, true]);
        // They were had just now, which counts for a run that does not meet them.
        aged(late, 40);
        let other = Store::new(folder.0.clone());
        other.tidy();
        assert_eq!(there(&other), [true, true, false, false]);
    }

    #[test]
    fn a_large_picture_is_kept_small() {
        let folder = Folder::new("large");
        let store = Store::new(folder.0.clone());
        let noise = |x: u32, y: u32| [(x * 7 + y * 13) as u8, (x * y) as u8, (x ^ y) as u8];
        let large = png(1000, noise);
        assert!(large.len() > LARGE);
        let file = fs::read(store.file(store.keep(&large, Path::new("1"))).unwrap()).unwrap();
        let image = Cover::decode(&file).unwrap();
        assert_eq!((image.width(), image.height()), (SIDE, SIDE));
    }

    #[test]
    fn a_record_has_the_cover_that_most_of_its_songs_have() {
        let art = |id: char| match id {
            '-' => Art::NONE,
            id => Art {
                id: id.into(),
                tint: Tint::LAMP,
            },
        };
        let most = |songs: &str| of_most(songs.chars().map(art));
        for (songs, wanted) in [
            ("abbbc", 'b'),
            ("ababc", 'a'),
            ("abbac", 'a'),
            ("abcde", 'a'),
            ("abcdb", 'b'),
        ] {
            assert_eq!(most(songs), Some(art(wanted)), "{songs}");
        }
        // One that has a cover speaks for those without.
        assert_eq!((most("--a"), most("--")), (Some(art('a')), Some(Art::NONE)));
        assert_eq!(most(""), None);
    }

    #[test]
    fn a_song_without_a_cover_has_that_of_its_record() {
        let art = |id| Art { id, tint: Tint::LAMP };
        let mut song = crate::library::by_place(Path::new("/a/1.mp3"), Path::new("/"));
        let mut arts = Arts::default();
        assert_eq!(arts.shown(&song), None);
        arts.records.insert(song.record(), art(1));
        assert_eq!(arts.shown(&song), Some(art(1)));
        // Its own, as soon as that is known.
        arts.found.insert(song.path.clone(), art(2));
        assert_eq!((arts.shown(&song), arts.record(&song)), (Some(art(2)), Some(art(1))));
        song.art = Some(Art::NONE);
        assert_eq!(arts.shown(&song), Some(art(1)));
    }
}
