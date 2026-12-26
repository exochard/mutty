//! The pictures of the records on screen, made in the background from their
//! covers and kept as long as there is room.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use image::RgbaImage;

use crate::cover::{Cover, Tint};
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
    /// The name of the record, the same for all of its songs.
    pub record: String,
    /// Songs of it. The cover that most of them have is that of the record.
    pub songs: Vec<PathBuf>,
    /// Nothing, when only the colour is needed.
    pub cut: Option<Cut>,
}

impl Want {
    /// The colour of a song's record.
    pub fn tint(song: &Song) -> Self {
        Want {
            record: song.record(),
            songs: vec![song.path.clone()],
            cut: None,
        }
    }

    /// The cover that one song carries itself, which can be another than that of
    /// its record: a single, or the picture of its video.
    pub fn own(song: &Song) -> Self {
        Want {
            record: own_name(song),
            ..Want::tint(song)
        }
    }
}

/// No record is called so, as each of them has the name of its artist first.
fn own_name(song: &Song) -> String {
    format!("\0{}", song.path.display())
}

/// What there is to know of a cover without painting it.
struct Known {
    tint: Tint,
    /// There is no cover.
    is_bare: bool,
    /// How many songs told which cover it is. While the folders are read there
    /// come more.
    songs: usize,
}

struct Made {
    image: Arc<RgbaImage>,
    /// The last time it was asked for.
    asked: u64,
}

#[derive(Default)]
struct State {
    known: HashMap<String, Known>,
    made: HashMap<String, HashMap<Cut, Made>>,
    /// What is on screen and not made yet, the last of it first.
    wanted: Vec<Want>,
    /// Records whose cover is being read.
    at_work: HashSet<String>,
    /// Counts how often everything was forgotten. What was begun before is old.
    round: u64,
    time: u64,
}

struct Shared {
    state: Mutex<State>,
    /// There is something to make.
    news: Condvar,
    /// More is ready.
    tell: Box<dyn Fn() + Send + Sync>,
}

pub struct Gallery(Arc<Shared>);

impl Gallery {
    pub fn open(tell: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            news: Condvar::new(),
            tell: Box::new(tell),
        });
        // Half of the machine stays free for the music and everything else.
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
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

    /// `None` until the cover has been read.
    pub fn tint(&self, record: &str) -> Option<Tint> {
        Some(self.0.state().known.get(record)?.tint)
    }

    /// The colour of one song: from the cover it carries, else from its record.
    pub fn tint_of(&self, song: &Song) -> Option<Tint> {
        let state = self.0.state();
        let own = state.known.get(&own_name(song))?;
        match own.is_bare {
            true => Some(state.known.get(&song.record())?.tint),
            false => Some(own.tint),
        }
    }

    /// Whether a song is known to carry no cover.
    pub fn is_bare(&self, song: &Song) -> bool {
        let state = self.0.state();
        state.known.get(&own_name(song)).is_some_and(|own| own.is_bare)
    }

    /// `None` until it has been made.
    pub fn picture(&self, record: &str, cut: &Cut) -> Option<Arc<RgbaImage>> {
        Some(self.0.state().made.get(record)?.get(cut)?.image.clone())
    }

    /// Make these next, the first of them first, and forget what was wanted
    /// before.
    pub fn want(&self, wants: Vec<Want>) {
        let mut state = self.0.state();
        state.time += 1;
        let time = state.time;
        let mut wanted = Vec::new();
        for want in wants {
            let is_known = state.is_known(&want);
            let made = want.cut.and_then(|cut| state.made.get_mut(&want.record)?.get_mut(&cut));
            let is_made = made.map(|made| made.asked = time).is_some();
            if !(is_known && (is_made || want.cut.is_none())) {
                wanted.push(want);
            }
        }
        wanted.reverse();
        state.wanted = wanted;
        if !state.wanted.is_empty() {
            self.0.news.notify_all();
        }
    }

    /// Read every cover again.
    pub fn forget(&self) {
        let mut state = self.0.state();
        state.round += 1;
        state.wanted.clear();
        state.known.clear();
        state.made.clear();
    }
}

impl State {
    /// Whether its cover has been read, and from no fewer songs.
    fn is_known(&self, want: &Want) -> bool {
        let known = self.known.get(&want.record);
        known.is_some_and(|known| known.songs >= want.songs.len())
    }

    /// The next record to work on and all that is wanted of it.
    fn next(&mut self) -> Option<Vec<Want>> {
        let mut wanted = std::mem::take(&mut self.wanted);
        // It may have been made since it was asked for.
        wanted.retain(|want| {
            let made = self.made.get(&want.record);
            let is_made = want
                .cut
                .is_none_or(|cut| made.is_some_and(|cuts| cuts.contains_key(&cut)));
            !(is_made && self.is_known(want))
        });
        self.wanted = wanted;
        let is_free = |want: &Want| !self.at_work.contains(&want.record);
        let record = self.wanted.iter().rev().find(|want| is_free(want))?.record.clone();
        let (mut own, rest): (Vec<Want>, Vec<Want>) = self.wanted.drain(..).partition(|want| want.record == record);
        own.reverse();
        self.wanted = rest;
        self.at_work.insert(record);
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
            let Some(wants) = state.next() else {
                state = self.news.wait(state).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let round = state.round;
            drop(state);
            let record = &wants[0].record;
            let cover = Cover::of(&wants[0].songs);
            {
                let mut state = self.state();
                if state.round == round {
                    let (tint, songs) = (cover.tint, wants[0].songs.len());
                    let is_bare = cover.is_bare();
                    let before = state.known.insert(record.clone(), Known { tint, is_bare, songs });
                    // With more songs it may be another cover. Then only those stay
                    // that are made anew now.
                    if before.is_some_and(|before| before.songs < songs)
                        && let Some(made) = state.made.get_mut(record)
                    {
                        made.retain(|cut, _| wants.iter().any(|want| want.cut == Some(*cut)));
                    }
                }
            }
            for cut in wants.iter().filter_map(|want| want.cut) {
                let image = cover.sleeve(&cut);
                let mut state = self.state();
                if state.round != round {
                    break;
                }
                let made = Made {
                    image: Arc::new(image),
                    asked: state.time,
                };
                state.made.entry(record.clone()).or_default().insert(cut, made);
                state.tidy();
            }
            state = self.state();
            state.at_work.remove(record);
            // Something of this record may have been wanted meanwhile.
            self.news.notify_one();
            (self.tell)();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::*;
    use crate::library::by_place;
    use std::path::Path;

    const LONG: Duration = Duration::from_secs(10);

    fn want(record: &str, side: Option<u32>) -> Want {
        Want {
            record: record.into(),
            songs: vec!["/nowhere/1.mp3".into()],
            cut: side.map(cut),
        }
    }

    fn cut(side: u32) -> Cut {
        Cut {
            size: [side; 2],
            cell: [1, 2],
            is_far: false,
        }
    }

    #[test]
    fn a_record_is_read_once_for_all_that_is_wanted_of_it() {
        let mut state = State {
            wanted: vec![
                want("b", Some(1)),
                want("a", Some(2)),
                want("b", None),
                want("a", Some(1)),
            ],
            ..State::default()
        };
        let sides = |wants: Vec<Want>| wants.iter().map(|w| (w.record.clone(), w.cut)).collect::<Vec<_>>();
        assert_eq!(
            sides(state.next().unwrap()),
            [("a".into(), Some(cut(1))), ("a".into(), Some(cut(2)))]
        );
        // While it is read nobody else begins on it.
        state.wanted.push(want("a", Some(3)));
        assert_eq!(
            sides(state.next().unwrap()),
            [("b".into(), None), ("b".into(), Some(cut(1)))]
        );
        assert!(state.next().is_none());
    }

    #[test]
    fn a_record_is_read_again_when_more_of_its_songs_are_known() {
        let (tx, news) = channel();
        let gallery = Gallery::open(move || tx.send(()).unwrap_or_default());
        let picture = |side| gallery.picture("a", &cut(side));
        let make = |wants| {
            gallery.want(wants);
            news.recv_timeout(LONG).unwrap();
        };
        make(vec![want("a", Some(4))]);
        let first = picture(4).unwrap();
        // Another size leaves the first alone.
        make(vec![want("a", Some(6))]);
        assert!(picture(6).is_some() && Arc::ptr_eq(&picture(4).unwrap(), &first));
        let mut more = want("a", Some(4));
        more.songs.push("/nowhere/2.mp3".into());
        make(vec![more.clone()]);
        assert!(picture(6).is_none() && !Arc::ptr_eq(&picture(4).unwrap(), &first));
        assert!(gallery.0.state().is_known(&more));
        gallery.forget();
        assert!(picture(4).is_none() && gallery.0.state().wanted.is_empty());
    }

    #[test]
    fn a_song_without_a_cover_has_that_of_its_record() {
        let gallery = Gallery::open(|| {});
        let song = by_place(Path::new("/a/1.mp3"), Path::new("/"));
        let blue = Tint::like(ratatui::style::Color::Rgb(20, 40, 200));
        let know = |name: String, tint, is_bare| {
            let known = Known {
                tint,
                is_bare,
                songs: 1,
            };
            gallery.0.state().known.insert(name, known);
        };
        // Until its own is read, what was before stays.
        know(song.record(), blue, false);
        assert_eq!(gallery.tint_of(&song), None);
        know(own_name(&song), Tint::LAMP, true);
        assert_eq!((gallery.tint_of(&song), gallery.is_bare(&song)), (Some(blue), true));
        know(own_name(&song), Tint::LAMP, false);
        assert_eq!(
            (gallery.tint_of(&song), gallery.is_bare(&song)),
            (Some(Tint::LAMP), false)
        );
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
        state.made.insert("a".into(), cuts([1, 2, 3, 4, 5, 6, 9]).collect());
        state.tidy();
        let mut left: Vec<u64> = state.made["a"].values().map(|m| m.asked).collect();
        left.sort();
        assert_eq!(left, [2, 3, 4, 5, 6, 9]);
        // Too much of it at once stays all the same, and nothing else does.
        state.made.insert("a".into(), cuts([9, 9, 9, 9, 9, 9, 8]).collect());
        state.made.insert("b".into(), cuts([9, 7, 6, 5, 4, 3, 2]).collect());
        state.tidy();
        assert_eq!((state.made["a"].len(), state.made["b"].len()), (6, 1));
    }

    #[test]
    fn pictures_come_with_news() {
        let (tx, news) = channel();
        let gallery = Gallery::open(move || tx.send(()).unwrap_or_default());
        assert!(gallery.tint("a").is_none());
        gallery.want(vec![want("a", Some(4))]);
        news.recv_timeout(LONG).unwrap();
        assert_eq!(gallery.tint("a"), Some(Tint::LAMP));
        assert_eq!(gallery.picture("a", &cut(4)).unwrap().width(), 4);
        gallery.forget();
        assert!(gallery.picture("a", &cut(4)).is_none());
    }
}
