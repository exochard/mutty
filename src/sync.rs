//! Favorites, plays and recipes shared between devices through a folder that
//! something like Syncthing keeps alike on all of them. Each device publishes
//! what it did itself, in `history-<device>.json` and `tuning-<device>.bin` with
//! paths relative to the music folders, and reads what the others published. Its
//! own files are only copies: what counts is kept in the state and cache folders,
//! so a file that is damaged or was not written is made anew at the next start.
//! One thread does all of it, since that folder and the music may be slow.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config;
use crate::library::{is_raw, lock, pack, unpack, write_whole};
use crate::listening::{Listening, Others};
use crate::tuning::{Shared, TasteKey, VERSION as TUNING_VERSION};

/// Songs are heard one after the other, and their recipes are written together.
const PACE: Duration = Duration::from_secs(10);
/// How long a thread that writes to a slow place may keep mutty from ending.
const PATIENCE: Duration = Duration::from_secs(2);
/// Far more than a lifetime of plays takes.
const LARGEST: u64 = 64 << 20;

/// What a device did, as it stands in its file.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct History {
    /// Whether a favorite, and since when.
    favorites: Vec<(String, bool, u64)>,
    plays: Vec<(String, u64)>,
}

/// The size of a file, the taste and the numbers.
type Found = (u64, TasteKey, Vec<f32>);
type Snapshot = Vec<(String, u64, TasteKey, Vec<f32>)>;

/// What the other devices published.
pub struct Heard {
    pub listening: Others,
    pub recipes: Vec<Shared>,
}

enum News {
    /// The listening history of this device has something new.
    History,
    Recipe(Box<Shared>),
}

/// The way to the thread that shares. It ends by itself once this is gone.
pub struct Sync {
    news: Sender<News>,
    worker: JoinHandle<()>,
}

impl Sync {
    /// Publish what is known here, and `tell` what the others published. It also
    /// tells when something could not be shared.
    pub fn start(
        dir: PathBuf,
        folders: Vec<PathBuf>,
        recipes: Vec<Shared>,
        tell: impl Fn(Result<Heard, String>) + Send + 'static,
    ) -> io::Result<Sync> {
        let (news, heard) = channel();
        let worker = std::thread::Builder::new().name("sync".into()).spawn(move || {
            let shared = Listening::named().and_then(|device| Share::open(dir, folders, &device, &state_folder()));
            let shared = shared.map(|mut share| {
                tell(Ok(share.others()));
                share.keep(recipes);
                share.follow(&heard, &tell, Listening::load);
            });
            if let Err(why) = shared {
                tell(Err(format!("{why:#}")));
            }
        })?;
        Ok(Sync { news, worker })
    }

    pub fn listened(&self) {
        self.send(News::History);
    }

    pub fn found(&self, recipe: Shared) {
        self.send(News::Recipe(Box::new(recipe)));
    }

    fn send(&self, news: News) {
        // A thread that has ended has told why.
        let _ = self.news.send(news);
    }

    /// Let it write what it still has, unless that takes too long.
    pub fn finish(self) {
        drop(self.news);
        wait_for(self.worker);
    }
}

/// Wait for a thread for as long as someone who quits will.
pub fn wait_for(worker: JoinHandle<()>) {
    let start = Instant::now();
    while !worker.is_finished() && start.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn state_folder() -> PathBuf {
    config::base_dir("XDG_STATE_HOME", ".local/state").join("mutty")
}

/// A name for the files of a new device. Two of them may have the same host name,
/// and phones have none, so a part of it is drawn by lot.
pub fn new_name() -> String {
    let host = match cfg!(target_os = "android") {
        true => "android".into(),
        false => fs::read_to_string("/etc/hostname").unwrap_or_default(),
    };
    let is_plain = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let host: String = host.chars().filter(is_plain).take(32).collect();
    let host = if host.is_empty() { "desktop" } else { &host };
    format!("{host}-{:08x}", RandomState::new().hash_one(0) as u32)
}

/// The folder, and what this device publishes in it.
struct Share {
    dir: PathBuf,
    folders: Vec<PathBuf>,
    history_file: PathBuf,
    recipes_file: PathBuf,
    recipes: BTreeMap<String, Found>,
    /// The songs whose recipes are not published yet. Of all others the file
    /// knows better, since another player may have written it.
    unsaved: HashSet<String>,
    /// Two players of this device write one after the other.
    lock: PathBuf,
    /// How long a new recipe waits for others.
    pace: Duration,
}

impl Share {
    fn open(dir: PathBuf, folders: Vec<PathBuf>, device: &str, state: &Path) -> Result<Share> {
        fs::create_dir_all(state)?;
        Ok(Share {
            history_file: dir.join(format!("history-{device}.json")),
            recipes_file: dir.join(format!("tuning-{device}.bin")),
            dir,
            folders,
            recipes: BTreeMap::new(),
            unsaved: HashSet::new(),
            lock: state.join("sync.lock"),
            pace: PACE,
        })
    }

    /// The files of the others that begin and end like this. A copy that
    /// Syncthing made of two versions has nothing that is not in one of them.
    fn files(&self, begin: &str, end: &str) -> Vec<PathBuf> {
        let files = fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let mut files: Vec<PathBuf> = files
            .filter(|file| {
                let name = file.file_name();
                let name = name.to_string_lossy();
                name.starts_with(begin) && name.ends_with(end) && !name.contains(".sync-conflict-")
            })
            .map(|file| file.path())
            .filter(|path| *path != self.history_file && *path != self.recipes_file)
            .collect();
        files.sort_unstable();
        files
    }

    /// What the others published. A file that cannot be read is made anew by its
    /// own device.
    fn others(&self) -> Heard {
        let files = self.files("history-", ".json").into_iter();
        let histories = files.filter_map(|path| read_history(&path));
        let mut listening = Others::default();
        for history in histories {
            let choices = history.favorites.into_iter();
            let choices = choices.filter_map(|(path, is, when)| Some((self.resolve(&path)?, is, when)));
            listening.choices.extend(choices);
            let plays = history.plays.into_iter();
            listening
                .plays
                .extend(plays.filter_map(|(path, when)| Some((self.resolve(&path)?, when))));
        }
        let files = self.files("tuning-", ".bin").into_iter();
        let recipes = files
            .filter_map(|path| unpack::<Snapshot>(TUNING_VERSION, &read(&path)?))
            .flatten();
        let recipes = recipes.filter_map(|(path, size, taste, numbers)| {
            let path = self.same_file(&path, size)?;
            let is_sound = numbers.iter().all(|number| number.is_finite());
            let numbers = numbers.try_into().ok()?;
            is_sound.then_some((path, size, taste, numbers))
        });
        Heard {
            recipes: recipes.collect(),
            listening,
        }
    }

    fn keep(&mut self, recipes: impl IntoIterator<Item = Shared>) {
        for (path, size, taste, numbers) in recipes {
            if let Some(path) = self.relative(&path) {
                self.unsaved.insert(path.clone());
                self.recipes.insert(path, (size, taste, numbers.to_vec()));
            }
        }
    }

    /// Keep the files of this device up to date until mutty ends.
    fn follow(
        &mut self,
        news: &Receiver<News>,
        tell: &impl Fn(Result<Heard, String>),
        load: impl Fn() -> Result<Listening>,
    ) {
        let mut has_failed = false;
        let mut check = |saved: Result<()>| {
            if let Err(why) = saved
                && !std::mem::replace(&mut has_failed, true)
            {
                tell(Err(format!("{why:#}")));
            }
        };
        check(self.save_history(&load));
        check(self.save_recipes(true));
        // Counted from the first recipe that waits, or more of them would put it
        // off again and again.
        let mut due: Option<Instant> = None;
        loop {
            let next = match due {
                Some(due) => news.recv_timeout(due.saturating_duration_since(Instant::now())),
                None => news.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match next {
                Ok(News::History) => check(self.save_history(&load)),
                Ok(News::Recipe(recipe)) => {
                    self.keep([*recipe]);
                    due.get_or_insert_with(|| Instant::now() + self.pace);
                }
                Err(why) => {
                    if due.take().is_some() {
                        check(self.save_recipes(false));
                    }
                    if why == RecvTimeoutError::Disconnected {
                        return;
                    }
                }
            }
        }
    }

    /// Publish the history as it is kept by now, by whichever player.
    fn save_history(&self, load: &impl Fn() -> Result<Listening>) -> Result<()> {
        let _turn = lock(&self.lock)?;
        load().and_then(|own| {
            let favorites = own.own_choices();
            let favorites = favorites.filter_map(|(path, is, when)| Some((self.relative(path)?, is, when)));
            let mut favorites: Vec<_> = favorites.collect();
            // Choices and plays still hold elsewhere when their folder is not one of
            // the music folders here any more.
            let chosen: HashSet<String> = favorites.iter().map(|(path, ..)| path.clone()).collect();
            let before = read_history(&self.history_file).unwrap_or_default();
            favorites.extend(before.favorites.into_iter().filter(|(path, ..)| !chosen.contains(path)));
            // Plays without a time are from before a device kept its own apart,
            // and may be known to the others already.
            let plays = own.own_plays().filter(|(_, when)| *when > 0);
            let plays = plays.filter_map(|(path, when)| Some((self.relative(path)?, when)));
            let mut plays: Vec<_> = plays.collect();
            // By their time, since the same play has another path below another folder.
            let played: HashSet<u64> = plays.iter().map(|(_, when)| *when).collect();
            plays.extend(before.plays.into_iter().filter(|(_, when)| !played.contains(when)));
            let history = History { favorites, plays };
            publish(&self.history_file, &serde_json::to_vec(&history)?)
        })
    }

    /// Publish what is new together with what other players of this device wrote
    /// since. At the start, recipes that only the file has are left out when their
    /// song is gone.
    fn save_recipes(&mut self, is_start: bool) -> Result<()> {
        if self.unsaved.is_empty() {
            return Ok(());
        }
        let _turn = lock(&self.lock)?;
        // A damaged file is made anew from what is known here. One that cannot be
        // read now may have more, and is not replaced.
        let written = try_read(&self.recipes_file).with_context(|| self.recipes_file.display().to_string())?;
        let written = written.and_then(|bytes| unpack::<Snapshot>(TUNING_VERSION, &bytes));
        for (path, size, taste, numbers) in written.into_iter().flatten() {
            if !self.unsaved.contains(&path) && (!is_start || self.same_file(&path, size).is_some()) {
                self.recipes.insert(path, (size, taste, numbers));
            }
        }
        let recipes = self.recipes.iter();
        let recipes: Vec<_> = recipes
            .map(|(path, (size, taste, numbers))| (path, size, taste, numbers))
            .collect();
        publish(&self.recipes_file, &pack(TUNING_VERSION, &recipes)?)?;
        self.unsaved.clear();
        Ok(())
    }

    /// A path as every device has it, below one of its music folders.
    fn relative(&self, path: &Path) -> Option<String> {
        let mut folders = self.folders.iter();
        let path = folders.find_map(|folder| path.strip_prefix(folder).ok())?;
        path.to_str().map(str::to_owned)
    }

    /// Where such a path leads here. It comes from outside, and must stay below
    /// the music folders.
    fn resolve(&self, path: &str) -> Option<PathBuf> {
        let is_below = Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        if path.is_empty() || !is_below {
            return None;
        }
        let mut places = self.folders.iter().map(|folder| folder.join(path));
        match self.folders.len() {
            // Its disk may be away, and the song keeps its place.
            1 => places.next(),
            _ => places.find(|place| place.exists()),
        }
    }

    /// The song there, when it is the same file. What was found out about another
    /// says nothing. The size does not tell where it only goes by the length, so each
    /// device hears those for itself.
    fn same_file(&self, path: &str, size: u64) -> Option<PathBuf> {
        let path = self.resolve(path).filter(|path| !is_raw(path))?;
        path.metadata().is_ok_and(|file| file.len() == size).then_some(path)
    }
}

/// What is in a file of the shared folder. A pipe or a device could keep the
/// thread for ever, and a file that never ends would take all memory.
fn read(path: &Path) -> Option<Vec<u8>> {
    try_read(path).ok()?
}

/// Nothing where there is no file that could be one of ours.
fn try_read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let is_ours = |meta: fs::Metadata| meta.is_file() && meta.len() <= LARGEST;
    match path.symlink_metadata().map(is_ours) {
        Ok(true) => fs::read(path).map(Some),
        Ok(false) => Ok(None),
        Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(why) => Err(why),
    }
}

/// A time that is far too large is not one, and nothing could come after it.
fn read_history(path: &Path) -> Option<History> {
    let mut history: History = serde_json::from_slice(&read(path)?).ok()?;
    history.favorites.retain(|(.., when)| i64::try_from(*when).is_ok());
    Some(history)
}

/// Nothing is written where nothing is new, or it would go to every device.
fn publish(file: &Path, bytes: &[u8]) -> Result<()> {
    if read(file).is_some_and(|before| before == bytes) {
        return Ok(());
    }
    write_whole(file, bytes).with_context(|| file.display().to_string())
}

#[cfg(test)]
mod tests {
    use mutty_filter::chain::NUMBERS;

    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::folder::Folder;

    const TASTE: TasteKey = TasteKey {
        strength: 1.0,
        bass: 0.0,
        treble: 0.0,
        room: 1.0,
        headphones: 42,
        headphones_strength: 0.85,
    };

    fn open(dir: &Path, root: &str, state: &Path) -> Share {
        Share::open(dir.to_path_buf(), vec![root.into()], &new_name(), state).unwrap()
    }

    /// Do as the thread does until mutty ends.
    fn run(share: &mut Share, news: Vec<News>) {
        let (tx, rx) = channel();
        news.into_iter().for_each(|news| tx.send(news).unwrap());
        drop(tx);
        share.follow(&rx, &|result| assert!(result.is_ok()), || Ok(Listening::default()));
    }

    #[test]
    fn devices_with_other_music_folders_hear_each_other() {
        let folders = [
            "mutty-sync-dir",
            "mutty-sync-desk",
            "mutty-sync-phone",
            "mutty-sync-music",
        ]
        .map(Folder::new);
        let [dir, desk, phone, music] = &folders;
        let mut desk = open(dir, "/home/me/Music", desk);
        let numbers = [0.25; NUMBERS];
        let song = "TOOL/Lateralus/07 Parabola.opus";
        let recipe = |song: &str, size| {
            let song = Path::new("/home/me/Music").join(song);
            News::Recipe(Box::new((song, size, TASTE, numbers)))
        };
        run(&mut desk, vec![recipe(song, 5), recipe("Wait...what.opus", 6)]);
        for song in [song, "Wait...what.opus"] {
            fs::create_dir_all(music.join(song).parent().unwrap()).unwrap();
            fs::write(music.join(song), "music").unwrap();
        }
        let history = History {
            favorites: vec![("Wait...what.opus".into(), true, 5), ("../outside".into(), true, 5)],
            plays: vec![(song.into(), 7), ("/etc/passwd".into(), 8)],
        };
        let write = |name: &str| fs::write(dir.join(name), serde_json::to_vec(&history).unwrap()).unwrap();
        write(desk.history_file.file_name().unwrap().to_str().unwrap());
        write("history-desk.sync-conflict-20261230.json");
        fs::write(dir.join("history-damaged.json"), "{\"favorites\":[[").unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &*dir.join("history-pipe.json"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();

        let mut phone = open(dir, music.to_str().unwrap(), phone);
        // One could lead anywhere, and to something without an end.
        std::os::unix::fs::symlink(&desk.history_file, dir.join("history-link.json")).unwrap();
        let heard = phone.others();
        let here = |path| music.join(path);
        assert_eq!(heard.listening.choices, [(here("Wait...what.opus"), true, 5)]);
        assert_eq!(heard.listening.plays, [(here(song), 7)]);
        assert_eq!(
            heard.recipes,
            [(here(song), 5, TASTE, numbers)],
            "the other is another file"
        );
        // Any recording of that length has the size of this one.
        fs::write(music.join("a.wav"), "music").unwrap();
        run(&mut desk, vec![recipe("a.wav", 5)]);
        assert_eq!(phone.others().recipes.len(), 1);
        phone.folders.insert(0, "/not/there".into());
        assert_eq!(phone.others().listening.plays, [(here(song), 7)]);
        fs::remove_file(here(song)).unwrap();
        assert_eq!(phone.others().listening.plays, [], "nobody knows in which folder");
        assert_eq!(desk.others().listening, Others::default(), "it does not hear itself");
    }

    #[test]
    fn two_players_of_a_device_publish_what_both_found_out() {
        let [dir, state, music] = ["mutty-sync-two", "mutty-sync-two-state", "mutty-sync-two-music"].map(Folder::new);
        fs::write(music.join("b"), "music").unwrap();
        let open = || Share::open(dir.to_path_buf(), vec![music.to_path_buf()], "desk", &state).unwrap();
        let recipe = |song: &str, number: f32| (music.join(song), 5, TASTE, [number; NUMBERS]);
        let found = |song, number| vec![News::Recipe(Box::new(recipe(song, number)))];
        let published = |share: &Share| -> Vec<(String, f32)> {
            let songs: Snapshot = unpack(TUNING_VERSION, &fs::read(&share.recipes_file).unwrap()).unwrap();
            songs
                .into_iter()
                .map(|(path, .., numbers)| (path, numbers[0]))
                .collect()
        };
        let (mut one, mut two) = (open(), open());
        run(&mut one, found("a", 1.0));
        run(&mut two, found("b", 1.0));
        assert_eq!(published(&one), [("a".into(), 1.0), ("b".into(), 1.0)]);
        // What the other found out later holds, also where this one knew the song.
        run(&mut one, found("b", 2.0));
        run(&mut two, found("c", 1.0));
        assert_eq!(
            published(&one),
            [("a".into(), 1.0), ("b".into(), 2.0), ("c".into(), 1.0)]
        );
        // What cannot be read now may have more, and stays.
        let allow = |mode| fs::set_permissions(&one.recipes_file, fs::Permissions::from_mode(mode)).unwrap();
        allow(0o000);
        two.keep([recipe("d", 1.0)]);
        if fs::read(&one.recipes_file).is_err() {
            assert!(two.save_recipes(false).is_err());
        }
        allow(0o600);
        two.save_recipes(false).unwrap();
        assert_eq!(published(&one).len(), 4);
        // The next start leaves out songs that are gone and not in the cache.
        let mut next = open();
        next.keep([recipe("c", 1.0)]);
        run(&mut next, Vec::new());
        assert_eq!(published(&next), [("b".into(), 2.0), ("c".into(), 1.0)]);
    }

    #[test]
    fn recipes_are_published_while_more_of_them_come() {
        let folder = Folder::new("mutty-sync-steady");
        let mut share = open(&folder, "/music", &folder);
        share.pace = Duration::from_millis(200);
        let file = share.recipes_file.clone();
        let (tx, rx) = channel();
        std::thread::scope(|scope| {
            scope.spawn(move || share.follow(&rx, &|_| {}, || Ok(Listening::default())));
            let is_published = (0..100).any(|song| {
                let song = Path::new("/music").join(song.to_string());
                tx.send(News::Recipe(Box::new((song, 5, TASTE, [0.0; NUMBERS]))))
                    .unwrap();
                std::thread::sleep(Duration::from_millis(20));
                file.exists()
            });
            drop(tx);
            assert!(is_published);
        });
    }

    #[test]
    fn a_file_with_nothing_new_is_left_alone() {
        let folder = Folder::new("mutty-sync-same");
        let file = folder.join("file");
        publish(&file, b"one").unwrap();
        let before = fs::metadata(&file).unwrap().modified().unwrap();
        publish(&file, b"one").unwrap();
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), before);
        publish(&file, b"two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two");
    }

    #[test]
    fn choices_and_plays_outlive_their_music_folder_here() {
        let folder = Folder::new("mutty-sync-gone");
        let mut share = open(&folder, "/music", &folder);
        let gone = History {
            favorites: vec![("a".into(), false, 9), ("b".into(), true, u64::MAX)],
            plays: vec![("a".into(), 7), ("a".into(), 8)],
        };
        fs::write(&share.history_file, serde_json::to_vec(&gone).unwrap()).unwrap();
        run(&mut share, Vec::new());
        let kept = read_history(&share.history_file).unwrap();
        assert_eq!(kept.favorites, [("a".into(), false, 9)]);
        assert_eq!(kept.plays, [("a".into(), 7), ("a".into(), 8)]);
    }
}
