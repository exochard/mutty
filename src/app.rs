//! All state, and what every key, click and report does to it.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect, Size};

use crate::analysis::Analysis;
use crate::browser::{self, Browser, Place, PlaceRow};
use crate::command::{Command, PaneMove, Seek, Side, Spec, Step, ViewChoice, Volume, specs};
use crate::config::{self, Settings, Source};
use crate::engine::{self, Engine, EngineEvent};
use crate::layout::{Hidden, Pane, Placed, Room, is_form};
use crate::library::{Library, ScanNews, Scanned, Scanner, Song};
use crate::mpv::EntryId;
use crate::queue::{Coming, Queue};
use crate::ui;

pub enum Msg {
    Term(Event),
    Engine(EngineEvent),
    Scanned(Scanned),
    /// More of the covers has been made.
    Covers,
    /// The settings file has changed.
    Settings,
    /// The system or the shell wants the program gone.
    End,
}

macro_rules! message_from {
    ($($kind:ident($from:ty)),*) => {
        $(impl From<$from> for Msg {
            fn from(value: $from) -> Self {
                Msg::$kind(value)
            }
        })*
    };
}
message_from!(Term(Event), Engine(EngineEvent), Scanned(Scanned));

/// What the main loop does after an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Go,
    /// Read the covers again, which may have changed with the songs.
    ReadCovers,
    Suspend,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typing {
    Search,
    Command,
}

/// What a click on a part of the screen means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Tab(usize),
    Place(usize),
    Record(usize),
    /// A song of the open place.
    Song(usize),
    /// One that the search has found, by its row.
    Found(usize),
    /// What comes next from this place in the queue on.
    Queued(usize),
    /// Anywhere along it is a moment of the song.
    Timeline,
}

/// How far mpv is with a song it was given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// What it reports still belongs to the song before.
    #[default]
    Asked,
    Opening,
    Open,
}

/// The song as it plays.
#[derive(Default)]
pub struct Playback {
    entry: Option<EntryId>,
    phase: Phase,
    /// The place in the queue that mpv goes on to by itself.
    next: Option<(EntryId, usize)>,
    /// Where the song was, and when that was read.
    position: f64,
    read_at: Option<Instant>,
    /// Where to go once the song is open.
    wanted: Option<f64>,
    pub length: f64,
    pub paused: bool,
    pub codec: String,
    pub sample_rate: f64,
    /// Songs in a row that would not play.
    failures: usize,
}

impl Playback {
    pub fn is_playing(&self) -> bool {
        self.entry.is_some()
    }

    /// Sound is coming out at this moment.
    pub fn is_running(&self) -> bool {
        self.read_at.is_some() && !self.paused
    }

    pub fn position(&self) -> f64 {
        let since = self
            .read_at
            .filter(|_| !self.paused)
            .map_or(0.0, |at| at.elapsed().as_secs_f64());
        let position = self.position + since;
        if self.length > 0.0 {
            position.min(self.length)
        } else {
            position
        }
    }
}

pub struct App {
    pub settings: Settings,
    source: Source,
    tx: Sender<Msg>,
    engine: Engine,
    /// Pixels of a cell.
    pub cell: Size,
    /// Whether the terminal can write in several sizes.
    pub large_text: bool,
    /// The folder mutty was opened on, beside those in the settings.
    here: Option<PathBuf>,
    /// Songs of each folder that is read.
    folders: BTreeMap<PathBuf, Vec<Arc<Song>>>,
    /// Files read so far and files in all, while a folder is being read.
    pub reading: BTreeMap<PathBuf, (usize, usize)>,
    /// The last scan, and how to stop it.
    scan: Option<(JoinHandle<()>, Arc<AtomicBool>)>,
    pub browser: Browser,
    /// The cursor of the index is on a place rather than on a record.
    pub at_places: bool,
    pub queue: Queue,
    /// The cursor in what comes next, by the place in the queue.
    pub queue_at: usize,
    pub playback: Playback,
    pub volume: f64,
    pub muted: bool,
    pub analysis: Option<Arc<Analysis>>,
    /// The song the cursor is on while the queue is empty, and since when.
    resting: Option<(PathBuf, Instant)>,
    pub tab: usize,
    pub hidden: Hidden,
    pub focus: Pane,
    pub typing: Option<(Typing, String)>,
    pub message: Option<Message>,
    /// The first line of the help that shows, while it is open.
    pub help: Option<usize>,
    /// The size of the window, and what the last drawing put where.
    pub screen: Rect,
    pub placed: Placed,
    pub hits: Vec<(Rect, Hit)>,
    /// Where a row was clicked last, and when.
    clicked: Option<(Position, Instant)>,
}

/// A line of news that goes away by itself.
pub struct Message {
    pub text: String,
    pub is_error: bool,
    since: Instant,
}

const MESSAGE_FOR: Duration = Duration::from_secs(5);
/// A cursor passes many songs. One it stays on this long is worth a wave.
const REST: Duration = Duration::from_millis(150);
/// Two clicks within this are one double click.
const DOUBLE: Duration = Duration::from_millis(400);

impl App {
    pub fn new(
        settings: Settings,
        source: Source,
        here: Option<PathBuf>,
        engine: Engine,
        large_text: bool,
        tx: Sender<Msg>,
    ) -> Self {
        let places = places(&settings.folders, here.as_ref());
        let open = here.clone().map_or(Place::Everywhere, Place::Folder);
        let volume = settings.audio.volume;
        let hidden = settings.hide.clone();
        let mut app = App {
            settings,
            source,
            tx,
            engine,
            cell: Size::new(1, 2),
            large_text,
            here,
            folders: BTreeMap::new(),
            reading: BTreeMap::new(),
            scan: None,
            browser: Browser::new(places, &open),
            at_places: false,
            queue: Queue::default(),
            queue_at: 0,
            playback: Playback::default(),
            volume,
            muted: false,
            analysis: None,
            resting: None,
            tab: 0,
            hidden,
            focus: Pane::Records,
            typing: None,
            message: None,
            help: None,
            screen: Rect::ZERO,
            placed: Placed::default(),
            hits: Vec::new(),
            clicked: None,
        };
        app.scan();
        app
    }

    /// Read every folder, the one mutty was opened on first.
    fn scan(&mut self) {
        let folder = |row: &PlaceRow| match &row.place {
            Place::Folder(folder) => Some(folder.clone()),
            Place::Everywhere => None,
        };
        let folders: Vec<PathBuf> = self.browser.places().iter().rev().filter_map(folder).collect();
        for folder in &folders {
            self.reading.insert(folder.clone(), (0, 0));
        }
        let before = self.scan.take().map(|(scan, stop)| {
            stop.store(true, Ordering::Relaxed);
            scan
        });
        let stop = Arc::new(AtomicBool::new(false));
        let scanners: Vec<Scanner> = folders
            .into_iter()
            .map(|folder| Scanner {
                cache: cache_file(&folder),
                folder,
                stop: stop.clone(),
            })
            .collect();
        let tx = self.tx.clone();
        let read = move || {
            // One at a time, since two could save the same folder. A scan that
            // panicked has ended the program.
            let _ = before.map(JoinHandle::join);
            scanners.iter().for_each(|s| s.run(&tx));
        };
        match std::thread::Builder::new().name("scan".into()).spawn(read) {
            Ok(scan) => self.scan = Some((scan, stop)),
            Err(e) => self.complain(format!("The folders cannot be read: {e}")),
        }
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.message = Some(Message {
            text: text.into(),
            is_error: false,
            since: Instant::now(),
        });
    }

    fn complain(&mut self, text: impl Into<String>) {
        self.message = Some(Message {
            text: text.into(),
            is_error: true,
            since: Instant::now(),
        });
    }

    /// Report a failed call and carry on.
    fn check<T>(&mut self, result: Result<T, crate::mpv::Error>) -> Option<T> {
        result.map_err(|e| self.complain(e.to_string())).ok()
    }

    pub fn update(&mut self, msg: Msg) -> Next {
        match msg {
            Msg::End => return Next::Quit,
            Msg::Term(event) => return self.input(event),
            Msg::Engine(event) => self.heard(event),
            Msg::Scanned(scanned) => self.scanned(scanned),
            // They are on screen, and every message brings a new drawing.
            Msg::Covers => {}
            Msg::Settings => match self.source.load() {
                Ok(settings) => self.set_settings(settings),
                Err(e) => self.complain(format!("{e:#}")),
            },
        }
        Next::Go
    }

    fn set_settings(&mut self, settings: Settings) {
        self.say("Settings loaded");
        let before = std::mem::replace(&mut self.settings, settings);
        self.tab = self.tab.min(self.settings.tabs.len() - 1);
        let (old, new) = (before.audio, self.settings.audio.clone());
        if new.replaygain != old.replaygain {
            let set = self.engine.replaygain(new.replaygain);
            self.check(set);
        }
        if new.output != old.output {
            let set = self.engine.output(&new.output);
            self.check(set);
        }
        if self.settings.hide != before.hide {
            self.hidden.clone_from(&self.settings.hide);
        }
        // A volume set by hand stays until the file names another.
        if new.volume != old.volume {
            self.set_volume(new.volume);
        }
        if self.settings.folders != before.folders {
            let places = places(&self.settings.folders, self.here.as_ref());
            self.reading.clear();
            self.folders.retain(|f, _| places.contains(&Place::Folder(f.clone())));
            self.browser.set_places(places);
            self.show_folders();
            self.scan();
        }
    }

    fn show_folders(&mut self) {
        self.browser
            .set_library(Library::new(self.folders.values().flatten().cloned()));
    }

    // ── What the workers report ────────────────────────────────────────────

    fn scanned(&mut self, scanned: Scanned) {
        let known = |row: &PlaceRow| matches!(&row.place, Place::Folder(f) if *f == scanned.folder);
        if !self.browser.places().iter().any(known) {
            return;
        }
        if let ScanNews::Reading(songs, _) | ScanNews::Songs(songs) = &scanned.news {
            self.queue.renew(songs);
        }
        match scanned.news {
            ScanNews::Reading(songs, count) => {
                self.reading.insert(scanned.folder.clone(), (count, songs.len()));
                self.folders.insert(scanned.folder, songs);
                self.show_folders();
            }
            ScanNews::Songs(songs) => {
                self.reading.remove(&scanned.folder);
                self.folders.insert(scanned.folder, songs);
                self.show_folders();
            }
            ScanNews::Failed(why) => {
                self.reading.remove(&scanned.folder);
                self.complain(why);
            }
        }
    }

    /// The song that the head of the window is about: the one that plays or would go on, and with
    /// an empty queue the one under the cursor.
    pub fn subject(&self) -> Option<&Arc<Song>> {
        self.queue.current().or(self.browser.selected())
    }

    pub fn plays(&self, song: &Song) -> bool {
        self.queue.current().is_some_and(|now| now.path == song.path)
    }

    /// The mark of the song that plays.
    pub fn mark(&self) -> &str {
        match self.playback.paused {
            true => &self.settings.symbols.paused,
            false => &self.settings.symbols.playing,
        }
    }

    fn heard(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Started(entry) => self.started(entry),
            EngineEvent::Running if self.playback.phase == Phase::Asked => {}
            EngineEvent::Running => {
                self.playback.phase = Phase::Open;
                self.playback.failures = 0;
                match self.playback.wanted.take() {
                    Some(to) => self.go_to(to),
                    None => self.read_position(),
                }
            }
            // Another song has been chosen since.
            EngineEvent::Ended(entry, _) if self.playback.entry != Some(entry) => {}
            EngineEvent::Ended(_, Ok(())) if self.playback.next.is_none() => self.stopped(),
            EngineEvent::Ended(_, Ok(())) => {}
            EngineEvent::Ended(_, Err(why)) => self.failed(&why),
            EngineEvent::NoSound(entry) if self.playback.entry != Some(entry) => {}
            // No other song would do better, so the queue stays where it is.
            EngineEvent::NoSound(_) => {
                self.halt();
                self.complain(engine::no_sound(&self.settings.audio.output));
            }
            EngineEvent::Length(secs) => self.playback.length = secs,
            EngineEvent::Paused(on) => {
                self.playback.position = self.playback.position();
                self.playback.read_at = self.playback.read_at.map(|_| Instant::now());
                self.playback.paused = on;
            }
            EngineEvent::Codec(name) => self.playback.codec = name,
            EngineEvent::SampleRate(rate) => self.playback.sample_rate = rate,
        }
    }

    pub fn read_position(&mut self) {
        if let Some(secs) = self.engine.position() {
            self.playback.position = secs;
            self.playback.read_at = Some(Instant::now());
        }
    }

    /// How long ago the position was read from mpv.
    pub fn position_age(&self) -> Option<Duration> {
        self.playback.read_at.map(|at| at.elapsed())
    }

    fn started(&mut self, entry: EntryId) {
        if let Some((_, place)) = self.playback.next.take_if(|(next, _)| *next == entry) {
            self.queue.jump(place);
            self.playback.entry = Some(entry);
            self.begin();
        }
        if self.playback.entry == Some(entry) && self.playback.phase == Phase::Asked {
            self.playback.phase = Phase::Opening;
        }
    }

    /// Change what comes when, and tell mpv.
    fn reorder<T>(&mut self, change: impl FnOnce(&mut Queue) -> T) -> T {
        // mpv may have gone on to the next song with the news still on its way.
        if let Some(entry) = self.engine.entry() {
            self.started(entry);
        }
        let result = change(&mut self.queue);
        self.follow();
        result
    }

    /// The queue points at a song that mpv has just opened.
    fn begin(&mut self) {
        self.playback.phase = Phase::Asked;
        self.playback.position = 0.0;
        self.playback.read_at = None;
        self.playback.wanted = None;
        self.playback.length = self.queue.current().map_or(0.0, |s| s.secs);
        self.follow();
    }

    /// Seconds of the song that the head of the window shows.
    pub fn length(&self) -> f64 {
        match self.subject() {
            Some(song) if !self.playback.is_playing() || self.playback.length == 0.0 => song.secs,
            _ => self.playback.length,
        }
    }

    /// Keep listening to the song that shows. With an empty queue that is
    /// the one under the cursor, once the cursor rests there: how long until then.
    pub fn tend_wave(&mut self) -> Option<Duration> {
        let song = self.subject().map(|s| s.path.clone());
        if self.analysis.as_ref().map(|a| &a.file) == song.as_ref() {
            return None;
        }
        if let Some(old) = self.analysis.take() {
            old.cancel();
        }
        let song = song?;
        if self.queue.current().is_none() {
            if self.resting.as_ref().is_none_or(|(on, _)| *on != song) {
                self.resting = Some((song.clone(), Instant::now()));
            }
            let since = self.resting.as_ref().map_or(REST, |(_, at)| at.elapsed());
            if let Some(left) = REST.checked_sub(since).filter(|left| !left.is_zero()) {
                return Some(left);
            }
        }
        // Without a thread for it the song plays all the same, only unseen.
        self.analysis = Analysis::start(&song).ok();
        None
    }

    /// Tell mpv what comes after this song, so the change has no gap.
    fn follow(&mut self) {
        if !self.playback.is_playing() {
            return;
        }
        let place = self.queue.upcoming();
        let file = place.and_then(|p| self.queue.song(p)).map(|s| s.path.clone());
        let entry = self.engine.follow_with(file.as_deref());
        self.playback.next = self.check(entry).flatten().zip(place);
    }

    fn stopped(&mut self) {
        self.playback = Playback {
            paused: self.playback.paused,
            ..Playback::default()
        };
    }

    fn failed(&mut self, why: &str) {
        self.playback.failures += 1;
        let title = self.queue.current().map(|s| s.title.clone()).unwrap_or_default();
        self.complain(format!("{title} does not play: {why}"));
        // A queue of broken files on repeat would go round for ever.
        if self.playback.next.is_none() || self.playback.failures >= self.queue.len() {
            self.halt();
        }
    }

    fn halt(&mut self) {
        let stop = self.engine.stop();
        self.check(stop);
        self.stopped();
    }

    // ── Playing ────────────────────────────────────────────────────────────

    fn play_place(&mut self, place: usize) {
        self.queue.jump(place);
        let Some(song) = self.queue.current().cloned() else {
            return;
        };
        let entry = self.engine.open(&song.path);
        if let Some(entry) = self.check(entry) {
            self.playback.entry = Some(entry);
            self.playback.next = None;
            self.begin();
        }
        let go = self.engine.pause(false);
        self.check(go);
        self.playback.paused = false;
    }

    pub fn play_songs(&mut self, songs: Vec<Arc<Song>>, start: usize) {
        if songs.is_empty() {
            return;
        }
        self.queue.replace(songs, start);
        if let Some(place) = self.queue.at() {
            self.queue_at = place + 1;
            self.play_place(place);
        }
    }

    /// The songs under the cursor: one, or all of a record or place.
    fn chosen(&self) -> Vec<Arc<Song>> {
        let some = |songs: Range<usize>| songs.filter_map(|i| self.browser.song(i).cloned()).collect();
        match self.focus {
            Pane::Records => self.browser.selected().cloned().into_iter().collect(),
            Pane::Index if self.at_places => self.browser.songs().cloned().collect(),
            Pane::Index => some(self.browser.open_songs()),
            Pane::Queue => {
                let songs = self.coming_at().map_or(0..0, |part| part.songs);
                songs.filter_map(|i| self.queue.song(i).cloned()).collect()
            }
            Pane::Tabs | Pane::Title | Pane::Wave | Pane::Cover | Pane::Line => Vec::new(),
        }
    }

    /// The part of what comes next that the cursor is on.
    fn coming_at(&self) -> Option<Coming> {
        let parts = self.queue.coming();
        let here = parts.iter().position(|part| part.songs.contains(&self.queue_at));
        parts.into_iter().nth(here.unwrap_or(0))
    }

    /// Play from the cursor on: what follows in the list comes after it.
    fn play(&mut self) {
        let start = match self.focus {
            Pane::Queue => {
                if let Some(part) = self.coming_at() {
                    self.play_place(part.songs.start);
                    self.queue_at = part.songs.start + 1;
                }
                return;
            }
            Pane::Index if self.at_places => 0,
            Pane::Index => self.browser.open_songs().start,
            _ => self.browser.at(),
        };
        self.play_songs(self.browser.songs().cloned().collect(), start);
    }

    fn add(&mut self, next: bool) {
        let songs = self.chosen();
        let said = match &songs[..] {
            [] => return,
            [song] => format!("Added {}", song.title),
            songs => format!("Added {} songs", songs.len()),
        };
        self.say(said);
        self.reorder(|queue| {
            if next {
                queue.push_next(songs);
            } else {
                queue.push(songs);
            }
        });
        self.step(1);
    }

    fn remove(&mut self) {
        let part = self.coming_at().filter(|_| self.focus == Pane::Queue);
        if let Some(part) = part {
            self.queue_at = part.songs.start;
            self.reorder(|queue| queue.remove(part.songs));
            self.step(0);
        }
    }

    fn pause(&mut self) {
        if self.playback.is_playing() {
            let pause = self.engine.pause(!self.playback.paused);
            self.check(pause);
        } else if self.queue.len() > 0 {
            self.play_place(self.queue.at().unwrap_or(0));
        } else {
            self.play();
        }
    }

    fn skip(&mut self, step: Step) {
        // Going back first returns to the start of a song that is well under way.
        if step == Step::Previous && self.playback.position() > 3.0 {
            return self.seek(Seek::To(0.0));
        }
        match self.queue.beside(step) {
            Some(place) => self.play_place(place),
            None if step == Step::Previous => self.seek(Seek::To(0.0)),
            None => self.say("This is the last song"),
        }
    }

    fn seek(&mut self, seek: Seek) {
        if !self.playback.is_playing() || self.playback.length <= 0.0 {
            return;
        }
        let length = self.playback.length;
        let to = match seek {
            Seek::By(secs) => self.playback.position() + secs,
            Seek::To(secs) => secs,
            Seek::Share(share) => length * share,
        };
        // Seeking onto the very end would skip to the next song by surprise.
        self.go_to(to.clamp(0.0, (length - 1.0).max(0.0)));
    }

    fn go_to(&mut self, to: f64) {
        if self.playback.phase == Phase::Open {
            let sought = self.engine.seek(to);
            if self.check(sought).is_none() {
                return self.read_position();
            }
        } else {
            self.playback.wanted = Some(to);
        }
        self.playback.position = to;
        self.playback.read_at = None;
    }

    fn turn_volume(&mut self, volume: Volume) {
        let level = match volume {
            Volume::By(change) => self.volume + change,
            Volume::To(level) => level,
        };
        let level = level.clamp(0.0, 100.0);
        self.say(format!("Volume {level:.0}%"));
        self.set_volume(level);
        if self.muted {
            self.mute();
        }
    }

    fn set_volume(&mut self, level: f64) {
        self.volume = level;
        let set = self.engine.volume(level);
        self.check(set);
    }

    fn mute(&mut self) {
        self.muted = !self.muted;
        let set = self.engine.mute(self.muted);
        self.check(set);
    }

    // ── Moving about ───────────────────────────────────────────────────────

    /// Move the cursor of a list by its rows.
    fn step(&mut self, by: i32) {
        if let Some(search) = &mut self.browser.search {
            search.at = browser::step(search.at, by, search.found.len());
            return;
        }
        match self.focus {
            Pane::Records => {
                let songs = self.browser.songs().len();
                self.browser.go_to(browser::step(self.browser.at(), by, songs));
            }
            Pane::Index => {
                // The places first, and then the records.
                let (places, records) = (self.browser.places().len(), self.browser.records().len());
                let at = match self.at_places {
                    true => self.browser.open_place(),
                    false => places + self.browser.open_record(),
                };
                match browser::step(at, by, places + records) {
                    to if to == at => {}
                    to if to < places => self.open_place(to),
                    to => self.open_record(to - places),
                }
            }
            Pane::Queue => {
                let parts = self.queue.coming();
                let here = parts.iter().position(|part| part.songs.contains(&self.queue_at));
                let to = browser::step(here.unwrap_or(0), by, parts.len());
                self.queue_at = parts.get(to).map_or(0, |part| part.songs.start);
            }
            _ => {}
        }
    }

    fn open_place(&mut self, place: usize) {
        self.at_places = true;
        self.browser.go_to_place(place);
    }

    fn open_record(&mut self, record: usize) {
        self.at_places = false;
        if let Some(songs) = self.browser.records().get(record) {
            self.browser.go_to(songs.start);
        }
    }

    fn page(&self) -> i32 {
        let height = self.placed.area(self.focus).map_or(20, |area| area.height);
        i32::from(height / 2).max(1)
    }

    /// The lists of the screen, those in drawers too.
    fn lists(&self) -> Vec<(Pane, Rect)> {
        let placed = self.place(self.tab, &self.hidden, None);
        placed.lists().map(|spot| (spot.pane, spot.area)).collect()
    }

    fn move_focus(&mut self, to: PaneMove) {
        let lists = self.lists();
        let Some(here) = lists.iter().position(|(p, _)| *p == self.focus) else {
            return self.settle_focus();
        };
        let from = lists[here].1;
        let found = match to {
            PaneMove::Cycle(Step::Next) => lists.get((here + 1) % lists.len()),
            PaneMove::Cycle(Step::Previous) => lists.get((here + lists.len() - 1) % lists.len()),
            PaneMove::To(side) => {
                // Read as a page: what lies below comes after, what lies above before.
                let or = match side {
                    Side::Left => Side::Up,
                    Side::Right => Side::Down,
                    side => side,
                };
                let there = lists.iter().filter(|(_, r)| lies(*r, side, from) || lies(*r, or, from));
                there.min_by_key(|(_, r)| (r.x.abs_diff(from.x) + r.y.abs_diff(from.y), r.y))
            }
        };
        if let Some((pane, _)) = found {
            self.focus = *pane;
        }
    }

    /// Keep the cursor in a list that is on screen, and out of one that is not.
    pub fn settle_focus(&mut self) {
        let lists: Vec<Pane> = self.placed.lists().map(|spot| spot.pane).collect();
        if !lists.contains(&self.focus) {
            let records = lists.iter().find(|pane| **pane == Pane::Records);
            self.focus = records.or(lists.first()).copied().unwrap_or(Pane::Wave);
        }
    }

    fn open_view(&mut self, choice: &ViewChoice) {
        let count = self.settings.tabs.len();
        let tab = match choice {
            ViewChoice::Named(name) => self.settings.tabs.iter().position(|t| t == name),
            ViewChoice::Number(n) => n.checked_sub(1).filter(|i| *i < count),
            ViewChoice::Cycle(Step::Next) => Some((self.tab + 1) % count),
            ViewChoice::Cycle(Step::Previous) => Some((self.tab + count - 1) % count),
        };
        match tab {
            Some(tab) => {
                self.tab = tab;
                self.help = None;
            }
            None if matches!(choice, ViewChoice::Named(_)) => self.complain("There is no such view"),
            None => {}
        }
    }

    fn toggle(&mut self, name: &str) {
        match self.toggled(name) {
            Some(hidden) => self.hidden = hidden,
            None => self.complain(format!("There is no {name} on this screen")),
        }
    }

    /// What is hidden once a view or pane is switched off or on; `None` where
    /// that makes no difference to the screen.
    pub fn toggled(&self, name: &str) -> Option<Hidden> {
        let mut hidden = self.hidden.clone();
        if !hidden.remove(name) {
            hidden.insert(name.to_string());
        }
        let place = |hidden| self.place(self.tab, hidden, None);
        (place(&hidden) != place(&self.hidden)).then_some(hidden)
    }

    /// What a tab puts where on the screen as it is, with the drawer open that
    /// the cursor is in, or all of them.
    pub fn place(&self, tab: usize, hidden: &Hidden, cursor: Option<Pane>) -> Placed {
        let room = Room {
            area: self.screen,
            cell: self.cell,
            hidden,
            cursor,
            rows: &|pane, name, room| ui::rows(self, pane, name, room),
        };
        self.settings.views.place(&self.settings.tabs[tab], &room)
    }

    /// Open the first view that has a pane, unless this one does.
    fn show_pane(&mut self, pane: Pane) {
        let shows = |tab: &usize| self.place(*tab, &self.hidden, None).area(pane).is_some();
        let tabs = std::iter::once(self.tab).chain(0..self.settings.tabs.len());
        if let Some(tab) = { tabs }.find(shows) {
            self.tab = tab;
        }
        self.focus = pane;
    }

    fn locate(&mut self) {
        if let Some(song) = self.queue.current().cloned() {
            self.browser.locate(&song);
            self.at_places = false;
            self.show_pane(Pane::Records);
        }
    }

    // ── Input ──────────────────────────────────────────────────────────────

    fn input(&mut self, event: Event) -> Next {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => {
                self.mouse(mouse);
                Next::Go
            }
            Event::Paste(text) => {
                if let Some((_, typed)) = &mut self.typing {
                    typed.push_str(&crate::text::clean(&text));
                    self.typed();
                }
                Next::Go
            }
            _ => Next::Go,
        }
    }

    fn key(&mut self, key: KeyEvent) -> Next {
        if self.typing.is_some() {
            return self.type_key(key);
        }
        match self.settings.keys.command(key).cloned() {
            Some(command) => self.run(&command),
            None => Next::Go,
        }
    }

    fn type_key(&mut self, key: KeyEvent) -> Next {
        let Some((kind, mut text)) = self.typing.take() else {
            return Next::Go;
        };
        match key.code {
            KeyCode::Enter => {
                return match kind {
                    Typing::Search => {
                        self.end_search(true);
                        Next::Go
                    }
                    Typing::Command if text.trim().is_empty() => Next::Go,
                    Typing::Command => match text.parse() {
                        Ok(command) => self.run(&command),
                        Err(why) => {
                            self.complain(why);
                            Next::Go
                        }
                    },
                };
            }
            KeyCode::Esc => {
                self.end_search(false);
                return Next::Go;
            }
            // An empty line closes, as in vi.
            KeyCode::Backspace if text.is_empty() => {
                self.end_search(false);
                return Next::Go;
            }
            KeyCode::Backspace => drop(text.pop()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.end_search(false);
                return Next::Go;
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                text.truncate(text.trim_end().rfind(' ').map_or(0, |i| i + 1));
            }
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => text.push(c),
            KeyCode::Tab if kind == Typing::Command => {
                text = self.completion(&text).unwrap_or(text);
            }
            KeyCode::Down => self.step(1),
            KeyCode::Up => self.step(-1),
            _ => {}
        }
        self.typing = Some((kind, text));
        self.typed();
        Next::Go
    }

    /// The words a command takes, with the names that there are now.
    pub fn takes(&self, spec: &Spec) -> Vec<String> {
        match spec.name {
            "view" => self.settings.tabs.clone(),
            "theme" => config::theme_names(),
            "toggle" => {
                let parts = self.settings.views.parts();
                // One name does for all forms of a view.
                let is_first = |name: &str| !parts.iter().any(|of| is_form(name, of));
                let names = parts
                    .iter()
                    .filter(|name| is_first(name) && self.toggled(name).is_some());
                names.map(|name| name.to_string()).collect()
            }
            _ => spec.takes.iter().map(|t| t.to_string()).collect(),
        }
    }

    /// The first command that begins with what was typed.
    pub fn completion(&self, typed: &str) -> Option<String> {
        let typed = typed.trim_start();
        let begins = |line: &String| !typed.is_empty() && line.starts_with(typed) && line != typed;
        specs().find_map(|spec| spec.lines(&self.takes(spec)).find(begins))
    }

    fn typed(&mut self) {
        if let Some((Typing::Search, text)) = &self.typing
            && self.browser.search.as_ref().is_none_or(|search| search.text() != text)
        {
            self.browser.look_for(text);
        }
    }

    /// Go back to the records, on the song that was found or where they were.
    fn end_search(&mut self, go: bool) {
        self.typing = None;
        let search = self.browser.search.take();
        if let Some(song) = search.and_then(|search| search.hit()).filter(|_| go) {
            self.browser.go_to(song);
        }
    }

    fn mouse(&mut self, mouse: MouseEvent) {
        let at = Position::new(mouse.column, mouse.row);
        let hit = self.hits.iter().find(|(r, _)| r.contains(at)).copied();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => match hit {
                Some((area, Hit::Timeline)) => {
                    let share = f64::from(at.x - area.x) / f64::from(area.width.max(1));
                    self.seek(Seek::Share(share));
                }
                Some((_, Hit::Tab(tab))) => self.open_view(&ViewChoice::Number(tab + 1)),
                Some((_, hit)) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                    // The first click may have moved the page. The second is
                    // meant for the row that the first one chose.
                    let before = self.clicked.replace((at, Instant::now()));
                    let again = before.is_some_and(|(place, when)| place == at && when.elapsed() < DOUBLE);
                    match self.row_here().filter(|_| again) {
                        Some(row) => self.click(row),
                        None => self.click(hit),
                    }
                }
                _ => {}
            },
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let by = if mouse.kind == MouseEventKind::ScrollDown {
                    3
                } else {
                    -3
                };
                if let Some(top) = self.help {
                    self.help = Some(top.saturating_add_signed(by as isize));
                    return;
                }
                let below = self
                    .placed
                    .lists()
                    .find(|spot| spot.area.contains(at))
                    .map(|spot| spot.pane);
                match below {
                    Some(pane) => {
                        self.focus = pane;
                        self.step(by);
                    }
                    None => self.turn_volume(Volume::By(f64::from(-by))),
                }
            }
            _ => {}
        }
    }

    /// The row under the cursor, by what a click on it means.
    fn row_here(&self) -> Option<Hit> {
        if let Some(search) = &self.browser.search {
            return Some(Hit::Found(search.at));
        }
        match self.focus {
            Pane::Index if self.at_places => Some(Hit::Place(self.browser.open_place())),
            Pane::Index => Some(Hit::Record(self.browser.open_record())),
            Pane::Records => Some(Hit::Song(self.browser.at())),
            Pane::Queue => self.coming_at().map(|part| Hit::Queued(part.songs.start)),
            _ => None,
        }
    }

    /// The first click puts the cursor there, the second plays.
    fn click(&mut self, hit: Hit) {
        self.help = None;
        if let Hit::Found(row) = hit {
            if let Some(search) = &mut self.browser.search {
                let again = std::mem::replace(&mut search.at, row) == row;
                if again {
                    self.end_search(true);
                }
            }
            return;
        }
        if self.row_here() == Some(hit) {
            return self.play();
        }
        self.focus = match hit {
            Hit::Place(row) => {
                self.open_place(row);
                Pane::Index
            }
            Hit::Record(row) => {
                self.open_record(row);
                Pane::Index
            }
            Hit::Song(song) => {
                // The record of a song that was found closes the search.
                self.end_search(false);
                self.browser.go_to(song);
                Pane::Records
            }
            Hit::Queued(at) => {
                self.queue_at = at;
                Pane::Queue
            }
            Hit::Tab(_) | Hit::Found(_) | Hit::Timeline => self.focus,
        };
    }

    /// The page of keys covers the lists, so commands for them turn the page or
    /// do nothing. True when that was all.
    fn run_in_help(&mut self, command: &Command, top: usize) -> bool {
        let line = |by: i32| Some(top.saturating_add_signed(by as isize));
        self.help = match command {
            Command::Rows(by) => line(*by),
            Command::Pages(by) => line(by * 10),
            Command::Top => Some(0),
            Command::Bottom => Some(usize::MAX),
            Command::Help | Command::Back => None,
            Command::Play
            | Command::Add
            | Command::AddNext
            | Command::Remove
            | Command::Clear
            | Command::Move(_)
            | Command::Locate
            | Command::Pane(_) => Some(top),
            // It would play the list below.
            Command::Pause if self.queue.len() == 0 => Some(top),
            // These need the line that the page covers.
            Command::Search | Command::Prompt => {
                self.help = None;
                return false;
            }
            Command::Pause
            | Command::Skip(_)
            | Command::Seek(_)
            | Command::Volume(_)
            | Command::Mute
            | Command::Shuffle
            | Command::Repeat
            | Command::View(_)
            | Command::Toggle(_)
            | Command::Theme(_)
            | Command::Rescan
            | Command::Suspend
            | Command::Quit => return false,
        };
        true
    }

    fn run(&mut self, command: &Command) -> Next {
        if let Some(top) = self.help
            && self.run_in_help(command, top)
        {
            return Next::Go;
        }
        match command {
            Command::Rows(by) => self.step(*by),
            Command::Pages(by) => self.step(by * self.page()),
            Command::Top => self.step(i32::MIN),
            Command::Bottom => self.step(i32::MAX),
            Command::Pane(to) => self.move_focus(*to),
            Command::View(choice) => self.open_view(choice),
            Command::Toggle(name) => self.toggle(name),
            Command::Play => self.play(),
            Command::Add => self.add(false),
            Command::AddNext => self.add(true),
            Command::Remove => self.remove(),
            Command::Clear => {
                self.queue.clear();
                self.halt();
            }
            Command::Move(by) if self.focus == Pane::Queue => {
                let from = self.coming_at().map_or(0, |part| part.songs.start);
                let step = if *by > 0 { Step::Next } else { Step::Previous };
                self.queue_at = self.reorder(|queue| queue.carry(from, step));
            }
            Command::Move(_) => {}
            Command::Locate => self.locate(),
            Command::Pause => self.pause(),
            Command::Skip(step) => self.skip(*step),
            Command::Seek(seek) => self.seek(*seek),
            Command::Volume(volume) => self.turn_volume(*volume),
            Command::Mute => self.mute(),
            Command::Shuffle => {
                self.reorder(Queue::toggle_shuffle);
                self.say(if self.queue.shuffled { "Shuffled" } else { "In order" });
            }
            Command::Repeat => self.reorder(|queue| queue.repeat = queue.repeat.cycle()),
            Command::Search => {
                self.show_pane(Pane::Records);
                self.browser.look_for("");
                self.typing = Some((Typing::Search, String::new()));
            }
            Command::Prompt => self.typing = Some((Typing::Command, String::new())),
            Command::Help => self.help = Some(0),
            Command::Back => self.message = None,
            Command::Theme(name) => {
                let before = self.source.theme.replace(name.clone());
                match self.source.load() {
                    Ok(settings) => self.settings.theme = settings.theme,
                    Err(e) => {
                        self.source.theme = before;
                        self.complain(format!("{e:#}"));
                    }
                }
            }
            Command::Rescan if self.reading.is_empty() => {
                self.say("Reading the music folders again");
                self.scan();
                return Next::ReadCovers;
            }
            Command::Rescan => {}
            Command::Suspend => return Next::Suspend,
            Command::Quit => return Next::Quit,
        }
        Next::Go
    }

    /// Drop a message that has been up long enough.
    pub fn expire_message(&mut self) {
        self.message.take_if(|m| m.since.elapsed() >= MESSAGE_FOR);
    }

    pub fn message_left(&self) -> Option<Duration> {
        self.message
            .as_ref()
            .map(|m| MESSAGE_FOR.saturating_sub(m.since.elapsed()))
    }
}

/// The music folders and the folder mutty was opened on, and when there are
/// several, everything in one.
fn places(folders: &[PathBuf], here: Option<&PathBuf>) -> Vec<Place> {
    let mut places: Vec<Place> = Vec::new();
    for folder in folders.iter().chain(here) {
        let place = Place::Folder(folder.clone());
        if !places.contains(&place) {
            places.push(place);
        }
    }
    if places.len() > 1 {
        places.insert(0, Place::Everywhere);
    }
    places
}

/// Whether `r` lies on that side of `from`, next to it rather than across a corner.
fn lies(r: Rect, side: Side, from: Rect) -> bool {
    let beside = r.y < from.bottom() && from.y < r.bottom();
    let stacked = r.x < from.right() && from.x < r.right();
    match side {
        Side::Left => beside && r.right() <= from.x,
        Side::Right => beside && r.x >= from.right(),
        Side::Up => stacked && r.bottom() <= from.y,
        Side::Down => stacked && r.y >= from.bottom(),
    }
}

/// One file per folder, at the folder's own path below the cache.
fn cache_file(folder: &Path) -> PathBuf {
    let mut name = folder.strip_prefix("/").unwrap_or(folder).as_os_str().to_owned();
    name.push(".songs");
    cache_folder().join(name)
}

fn cache_folder() -> PathBuf {
    config::base_dir("XDG_CACHE_HOME", ".cache").join("mutty")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_folders_are_also_one() {
        let folders = ["/a", "/b"].map(PathBuf::from);
        let [a, b] = folders.clone().map(Place::Folder);
        assert_eq!(places(&folders, None), [Place::Everywhere, a.clone(), b.clone()]);
        assert_eq!(
            places(&folders[..1], Some(&folders[1])),
            [Place::Everywhere, a.clone(), b]
        );
        // One folder is everything already.
        assert_eq!(places(&folders[..1], Some(&folders[0])), [a]);
    }
}
