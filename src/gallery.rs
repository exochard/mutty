//! The sleeves on screen, made in the background from covers and kept as long as
//! there is room.

use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use image::RgbaImage;

use crate::art::{Art, Store};
use crate::disk::Disk;
use crate::library::Song;

/// Bytes of pictures to keep. Those asked for last are kept in any case.
const ROOM: usize = 96 << 20;

/// How a cover is painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Cut {
    /// How many dots wide and high.
    pub size: [u32; 2],
    /// How many of them share the two colours of a cell.
    pub cell: [u32; 2],
    /// It lies further back.
    pub is_far: bool,
}

#[derive(Clone, Debug)]
pub struct Want {
    /// Nothing while it is not known, and has to be read from the song.
    pub art: Option<Art>,
    pub song: PathBuf,
    /// Nothing, when only the colour is needed.
    pub cut: Option<Cut>,
}

/// What one worker does while the others do something else.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Job {
    Paint(u64),
    Read(PathBuf),
}

impl Want {
    pub fn new(song: &Song, art: Option<Art>, cut: Option<Cut>) -> Self {
        let song = song.path.clone();
        Want { art, song, cut }
    }

    fn job(&self) -> Job {
        match self.art {
            Some(art) => Job::Paint(art.id()),
            None => Job::Read(self.song.clone()),
        }
    }
}

/// What the gallery has to tell.
pub enum News {
    /// More sleeves are ready.
    Ready,
    /// The cover of a song that had not been read.
    Found(PathBuf, Art),
}

struct Made {
    image: Arc<RgbaImage>,
    /// The last time it was asked for.
    asked: u64,
}

#[derive(Default)]
struct State {
    /// By the number of the cover.
    made: HashMap<u64, HashMap<Cut, Made>>,
    /// What is on screen and not made yet, the last of it first.
    wanted: Vec<Want>,
    at_work: HashSet<Job>,
    /// Counts how often everything was forgotten. What was begun before is old.
    round: u64,
    time: u64,
}

struct Shared {
    covers: Arc<Store>,
    disk: Arc<Disk>,
    workers: usize,
    state: Mutex<State>,
    /// There is something to make.
    news: Condvar,
    tell: Box<dyn Fn(News) + Send + Sync>,
}

pub struct Gallery(Arc<Shared>);

impl Gallery {
    pub fn open(covers: Arc<Store>, disk: Arc<Disk>, tell: impl Fn(News) + Send + Sync + 'static) -> Self {
        // Half of the machine stays free for the music and everything else.
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
        let shared = Arc::new(Shared {
            covers,
            disk,
            workers,
            state: Mutex::default(),
            news: Condvar::new(),
            tell: Box::new(tell),
        });
        for _ in 0..workers {
            let ours = shared.clone();
            let started = std::thread::Builder::new()
                .name("covers".into())
                .spawn(move || ours.work());
            // With fewer of them it takes longer, and without any none shows.
            if started.is_err() {
                break;
            }
        }
        Gallery(shared)
    }

    /// `None` until it has been made.
    pub fn picture(&self, art: Art, cut: &Cut) -> Option<Arc<RgbaImage>> {
        Some(self.0.state().made.get(&art.id())?.get(cut)?.image.clone())
    }

    /// Make these next, the first of them first, and forget what was wanted
    /// before.
    pub fn want(&self, mut wants: Vec<Want>) {
        let mut state = self.0.state();
        state.time += 1;
        let time = state.time;
        wants.retain(|want| {
            if let Some((art, cut)) = want.art.zip(want.cut)
                && let Some(made) = state.made.get_mut(&art.id()).and_then(|cuts| cuts.get_mut(&cut))
            {
                made.asked = time;
            }
            state.is_missing(want)
        });
        wants.reverse();
        state.wanted = wants;
        if !state.wanted.is_empty() {
            self.0.news.notify_all();
        }
    }

    /// Make all of them again.
    pub fn forget(&self) {
        let mut state = self.0.state();
        state.round += 1;
        state.wanted.clear();
        state.made.clear();
    }
}

impl State {
    /// Whether there is something to do for it.
    fn is_missing(&self, want: &Want) -> bool {
        let Some(art) = want.art else { return true };
        let made = self.made.get(&art.id());
        want.cut
            .is_some_and(|cut| made.is_none_or(|cuts| !cuts.contains_key(&cut)))
    }

    /// The next cover to work on and all that is wanted of it. While the disk is
    /// left to a song no other is read, and of all the workers one never reads:
    /// those that do may have to wait, and there is always something to paint.
    fn next(&mut self, left_to: Option<&Path>, workers: usize) -> Option<Vec<Want>> {
        let mut wanted = std::mem::take(&mut self.wanted);
        // It may have been made since it was asked for.
        wanted.retain(|want| self.is_missing(want));
        let reading = self.at_work.iter().filter(|job| matches!(job, Job::Read(_))).count();
        let can_begin = |job: &Job| match (job, left_to) {
            (Job::Read(song), Some(first)) => song == first,
            (Job::Read(_), None) => reading == 0 || reading + 1 < workers,
            (Job::Paint(_), _) => true,
        };
        let job = wanted
            .iter()
            .rev()
            .map(Want::job)
            .find(|job| can_begin(job) && !self.at_work.contains(job));
        let is_own = |want: &Want| Some(want.job()) == job;
        let (mut own, rest): (Vec<Want>, Vec<Want>) = wanted.into_iter().partition(is_own);
        own.reverse();
        self.wanted = rest;
        self.at_work.insert(job?);
        Some(own)
    }

    /// Let go of what nobody has asked for the longest.
    fn tidy(&mut self) {
        let size = |made: &Made| made.image.as_raw().len();
        let all = self.made.values().flat_map(HashMap::values);
        let mut ages: Vec<(u64, usize)> = all.map(|made| (made.asked, size(made))).collect();
        ages.sort_unstable_by_key(|(asked, _)| std::cmp::Reverse(*asked));
        let mut room = ROOM;
        let too_much = ages.into_iter().find(|(_, size)| {
            let fits = room.checked_sub(*size);
            room = fits.unwrap_or(0);
            fits.is_none()
        });
        if let Some((oldest, _)) = too_much {
            for cuts in self.made.values_mut() {
                cuts.retain(|_, made| made.asked > oldest || made.asked == self.time);
            }
        }
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn work(&self) {
        let mut state = self.state();
        loop {
            let Some(wants) = state.next(self.disk.left_to().as_deref(), self.workers) else {
                state = self.news.wait(state).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let round = state.round;
            drop(state);
            let Want { art: known, song, .. } = &wants[0];
            let art = known.unwrap_or_else(|| self.covers.read(song, &self.disk));
            // Of some only the colour is wanted.
            let cover = LazyCell::new(|| self.covers.open(art));
            for cut in wants.iter().filter_map(|want| want.cut) {
                let image = Arc::new(cover.sleeve(&cut));
                let mut state = self.state();
                if state.round != round {
                    break;
                }
                let asked = state.time;
                state
                    .made
                    .entry(art.id())
                    .or_default()
                    .insert(cut, Made { image, asked });
                state.tidy();
            }
            state = self.state();
            state.at_work.remove(&wants[0].job());
            if state.round == round {
                // By now it is known, and the next drawing asks for what it lacks.
                state.wanted.retain(|want| want.job() != Job::Read(song.clone()));
            }
            // Something of this cover may have been wanted meanwhile.
            self.news.notify_one();
            // Told last, or another would begin to paint it as well. What was read
            // before all was forgotten may be wrong by now.
            let is_new = known.is_none() && state.round == round;
            (self.tell)(match is_new {
                true => News::Found(song.clone(), art),
                false => News::Ready,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::*;
    use crate::art::tests::png;
    use crate::folder::Folder;

    const LONG: Duration = Duration::from_secs(10);

    fn cut(side: u32) -> Cut {
        Cut {
            size: [side; 2],
            cell: [1, 2],
            is_far: false,
        }
    }

    fn want(song: &str, art: Option<Art>, side: Option<u32>) -> Want {
        Want {
            art,
            song: song.into(),
            cut: side.map(cut),
        }
    }

    /// A gallery that ends its work before the folder with its covers goes: a
    /// worker makes that folder where it is missing.
    struct Idle(Gallery);

    impl std::ops::Deref for Idle {
        type Target = Gallery;

        fn deref(&self) -> &Gallery {
            &self.0
        }
    }

    impl Drop for Idle {
        fn drop(&mut self) {
            self.forget();
            let start = std::time::Instant::now();
            // One that panicked never ends its work.
            while !self.0.0.state().at_work.is_empty() && start.elapsed() < LONG {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn covers_are_painted_while_songs_wait_for_the_disk() {
        let art = Some(Art::NONE);
        let next = |left_to: Option<&str>, at_work: &[&str], wanted: &[Want]| {
            let at_work = at_work.iter().map(|song| Job::Read(song.into())).collect();
            let mut state = State {
                wanted: wanted.iter().rev().cloned().collect(),
                at_work,
                ..State::default()
            };
            let wants = state.next(left_to.map(Path::new), 3)?;
            Some(wants[0].job())
        };
        let read = |song: &str| want(song, None, None);
        let paint = want("p", art, Some(1));
        let all = [read("a"), read("b"), paint];
        assert_eq!(next(None, &[], &all), Some(Job::Read("a".into())));
        assert_eq!(next(Some("b"), &[], &all), Some(Job::Read("b".into())));
        assert_eq!(next(Some("c"), &[], &all), Some(Job::Paint(0)));
        // The last of three workers does not read, but for the song that was chosen.
        assert_eq!(next(None, &["x", "y"], &all), Some(Job::Paint(0)));
        assert_eq!(next(None, &["x", "y"], &all[..2]), None);
        assert_eq!(next(Some("b"), &["x", "y"], &all), Some(Job::Read("b".into())));
    }

    #[test]
    fn a_cover_is_opened_once_for_all_that_is_wanted_of_it() {
        let art = Some(Art::NONE);
        let mut state = State {
            wanted: vec![
                want("b", None, Some(1)),
                want("a", art, Some(2)),
                want("b", None, None),
                want("c", art, Some(1)),
            ],
            ..State::default()
        };
        let cuts = |wants: Vec<Want>| wants.iter().map(|w| (w.job(), w.cut)).collect::<Vec<_>>();
        let (paint, read) = (Job::Paint(0), Job::Read("b".into()));
        assert_eq!(
            cuts(state.next(None, 4).unwrap()),
            [(paint.clone(), Some(cut(1))), (paint, Some(cut(2)))]
        );
        // While it is painted nobody else begins on it.
        state.wanted.push(want("a", art, Some(3)));
        assert_eq!(
            cuts(state.next(None, 4).unwrap()),
            [(read.clone(), None), (read, Some(cut(1)))]
        );
        assert!(state.next(None, 4).is_none() && state.wanted.len() == 1);
    }

    #[test]
    fn a_song_that_was_not_read_tells_its_cover_and_shows_it() {
        let folder = Folder::new("mutty-gallery");
        std::fs::write(folder.join("cover.png"), png(64, |_, _| [20, 40, 200])).unwrap();
        let (tx, news) = channel();
        let store = Arc::new(Store::new(folder.join("covers")));
        let gallery = Idle(Gallery::open(store, Arc::default(), move |news| {
            tx.send(news).unwrap_or_default()
        }));
        let song = folder.join("1.mp3");
        gallery.want(vec![want(song.to_str().unwrap(), None, Some(4))]);
        let Ok(News::Found(of, art)) = news.recv_timeout(LONG) else {
            panic!("nothing was found")
        };
        assert!(of == song && !art.is_none());
        let first = gallery.picture(art, &cut(4)).unwrap();
        assert!(first.get_pixel(1, 1).0[2] > 150);
        // Another size leaves the first alone, and what is there is not made again.
        gallery.want(vec![want("1", Some(art), Some(4)), want("1", Some(art), Some(6))]);
        assert!(matches!(news.recv_timeout(LONG), Ok(News::Ready)));
        assert!(gallery.picture(art, &cut(6)).is_some());
        assert!(Arc::ptr_eq(&gallery.picture(art, &cut(4)).unwrap(), &first));
        gallery.forget();
        assert!(gallery.picture(art, &cut(4)).is_none());
    }

    /// What is told of a song when this happens while its cover is read, and
    /// whether that leaves something to do.
    fn meanwhile(name: &str, happens: impl FnOnce(&Gallery, Want)) -> (News, bool) {
        use rustix::fs::{CWD, FileType, Mode, mknodat};

        let folder = Folder::new(&format!("mutty-{name}"));
        // Reading a pipe takes until somebody writes into it.
        let cover = folder.join("cover.png");
        mknodat(CWD, &cover, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
        let (tx, news) = channel();
        let store = Arc::new(Store::new(folder.join("covers")));
        let gallery = Idle(Gallery::open(store, Arc::default(), move |news| {
            tx.send(news).unwrap_or_default()
        }));
        let song = want(folder.join("1.mp3").to_str().unwrap(), None, None);
        gallery.want(vec![song.clone()]);
        let mut pipe = std::fs::OpenOptions::new().write(true).open(&cover).unwrap();
        happens(&gallery, song);
        std::io::Write::write_all(&mut pipe, &png(8, |_, _| [20, 40, 200])).unwrap();
        drop(pipe);
        let told = news.recv_timeout(LONG).unwrap();
        let state = gallery.0.0.state();
        let is_busy = !state.wanted.is_empty() || !state.at_work.is_empty();
        (told, is_busy)
    }

    #[test]
    fn a_song_that_is_wanted_again_while_it_is_read_is_read_once() {
        let (told, is_busy) = meanwhile("once", |gallery, song| gallery.want(vec![song]));
        assert!(matches!(told, News::Found(..)) && !is_busy);
    }

    #[test]
    fn what_was_read_before_all_was_forgotten_is_not_told() {
        let (told, _) = meanwhile("forgotten", |gallery, _| gallery.forget());
        assert!(matches!(told, News::Ready));
    }

    #[test]
    fn a_record_without_a_cover_has_a_sleeve() {
        let (tx, news) = channel();
        let store = Arc::new(Store::new(Path::new("/nowhere").into()));
        let gallery = Gallery::open(store, Arc::default(), move |news| tx.send(news).unwrap_or_default());
        gallery.want(vec![want("/nowhere/1.mp3", Some(Art::NONE), Some(4))]);
        news.recv_timeout(LONG).unwrap();
        assert_eq!(gallery.picture(Art::NONE, &cut(4)).unwrap().width(), 4);
    }

    #[test]
    fn what_is_on_screen_outlasts_what_was() {
        let made = |asked| Made {
            image: Arc::new(RgbaImage::new(2048, 2048)),
            asked,
        };
        let mut state = State {
            time: 9,
            ..State::default()
        };
        let cuts = |times: [u64; 7]| (0..).zip(times).map(|(i, t)| (cut(i), made(t)));
        state.made.insert(1, cuts([1, 2, 3, 4, 5, 6, 9]).collect());
        state.tidy();
        let mut left: Vec<u64> = state.made[&1].values().map(|m| m.asked).collect();
        left.sort();
        assert_eq!(left, [2, 3, 4, 5, 6, 9]);
        // Too much of it at once stays all the same, and nothing else does.
        state.made.insert(1, cuts([9, 9, 9, 9, 9, 9, 8]).collect());
        state.made.insert(2, cuts([9, 7, 6, 5, 4, 3, 2]).collect());
        state.tidy();
        assert_eq!((state.made[&1].len(), state.made[&2].len()), (6, 1));
    }
}
