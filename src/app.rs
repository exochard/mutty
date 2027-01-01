//! All state, and what every key, click and report does to it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect, Size};

use crate::analysis::Analysis;
use crate::art::{Art, Arts, Store};
use crate::blind::{self, Blind, Ear};
use crate::browser::{self, Browser, Place, PlaceRow};
use crate::command::{Command, Knob, PaneMove, Scope, Seek, Side, Spec, Step, ViewChoice, Volume};
use crate::config::{self, ReplayGain, Settings, Source};
use crate::desktop::{Clock, Desktop, Facts, Status, Wish};
use crate::disk::Disk;
use crate::edges::{self, Edges};
use crate::engine::{self, Engine, EngineEvent, Play, Update};
use crate::files::{self, Change, Expected, Filed};
use crate::focus::{Action, Focus, IndexRow};
use crate::form::Form;
use crate::layout::{Hidden, Pane, Placed, Room};
use crate::library::{Library, ScanNews, Scanned, Scanner, Song};
use crate::listening::{Collection, Listening, Others};
use crate::lyrics::{self, Lyrics};
use crate::mpv::EntryId;
use crate::notes::Notes;
use crate::phone::{MediaKey, Phone, PhoneEvent};
use crate::playlist::{Edit, Playlist};
use crate::prompt::{self, Choice};
use crate::queue::{Coming, Queue, Repeat};
use crate::resume::{Chosen, Keeper, Saved, Stand, Turned};
use crate::sync::{Heard, Sync};
use crate::text::clean;
use crate::tuning::{self, Recipe, Tuning};
use crate::typed::Typed;
use crate::ui;
use crate::verify::{self, Checker, Verdict, VerifyNews};

pub enum Msg {
    Term(Event),
    Engine(EngineEvent),
    Scanned(Scanned),
    Filed(Filed),
    Saved(PathBuf, Result<Playlist, String>),
    /// From a media key or the panel.
    Desktop(Wish),
    /// More of what is drawn has been made.
    Ready,
    /// The cover of a song that had not been read.
    Cover(PathBuf, Art),
    /// A song has been heard, and has its recipe.
    Heard,
    /// A question of the blind test is ready.
    Blind,
    /// The head and tail of a song have been measured for gapless joining.
    Edge,
    /// Official track lengths for an album have been checked.
    Verified(VerifyNews),
    CachedVerdicts(HashMap<PathBuf, Verdict>),
    /// Opt-in lyrics for a song arrived.
    Lyrics(PathBuf, Result<(Lyrics, bool), String>),
    /// Wired Android phone state, metadata, or live stream event.
    Phone(PhoneEvent),
    /// What all devices know together, or why something was not shared.
    Synced(usize, Result<Heard, String>),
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
message_from!(
    Term(Event),
    Engine(EngineEvent),
    Scanned(Scanned),
    Filed(Filed),
    Desktop(Wish),
    Phone(PhoneEvent)
);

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

/// Which top-level page is shown on narrow phone screens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhonePage {
    Places,
    #[default]
    Library,
    Queue,
}

/// Buttons in the phone top navigation bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhoneNav {
    Places,
    Library,
    Queue,
    Search,
    Back,
    Lyrics,
    Compare,
}

/// Buttons in the phone bottom transport bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhoneControl {
    Previous,
    PlayPause,
    Next,
    Tune,
    Favorite,
    Menu,
}

/// What a click on a part of the screen means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Tab(usize),
    Nav(PhoneNav),
    Control(PhoneControl),
    Place(usize),
    Record(usize),
    /// A song of the open place.
    Song(usize),
    /// The per-row action button on a song in touch mode.
    SongMenu(usize),
    /// One that the search has found, by its row.
    Found(usize),
    /// The per-row action button on a search hit in touch mode.
    FoundMenu(usize),
    /// A part of what comes next, by the number of its first song.
    Queued(u32),
    /// The per-row action button on a queued row in touch mode.
    QueuedMenu(u32),
    /// A row of the menu, or of the names that are edited.
    Item(usize),
    /// A row of the list of commands.
    Choice(usize),
    /// The cover of the song that plays.
    Cover,
    /// The playing title header (tapping opens Now Playing in touch mode).
    Title,
    /// What is told of it.
    About,
    /// Anywhere along it is a moment of the song.
    Timeline,
    /// A synced lyric line, in milliseconds from the start of the song.
    Lyric(u32),
    /// The wired Android phone row in Places.
    Phone,
    /// A part of the blind test.
    Blind(BlindPart),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlindPart {
    /// A or B.
    Side(usize),
    /// The one that sounds, or all that was found out.
    Pick,
    Neither,
    End,
}

impl Hit {
    /// Whether it is a row of a list, which the cursor can be on.
    fn is_row(self) -> bool {
        !matches!(
            self,
            Hit::Tab(_)
                | Hit::Nav(_)
                | Hit::Control(_)
                | Hit::SongMenu(_)
                | Hit::FoundMenu(_)
                | Hit::QueuedMenu(_)
                | Hit::Item(_)
                | Hit::Choice(_)
                | Hit::Cover
                | Hit::Title
                | Hit::Timeline
                | Hit::Lyric(_)
                | Hit::Phone
                | Hit::Blind(_)
        )
    }
}

/// What can be done with a song, its record and its artist.
pub struct Menu {
    pub sections: Vec<Section>,
    /// The row the cursor is on, counted without the names of the sections.
    pub at: usize,
    /// The column where the mouse asked for it.
    pub pointer: Option<u16>,
    /// The part of the queue that it is about.
    part: Option<u32>,
}

pub struct Section {
    /// Of the song, the record or the artist.
    pub name: String,
    /// Which of them, where that is not what the cursor is on.
    pub kind: &'static str,
    pub items: Vec<MenuItem>,
}

pub struct MenuItem {
    pub label: &'static str,
    /// The key that does the same without the menu.
    pub key: Option<String>,
    act: Act,
}

/// What a row of the menu does.
enum Act {
    Run(Command),
    /// Put these in the trash, now that it was asked.
    Trash(Vec<Change>, String),
    Close,
}

impl Menu {
    pub fn items(&self) -> impl Iterator<Item = &MenuItem> {
        self.sections.iter().flat_map(|section| &section.items)
    }

    /// To the same row of the section before or after, or to its last.
    fn go_beside(&mut self, after: bool) {
        let mut first = 0;
        let starts: Vec<(usize, usize)> = { self.sections.iter() }
            .map(|section| {
                first += section.items.len();
                (first - section.items.len(), section.items.len())
            })
            .collect();
        let here = starts.iter().rposition(|(first, _)| *first <= self.at).unwrap_or(0);
        let there = if after { here + 1 } else { here.wrapping_sub(1) };
        if let Some((first, count)) = starts.get(there) {
            self.at = first + (self.at - starts[here].0).min(count.saturating_sub(1));
        }
    }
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
    continuing: bool,
    /// The place in the queue that mpv goes on to by itself.
    next: Option<(EntryId, u32)>,
    /// What mpv went on from since a song was last heard, by its place in the queue and
    /// the second it was at. Why it did may still have to be told.
    passed: Vec<(EntryId, u32, f64)>,
    /// Gapless end-trim currently active on `entry`, and on `next`.
    end: Option<f64>,
    next_end: Option<f64>,
    /// The filters that mpv took for them.
    filter: Option<String>,
    next_filter: Option<String>,
    /// Where the song was, and when that was read.
    position: f64,
    read_at: Option<Instant>,
    /// Where to go once the song is open.
    wanted: Option<f64>,
    /// Tuned sound of it may be ready that the gain of its tags must not reach.
    drops_tuned: bool,
    /// The song is on, but opens only when it is asked for.
    waits: bool,
    pub length: f64,
    pub paused: bool,
    pub codec: String,
    pub sample_rate: f64,
    failed: Option<Failed>,
}

/// Songs in a row that would not play. The queue goes back to the first of them
/// when the last fails too, unless it has been changed since.
struct Failed {
    queue: Queue,
    /// The second that the first was to play from.
    secs: f64,
    count: usize,
}

impl Playback {
    pub fn is_playing(&self) -> bool {
        self.entry.is_some()
    }

    /// There is a song with a moment it is at, whether it plays or not.
    pub fn is_on(&self) -> bool {
        self.is_playing() || self.waits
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
    /// The folder mutty was opened on, beside those in the settings.
    here: Option<PathBuf>,
    /// Songs of each folder that is read.
    folders: BTreeMap<PathBuf, Vec<Arc<Song>>>,
    /// Playlists discovered under each folder.
    playlists: BTreeMap<PathBuf, Vec<Playlist>>,
    saving: Option<JoinHandle<()>>,
    /// A remembered place (e.g. a playlist) waiting to be discovered on scan.
    awaited_place: Option<PathBuf>,
    /// Files read so far and files in all, while a folder is being read.
    pub reading: BTreeMap<PathBuf, (usize, usize)>,
    /// Folders that could not be read, as when their disk is not there.
    away: Vec<PathBuf>,
    /// The last scan, and how to stop it. Files are changed ahead of one.
    scan: Option<(JoinHandle<()>, Arc<AtomicBool>)>,
    disk: Arc<Disk>,
    pub at_work: Option<Work>,
    /// Close mutty as soon as files are no longer being changed.
    is_leaving: bool,
    covers: Arc<Store>,
    pub arts: Arts,
    pub browser: Browser,
    pub index_row: IndexRow,
    /// None follows the current lyric. A manual selection lasts until seek or Esc.
    pub lyric_row: Option<usize>,
    pub queue: Queue,
    /// The cursor in what comes next: the first song of its part, by its number.
    queue_at: u32,
    /// How things were before each of the last changes.
    before: Vec<Before>,
    /// Songs to do something with together, in the order they were marked.
    pub marked: Vec<Arc<Song>>,
    /// What can be done with the row under the cursor, while that is asked.
    pub menu: Option<Menu>,
    /// The names of songs while they are edited.
    pub form: Option<Form>,
    pub blind: Option<Blind>,
    pub playback: Playback,
    /// Keeps where things stand, unless files were opened for once.
    keeper: Option<Keeper>,
    desktop: Option<Desktop>,
    sync: Option<Sync>,
    /// How often sharing began. What an earlier thread still says is of folders
    /// that no longer hold.
    share_count: usize,
    pub volume: f64,
    pub muted: bool,
    /// A theme chosen with `:theme` (or remembered), apart from `--theme`.
    chosen_theme: Option<String>,
    chosen_headphones: Option<Chosen<String>>,
    turned: Turned,
    pub tuning: Tuning,
    edges: Edges,
    verdicts: HashMap<PathBuf, Verdict>,
    verifying: Option<Arc<AtomicBool>>,
    pub analysis: Option<Arc<Analysis>>,
    /// The notes of the song that plays and of the next, while they show.
    pub notes: Vec<Arc<Notes>>,
    /// Opt-in lyrics per song, populated only while the lyrics pane is shown.
    lyrics: HashMap<PathBuf, lyrics::State>,
    lyric_requests: Option<Sender<(Arc<Song>, bool)>>,
    /// Wired Android phone live playback and passive USB/ADB watcher.
    pub phone: Phone,
    /// The songs the cursor is on, in the records and in the list that has the
    /// keys, and since when.
    resting: Option<([Option<PathBuf>; 2], Instant)>,
    pub tab: usize,
    /// While the screen of the song that plays is open, the list to go back to.
    pub song: Option<Pane>,
    /// The page that a view with a navigation bar shows.
    pub phone_page: PhonePage,
    /// Free touch scroll offsets for Places (`index`) and Next (`queue`).
    pub index_scroll: i32,
    pub index_free: bool,
    pub queue_scroll: i32,
    pub queue_free: bool,
    pub hidden: Hidden,
    pub focus: Pane,
    pub typing: Option<(Typing, Typed)>,
    /// Escape from a search restores the pane and the song screen it covered.
    search_origin: Option<(usize, Pane, Option<Pane>)>,
    /// The row of the list of commands while one is typed.
    pub choice: usize,
    pub message: Option<Message>,
    /// The first line of the help that shows, while it is open.
    pub help: Option<usize>,
    /// The size of the window, and what the last drawing put where.
    pub screen: Rect,
    pub placed: Placed,
    pub hits: Vec<(Rect, Hit)>,
    /// The row under the cursor, and where the name in it begins.
    pub row: Option<(Rect, u16)>,
    /// Where and when a row was clicked last, and which one.
    clicked: Option<(Position, Instant, Hit)>,
}

/// What a change to the queue did to the music, and so what undoing it does.
#[derive(Clone, Copy)]
enum Sound {
    /// The song went on.
    Same,
    /// Another one began where nothing had played.
    Began,
    /// It was cut off there, or while it was paused there.
    /// `is_told` is whether the history has that play already.
    Cut { at: f64, paused: bool, is_told: bool },
}

struct Before {
    /// What takes back the change to the files that came with it, and whether
    /// that has failed once.
    files: Vec<Change>,
    has_failed: bool,
    /// The queue has gone on since, so that only the files go back.
    is_late: bool,
    queue: Queue,
    sound: Sound,
    /// What the change was, as it was told.
    told: String,
    /// The part that was moved. Moves of one part in a row are one change.
    moved: Option<u32>,
}

/// Files that are being changed.
pub struct Work {
    pub done: usize,
    pub all: usize,
    then: Then,
    /// Set by whoever comes first: the thread to begin, or the end of mutty to
    /// have it left alone.
    is_taken: Arc<AtomicBool>,
    /// Whether the queue has been changed since.
    is_late: bool,
}

/// What follows once files have been changed.
enum Then {
    /// Keep how it can be taken back, and say what was done.
    Keep(String),
    /// They were the first part of taking a change back.
    Restore(Box<Before>),
}

/// Changes that can be taken back.
const CHANGES: usize = 50;

/// A line of news that goes away by itself.
pub struct Message {
    pub text: String,
    pub is_error: bool,
    since: Instant,
}

const MESSAGE_FOR: Duration = Duration::from_secs(5);
/// A cursor passes many songs. One it stays on this long is worth a wave.
const REST: Duration = Duration::from_millis(150);
/// How many of the songs to come are heard before their turn.
const HEARD_AHEAD: usize = 5;
/// Two clicks within this are one double click.
const DOUBLE: Duration = Duration::from_millis(400);

impl App {
    pub fn new(
        settings: Settings,
        source: Source,
        here: Option<PathBuf>,
        engine: Engine,
        covers: Arc<Store>,
        disk: Arc<Disk>,
        tx: Sender<Msg>,
    ) -> Self {
        let mut places = places(&settings.folders, here.as_ref());
        places.extend(Collection::ALL.map(Place::Collection));
        let open = here.clone().map_or(Place::Everywhere, Place::Folder);
        let volume = settings.audio.volume;
        let hidden = settings.hide.clone();
        let phone = Phone::start(tx.clone());
        let mut app = App {
            settings,
            source,
            tx,
            engine,
            cell: Size::new(1, 2),
            here,
            folders: BTreeMap::new(),
            playlists: BTreeMap::new(),
            saving: None,
            awaited_place: None,
            reading: BTreeMap::new(),
            at_work: None,
            is_leaving: false,
            away: Vec::new(),
            scan: None,
            disk,
            covers,
            arts: Arts::default(),
            browser: Browser::new(places, &open),
            index_row: IndexRow::Album,
            lyric_row: None,
            queue: Queue::default(),
            queue_at: 0,
            before: Vec::new(),
            marked: Vec::new(),
            menu: None,
            form: None,
            blind: None,
            playback: Playback::default(),
            keeper: None,
            desktop: None,
            sync: None,
            share_count: 0,
            volume,
            muted: false,
            chosen_theme: None,
            chosen_headphones: None,
            turned: Turned::default(),
            tuning: Tuning::new(cache_folder().join("tuning")),
            edges: Edges::new(cache_folder().join("edges")),
            verdicts: HashMap::new(),
            verifying: None,
            analysis: None,
            notes: Vec::new(),
            lyrics: HashMap::new(),
            lyric_requests: None,
            phone,
            resting: None,
            tab: 0,
            song: None,
            phone_page: PhonePage::Library,
            index_scroll: 0,
            index_free: false,
            queue_scroll: 0,
            queue_free: false,
            hidden,
            focus: Pane::Records,
            typing: None,
            search_origin: None,
            choice: 0,
            message: None,
            help: None,
            screen: Rect::ZERO,
            placed: Placed::default(),
            hits: Vec::new(),
            row: None,
            clicked: None,
        };
        match Listening::load() {
            Ok(data) => {
                app.browser.listening = data;
                app.share();
            }
            // Nor is it shared, which would say the same once more.
            Err(error) => app.complain(format!("Cannot read listening history · {error}")),
        }
        app.scan();
        if app.settings.tuning.on {
            app.set_tuning(true);
        }
        app
    }

    /// Share favorites, plays and recipes with other devices, where that is wanted.
    fn share(&mut self) {
        // The one before writes what it still has, and is not waited for.
        self.sync = None;
        self.share_count += 1;
        let Some(dir) = self.settings.sync.clone() else {
            self.browser.listening.join(Others::default());
            return self.browser.refresh_collections();
        };
        let (tx, count) = (self.tx.clone(), self.share_count);
        // Without a main loop there is nobody to tell.
        let tell = move |result| drop(tx.send(Msg::Synced(count, result)));
        match Sync::start(dir, self.settings.folders.clone(), self.tuning.shared(), tell) {
            Ok(sync) => self.sync = Some(sync),
            Err(why) => self.complain(format!("Nothing is shared: {why}")),
        }
    }

    fn synced(&mut self, heard: Heard) {
        self.browser.listening.join(heard.listening);
        self.browser.refresh_collections();
        let new = self.tuning.import(heard.recipes, &self.settings.tuning.taste());
        self.catch_up();
        self.found_out(&new);
    }

    /// The theme in use, by name.
    pub fn theme_name(&self) -> &str {
        self.source
            .theme
            .as_deref()
            .or(self.chosen_theme.as_deref())
            .unwrap_or(&self.settings.theme_name)
    }

    /// The active headphone calibration profile, or `"off"`.
    pub fn headphones_name(&self) -> &str {
        self.settings.tuning.headphone_name().unwrap_or("off")
    }

    /// Go on where the last time ended: with its song, paused, the queue, the
    /// place that was open unless mutty was opened on another, and what was
    /// changed while it ran.
    pub fn resume(&mut self) {
        let keeper = self.keeper.insert(Keeper::new());
        if !self.settings.resume {
            return;
        }
        let (queue, saved) = keeper.read();
        let stand = saved.stand;
        self.queue = queue;
        self.queue_at = saved.queue_at;
        self.lyric_row = saved.lyric_row;
        if let Some(secs) = stand.secs.filter(|_| self.queue.at().is_some()) {
            self.wait_at(secs);
        }
        let is_open = |row: &PlaceRow| row.place.saved() == stand.place;
        if self.here.is_none() && stand.place != Path::new("") {
            if let Some(place) = self.browser.places().iter().position(is_open) {
                self.browser.go_to_place(place);
            } else {
                self.awaited_place = Some(stand.place.clone());
            }
        }
        self.browser
            .resume(saved.browsing, stand.song.clone(), self.awaited_place.as_deref());
        self.apply_choices(stand, saved.headphones, saved.turned);
    }

    /// Take over the volume and switches from the last time, without touching
    /// what was kept for the library.
    pub fn resume_choices(&mut self) {
        if self.settings.resume {
            let saved = Keeper::new().choices();
            self.apply_choices(saved.stand, saved.headphones, saved.turned);
        }
    }

    fn apply_choices(&mut self, stand: Stand, headphones: Option<Chosen<String>>, turned: Turned) {
        if let Some(name) = headphones.and_then(|c| c.apply(&self.settings.tuning.headphones)) {
            self.set_headphones(&name);
        }
        let ear = turned.apply(self.settings.tuning.taste().ear());
        self.set_ear(ear);
        if let Some(volume) = stand
            .volume
            .and_then(|c| c.apply(&self.settings.audio.volume))
            .filter(|v| v.is_finite())
        {
            self.set_volume(volume.clamp(0.0, 100.0));
        }
        if stand.muted != self.muted {
            self.mute();
        }
        if let Some(on) = stand.tuning.and_then(|c| c.apply(&self.settings.tuning.on)) {
            self.set_tuning(on);
        }
        if let Some(name) = stand.theme.and_then(|c| c.apply(&self.settings.theme_name)) {
            if self.source.theme.is_some() {
                // CLI `--theme` holds for this run; keep the remembered one for later.
                self.chosen_theme = Some(name);
            } else if let Ok(loaded) = self.source.load_with(Some(&name)) {
                self.settings.theme = loaded.theme;
                self.chosen_theme = Some(name);
            }
        }
        if let Some(hidden) = stand.hidden.and_then(|c| c.apply(&self.settings.hide)) {
            self.hidden = hidden;
        }
        if let Some(first) = self.settings.tabs.first()
            && let Some(name) = stand.tab.and_then(|c| c.apply(first))
            && let Some(tab) = self.settings.tabs.iter().position(|t| t == &name)
        {
            self.tab = tab;
        }
    }

    /// The queue and the second to go on from. While songs fail one after the
    /// other that is where they began to.
    fn standing<'a>(queue: &'a Queue, playback: &'a Playback) -> (&'a Queue, Option<f64>) {
        match &playback.failed {
            Some(failed) => (&failed.queue, Some(failed.secs)),
            None => (queue, playback.is_on().then(|| playback.position())),
        }
    }

    fn stand(&self) -> Saved {
        let place = self.browser.places().get(self.browser.open_place());
        let theme = self
            .chosen_theme
            .as_ref()
            .and_then(|name| Chosen::new(self.settings.theme_name.clone(), name.clone()));
        let stand = Stand {
            secs: Self::standing(&self.queue, &self.playback).1,
            place: place.map(|row| row.place.saved().to_owned()).unwrap_or_default(),
            song: self
                .browser
                .cursor()
                .filter(|p| p.is_absolute())
                .map(Path::to_path_buf)
                .unwrap_or_default(),
            volume: Chosen::new(self.settings.audio.volume, self.volume),
            muted: self.muted,
            tuning: Chosen::new(self.settings.tuning.on, self.tuning.is_on),
            theme,
            hidden: Chosen::new(self.settings.hide.clone(), self.hidden.clone()),
            tab: self
                .settings
                .tabs
                .first()
                .zip(self.settings.tabs.get(self.tab))
                .and_then(|(first, now)| Chosen::new(first.clone(), now.clone())),
        };
        Saved {
            stand,
            headphones: self.chosen_headphones.clone(),
            turned: self.turned.clone(),
            browsing: self.browser.positions(),
            queue_at: self.queue_at,
            lyric_row: self.queue.current().and(self.lyric_row),
        }
    }

    /// Keep where things stand, for the next time: at the `end` all of it, what
    /// ever another player has written since.
    pub fn keep_stand(&mut self, end: bool) -> Result<()> {
        let stand = self.stand();
        let keeper = self.keeper.as_mut().filter(|_| self.settings.resume);
        let (queue, _) = Self::standing(&self.queue, &self.playback);
        let kept = keeper.map_or(Ok(()), |keeper| keeper.write(queue, stand, end));
        kept.context("The queue could not be kept for the next time")
    }

    /// The same now and then, for a time that has no proper end: how long until
    /// it is due.
    pub fn tend_stand(&mut self) -> Option<Duration> {
        let keeper = self.keeper.as_ref().filter(|_| self.settings.resume)?;
        let (queue, _) = Self::standing(&self.queue, &self.playback);
        let left = keeper.wait(queue, &self.stand())?;
        if !left.is_zero() {
            return Some(left);
        }
        if let Err(why) = self.keep_stand(false) {
            self.complain(format!("{why:#}"));
            self.keeper = None;
        }
        None
    }

    /// Tell the desktop what is new, as long as that is wanted.
    pub fn tend_desktop(&mut self) {
        if !self.settings.desktop {
            self.desktop = None;
            return;
        }
        if self.desktop.is_none() {
            match Desktop::start(self.tx.clone()) {
                Ok(desktop) => self.desktop = Some(desktop),
                Err(e) => {
                    self.settings.desktop = false;
                    return self.complain(format!("Media keys do not work: {e}"));
                }
            }
        }
        let live = self.phone.is_live();
        let song = self
            .queue
            .at()
            .filter(|_| !live)
            .and_then(|at| Some((self.queue.id(at)?, self.queue.song(at)?.clone())));
        let phone = live.then(|| {
            let mut track = self.phone.track.clone();
            if track.title.is_empty() {
                track.title = self
                    .phone
                    .state
                    .as_ref()
                    .map_or("Android phone", |s| s.label())
                    .to_string();
                track.playing = true;
            }
            track
        });
        let art = song.as_ref().and_then(|(_, song)| self.arts.shown(song));
        let facts = Facts {
            cover: art.and_then(|art| self.covers.file(art)),
            length: phone
                .as_ref()
                .map_or_else(|| song.as_ref().map_or(0.0, |_| self.length()), |t| t.duration_secs),
            song,
            status: match self.playback.is_on() {
                _ if phone.as_ref().is_some_and(|track| track.playing) => Status::Playing,
                _ if live => Status::Paused,
                true if self.playback.paused => Status::Paused,
                true => Status::Playing,
                false => Status::Stopped,
            },
            phone,
            can_play: live || self.subject().is_some(),
            has_next: live || self.queue.beside(Step::Next).is_some(),
            has_previous: live || self.queue.at().is_some(),
            volume: self.volume / 100.0,
            is_shuffled: self.queue.shuffled,
            repeat: self.queue.repeat,
        };
        let clock = Clock {
            secs: if live {
                self.phone.track.position_secs
            } else {
                self.playback.position()
            },
            at: Instant::now(),
            runs: self.playback.is_running(),
        };
        if let Some(desktop) = &mut self.desktop {
            desktop.tell(facts, clock);
        }
    }

    /// Do what a media key or the panel asks for. As with a key of mutty, skipping
    /// goes on playing after a pause.
    fn wished(&mut self, wish: Wish) -> Next {
        self.catch_up();
        let (position, length) = (self.playback.position(), self.playback.length);
        match wish {
            Wish::Play if self.phone.is_live() => self.phone.dispatch(MediaKey::Play),
            Wish::Pause if self.phone.is_live() => self.phone.dispatch(MediaKey::Pause),
            Wish::Stop if self.phone.is_live() || self.phone.connecting() => self.stop_phone_live(true),
            Wish::SeekBy(_) | Wish::SeekTo(..) if self.phone.is_live() => {}
            Wish::Play if self.playback.is_playing() => self.hold(false),
            Wish::Pause if self.playback.is_playing() => self.hold(true),
            Wish::Pause => {}
            Wish::Play | Wish::PlayPause => self.pause(),
            Wish::Stop => self.halt(),
            Wish::Skip(step) => self.skip(step),
            Wish::SeekBy(secs) if length > 0.0 && position + secs > length => self.skip(Step::Next),
            Wish::SeekBy(secs) => self.seek(Seek::By(secs)),
            Wish::SeekTo(entry, secs) => {
                let on = self.queue.at().and_then(|at| self.queue.id(at));
                if on == Some(entry) && (0.0..=length).contains(&secs) {
                    self.seek(Seek::To(secs));
                }
            }
            Wish::Volume(share) => self.turn_volume(Volume::To(share * 100.0)),
            Wish::VolumeBy(percent) => self.turn_volume(Volume::By(percent)),
            Wish::Shuffle(on) if on == self.queue.shuffled => {}
            Wish::Shuffle(_) | Wish::ToggleShuffle => return self.run(&Command::Shuffle),
            Wish::Repeat(repeat) => self.reorder(|queue| queue.repeat = repeat),
            Wish::Tune => self.tune(),
            Wish::Quit => return self.leave(),
        }
        Next::Go
    }

    /// Read every folder, the one mutty was opened on first.
    fn scan(&mut self) {
        self.read_folders(self.folders(), Vec::new(), Arc::default());
    }

    fn folders(&self) -> Vec<PathBuf> {
        let folder = |row: &PlaceRow| match &row.place {
            Place::Folder(folder) => Some(folder.clone()),
            Place::Everywhere | Place::Playlist(_) | Place::Phone | Place::Collection(_) => None,
        };
        self.browser.places().iter().rev().filter_map(folder).collect()
    }

    /// Change files unless mutty ends before that begins, and read these folders.
    /// Whatever is asked meanwhile, the changes are made in full.
    fn read_folders(&mut self, folders: Vec<PathBuf>, changes: Vec<Change>, is_taken: Arc<AtomicBool>) {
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
                covers: self.covers.clone(),
                folder,
                stop: stop.clone(),
                disk: self.disk.clone(),
            })
            .collect();
        let (tx, covers, is_stopped) = (self.tx.clone(), self.covers.clone(), stop.clone());
        let read = move || {
            // One at a time, since two could save the same folder. A scan that
            // panicked has ended the program.
            let _ = before.map(JoinHandle::join);
            if !changes.is_empty() && !is_taken.swap(true, Ordering::AcqRel) {
                // Without a receiver mutty is at its end.
                files::make(changes, &scanners, |news| drop(tx.send(news.into())));
            }
            let checker = std::cell::OnceCell::new();
            for scanner in &scanners {
                scanner.run_with(&tx, |news| {
                    if let ScanNews::Songs(songs) = news {
                        let checker = checker.get_or_init(|| Checker::new(cache_folder().join("verify")));
                        let cached = checker.cached_verdicts(songs);
                        // The player may have closed during the scan.
                        let _ = tx.send(Msg::CachedVerdicts(cached));
                    }
                });
            }
            // Else some folders may not have told what covers their songs have.
            if !is_stopped.load(Ordering::Relaxed) {
                covers.tidy();
            }
        };
        match std::thread::Builder::new().name("scan".into()).spawn(read) {
            Ok(scan) => self.scan = Some((scan, stop)),
            Err(e) => {
                self.at_work = None;
                self.complain(format!("The folders cannot be read: {e}"));
            }
        }
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.message = Some(Message {
            text: text.into(),
            is_error: false,
            since: Instant::now(),
        });
    }

    pub fn complain(&mut self, text: impl Into<String>) {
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
            Msg::Engine(event) => {
                let is_running =
                    matches!(event, EngineEvent::Update(id, Update::Running) if self.playback.entry == Some(id));
                self.heard(event);
                // Not of a song that was on before.
                if is_running && self.playback.phase == Phase::Open {
                    return self.come_back();
                }
            }
            Msg::Scanned(scanned) => self.scanned(scanned),
            Msg::CachedVerdicts(cached) => self.verdicts.extend(cached),
            Msg::Filed(news) => {
                self.filed(news);
                if self.is_leaving && self.at_work.is_none() {
                    return Next::Quit;
                }
            }
            // Two players at once would be no test.
            Msg::Desktop(wish)
                if self.blind.is_some() && !matches!(wish, Wish::Quit | Wish::Volume(_) | Wish::VolumeBy(_)) => {}
            Msg::Desktop(wish) => {
                let next = self.wished(wish);
                self.level_blind();
                return next;
            }
            Msg::Blind => {
                if let Some(blind) = &mut self.blind {
                    blind.go_on();
                }
            }
            // Every message brings a new drawing.
            Msg::Ready => {}
            Msg::Cover(song, art) => drop(self.arts.found.insert(song, art)),
            Msg::Heard => self.heard_song(),
            Msg::Edge => self.measured_edge(),
            Msg::Verified(news) => self.verified(news),
            Msg::Saved(folder, result) => {
                self.saving = None;
                match result {
                    Ok(list) => {
                        self.say(format!("Saved {} · {} songs", list.name, list.tracks.len()));
                        self.playlists.entry(folder).or_default().push(list);
                        self.sync_places();
                    }
                    Err(why) => self.complain(why),
                }
            }
            Msg::Lyrics(path, result) => {
                let state = match result {
                    Ok((mut data, local)) => {
                        // The file may have fewer lines than when the cursor was saved.
                        if self.queue.current().is_some_and(|song| song.path == path) {
                            let last = data.line_count().checked_sub(1);
                            self.lyric_row = self.lyric_row.zip(last).map(|(row, last)| row.min(last));
                        }
                        let shift = lyrics::shift_of(&path).unwrap_or_else(|why| {
                            self.complain(format!("Timing of lyrics unknown: {why:#}"));
                            0
                        });
                        data.shift(shift);
                        lyrics::State::Ready { data, local, shift }
                    }
                    Err(why) => lyrics::State::Error(why),
                };
                self.lyrics.insert(path, state);
            }
            Msg::Phone(event) => self.on_phone(event),
            Msg::Synced(count, _) if count != self.share_count => {}
            Msg::Synced(_, Ok(heard)) => self.synced(heard),
            Msg::Synced(_, Err(why)) => self.complain(format!("Not shared: {why}")),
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
            self.settle();
            self.even_out();
            self.follow();
        }
        if new.output != old.output {
            let set = self.engine.output(&new.output);
            self.check(set);
        }
        if let Some(chosen) = &self.chosen_headphones {
            if self.settings.tuning.headphones == chosen.from {
                self.settings
                    .tuning
                    .set_headphones(chosen.value.clone(), before.tuning.profile.clone());
            } else {
                self.chosen_headphones = None;
            }
        }
        let file = self.settings.tuning.taste().ear();
        let ear = self.turned.apply(file);
        self.turned = Turned::new(file, ear);
        self.settings.tuning.set_ear(ear);
        let (is_on, taste) = (self.settings.tuning.on, self.settings.tuning.taste());
        if is_on != before.tuning.on && is_on != self.tuning.is_on {
            self.set_tuning(is_on);
        } else if taste != before.tuning.taste() {
            self.refresh_tuning();
        }
        if self.source.theme.is_none() {
            if self.settings.theme_name != before.theme_name {
                self.chosen_theme = None;
            } else if let Some(name) = &self.chosen_theme
                && let Ok(loaded) = self.source.load_with(Some(name))
            {
                self.settings.theme = loaded.theme;
            }
        }
        if self.settings.hide != before.hide {
            self.hidden.clone_from(&self.settings.hide);
        }
        if self.settings.sync != before.sync || self.settings.folders != before.folders {
            self.share();
        }
        // A volume set by hand stays until the file names another.
        if new.volume != old.volume {
            self.set_volume(new.volume);
            self.level_blind();
        }
        if self.settings.folders != before.folders {
            let folder_places = places(&self.settings.folders, self.here.as_ref());
            self.reading.clear();
            self.folders
                .retain(|f, _| folder_places.contains(&Place::Folder(f.clone())));
            self.playlists
                .retain(|f, _| folder_places.contains(&Place::Folder(f.clone())));
            self.sync_places();
            self.show_folders();
            self.scan();
        }
    }

    fn sync_places(&mut self) {
        let mut all_places = places(&self.settings.folders, self.here.as_ref());
        let one = all_places.len() == 1;
        all_places.extend(Collection::ALL.map(Place::Collection));
        if self
            .phone
            .state
            .as_ref()
            .and_then(crate::phone::PhoneState::serial)
            .is_some()
        {
            if one {
                all_places.insert(0, Place::Everywhere);
            }
            all_places.push(Place::Phone);
        }
        let mut all_playlists: Vec<Playlist> = self.playlists.values().flatten().cloned().collect();
        all_playlists.sort_by(|a, b| {
            crate::text::fold(&a.name)
                .cmp(&crate::text::fold(&b.name))
                .then_with(|| a.path.cmp(&b.path))
        });
        all_playlists.dedup_by(|a, b| a.path == b.path);
        for pl in &all_playlists {
            all_places.push(Place::Playlist(pl.path.clone()));
        }
        self.browser.set_playlists(all_playlists);
        self.browser.set_places(all_places);
        if let Some(wanted) = &self.awaited_place {
            let is_wanted = |row: &PlaceRow| row.place.saved() == wanted;
            if let Some(at) = self.browser.places().iter().position(is_wanted) {
                self.browser.go_to_place(at);
                self.awaited_place = None;
            }
        }
    }

    fn show_folders(&mut self) {
        let library = Library::new(
            self.folders
                .values()
                .flatten()
                .chain(&self.phone.catalog.songs)
                .cloned(),
        );
        self.arts.records = library.arts();
        self.browser.set_library(library);
    }

    // ── What the workers report ────────────────────────────────────────────

    fn scanned(&mut self, scanned: Scanned) {
        let known = |row: &PlaceRow| matches!(&row.place, Place::Folder(f) if *f == scanned.folder);
        if !self.browser.places().iter().any(known) {
            return;
        }
        if let ScanNews::Reading(songs, _) | ScanNews::Songs(songs) = &scanned.news {
            self.renew(songs);
        }
        match scanned.news {
            ScanNews::Reading(songs, count) => {
                self.reading.insert(scanned.folder.clone(), (count, songs.len()));
                self.folders.insert(scanned.folder, songs);
                self.show_folders();
            }
            ScanNews::Playlists(playlists) => {
                self.playlists.insert(scanned.folder, playlists);
                self.sync_places();
            }
            ScanNews::Replaced(songs) => self.tuning.forget(&songs),
            ScanNews::Songs(songs) => {
                if let Err(why) = self.browser.listening.discover(songs.iter().map(|s| s.path.as_path())) {
                    self.complain(format!("{why:#}"));
                }
                self.reading.remove(&scanned.folder);
                self.away.retain(|folder| *folder != scanned.folder);
                self.folders.insert(scanned.folder.clone(), songs);
                let there: HashSet<&Path> = paths(self.folders.values().flatten());
                self.tuning.prune_folder(&scanned.folder, &there);
                if !self.marked.is_empty() {
                    let is_there = |song: &Song| there.contains(song.path.as_path());
                    self.marked
                        .retain(|song| !song.path.starts_with(&scanned.folder) || is_there(song));
                }
                self.show_folders();
            }
            ScanNews::Failed(why) => {
                // Else it was read, and only saving it failed.
                if self.reading.remove(&scanned.folder).is_some() {
                    self.away.push(scanned.folder);
                }
                self.complain(why);
            }
        }
    }

    /// Take over what was read about songs wherever they are held.
    fn renew(&mut self, songs: &[Arc<Song>]) {
        let read = read(songs);
        self.queue.renew(&read);
        if let Some(failed) = &mut self.playback.failed {
            failed.queue.renew(&read);
        }
        for before in &mut self.before {
            before.queue.renew(&read);
        }
        for song in &mut self.marked {
            if let Some(read) = read.get(song.path.as_path()) {
                *song = Arc::clone(read);
            }
        }
    }

    /// Files have been changed.
    fn filed(&mut self, news: Filed) {
        let (back, failed, read) = match news {
            Filed::Reached(count) => {
                if let Some(work) = &mut self.at_work {
                    work.done = count;
                }
                return;
            }
            Filed::Done { back, failed, read } => (back, failed, read),
        };
        let Some(work) = self.at_work.take() else { return };
        for change in &back {
            if let Change::Playlist(edit) = change {
                let moved = edit.moved.filter(|&(_, from)| {
                    self.browser.at() == from && self.browser.open_playlist().is_some_and(|p| p.path == edit.path)
                });
                let updated = crate::playlist::parse_text(&edit.path, &edit.before);
                for list in self.playlists.values_mut().flatten().filter(|pl| pl.path == edit.path) {
                    *list = updated.clone();
                }
                self.sync_places();
                if let Some((to, _)) = moved {
                    self.browser.go_to(to);
                }
            }
        }
        let trouble = failed.first().map(|(change, why)| {
            let name = change.path().file_name().unwrap_or_default();
            let name = clean(&name.to_string_lossy());
            match failed.len() - 1 {
                0 => format!("{name} stays as it is: {why}"),
                more => format!("{name} and {more} more stay as they are: {why}"),
            }
        });
        match work.then {
            Then::Keep(_) if back.is_empty() => {}
            Then::Keep(told) => {
                let gone = |change: &Change| match change {
                    Change::Fetch(trashed) => Some(trashed.from.clone()),
                    Change::Tell(..) | Change::Retell(..) | Change::Trash(..) | Change::Playlist(_) => None,
                };
                let gone: Vec<PathBuf> = back.iter().filter_map(gone).collect();
                let queue = self.queue.clone();
                let sound = self.forget(&gone.iter().map(PathBuf::as_path).collect());
                self.keep(queue, sound, told.clone());
                if let Some(before) = self.before.last_mut() {
                    before.files = back;
                }
                self.say(told);
            }
            // It can be tried once more. What fails again never will do, and
            // must not stand in the way of the changes before it.
            Then::Restore(before) if !failed.is_empty() => {
                if !before.has_failed {
                    self.before.push(Before {
                        files: failed.into_iter().map(|(change, _)| change).collect(),
                        has_failed: true,
                        is_late: before.is_late || work.is_late,
                        ..*before
                    });
                }
            }
            Then::Restore(before) if before.is_late || work.is_late => self.say(format!("Undone: {}", before.told)),
            Then::Restore(before) => self.restore(*before),
        }
        // Last, since a queue that came back has the names it had.
        self.renew(&read);
        // A change of the same song goes by these before its folder is read again.
        let now = crate::app::read(&read);
        let mut is_other = false;
        for song in self.folders.values_mut().flatten() {
            if let Some(now) = now.get(song.path.as_path()) {
                *song = Arc::clone(now);
                is_other = true;
            }
        }
        if is_other {
            self.show_folders();
        }
        if let Some(trouble) = trouble {
            self.complain(trouble);
        }
    }

    /// Let go of songs whose files are gone. When the one that plays is among
    /// them, the next one begins.
    fn forget(&mut self, gone: &HashSet<&Path>) -> Sound {
        if gone.is_empty() {
            return Sound::Same;
        }
        let is_gone = |song: &Arc<Song>| gone.contains(song.path.as_path());
        self.marked.retain(|song| !is_gone(song));
        self.settle();
        self.playback.failed = None;
        let row = self.queue.place(self.queue_at);
        let above = |place: &usize| self.queue.song(*place).is_some_and(is_gone);
        let row = row.map(|row| row - (0..row).filter(above).count());
        self.queue.forget(gone);
        let mut sound = Sound::Same;
        if self.queue.current().is_some_and(is_gone) {
            sound = self.cut();
            self.pass();
            // Now that another is on.
            self.queue.forget(gone);
        }
        self.follow();
        if let Some(row) = row {
            self.go_to_coming(row);
        }
        sound
    }

    /// Go on to the next song in the same way, or stop at the one before when it
    /// was the last.
    fn pass(&mut self) {
        let at = self.queue.at();
        let next = self.queue.beside(Step::Next).filter(|next| Some(*next) != at);
        match next.or(at.and_then(|at| at.checked_sub(1))) {
            Some(place) if next.is_some() && self.playback.is_on() => {
                let is_paused = self.playback.paused;
                self.play_place(place);
                if is_paused {
                    self.hold(true);
                }
            }
            Some(place) => {
                self.queue.jump(place);
                self.halt();
            }
            None => {
                self.queue.clear();
                self.halt();
            }
        }
    }

    /// Close mutty, but not in the middle of changing files. When that has to
    /// wait itself, as for a disk that does not answer, it can be asked again.
    fn leave(&mut self) -> Next {
        let has_begun = |work: &Work| work.is_taken.load(Ordering::Acquire);
        if self
            .at_work
            .as_ref()
            .is_none_or(|work| self.is_leaving && !has_begun(work))
        {
            return Next::Quit;
        }
        self.is_leaving = true;
        self.say("mutty closes once the files are written");
        Next::Go
    }

    /// Let no file be left half done. What has not been begun is left alone.
    pub fn finish(&mut self) {
        self.stop_phone_live(true);
        if let Some(worker) = self.saving.take() {
            let _ = worker.join();
        }
        if let Some(sync) = self.sync.take() {
            sync.finish();
        }
        if let Some(stop) = self.verifying.take() {
            stop.store(true, Ordering::Relaxed);
        }
        let has_begun = |work: &Work| work.is_taken.swap(true, Ordering::AcqRel);
        if self.at_work.as_ref().is_some_and(has_begun)
            && let Some((scan, stop)) = self.scan.take()
        {
            stop.store(true, Ordering::Relaxed);
            self.disk.leave_to(None);
            // One that panicked has ended the program.
            let _ = scan.join();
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

    /// What stands beside the song that plays.
    pub fn sign(&self) -> &str {
        match self.playback.paused {
            true => &self.settings.symbols.paused,
            false => &self.settings.symbols.playing,
        }
    }

    fn heard(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Ended(id, result) if self.phone.entry == Some(id) => {
                self.stop_phone_live(false);
                match result {
                    Ok(()) => self.say("Phone audio ended"),
                    Err(e) => self.complain(format!("Phone audio failed: {e}")),
                }
            }
            EngineEvent::NoSound(id) if self.phone.entry == Some(id) => {
                self.stop_phone_live(false);
                self.complain(engine::no_sound(&self.settings.audio.output));
            }
            EngineEvent::Started(entry) => self.started(entry),
            EngineEvent::Update(entry, _) if self.playback.entry != Some(entry) => {}
            EngineEvent::Update(_, Update::Running) if self.playback.phase == Phase::Asked => {}
            EngineEvent::Update(_, Update::Running) => {
                if self.playback.phase == Phase::Opening
                    && !self.playback.continuing
                    && let Some(song) = self.queue.current().filter(|s| !s.on_phone())
                {
                    match self.browser.listening.played(&song.path) {
                        Ok(()) => {
                            if let Some(sync) = &self.sync {
                                sync.listened();
                            }
                            self.browser.refresh_collections();
                        }
                        Err(why) => self.complain(format!("{why:#}")),
                    }
                }
                self.playback.phase = Phase::Open;
                self.playback.failed = None;
                self.playback.passed.clear();
                let drops_tuned = std::mem::take(&mut self.playback.drops_tuned);
                match self.playback.wanted.take() {
                    Some(to) => self.go_to(to),
                    None if drops_tuned => self.go_to(self.playback.position()),
                    None => self.read_position(),
                }
                // Its filter is new, and may not know what was sent before. Nor may
                // it have the loudness that was set while it was being opened.
                if !drops_tuned {
                    self.even_out();
                }
                self.adjust();
            }
            // Another song has been chosen since.
            EngineEvent::Ended(entry, _) if self.playback.entry != Some(entry) => {}
            EngineEvent::Ended(_, Ok(())) if self.playback.next.is_none() => self.stopped(),
            EngineEvent::Ended(_, Ok(())) => {}
            EngineEvent::Ended(_, Err(why)) => self.failed(&why),
            // No other song would do better, so the queue stays where it is, or goes back
            // to where it was.
            EngineEvent::NoSound(entry) => {
                let secs = if self.playback.entry == Some(entry) {
                    self.playback.position()
                } else {
                    let passed = self.playback.passed.iter().find(|(passed, ..)| *passed == entry);
                    let Some((place, secs)) = passed.and_then(|(_, id, secs)| Some((self.queue.place(*id)?, *secs)))
                    else {
                        return;
                    };
                    self.queue.jump(place);
                    secs
                };
                self.stay(secs);
                self.complain(engine::no_sound(&self.settings.audio.output));
            }
            EngineEvent::Update(_, Update::Length(secs)) => self.playback.length = secs,
            EngineEvent::Update(_, Update::Codec(name)) => self.playback.codec = name,
            EngineEvent::Update(_, Update::SampleRate(rate)) => {
                self.playback.sample_rate = rate;
                if self.queue.upcoming().is_none() {
                    self.follow();
                }
            }
        }
    }

    /// A song can be heard, so its disk is there. If it was not before, all that
    /// could not be read from it is read now.
    fn come_back(&mut self) -> Next {
        let Some(song) = self.queue.current() else {
            return Next::Go;
        };
        let is_back = |folder: &PathBuf| song.path.starts_with(folder);
        // While others are still read it has to wait for the next song.
        if !self.reading.is_empty() || !self.away.iter().any(is_back) {
            return Next::Go;
        }
        self.away.retain(|folder| !is_back(folder));
        self.tuning.come_back();
        self.edges.come_back();
        if let Some(analysis) = self.analysis.take() {
            analysis.cancel();
        }
        self.obey(&Command::Rescan);
        Next::ReadCovers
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
        if let Some((_, id)) = self.playback.next.take_if(|(next, _)| *next == entry) {
            let Some(place) = self.queue.place(id) else {
                // Taken out of the queue in the moment it began.
                return match self.queue.upcoming() {
                    Some(place) => self.play_place(place),
                    None => self.halt(),
                };
            };
            let before = self.queue.at().and_then(|at| self.queue.id(at));
            if let Some((before, id)) = self.playback.entry.zip(before) {
                let secs = self.playback.position();
                self.playback.passed.push((before, id, secs));
            }
            self.queue.jump(place);
            self.playback.entry = Some(entry);
            self.playback.end = self.playback.next_end.take();
            self.playback.filter = self.playback.next_filter.take();
            self.begin();
        }
        if self.playback.entry == Some(entry) && self.playback.phase == Phase::Asked {
            self.playback.phase = Phase::Opening;
        }
    }

    /// mpv may have gone on to the next song with the news still on its way.
    fn catch_up(&mut self) {
        if let Some(entry) = self.engine.entry() {
            self.started(entry);
        }
    }

    /// Leave mpv nothing to go on to, and catch up with it. From here on it stays at
    /// the song that is on, so what is changed belongs to that one, until `follow`
    /// lines up what comes next: whoever calls this calls that too.
    fn settle(&mut self) {
        while let Some((next, _)) = self.playback.next
            && self.take_back() == Some(true)
        {
            self.started(next);
        }
    }

    /// Whether mpv has begun the next song, which is taken back if not. Nothing is
    /// known where mpv refuses.
    fn take_back(&mut self) -> Option<bool> {
        let next = self.playback.next.map(|(next, _)| next);
        let has_begun = self.engine.take_back(self.playback.entry, next);
        let has_begun = self.check(has_begun)?;
        if !has_begun {
            self.playback.next = None;
            self.playback.next_end = None;
            self.playback.next_filter = None;
        }
        Some(has_begun)
    }

    /// Change what comes when, and tell mpv.
    fn reorder<T>(&mut self, change: impl FnOnce(&mut Queue) -> T) -> T {
        self.settle();
        self.playback.failed = None;
        let result = change(&mut self.queue);
        self.follow();
        result
    }

    /// The queue points at a song that mpv has just opened.
    fn begin(&mut self) {
        self.lyric_row = None;
        self.playback.codec.clear();
        self.playback.sample_rate = 0.0;
        self.playback.phase = Phase::Asked;
        self.playback.continuing = false;
        self.playback.drops_tuned = false;
        self.playback.position = 0.0;
        self.playback.read_at = None;
        self.playback.wanted = None;
        self.playback.length = self.queue.current().map_or(0.0, |s| s.secs);
        if let Some(song) = self.queue.current() {
            self.tuning.try_again(song);
        }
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
        if self.queue.current().is_none()
            && let Some(left) = self.unrest()
        {
            return Some(left);
        }
        // Without a thread for it the song plays all the same, only unseen.
        self.analysis = Analysis::start(&song).ok();
        None
    }

    /// How long until the cursor has rested where it is.
    fn unrest(&mut self) -> Option<Duration> {
        let songs = [self.browser.selected().cloned(), self.here()];
        let songs = songs.map(|song| song.map(|song| song.path.clone()));
        if self.resting.as_ref().is_none_or(|(on, _)| *on != songs) {
            self.resting = Some((songs, Instant::now()));
        }
        let (_, since) = self.resting.as_ref()?;
        REST.checked_sub(since.elapsed()).filter(|left| !left.is_zero())
    }

    /// Leave the disk to the song that plays while it is opened and heard. How long
    /// until that ends in any case.
    pub fn tend_disk(&self) -> Option<Duration> {
        let is_wanted = |song: &&Arc<Song>| {
            let is_heard = self
                .analysis
                .as_ref()
                .is_some_and(|a| a.file == song.path && a.is_done());
            self.playback.phase != Phase::Open || !is_heard || self.tuning.is_listening(song)
        };
        let song = self.queue.current().filter(|_| self.playback.is_playing());
        let song = song.filter(is_wanted).map(|song| song.path.clone());
        self.disk.leave_to(song.as_deref())
    }

    /// Find the notes of the song that plays and then those of the next one, as
    /// long as there is a place for them.
    pub fn tend_notes(&mut self) {
        let is_shown = self.placed.area(Pane::Notes).is_some() && self.playback.is_playing();
        let places = [self.queue.at(), self.queue.upcoming()].into_iter().flatten();
        let songs = places.filter_map(|place| Some(self.queue.song(place)?.path.clone()));
        let wanted: Vec<PathBuf> = songs.filter(|_| is_shown).collect();
        for old in self.notes.extract_if(.., |notes| !wanted.contains(&notes.file)) {
            old.cancel();
        }
        if self.notes.iter().all(|notes| notes.found().is_some())
            && let Some(song) = wanted
                .iter()
                .find(|song| self.notes.iter().all(|notes| notes.file != **song))
        {
            let tx = self.tx.clone();
            // Without a main loop there is nobody to draw them for.
            let notes = Notes::start(song, move || drop(tx.send(Msg::Ready)));
            self.notes.extend(notes.ok());
        }
    }

    /// Lyrics known for `song`, if any.
    pub fn lyrics_for(&self, song: &Song) -> Option<&lyrics::State> {
        self.lyrics.get(&song.path)
    }

    /// Fetch lyrics for the current song only when the lyrics pane is visible.
    pub fn tend_lyrics(&mut self) {
        if self.phone.is_live() || self.placed.area(Pane::Lyrics).is_none() {
            return;
        }
        let Some(song) = self.subject().cloned() else {
            return;
        };
        if self.lyrics.contains_key(&song.path) {
            return;
        }
        self.fetch_lyrics(song, false);
    }

    fn fetch_lyrics(&mut self, song: Arc<Song>, force: bool) {
        let path = song.path.clone();
        if self.lyric_requests.is_none() {
            let tx = self.tx.clone();
            let worker = lyrics::Fetcher::new(cache_folder().join("lyrics")).worker(move |path, result| {
                let _ = tx.send(Msg::Lyrics(path, result.map_err(|e| format!("{e:#}"))));
            });
            match worker {
                Ok(worker) => self.lyric_requests = Some(worker),
                Err(e) => {
                    self.lyrics.insert(path, lyrics::State::Error(e.to_string()));
                    return;
                }
            }
        }
        let state = if self
            .lyric_requests
            .as_ref()
            .is_some_and(|tx| tx.send((song, force)).is_ok())
        {
            lyrics::State::Loading
        } else {
            self.lyric_requests = None;
            lyrics::State::Error("Lyrics worker stopped".into())
        };
        self.lyrics.insert(path, state);
    }

    fn toggle_lyrics(&mut self, reload: bool) {
        if reload {
            self.lyric_row = None;
            if self.phone.is_live() {
                return self.say("Lyrics follow local songs");
            }
            self.hidden.remove(Pane::Lyrics.name());
            if let Some(song) = self.subject().cloned() {
                self.fetch_lyrics(song, true);
                self.say("Reloading lyrics…");
            }
        } else {
            self.toggle(Pane::Lyrics.name());
        }
    }

    fn set_headphones(&mut self, spec: &str) {
        let name = spec.trim();
        let (name, profile) =
            if name.is_empty() || name.eq_ignore_ascii_case("off") || name.eq_ignore_ascii_case("none") {
                ("", None)
            } else {
                match tuning::Headphones::load(name) {
                    Ok(hp) => (name, Some(Arc::new(hp))),
                    Err(e) => return self.complain(format!("{e:#}")),
                }
            };
        let configured = self
            .chosen_headphones
            .take()
            .map_or_else(|| self.settings.tuning.headphones.clone(), |choice| choice.from);
        self.chosen_headphones = Chosen::new(configured, name.to_string());
        self.settings.tuning.set_headphones(name.to_string(), profile);
        self.refresh_tuning();
        self.say(format!("Headphones: {}", if name.is_empty() { "off" } else { name }));
    }

    fn set_ear(&mut self, ear: Ear) {
        let (now, ear) = (self.settings.tuning.taste().ear(), ear.within());
        if now == ear {
            return;
        }
        self.turned = Turned::new(self.turned.file(now), ear);
        self.settings.tuning.set_ear(ear);
        self.refresh_tuning();
    }

    fn turn(&mut self, knob: Knob, to: f64) {
        let told = match knob {
            Knob::Strength => format!("Strength: {to}%"),
            Knob::Bass => format!("Bass: {to:+} dB"),
            Knob::Treble => format!("Treble: {to:+} dB"),
            Knob::Room => format!("Room: {to}%"),
        };
        let to = match knob {
            Knob::Strength | Knob::Room => to / 100.0,
            Knob::Bass | Knob::Treble => to,
        };
        self.set_ear(self.settings.tuning.taste().ear().turned(knob, to));
        self.say(told);
    }

    // ── Blind test ─────────────────────────────────────────────────────────

    /// Start it with songs from the queue, then from the open list.
    fn start_blind(&mut self) {
        if self.phone.is_live() || self.phone.connecting() {
            return self.say("Stop the phone's audio first");
        }
        if self.muted || self.volume < 1.0 {
            return self.say("Turn the sound on first");
        }
        let mut seen = HashSet::new();
        let queued = (0..self.queue.len()).filter_map(|at| self.queue.song(at));
        let mut some = |songs: Vec<&Arc<Song>>| {
            let mut songs: Vec<_> = songs
                .into_iter()
                .filter(|song| !song.on_phone() && seen.insert(song.path.clone()))
                .cloned()
                .collect();
            blind::shuffle(&mut songs);
            songs
        };
        let mut songs = some(queued.collect());
        songs.extend(some(self.browser.songs().collect()));
        if songs.len() < blind::SONGS {
            return self.complain(format!("No blind test: Open at least {} songs first", blind::SONGS));
        }
        let tx = self.tx.clone();
        // Without a main loop there is nobody to tell.
        let tell = move || drop(tx.send(Msg::Blind));
        // It is heard as songs will be, also while the tuning is off.
        if let Err(why) = self.tuning.check() {
            return self.complain(format!("No blind test: {why:#}"));
        }
        let taste = (self.settings.tuning.taste(), self.tuning.is_equalizer());
        let was_playing = self.playback.is_playing() && !self.playback.paused;
        self.make_room();
        match Blind::start(songs, taste, (&self.settings.audio.output, self.volume), tell) {
            Ok(mut blind) => {
                blind.was_playing = was_playing;
                (self.help, self.menu, self.typing) = (None, None, None);
                self.blind = Some(blind);
            }
            Err(why) => {
                self.go_back(was_playing);
                self.complain(format!("No blind test: {why:#}"));
            }
        }
    }

    fn close_blind(&mut self) {
        // Its player goes before the song takes the output back.
        if let Some(was_playing) = self.blind.take().map(|blind| blind.was_playing) {
            self.go_back(was_playing);
        }
    }

    /// Stop the song where it is. One that is only paused keeps the audio output,
    /// and one that is exclusive then refuses the test.
    fn make_room(&mut self) {
        self.catch_up();
        if self.playback.is_playing() {
            let secs = self.playback.wanted.unwrap_or_else(|| self.playback.position());
            // What takes its place meanwhile, as when it is deleted, is silent too.
            self.hold(true);
            self.halt();
            self.wait_at(secs);
        }
    }

    fn go_back(&mut self, was_playing: bool) {
        if was_playing && self.playback.is_on() {
            self.pause();
        }
    }

    /// End it where nothing of it can be heard, with what was picked by then.
    pub fn tend_blind(&mut self) {
        let Some(blind) = &mut self.blind else { return };
        if let Some(why) = blind.failed.take() {
            self.close_blind();
            self.complain(format!("No blind test: {why}"));
        } else if blind.is_silent() {
            match blind.count().0 > 1 {
                true => blind.end(),
                false => self.close_blind(),
            }
            self.complain(engine::no_sound(&self.settings.audio.output));
        }
    }

    fn take_over_blind(&mut self) {
        let Some((is_on, turned)) = self.blind.as_ref().map(Blind::chosen) else {
            return;
        };
        self.close_blind();
        let ear = turned
            .iter()
            .fold(self.settings.tuning.taste().ear(), |ear, (knob, to)| {
                ear.turned(*knob, *to)
            });
        self.set_ear(ear);
        if is_on.is_some_and(|is_on| !self.set_tuning(is_on)) {
            // It has said why.
            return;
        }
        if is_on == Some(true) && self.tuning.is_raw {
            self.compare();
        }
        match (is_on, turned.is_empty()) {
            (Some(false), _) => self.say("Songs play as they are"),
            (None, true) => {}
            _ if self.tuning.is_on => self.say("Tuned as you picked"),
            _ => self.say("Kept for when songs are tuned"),
        }
    }

    /// What its keys do, and the places on the screen that stand for them.
    fn in_blind(&mut self, part: BlindPart) {
        let Some(blind) = &mut self.blind else { return };
        match part {
            BlindPart::Side(side) => blind.hear(side),
            // A key pressed for what was there a moment ago is not an answer.
            BlindPart::Pick | BlindPart::Neither if !blind.is_settled() => {}
            BlindPart::Pick if blind.is_over => self.take_over_blind(),
            // Nor is one for a version that has just been chosen and not heard yet.
            BlindPart::Pick if !blind.is_heard() => {}
            BlindPart::Pick => blind.answer(true),
            BlindPart::Neither => blind.answer(false),
            BlindPart::End if blind.is_over || blind.count().0 <= 1 => self.close_blind(),
            BlindPart::End => blind.end(),
        }
    }

    /// The drawing knows where the end is.
    fn scroll_blind(&self, by: isize) {
        if let Some(blind) = &self.blind {
            blind.top.set(blind.top.get().saturating_add_signed(by));
        }
    }

    fn blind_key(&mut self, key: KeyEvent) -> Next {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.scroll_blind(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_blind(-1),
            _ => {}
        }
        if key.kind == KeyEventKind::Repeat {
            return Next::Go;
        }
        let is_control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if is_control => self.close_blind(),
            KeyCode::Char('h' | 'a') | KeyCode::Left => self.in_blind(BlindPart::Side(0)),
            KeyCode::Char('l' | 'b') | KeyCode::Right => self.in_blind(BlindPart::Side(1)),
            KeyCode::Enter => self.in_blind(BlindPart::Pick),
            KeyCode::Char(' ') => self.in_blind(BlindPart::Neither),
            KeyCode::Esc => self.in_blind(BlindPart::End),
            _ => {
                let command = self.keys().command(key).cloned();
                if let Some(command @ (Command::Volume(_) | Command::Mute | Command::Suspend)) = command {
                    let next = self.run(&command);
                    self.level_blind();
                    return next;
                }
            }
        }
        Next::Go
    }

    /// Let it be as loud as the songs are.
    fn level_blind(&mut self) {
        let volume = if self.muted { 0.0 } else { self.volume };
        let set = self.blind.as_ref().map_or(Ok(()), |blind| blind.level(volume));
        self.check(set);
    }

    fn refresh_tuning(&mut self) {
        if self.tuning.is_on {
            self.catch_up();
            self.tend_tuning();
            self.adjust();
            self.follow();
        }
    }

    fn save_queue(&mut self, name: &str) {
        let queue = self.without_gone(&self.queue);
        if (0..queue.len()).any(|i| queue.song(i).is_some_and(|s| s.on_phone())) {
            return self.complain("Playlists need local files");
        }
        if self.saving.is_some() {
            return self.say("Still saving the previous playlist");
        }
        let Some(folder) = self.here.as_ref().or_else(|| self.settings.folders.first()).cloned() else {
            return self.complain("Open a music folder first");
        };
        let tracks = (0..queue.len())
            .filter_map(|i| queue.song(i).map(|s| s.path.clone()))
            .collect();
        let tx = self.tx.clone();
        let name = name.to_string();
        match std::thread::Builder::new().name("playlist".into()).spawn(move || {
            let saved = crate::playlist::save(&folder, name, tracks).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Saved(folder, saved));
        }) {
            Ok(worker) => self.saving = Some(worker),
            Err(e) => self.complain(format!("Cannot save playlist: {e}")),
        }
    }

    fn favorite_subject(&mut self) {
        let Some(song) = self.subject().cloned() else {
            return self.say("Nothing plays");
        };
        // What shows is the song of the phone then, and not the one that waits here.
        if self.phone.is_live() || song.on_phone() {
            return self.say("Choose local songs for favorites");
        }
        let paths = [song.path.as_path()];
        match self.browser.listening.toggle(&paths) {
            Ok(added) => {
                if let Some(sync) = &self.sync {
                    sync.listened();
                }
                self.browser.refresh_collections();
                self.say(if added {
                    "Added to favorites"
                } else {
                    "Removed from favorites"
                });
            }
            Err(why) => self.complain(format!("{why:#}")),
        }
    }

    fn favorite(&mut self) {
        let (songs, _) = self.chosen(Scope::Chosen);
        if songs.is_empty() || songs.iter().any(|song| song.on_phone()) {
            return self.say("Choose local songs for favorites");
        }
        let paths: Vec<_> = songs.iter().map(|s| s.path.as_path()).collect();
        match self.browser.listening.toggle(&paths) {
            Ok(added) => {
                if let Some(sync) = &self.sync {
                    sync.listened();
                }
                self.marked.clear();
                self.browser.refresh_collections();
                self.say(if added {
                    "Added to favorites"
                } else {
                    "Removed from favorites"
                });
            }
            Err(why) => self.complain(format!("{why:#}")),
        }
    }

    fn collection(&mut self, kind: Collection) {
        if let Some(at) = self
            .browser
            .places()
            .iter()
            .position(|row| row.place == Place::Collection(kind))
        {
            self.open_place(at);
            self.show_pane(Pane::Records);
        }
    }

    fn open_playlist_by_name(&mut self, name: &str) {
        let want = crate::text::fold(name);
        let places = self.browser.places();
        let exact = places
            .iter()
            .position(|row| row.place.is_playlist() && crate::text::fold(&row.label) == want);
        let prefix = places
            .iter()
            .position(|row| row.place.is_playlist() && crate::text::fold(&row.label).starts_with(&want));
        let contains = places
            .iter()
            .position(|row| row.place.is_playlist() && crate::text::fold(&row.label).contains(&want));
        match exact.or(prefix).or(contains) {
            Some(at) => {
                let label = places[at].label.clone();
                self.awaited_place = None;
                self.index_row = IndexRow::Album;
                self.browser.go_to_place(at);
                self.show_pane(Pane::Records);
                self.say(format!("Playlist: {label}"));
            }
            None => self.complain(format!("No playlist matching {name:?}")),
        }
    }

    fn edit_playlist(&mut self, command: &Command) {
        if self.is_at_work() {
            return;
        }
        let append = match command {
            Command::Append(name) => Some(name.as_str()),
            _ => None,
        };
        if append == Some("") || matches!(command, Command::PlaylistName(name) if name.is_empty()) {
            let prefix = if append.is_some() { "append " } else { "playlist-name " };
            self.typing = Some((Typing::Command, prefix.to_string().into()));
            self.choice = 0;
            return;
        }
        let list = match append {
            Some(name) => self.browser.playlist_named(name),
            None => self.browser.open_playlist(),
        };
        let Some(list) = list else {
            return self.say("Choose a playlist by its full name");
        };
        let at = self.browser.at();
        let slot = |row| self.browser.playlist_slot(row);
        let mut target = None;
        let (edit, told) = match command {
            Command::Append(_) => {
                let (songs, _) = self.chosen(Scope::Chosen);
                let paths = songs.iter().map(|s| s.path.clone()).collect();
                (Edit::Append(paths), format!("Added to {}", list.name))
            }
            Command::PlaylistName(name) => (Edit::Name(name.clone()), format!("Named {name}")),
            Command::TrashPlaylist => {
                let change = Change::Trash(list.path.clone(), Expected::Playlist(list.source.clone()));
                return self.confirm_trash(format!("Playlist · {}", list.name), vec![change]);
            }
            Command::Unlist => {
                let Some(i) = slot(at) else {
                    return self.say("Choose a playlist song");
                };
                (Edit::Remove(i), format!("Removed from {}", list.name))
            }
            Command::Move(by) => {
                let to = browser::step(at, *by, self.browser.songs().len());
                if at == to {
                    return;
                }
                let (Some(a), Some(b)) = (slot(at), slot(to)) else {
                    return;
                };
                target = Some(to);
                (Edit::Swap(a, b), format!("Moved in {}", list.name))
            }
            _ => return,
        };
        match list.edit(edit) {
            Ok(mut edit) => {
                if append.is_some() {
                    self.marked.clear();
                }
                edit.moved = target.map(|to| (at, to));
                self.change(vec![Change::Playlist(edit)], Then::Keep(told));
            }
            Err(error) => self.complain(error.to_string()),
        }
    }

    fn toggle_phone(&mut self, stop_only: bool) {
        if self.phone.is_live() || self.phone.connecting() {
            self.stop_phone_live(true);
            self.say("Phone live audio stopped");
            return;
        }
        if stop_only {
            self.say("Phone live audio is not active");
            return;
        }
        match self.phone.begin_live(
            self.settings.phone.scrcpy_server.clone(),
            self.settings.phone.audio_source,
            self.tx.clone(),
        ) {
            Ok(()) => {
                self.say("Connecting to wired phone audio…");
            }
            Err(e) => self.complain(format!("{e:#}")),
        }
    }

    fn phone_files(&mut self) {
        let Some(at) = self.browser.places().iter().position(|row| row.place == Place::Phone) else {
            let Some(state) = &self.phone.state else {
                return self.say("No Android phone connected");
            };
            return self.say(format!("Android phone · {}", state.badge(false)));
        };
        if self.phone.music_error.is_some() {
            self.phone.read_music(self.tx.clone());
        }
        self.open_place(at);
        self.show_pane(Pane::Records);
    }

    fn stop_phone_live(&mut self, pause_phone: bool) {
        let live = self.phone.is_live();
        self.phone.stop_live(pause_phone);
        if live {
            let stop = self.engine.stop();
            self.check(stop);
        }
    }

    fn on_phone(&mut self, event: PhoneEvent) {
        match event {
            PhoneEvent::State(state) => {
                let serial = |s: &crate::phone::PhoneState| s.serial().map(str::to_owned);
                let old = self.phone.state.as_ref().and_then(serial);
                let changed = old != state.as_ref().and_then(serial);
                self.phone.state = state;
                if self.phone.state.is_none() && self.index_row == IndexRow::Phone {
                    self.index_row = IndexRow::Place;
                }
                if changed {
                    if old.is_some() {
                        self.stop_phone_live(false);
                        self.phone.disconnected();
                        self.settle();
                        let gone = paths(self.phone.catalog.songs.iter());
                        self.marked.retain(|s| !s.on_phone());
                        self.playback.failed = None;
                        self.queue.forget(&gone);
                        for before in &mut self.before {
                            before.queue = before.queue.local();
                            // What was cut off went with the phone.
                            if matches!(before.sound, Sound::Cut { .. }) && before.queue.at().is_none() {
                                before.sound = Sound::Began;
                            }
                        }
                        self.say("Phone disconnected");
                    }
                    self.phone.read_music(self.tx.clone());
                    self.sync_places();
                    self.show_folders();
                    self.follow();
                }
            }
            PhoneEvent::Songs(flag, result) if self.phone.connected(&flag) => {
                self.phone.indexing = false;
                match result {
                    Ok(catalog) => {
                        self.phone.catalog = catalog;
                        self.show_folders();
                    }
                    Err(why) => self.phone.music_error = Some(why),
                }
            }
            PhoneEvent::File(flag, path, result) if self.phone.connected(&flag) => match result {
                Ok(art) => {
                    self.arts.found.insert(path, art);
                }
                Err(why) => {
                    if let Some(song) = self.phone.catalog.songs.iter().find(|s| s.path == path) {
                        self.complain(format!("{} · {why}", song.title));
                    }
                }
            },
            PhoneEvent::Track(stop, track) if self.phone.accepts(&stop) => self.phone.track = track,
            PhoneEvent::LiveReady {
                stop,
                session,
                fd,
                levels,
            } if self.phone.accepts(&stop) => {
                self.catch_up();
                let resume = self.playback.is_on().then(|| self.playback.position());
                let entry = match self.engine.open_fd(fd, None) {
                    Ok(entry) => entry,
                    Err(e) => {
                        self.stop_phone_live(false);
                        return self.complain(format!("Could not open phone audio stream: {e}"));
                    }
                };
                // The queue and resume file describe local music alone.
                match resume {
                    Some(secs) => self.wait_at(secs),
                    None => self.stopped(),
                }
                self.phone.attach_live(entry, *session, levels, self.tx.clone());
                if let Err(e) = self.engine.pause(false) {
                    self.stop_phone_live(false);
                    return self.complain(format!("Could not play phone audio: {e}"));
                }
                let name = self.phone.state.as_ref().map(|s| s.label()).unwrap_or("Phone");
                self.say(format!("Playing live audio from {name}"));
            }
            PhoneEvent::LiveFailed(stop, why) if self.phone.accepts(&stop) => {
                self.stop_phone_live(false);
                self.complain(format!("Phone audio failed: {why}"));
            }
            // Cancelled while the worker was opening the socket or reading tags.
            _ => {}
        }
    }

    /// Inspect the head and tail of consecutive album tracks so encoder
    /// padding is trimmed before the join.
    pub fn tend_edges(&mut self) {
        if !self.playback.is_playing() {
            return;
        }
        let Some(current) = self.queue.current() else {
            return;
        };
        let next = self.queue.upcoming().and_then(|p| self.queue.song(p));
        let Some(next) = next.filter(|next| edges::are_consecutive(current, next)) else {
            return;
        };
        let tx = self.tx.clone();
        self.edges.inspect([current.as_ref(), next.as_ref()], move || {
            // Without a main loop there is nobody to tell.
            let _ = tx.send(Msg::Edge);
        });
    }

    fn measured_edge(&mut self) {
        let Some(file) = self.edges.ready() else {
            return;
        };
        self.catch_up();
        let touches = |song: &Arc<Song>| song.path == file;
        let current = self.queue.current().cloned();
        let next = self.queue.upcoming().and_then(|p| self.queue.song(p)).cloned();
        let is_cur = current.as_ref().is_some_and(touches);
        let is_next = next.as_ref().is_some_and(touches);
        if !is_cur && !is_next {
            return;
        }
        let (end_cur, start_next) = match &current {
            Some(cur) => self.join_cut(cur, next.as_deref()),
            None => (None, None),
        };
        let end_cur = end_cur.filter(|end| self.playback.position() < end - 0.1);
        let after_next = self.queue.upcoming().and_then(|p| self.queue.song(p + 1));
        let end_next = next
            .as_ref()
            .and_then(|n| self.join_cut(n, after_next.map(|s| s.as_ref())).0);
        if start_next.is_some() || end_next != self.playback.next_end {
            self.follow();
        } else if is_cur && end_cur != self.playback.end && self.engine.entry() == self.playback.entry {
            let set = self.engine.end(end_cur);
            if self.check(set).is_some() {
                self.playback.end = end_cur;
            }
        }
        self.tend_edges();
    }

    /// Exact end of `before` and start of `after` for a consecutive-album join.
    fn join_cut(&self, before: &Song, after: Option<&Song>) -> (Option<f64>, Option<f64>) {
        let Some(after) = after.filter(|after| edges::are_consecutive(before, after)) else {
            return (None, None);
        };
        let Some(edge_before) = self.edges.edge(before).filter(|e| e.loud_end) else {
            return (None, None);
        };
        let start_after = self.edges.edge(after).map(|e| e.lead).filter(|lead| *lead > 0.0);
        (edge_before.cut_end, start_after)
    }

    /// Tell mpv what comes after this song, so the change has no gap.
    fn follow(&mut self) {
        if !self.playback.is_playing() {
            return;
        }
        // Where mpv has gone on, this would be lined up after the wrong song. The news
        // of it is on its way, and with it this is asked for again.
        if self.take_back() != Some(false) {
            return;
        }
        let current = self.queue.current().cloned();
        let place = self.queue.upcoming();
        let next = place.and_then(|p| self.queue.song(p)).cloned();
        crate::phone::copy::retain(current.as_deref(), next.as_deref());
        if let Some(song) = &next
            && let Err(why) = self.phone.prepare(song, &self.covers, self.tx.clone())
        {
            self.complain(format!("{} · {why}", song.title));
        }
        let (end_cur, start_next) = match &current {
            Some(cur) => self.join_cut(cur, next.as_deref()),
            None => (None, None),
        };
        if self.engine.entry() == self.playback.entry {
            let end_cur = end_cur.filter(|end| self.playback.position() < end - 0.1);
            if end_cur != self.playback.end {
                let set = self.engine.end(end_cur);
                if self.check(set).is_some() {
                    self.playback.end = end_cur;
                }
            }
        }
        let after_next = place.and_then(|p| self.queue.song(p + 1));
        let end_next = next
            .as_ref()
            .and_then(|next| self.join_cut(next, after_next.map(|s| s.as_ref())).0);
        let filter = next.as_ref().and_then(|next| {
            let before = current.as_deref();
            self.tuning.filter(next, &self.settings.tuning.taste(), before)
        });
        let next = next.as_ref().map(|next| Play {
            file: &next.path,
            start: start_next,
            end: end_next,
            filter: filter.as_deref(),
        });
        let Some(next) = next else {
            return self.follow_with_silence();
        };
        let entry = self.engine.follow_with(Some(next));
        self.playback.next = self
            .check(entry)
            .flatten()
            .zip(place.and_then(|place| self.queue.id(place)));
        self.playback.next_end = self.playback.next.and(end_next);
        self.playback.next_filter = self.playback.next.and(filter);
    }

    /// After the last song, where it is tuned. Nobody is told of it: for the queue the
    /// song is over when its file is.
    fn follow_with_silence(&mut self) {
        let (taste, rate) = (self.settings.tuning.taste(), self.playback.sample_rate);
        let current = self.queue.current();
        let silence = current.and_then(|song| self.tuning.silence(song, &taste, rate));
        if let Some((file, filter)) = silence {
            let set = self.engine.follow_with_silence(Play {
                file: &file,
                start: None,
                end: None,
                filter: Some(&filter),
            });
            self.check(set);
        }
    }

    // ── Tuning ─────────────────────────────────────────────────────────────

    /// What the song that plays is given, once that is known.
    pub fn recipe(&self) -> Option<Recipe> {
        self.tuning.recipe(self.queue.current()?, &self.settings.tuning.taste())
    }

    /// Whether that is being found out.
    pub fn is_listening(&self) -> bool {
        self.queue.current().is_some_and(|song| self.tuning.is_listening(song))
    }

    /// Find out what the song that plays needs and what the next one does. Then
    /// hear those that may well be chosen, once the disk is free: the one under the
    /// cursor, when that rests there, and some of those to come. How long until it
    /// rests.
    pub fn tend_tuning(&mut self) -> Option<Duration> {
        let left = self.unrest().filter(|_| self.tuning.is_on);
        let queued = |place| self.queue.song(place).map(|song| &**song);
        let at = self.queue.at().filter(|_| self.playback.is_playing());
        let now = [at, at.and(self.queue.upcoming())]
            .into_iter()
            .flatten()
            .filter_map(queued);
        let under = self.here().filter(|_| left.is_none());
        let to_come = at
            .map(|_| self.queue.ahead_places(HEARD_AHEAD))
            .into_iter()
            .flatten()
            .filter_map(queued);
        let is_free = self.disk.left_to().is_none();
        let later = under.as_deref().into_iter().chain(to_come).filter(|_| is_free);
        let tx = self.tx.clone();
        // Without a main loop there is nobody to tell.
        let tell = move || drop(tx.send(Msg::Heard));
        self.tuning.listen(now, later, &self.settings.tuning.taste(), tell);
        left
    }

    fn heard_song(&mut self) {
        let Some(heard) = self.tuning.heard() else {
            return;
        };
        if let Some(sync) = &self.sync
            && let Some(recipe) = self.tuning.shared_of(&heard)
        {
            sync.found(recipe);
        }
        self.catch_up();
        self.found_out(&HashSet::from([heard]));
    }

    /// Have the songs that mpv has make use of recipes that are new.
    fn found_out(&mut self, songs: &HashSet<PathBuf>) {
        if self.queue.current().is_some_and(|song| songs.contains(&song.path)) {
            self.adjust();
        }
        // mpv has the next song without what it needs.
        let place = self.playback.next.and_then(|(_, id)| self.queue.place(id));
        let next = place.and_then(|place| self.queue.song(place));
        if next.is_none_or(|song| songs.contains(&song.path)) {
            self.follow();
        }
    }

    /// Have the song that plays go over to what it should be given by now. Where
    /// mpv has gone on to the next, that one is adjusted when its sound runs:
    /// catching up from here would pass over what mpv still has to say of this
    /// one, such as that it could not be heard.
    fn adjust(&mut self) {
        let is_there = self.playback.is_playing() && self.engine.entry() == self.playback.entry;
        let song = self.queue.current().filter(|_| is_there);
        let has = self.playback.filter.as_deref();
        if song.is_some() && has.is_some() != self.tuning.is_on {
            // Songs were tuned, or no longer, while this one was being opened.
            return self.put_filter();
        }
        if let Some(filter) = song.and_then(|song| self.tuning.renewed(song, &self.settings.tuning.taste(), has)) {
            return self.set_filter(Some(filter));
        }
        let numbers = song.and_then(|song| self.tuning.sent(song, &self.settings.tuning.taste()));
        let sent = numbers.map_or(Ok(()), |numbers| self.engine.adjust(tuning::LABEL, numbers));
        self.check(sent);
    }

    /// Give the song that plays the filter it should have, or take it away.
    fn put_filter(&mut self) {
        let is_there = self.playback.is_playing() && self.engine.entry() == self.playback.entry;
        let Some(song) = self.queue.current().filter(|_| is_there) else {
            return;
        };
        self.set_filter(self.tuning.filter(song, &self.settings.tuning.taste(), None));
    }

    fn set_filter(&mut self, filter: Option<String>) {
        let set = self.engine.filter(filter.as_deref());
        if self.check(set).is_some() {
            self.playback.filter = filter;
        }
        if let Some((begun, _)) = self.playback.next
            && self.engine.entry() == Some(begun)
        {
            // It may have been given to the song after this one.
            let set = self.engine.filter(self.playback.next_filter.as_deref());
            self.check(set);
        }
    }

    fn set_tuning(&mut self, on: bool) -> bool {
        if on == self.tuning.is_on {
            return true;
        }
        if on && let Err(e) = self.tuning.check() {
            self.complain(format!("No tuning here: {e:#}"));
            return false;
        }
        self.tuning.is_on = on;
        self.tuning.is_raw = false;
        self.settle();
        let is_tuned = self.playback.is_playing() && self.playback.filter.is_some();
        self.put_filter();
        if !on && is_tuned && self.settings.audio.replaygain != ReplayGain::No {
            // mpv turns up what it has ready as well, and tuned sound would go far over
            // full scale with that gain. So that is dropped, and `heard` sets the gain
            // once the song runs again.
            self.engine.replaygain_next(self.settings.audio.replaygain);
            match self.playback.phase {
                Phase::Open => self.go_to(self.playback.position()),
                _ => self.playback.drops_tuned = true,
            }
        } else {
            self.even_out();
        }
        self.follow();
        true
    }

    fn tune(&mut self) {
        if self.set_tuning(!self.tuning.is_on) {
            self.say(if self.tuning.is_on {
                if self.tuning.is_equalizer() {
                    "Tuned (EQ fallback, no LADSPA)"
                } else {
                    "Tuned"
                }
            } else {
                "The song as it is"
            });
        }
    }

    fn compare(&mut self) {
        if !self.tuning.is_on {
            return self.say("Nothing to compare while songs are not tuned");
        }
        self.tuning.is_raw = !self.tuning.is_raw;
        self.adjust();
        self.follow();
        self.say(if self.tuning.is_raw {
            "Raw, equally loud"
        } else {
            "Tuned"
        });
    }

    /// Loudness by the songs' tags would be on top of the tuning's own.
    fn even_out(&mut self) {
        let how = match self.tuning.is_on {
            true => ReplayGain::No,
            false => self.settings.audio.replaygain,
        };
        let set = self.engine.replaygain(how);
        self.check(set);
    }

    fn stopped(&mut self) {
        self.playback = Playback {
            paused: self.playback.paused,
            ..Playback::default()
        };
    }

    fn failed(&mut self, why: &str) {
        let secs = self.playback.position();
        let failed = self.playback.failed.get_or_insert_with(|| Failed {
            queue: self.queue.clone(),
            secs,
            count: 0,
        });
        failed.count += 1;
        let is_all = failed.count >= self.queue.len();
        let title = self.queue.current().map(|s| s.title.clone()).unwrap_or_default();
        self.complain(format!("{title} does not play: {why}"));
        let is_away = |song: &Arc<Song>| self.away.iter().any(|folder| song.path.starts_with(folder));
        // All of them come round when something repeats, be it one song that fails.
        let (at, len) = (self.queue.at().unwrap_or(0), self.queue.len());
        let before = if self.queue.repeat == Repeat::Off { 0 } else { at };
        let mut ahead = (at..len).chain(0..before).filter_map(|at| self.queue.song(at));
        // With their disk away it would only take long to run through them all,
        // and a queue of broken files on repeat would go round for ever.
        if ahead.all(is_away) || self.playback.next.is_none() || is_all {
            // Nothing could be heard since the first that failed.
            if let Some(first) = self.playback.failed.take() {
                self.queue.restore(first.queue);
                self.stay(first.secs);
            }
        } else if self.queue.repeat == Repeat::One
            && let Some(next) = self.queue.beside(Step::Next)
        {
            // Again would be no better, so it is passed over like any other.
            let (failed, paused) = (self.playback.failed.take(), self.playback.paused);
            self.play_place(next);
            self.playback.failed = failed;
            if paused {
                self.hold(true);
            }
        }
    }

    /// The song of the queue is on from this second, but opens only when it is
    /// asked for.
    fn wait_at(&mut self, secs: f64) {
        self.playback = Playback {
            waits: true,
            paused: true,
            position: secs,
            length: self.queue.current().map_or(0.0, |song| song.secs),
            ..Playback::default()
        };
    }

    /// Stop, but keep the second of a song that cannot be heard now.
    fn stay(&mut self, secs: f64) {
        self.halt();
        if secs > 0.0 {
            self.wait_at(secs);
        }
    }

    fn halt(&mut self) {
        if self.phone.is_live() {
            self.stop_phone_live(true);
        } else {
            let stop = self.engine.stop();
            self.check(stop);
        }
        self.stopped();
    }

    // ── Playing ────────────────────────────────────────────────────────────

    fn play_place(&mut self, place: usize) {
        self.play_from(place, 0.0);
    }

    fn play_from(&mut self, place: usize, secs: f64) {
        if let Some(song) = self.queue.song(place)
            && let Err(why) = self.phone.prepare(song, &self.covers, self.tx.clone())
        {
            return self.complain(format!("{} · {why}", song.title));
        }
        self.stop_phone_live(true);
        self.queue.jump(place);
        let Some(song) = self.queue.current().cloned() else {
            return;
        };
        self.playback.failed = None;
        let next = self.queue.upcoming().and_then(|p| self.queue.song(p));
        let end = self
            .join_cut(&song, next.map(|s| s.as_ref()))
            .0
            .filter(|end| secs < end - 0.1);
        let filter = self.tuning.filter(&song, &self.settings.tuning.taste(), None);
        let entry = self.engine.open(Play {
            file: &song.path,
            start: Some(secs),
            end,
            filter: filter.as_deref(),
        });
        if let Some(entry) = self.check(entry) {
            self.playback.entry = Some(entry);
            self.playback.next = None;
            self.playback.passed.clear();
            self.playback.end = end;
            self.playback.next_end = None;
            self.playback.filter = filter;
            self.playback.next_filter = None;
            self.playback.waits = false;
            self.begin();
            self.playback.position = secs;
        }
        self.hold(false);
    }

    /// Play these songs instead of the list there is.
    pub fn play_songs(&mut self, songs: Vec<Arc<Song>>, start: usize) {
        let Some(song) = songs.get(start) else { return };
        self.catch_up();
        self.keep(self.queue.clone(), self.cut(), song.title.clone());
        self.queue.replace(songs, start);
        if let Some(place) = self.queue.at() {
            self.play_place(place);
        }
    }

    /// The song under the cursor. A record is spoken for by its first.
    pub(crate) fn here(&self) -> Option<Arc<Song>> {
        if let Some(search) = &self.browser.search {
            return self.browser.song(search.hit()?).cloned();
        }
        match self.focus {
            Pane::About => self.queue.current().cloned(),
            Pane::Index if self.index_row == IndexRow::Phone => None,
            Pane::Index if self.index_row == IndexRow::Place => None,
            Pane::Index => self.browser.song(self.browser.open_songs().start).cloned(),
            Pane::Queue => self.queue.song(self.coming_at()?.songs.start).cloned(),
            Pane::Records => self.browser.selected().cloned(),
            _ => None,
        }
    }

    /// What a command is about, and whether that is one thing: a record or all
    /// of a place, not some songs.
    fn chosen(&self, scope: Scope) -> (Vec<Arc<Song>>, bool) {
        if scope != Scope::Chosen {
            let songs = self.here().map(|song| self.browser.alike(&song, scope));
            return (songs.unwrap_or_default(), true);
        }
        if !self.marked.is_empty() {
            return (self.marked.clone(), false);
        }
        let songs = |songs: Range<usize>| songs.filter_map(|i| self.browser.song(i).cloned()).collect();
        match self.focus {
            _ if self.browser.search.is_some() => match self.here() {
                // The row of an artist is about all of theirs.
                Some(song) if self.browser.is_on_artist() => (self.browser.alike(&song, Scope::Artist), true),
                song => (song.into_iter().collect(), false),
            },
            Pane::Index if self.index_row == IndexRow::Place => (self.browser.songs().cloned().collect(), true),
            Pane::Index => (songs(self.browser.open_songs()), true),
            Pane::Queue => {
                let part = self.coming_at();
                let is_record = part.as_ref().is_some_and(|part| part.is_record);
                let songs = part.map_or(0..0, |part| part.songs);
                (songs.filter_map(|i| self.queue.song(i).cloned()).collect(), is_record)
            }
            _ => (self.here().into_iter().collect(), false),
        }
    }

    /// The part of what comes next that the cursor is on.
    pub fn coming_at(&self) -> Option<Coming> {
        let parts = self.queue.coming();
        let place = self.queue.place(self.queue_at);
        let here = place.and_then(|place| parts.iter().find(|part| part.songs.contains(&place)));
        here.or(parts.first()).cloned()
    }

    /// Put the cursor of the queue on the part with this place, or on the last.
    fn go_to_coming(&mut self, place: usize) {
        let parts = self.queue.coming();
        let part = parts.iter().find(|part| part.songs.contains(&place)).or(parts.last());
        self.queue_at = part.and_then(|part| self.queue.id(part.songs.start)).unwrap_or(0);
    }

    // ── Changes that can be taken back ─────────────────────────────────────

    /// What stopping the music now cuts off.
    fn cut(&self) -> Sound {
        match self.playback.is_on() {
            true => Sound::Cut {
                at: self.playback.position(),
                paused: self.playback.paused,
                is_told: self.playback.phase == Phase::Open || self.playback.continuing || self.playback.waits,
            },
            false => Sound::Began,
        }
    }

    /// Change what comes when, so that it can be taken back. Moves of one part
    /// in a row are one change, and what changes nothing is none.
    fn alter<T>(&mut self, told: String, moved: Option<u32>, change: impl FnOnce(&mut Queue) -> T) -> T {
        self.settle();
        self.playback.failed = None;
        let before = self.queue.clone();
        let result = change(&mut self.queue);
        self.follow();
        let last = self.before.last().filter(|last| moved.is_some() && last.moved == moved);
        match last.map(|last| self.queue.is_like(&last.queue)) {
            // Moved back to where it was.
            Some(true) => drop(self.before.pop()),
            Some(false) => {}
            None if self.queue.is_like(&before) => {}
            None => {
                self.keep(before, Sound::Same, told);
                if let Some(before) = self.before.last_mut() {
                    before.moved = moved;
                }
            }
        }
        result
    }

    /// A queue without the songs of a phone that is gone. One of them can still be
    /// on, from its copy.
    fn without_gone(&self, queue: &Queue) -> Queue {
        let known = &self.phone.catalog.paths;
        queue.without(|song| song.on_phone() && !known.contains_key(&song.path))
    }

    /// Keep a queue to go back to.
    fn keep(&mut self, mut queue: Queue, mut sound: Sound, told: String) {
        // A song that was still on after its phone had gone cannot come back, and a
        // phone that is there again has given it another name.
        let was_on = queue.at().is_some();
        queue = self.without_gone(&queue);
        if was_on && queue.at().is_none() && matches!(sound, Sound::Cut { .. }) {
            sound = Sound::Began;
        }
        if let Some(work) = &mut self.at_work {
            work.is_late = true;
        }
        if self.before.len() == CHANGES {
            // Files are worth more than an old queue.
            let old = self.before.iter().position(|before| before.files.is_empty());
            self.before.remove(old.unwrap_or(0));
        }
        self.before.push(Before {
            files: Vec::new(),
            has_failed: false,
            is_late: false,
            queue,
            sound,
            told,
            moved: None,
        });
    }

    fn undo(&mut self) {
        if self.is_at_work() {
            return;
        }
        let Some(mut before) = self.before.pop() else {
            return self.say("Nothing to undo");
        };
        if let Some(earlier) = self.before.last_mut() {
            earlier.moved = None;
        }
        // Songs that come back can only play once their files are there.
        match std::mem::take(&mut before.files) {
            files if files.is_empty() => self.restore(before),
            files => self.change(files, Then::Restore(before.into())),
        }
    }

    fn restore(&mut self, before: Before) {
        self.settle();
        match before.sound {
            Sound::Same => {
                self.playback.failed = None;
                self.queue.restore_around(before.queue, self.playback.is_on());
                self.follow();
            }
            Sound::Began => {
                self.queue.restore(before.queue);
                self.halt();
            }
            Sound::Cut { at, paused, is_told } => {
                self.queue.restore(before.queue);
                match self.queue.len() {
                    // They went with the phone, and what plays was not among them.
                    0 => self.halt(),
                    _ => {
                        self.play_from(self.queue.at().unwrap_or(0), at);
                        // It is the same play as before.
                        self.playback.continuing = is_told;
                    }
                }
                if paused {
                    self.hold(true);
                }
            }
        }
        self.say(format!("Undone: {}", before.told));
    }

    // ── What can be done with songs ────────────────────────────────────────

    fn play(&mut self, scope: Scope) {
        if scope != Scope::Chosen {
            self.play_songs(self.chosen(scope).0, 0);
        } else if self.marked.is_empty() {
            self.play_row();
        } else {
            let marked = std::mem::take(&mut self.marked);
            self.play_songs(marked, 0);
        }
    }

    /// Play the row under the cursor. A song of a list is followed by the rest
    /// of it, and one that was found by the rest of the list it stands in.
    fn play_row(&mut self) {
        self.catch_up();
        if self.browser.search.is_some() {
            self.end_search(true);
        }
        let start = match self.focus {
            // It is on already.
            Pane::About => {
                if self.playback.paused {
                    self.pause();
                }
                return;
            }
            Pane::Queue => {
                if let Some(part) = self.coming_at()
                    && let Some(song) = self.queue.song(part.songs.start)
                {
                    self.keep(self.queue.clone(), self.cut(), song.title.clone());
                    self.play_place(part.songs.start);
                    self.go_to_coming(self.queue.at().map_or(0, |at| at + 1));
                }
                return;
            }
            Pane::Index if self.index_row == IndexRow::Place => 0,
            Pane::Index => self.browser.open_songs().start,
            _ => self.browser.at(),
        };
        self.play_songs(self.browser.songs().cloned().collect(), start);
    }

    /// Put what was chosen among the added songs, as the first or the last of
    /// them. What is in the queue moves there.
    fn add(&mut self, scope: Scope, first: bool) {
        // A part of the queue is a range of places, and the next song may begin at
        // any moment, which takes it out of what comes.
        self.settle();
        let (songs, is_one) = self.chosen(scope);
        if songs.is_empty() {
            return self.follow();
        }
        let what = told(&songs);
        let in_queue = scope == Scope::Chosen && self.focus == Pane::Queue;
        let part = self.coming_at().filter(|_| in_queue && self.marked.is_empty());
        let count = songs.len();
        let was_added = in_queue && songs.iter().all(|song| self.queue.which_added(&song.path).is_some());
        let which = self.alter(what.clone(), None, |queue| match part {
            Some(part) => queue.bring(part, first),
            None if in_queue => queue.gather(&songs, first),
            None => queue.add(songs, first, is_one),
        });
        self.say(match first {
            true if count == 1 => format!("{what} plays next"),
            true => format!("{what} play next"),
            false if was_added => format!("{what} moved, +{which}"),
            false => format!("{what} added, +{which}"),
        });
        if scope == Scope::Chosen {
            self.marked.clear();
        }
    }

    /// Take what was chosen out of the queue. From the library that is only what
    /// was added.
    fn remove(&mut self) {
        self.settle();
        let (songs, _) = self.chosen(Scope::Chosen);
        if songs.is_empty() {
            return self.follow();
        }
        let what = told(&songs);
        let here = self.coming_at().filter(|_| self.focus == Pane::Queue);
        let part = here.clone().filter(|_| self.marked.is_empty());
        let gone = self.alter(format!("{what} removed"), None, |queue| match part {
            Some(part) => queue.remove(part.songs),
            None => queue.take_out(&songs, here.is_none()),
        });
        if gone.is_empty() {
            return self.say(format!("{what} was not added"));
        }
        self.say(format!("{what} removed"));
        self.marked.clear();
        if let Some(here) = here {
            // It stays where it was among what is left.
            let above = gone.iter().filter(|place| **place < here.songs.start).count();
            self.go_to_coming(here.songs.start - above);
        }
    }

    /// Empty what comes next, and when nothing does the rest of the queue.
    fn clear(&mut self) {
        if self.queue.len() == 0 {
            return;
        }
        if self.alter("cleared".into(), None, Queue::clear_coming) {
            return self.say("Cleared what comes next");
        }
        self.keep(self.queue.clone(), self.cut(), "cleared".into());
        self.queue.clear();
        self.halt();
    }

    /// Move the part of the queue under the cursor.
    fn carry(&mut self, step: Step) {
        self.settle();
        let Some(part) = self.coming_at().filter(|_| self.focus == Pane::Queue) else {
            return self.follow();
        };
        let id = self.queue.id(part.songs.start);
        let songs: Vec<_> = part.songs.clone().filter_map(|i| self.queue.song(i).cloned()).collect();
        self.alter(format!("{} moved", told(&songs)), id, |queue| {
            queue.carry(part.songs.start, step);
        });
        self.queue_at = id.unwrap_or(0);
    }

    /// Mark songs, or let go of them when all of them are marked.
    fn mark(&mut self, scope: Scope) {
        let marked = std::mem::take(&mut self.marked);
        let (songs, _) = self.chosen(scope);
        self.marked = marked;
        let mut marked = paths(&self.marked);
        let mut news = Vec::new();
        for song in &songs {
            // One that is queued twice is marked once.
            if marked.insert(&song.path) {
                news.push(song.clone());
            }
        }
        if news.is_empty() {
            let songs = paths(&songs);
            self.marked.retain(|song| !songs.contains(song.path.as_path()));
        } else {
            self.marked.extend(news);
        }
        // The last line tells how many there are.
        self.message = None;
    }

    /// Go to the record of the song under the cursor, or to the first of its
    /// artist.
    fn show(&mut self, scope: Scope) {
        let Some(song) = self.here() else { return };
        if let Some(first) = self.browser.alike(&song, scope).first() {
            self.end_search(false);
            self.browser.locate(first);
            self.index_row = IndexRow::Album;
            self.show_pane(Pane::Records);
        }
    }

    /// Everything that can be done with what the cursor is on.
    fn open_menu(&mut self) {
        let item = |(label, command): (&'static str, Command)| {
            // The key to let go of marks closes the menu first.
            let key = self.key_of(&command).filter(|_| command != Command::Back);
            let act = Act::Run(command);
            MenuItem { label, key, act }
        };
        let (songs, is_one) = self.chosen(Scope::Chosen);
        let playlist = self.editing_playlist() || self.context() == Focus::Playlists;
        if songs.is_empty() && !playlist {
            return;
        }
        let is_queued = |song: &Arc<Song>| self.queue.which_added(&song.path).is_some();
        let mut chosen = vec![("Play", Command::Play(Scope::Chosen))];
        let part = self.coming_at();
        match part.filter(|_| self.focus == Pane::Queue && self.marked.is_empty()) {
            // What is in the queue only changes its place.
            Some(part) => {
                let parts = self.queue.coming();
                let (is_first, is_last) = (parts.first() == Some(&part), parts.last() == Some(&part));
                let added = parts.iter().rfind(|part| part.is_added);
                let moves = [
                    (!is_first, "Play next", Command::AddNext(Scope::Chosen)),
                    (
                        added.is_some_and(|last| *last != part),
                        "Move behind added",
                        Command::Add(Scope::Chosen),
                    ),
                    (!is_first, "Move up", Command::Move(-1)),
                    (!is_last, "Move down", Command::Move(1)),
                ];
                let moves = moves.into_iter().filter(|(is_of_use, ..)| *is_of_use);
                chosen.extend(moves.map(|(_, label, command)| (label, command)));
            }
            None => chosen.extend([
                ("Play next", Command::AddNext(Scope::Chosen)),
                match self.focus == Pane::Queue && songs.iter().all(is_queued) {
                    true => ("Move behind added", Command::Add(Scope::Chosen)),
                    false => ("Add to queue", Command::Add(Scope::Chosen)),
                },
            ]),
        }
        if !self.marked.is_empty() {
            chosen.push(("Let go", Command::Back));
        } else if !(self.focus == Pane::Index && self.index_row == IndexRow::Place) {
            chosen.push(("Mark", Command::Mark(Scope::Chosen)));
        }
        if songs.len() == 1 && self.plays(&songs[0]) && self.song.is_none() {
            chosen.push(("Its screen", Command::Song));
        }
        if self.focus == Pane::Queue || songs.iter().any(is_queued) {
            chosen.push(("Remove", Command::Remove));
        }
        let is_place = self.focus == Pane::Index && self.index_row == IndexRow::Place && self.marked.is_empty();
        if !is_place && !songs.iter().any(|s| s.on_phone()) {
            let favorite = songs.iter().all(|song| self.browser.listening.favorite(&song.path));
            chosen.push((if favorite { "Unfavorite" } else { "Favorite" }, Command::Favorite));
            if self.browser.places().iter().any(|r| r.place.is_playlist()) {
                chosen.push(("Add to playlist", Command::Append(String::new())));
            }
        }
        if self.editing_playlist() && !songs.is_empty() && self.marked.is_empty() {
            if self.browser.at() > 0 {
                chosen.push(("Move up", Command::Move(-1)));
            }
            if self.browser.at() + 1 < self.browser.songs().len() {
                chosen.push(("Move down", Command::Move(1)));
            }
            chosen.push(("Remove from playlist", Command::Unlist));
        }
        let on_disk = |scope| {
            [
                ("Rename", Command::Rename(scope)),
                ("To the trash", Command::Trash(scope)),
            ]
        };
        let mut sections = Vec::new();
        let mut about = |name: String, kind, items: Vec<(&'static str, Command)>| {
            let items = items
                .into_iter()
                .filter(|(_, cmd)| !matches!(self.action(cmd), Action::Unavailable(_)))
                .map(item)
                .collect();
            sections.push(Section { name, kind, items });
        };
        if let Some(song) = self.here() {
            let more = |scope| {
                vec![
                    ("Play", Command::Play(scope)),
                    ("Play next", Command::AddNext(scope)),
                    ("Add to queue", Command::Add(scope)),
                    ("Mark", Command::Mark(scope)),
                    ("Show", Command::Show(scope)),
                ]
                .into_iter()
                .chain(on_disk(scope))
                .collect::<Vec<_>>()
            };
            // A record that is chosen itself needs no second section.
            let show = Command::Show(Scope::Album);
            if is_one && self.marked.is_empty() {
                chosen.push(("Show", show));
                chosen.push(("Verify", Command::Verify(false)));
                chosen.extend(on_disk(Scope::Chosen));
                about(told(&songs), "", chosen);
            } else {
                chosen.extend(on_disk(Scope::Chosen));
                about(told(&songs), "", chosen);
                let mut album = more(Scope::Album);
                album.push(("Verify", Command::Verify(false)));
                // The records show it already.
                let shows = self.focus == Pane::Records && self.browser.search.is_none();
                album.retain(|(_, command)| !shows || *command != show);
                about(song.album_name().to_string(), "album", album);
            }
            about(song.album_artist.clone(), "artist", more(Scope::Artist));
        } else {
            chosen.extend(on_disk(Scope::Chosen).into_iter().filter(|_| !is_place));
            about(told(&songs), "", chosen);
        }
        if playlist && let Some(list) = self.browser.open_playlist() {
            if songs.is_empty() {
                sections.clear();
            }
            sections.push(Section {
                name: list.name.clone(),
                kind: "playlist",
                items: vec![
                    item(("Rename playlist", Command::PlaylistName(String::new()))),
                    item(("Trash playlist", Command::TrashPlaylist)),
                ],
            });
        }
        self.menu = Some(Menu {
            sections,
            at: 0,
            pointer: None,
            part: self.queued_row(),
        });
    }

    /// Compact player menu opened from the phone bottom transport bar.
    fn open_phone_menu(&mut self) {
        let item = |(label, command): (&'static str, Command)| MenuItem {
            label,
            key: self.key_of(&command),
            act: Act::Run(command),
        };
        let mut items = Vec::new();
        if self.song.is_none() && self.queue.current().is_some() {
            items.push(("Now playing", Command::Song));
        }
        if self.queue.current().is_some() {
            items.push(("Go to album", Command::Locate));
        }
        items.push((
            if self.queue.shuffled {
                "Shuffle: on"
            } else {
                "Shuffle: off"
            },
            Command::Shuffle,
        ));
        items.push((
            match self.queue.repeat {
                crate::queue::Repeat::Off => "Repeat: off",
                crate::queue::Repeat::All => "Repeat: all",
                crate::queue::Repeat::One => "Repeat: one",
            },
            Command::Repeat,
        ));
        if self.tuning.is_on {
            items.push((
                if self.tuning.is_raw {
                    "Use tuned sound"
                } else {
                    "Compare raw"
                },
                Command::Compare,
            ));
        }
        items.push(("Blind test", Command::Blind));
        if self.song.is_some() {
            items.push((
                if self.hidden.contains(Pane::Lyrics.name()) {
                    "Show lyrics"
                } else {
                    "Hide lyrics"
                },
                Command::Lyrics(false),
            ));
        }
        items.push(("Rescan library", Command::Rescan));
        items.push(("Quit", Command::Quit));
        let name = self
            .subject()
            .map(|song| song.title.clone())
            .unwrap_or_else(|| "Player".into());
        self.menu = Some(Menu {
            sections: vec![Section {
                name,
                kind: "",
                items: items.into_iter().map(item).collect(),
            }],
            at: 0,
            pointer: None,
            part: self.queued_row(),
        });
    }

    /// The part of the queue under the cursor, by its first song, or the song that
    /// its own screen is about.
    fn queued_row(&self) -> Option<u32> {
        if self.focus == Pane::About {
            return self.queue.id(self.queue.at()?);
        }
        let part = self.coming_at().filter(|_| self.focus == Pane::Queue)?;
        self.queue.id(part.songs.start)
    }

    /// The menu goes with its row, for example when that song begins to play.
    pub fn settle_menu(&mut self) {
        let row = self.queued_row();
        self.menu.take_if(|menu| menu.part != row);
    }

    /// Keys while the menu is open. Those of its own rows and those for the music
    /// do what they always do, and any other closes it.
    fn run_in_menu(&mut self, command: Option<&Command>) -> Next {
        let Some(command) = command.filter(|command| **command != Command::Back) else {
            self.menu = None;
            return Next::Go;
        };
        let Some(menu) = &mut self.menu else {
            return Next::Go;
        };
        let count = menu.items().count();
        match command {
            Command::Rows(by) | Command::Pages(by) => menu.at = browser::step(menu.at, *by, count),
            Command::Top => menu.at = 0,
            Command::Bottom => menu.at = count.saturating_sub(1),
            Command::Pane(
                PaneMove::To(Side::Left) | PaneMove::Across(Side::Left) | PaneMove::Cycle(Step::Previous),
            ) => menu.go_beside(false),
            Command::Pane(PaneMove::To(Side::Right) | PaneMove::Across(Side::Right) | PaneMove::Cycle(Step::Next)) => {
                menu.go_beside(true)
            }
            Command::Pane(PaneMove::Across(Side::Down)) => menu.at = browser::step(menu.at, 1, count),
            Command::Pane(PaneMove::Across(Side::Up)) => menu.at = browser::step(menu.at, -1, count),
            Command::Play(Scope::Chosen) => {
                let row = menu.at;
                return self.choose(row);
            }
            Command::Pause
            | Command::Skip(_)
            | Command::Seek(_)
            | Command::Volume(_)
            | Command::Mute
            | Command::Tune
            | Command::Compare
            | Command::Suspend
            | Command::Quit => return self.run(command),
            own => {
                let is_own = |item: &MenuItem| matches!(&item.act, Act::Run(command) if command == own);
                let row = menu.items().position(is_own);
                self.menu = None;
                if row.is_some() {
                    return self.run(own);
                }
            }
        }
        Next::Go
    }

    /// Do what a row of the menu says.
    fn choose(&mut self, row: usize) -> Next {
        let items = self.menu.take().into_iter().flat_map(|menu| menu.sections);
        match items.flat_map(|section| section.items).nth(row).map(|item| item.act) {
            Some(Act::Run(command)) => return self.run(&command),
            Some(Act::Trash(changes, told)) => {
                self.change(changes, Then::Keep(told));
            }
            Some(Act::Close) | None => {}
        }
        Next::Go
    }

    // ── Files ──────────────────────────────────────────────────────────────

    fn is_at_work(&mut self) -> bool {
        if self.at_work.is_some() {
            self.say("Files are still being written");
        }
        self.at_work.is_some()
    }

    /// Change files, one such piece of work at a time.
    fn change(&mut self, changes: Vec<Change>, then: Then) {
        let is_taken = Arc::new(AtomicBool::new(false));
        self.at_work = Some(Work {
            done: 0,
            all: changes.len(),
            then,
            is_taken: is_taken.clone(),
            is_late: false,
        });
        // Those that are still being read begin again.
        let mut folders = self.folders();
        let is_in = |folder: &PathBuf| changes.iter().any(|change| change.path().starts_with(folder));
        folders.retain(|folder| self.reading.contains_key(folder) || is_in(folder));
        self.read_folders(folders, changes, is_taken);
    }

    /// The songs whose files a command is about, each of them once, and what
    /// they are called. A whole place is more than anyone means by it.
    fn on_disk(&mut self, scope: Scope) -> Option<(String, Vec<Arc<Song>>)> {
        if self.is_at_work() {
            return None;
        }
        let is_place = self.focus == Pane::Index && self.index_row == IndexRow::Place && self.browser.search.is_none();
        let (mut songs, _) = self.chosen(scope);
        let mut seen = HashSet::new();
        songs.retain(|song| seen.insert(song.path.clone()));
        // The library can have another copy of what plays from elsewhere.
        if let Some(here) = self
            .here()
            .filter(|here| scope != Scope::Chosen && !seen.contains(&here.path))
        {
            songs = vec![here];
        }
        if songs.is_empty() || is_place && self.marked.is_empty() {
            self.say("Choose a song or a record");
            return None;
        }
        if songs.iter().any(|song| song.on_phone()) {
            self.say("Phone music is read-only");
            return None;
        }
        let name = match scope {
            Scope::Artist if songs.len() == 1 => songs[0].album_artist.clone(),
            Scope::Artist => format!("{}, {} songs", songs[0].album_artist, songs.len()),
            Scope::Chosen | Scope::Album => told(&songs),
        };
        Some((name, songs))
    }

    /// Cached official-release verdict for a song, if its album was verified.
    pub fn verdict(&self, song: &Song) -> Option<&Verdict> {
        self.verdicts.get(&song.path)
    }

    fn start_verify(&mut self, all: bool) {
        let songs: Vec<Arc<Song>> = if all {
            self.browser.songs().cloned().collect()
        } else {
            let Some(song) = self.here() else {
                return self.say("Nothing to verify");
            };
            self.browser.alike(&song, Scope::Album)
        };
        let songs: Vec<_> = songs.into_iter().filter(|song| !song.on_phone()).collect();
        let albums = verify::group_by_album(&songs);
        if albums.is_empty() {
            return self.say("No tagged album to verify");
        }
        if let Some(old) = self.verifying.take() {
            old.store(true, Ordering::Relaxed);
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let count = albums.len();
        let label = if count == 1 {
            format!("Verifying {}…", albums[0].0.1)
        } else {
            format!("Verifying {count} albums…")
        };
        self.say(label);
        let tx = self.tx.clone();
        if verify::start(cache_folder().join("verify"), albums, cancelled.clone(), move |news| {
            let _ = tx.send(Msg::Verified(news));
        })
        .is_ok()
        {
            self.verifying = Some(cancelled);
        } else {
            self.complain("Could not start verification");
        }
    }

    fn verified(&mut self, news: VerifyNews) {
        if let Some(err) = news.error {
            self.complain(format!("Verify {}: {err}", news.album));
        } else {
            let told = verify::told(&news.album, &news.results);
            for (path, verdict) in news.results {
                self.verdicts.insert(path, verdict);
            }
            if news.total == 1 {
                match told {
                    Ok(told) => self.say(told),
                    Err(told) => self.complain(told),
                }
            } else if news.done == news.total {
                let total_suspect = self.verdicts.values().filter(|v| v.is_suspect()).count();
                self.say(format!(
                    "Verified {} albums: {} suspect track(s)",
                    news.total, total_suspect
                ));
            } else {
                self.say(format!("Verified {}/{}: {}", news.done, news.total, news.album));
            }
        }
        if news.done >= news.total {
            self.verifying = None;
        }
    }

    fn rename(&mut self, scope: Scope) {
        let Some((name, songs)) = self.on_disk(scope) else {
            return;
        };
        if !songs.iter().any(|song| files::is_written(song)) {
            return self.complain(format!("The tags of {} files cannot be edited", songs[0].format));
        }
        let has_others = self.browser.has_others(&songs[0]);
        self.form = Some(Form::new(name, songs, scope, has_others));
    }

    /// Ask once more before files go.
    fn ask_to_trash(&mut self, scope: Scope) {
        let Some((name, songs)) = self.on_disk(scope) else {
            return;
        };
        let changes = songs
            .iter()
            .map(|song| Change::Trash(song.path.clone(), Expected::Song(song.size)))
            .collect();
        self.confirm_trash(name, changes);
    }

    fn confirm_trash(&mut self, name: String, changes: Vec<Change>) {
        let key = |command| self.key_of(&command);
        let items = vec![
            MenuItem {
                label: "Move to the trash",
                key: key(Command::Play(Scope::Chosen)),
                act: Act::Trash(changes, format!("{name} moved to the trash")),
            },
            MenuItem {
                label: "Keep",
                key: key(Command::Back),
                act: Act::Close,
            },
        ];
        self.menu = Some(Menu {
            sections: vec![Section { name, kind: "", items }],
            at: 0,
            pointer: None,
            part: self.queued_row(),
        });
    }

    fn type_form(&mut self, key: KeyEvent) {
        let Some(form) = &mut self.form else { return };
        match key.code {
            KeyCode::Enter => self.save_form(),
            KeyCode::Esc => self.form = None,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.form = None,
            KeyCode::Tab => form.step(1),
            KeyCode::BackTab => form.step(-1),
            _ => match stepped(key) {
                Some(by) => form.step(by),
                None => drop(form.rows[form.at].typed.key(key)),
            },
        }
    }

    fn save_form(&mut self) {
        let Some(mut form) = self.form.take() else { return };
        match form.changes() {
            Ok(changes) if changes.is_empty() => {}
            Ok(changes) => {
                self.marked.retain(|song| !form.songs.contains(song));
                self.change(changes, Then::Keep(format!("{} edited", form.name)));
            }
            Err((row, why)) => {
                form.at = row;
                self.form = Some(form);
                self.complain(why);
            }
        }
    }

    fn pause(&mut self) {
        if self.phone.is_live() {
            self.phone.dispatch(MediaKey::PlayPause);
            return;
        }
        if self.playback.is_playing() {
            self.hold(!self.playback.paused);
        } else if self.queue.len() > 0 {
            // One that waits goes on, and any other begins.
            let continuing = self.playback.waits;
            self.play_from(self.queue.at().unwrap_or(0), self.playback.position());
            self.playback.continuing = continuing;
        } else {
            self.play(Scope::Chosen);
        }
    }

    /// Let the song rest or go on. Nobody else does, so mpv is not asked.
    fn hold(&mut self, on: bool) {
        let held = self.engine.pause(on);
        if self.check(held).is_some() {
            self.playback.position = self.playback.position();
            self.playback.read_at = self.playback.read_at.map(|_| Instant::now());
            self.playback.paused = on;
        }
    }

    fn skip(&mut self, step: Step) {
        if self.phone.is_live() {
            self.phone.dispatch(match step {
                Step::Next => MediaKey::Next,
                Step::Previous => MediaKey::Previous,
            });
            return;
        }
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
        if self.phone.is_live() || !self.playback.is_on() || self.playback.length <= 0.0 {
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
                self.browser.browsing.scroll.free = false;
                let songs = self.browser.songs().len();
                self.browser.go_to(browser::step(self.browser.at(), by, songs));
            }
            Pane::Index => {
                self.index_free = false;
                // The device sits between folders and playlists and is never
                // passed to the browser as a folder number.
                let places = self.browser.places();
                let phone = self
                    .phone
                    .state
                    .as_ref()
                    .map(|_| places.partition_point(|p| !p.place.is_playlist()));
                let count = places.len() + usize::from(phone.is_some());
                let at = match self.index_row {
                    IndexRow::Place => {
                        self.browser.open_place() + usize::from(phone.is_some_and(|p| self.browser.open_place() >= p))
                    }
                    IndexRow::Phone => phone.unwrap_or(0),
                    IndexRow::Album => count + self.browser.open_record(),
                };
                match browser::step(at, by, count + self.browser.records().len()) {
                    to if to == at => {}
                    to if Some(to) == phone => self.index_row = IndexRow::Phone,
                    to if to < count => self.open_place(to - usize::from(phone.is_some_and(|p| to > p))),
                    to => self.open_record(to - count),
                }
            }
            Pane::Lyrics => self.move_lyric(by),
            Pane::Queue => {
                self.queue_free = false;
                let parts = self.queue.coming();
                let here = self
                    .coming_at()
                    .and_then(|here| parts.iter().position(|part| *part == here));
                if let Some(part) = parts.get(browser::step(here.unwrap_or(0), by, parts.len())) {
                    self.queue_at = self.queue.id(part.songs.start).unwrap_or(0);
                }
            }
            _ => {}
        }
    }

    fn move_lyric(&mut self, by: i32) {
        let Some(lyrics::State::Ready { data, .. }) = self.subject().and_then(|song| self.lyrics_for(song)) else {
            return;
        };
        let count = data.line_count();
        if count == 0 {
            return;
        }
        let row = self
            .lyric_row
            .or_else(|| data.active(self.playback.position()))
            .unwrap_or(0);
        self.lyric_row = Some(browser::step(row, by, count));
    }

    fn seek_lyric(&mut self) {
        if let Some(lyrics::State::Ready {
            data: data @ Lyrics::Synced(lines),
            ..
        }) = self.queue.current().and_then(|song| self.lyrics_for(song))
        {
            let at = self
                .lyric_row
                .or_else(|| data.active(self.playback.position()))
                .unwrap_or(0);
            if let Some(line) = lines.get(at) {
                let to = line.at;
                self.lyric_row = None;
                self.seek(Seek::To(to));
            }
        }
    }

    fn shift_lyrics(&mut self, by: Option<i32>) {
        let Some(song) = self.queue.current().cloned() else {
            return;
        };
        let Some(lyrics::State::Ready { data, shift, .. }) = self.lyrics.get_mut(&song.path) else {
            return;
        };
        let to = by.map_or(0, |by| shift.saturating_add(by));
        data.shift(to.saturating_sub(*shift));
        *shift = to;
        // The path of a song on the phone holds for one connection only.
        if !song.on_phone()
            && let Err(why) = lyrics::keep_shift(&song.path, to)
        {
            return self.complain(format!("Timing of lyrics not kept: {why:#}"));
        }
        let secs = f64::from(to).abs() / 1000.0;
        self.say(match to {
            0 => "Lyrics at their own times".into(),
            ..0 => format!("Lyrics {secs} s sooner"),
            _ => format!("Lyrics {secs} s later"),
        });
    }

    fn open_place(&mut self, place: usize) {
        self.awaited_place = None;
        self.index_row = IndexRow::Place;
        self.browser.browsing.scroll.free = false;
        self.browser.go_to_place(place);
    }

    fn open_record(&mut self, record: usize) {
        self.awaited_place = None;
        self.index_row = IndexRow::Album;
        self.browser.browsing.scroll.free = false;
        if let Some(songs) = self.browser.records().get(record) {
            self.browser.go_to(songs.start);
        }
    }

    fn page(&self) -> i32 {
        let height = self.placed.area(self.focus).map_or(20, |area| area.height);
        i32::from(height / 2).max(1)
    }

    /// With no cursor the layout includes closed drawers for list navigation.
    fn lists(&self, cursor: Option<Pane>) -> Vec<(Pane, Rect)> {
        let placed = self.place(self.tab, &self.hidden, cursor);
        // From a queue that has become empty the way out is the same.
        let has_rows = |pane| pane == self.focus || self.has_rows(pane);
        let lists = placed.focusable().filter(|spot| has_rows(spot.pane));
        lists.map(|spot| (spot.pane, spot.area)).collect()
    }

    /// Whether the cursor would show in a list. The queue has no row until
    /// something is to come.
    fn has_rows(&self, list: Pane) -> bool {
        match list {
            Pane::Queue => !self.queue.coming().is_empty(),
            Pane::About => self.queue.current().is_some(),
            _ => true,
        }
    }

    fn focus_on(&mut self, to: Focus) {
        let pane = to.pane();
        match to {
            Focus::Song if self.song.is_none() => return self.turn_song(),
            Focus::Queue if !self.has_rows(pane) => return self.say("Nothing queued next"),
            Focus::Phone if self.phone.state.is_none() => return self.say("No Android phone connected"),
            Focus::Playlists if !self.browser.places().iter().any(|row| row.place.is_playlist()) => {
                return self.say("No playlists found");
            }
            _ => {}
        }
        let mut hidden = self.hidden.clone();
        hidden.remove(pane.name());
        if self.place(self.tab, &hidden, None).area(pane).is_none() {
            self.leave_song();
        }
        let tabs = std::iter::once(self.tab).chain(0..self.settings.tabs.len());
        let Some(tab) = { tabs }.find(|i| self.place(*i, &hidden, None).area(pane).is_some()) else {
            return self.say(format!("{} is unavailable in this layout", to.label()));
        };
        self.tab = tab;
        self.hidden = hidden;
        self.focus = pane;
        self.sync_phone_page();
        match to {
            Focus::Phone => self.index_row = IndexRow::Phone,
            Focus::Albums => self.index_row = IndexRow::Album,
            Focus::Places | Focus::Playlists => {
                let playlist = to == Focus::Playlists;
                let here = self.browser.open_place();
                let places = self.browser.places();
                if places.get(here).is_some_and(|row| row.place.is_playlist() == playlist) {
                    self.index_row = IndexRow::Place;
                } else if let Some(row) = places.iter().position(|row| row.place.is_playlist() == playlist) {
                    self.open_place(row);
                }
            }
            _ => {}
        }
    }

    fn move_focus(&mut self, to: PaneMove) {
        let visible = matches!(to, PaneMove::Across(_)).then_some(self.focus);
        let mut lists = self.lists(visible);
        // Keep Tab and horizontal browsing among lists. In particular, h at
        // a closed index must not jump to the playback controls above it.
        if matches!(to, PaneMove::Cycle(_) | PaneMove::To(Side::Left | Side::Right))
            && (self.focus.is_list() || self.focus == Pane::Lyrics || matches!(to, PaneMove::Cycle(_)))
        {
            lists.retain(|(pane, _)| pane.is_list() || *pane == Pane::Lyrics || *pane == self.focus);
        }
        let Some(here) = lists.iter().position(|(p, _)| *p == self.focus) else {
            return self.settle_focus();
        };
        let from = lists[here].1;
        let found = match to {
            PaneMove::Across(side) => lists
                .iter()
                .filter(|(_, area)| lies(*area, side, from))
                .min_by_key(|(_, area)| distance(*area, side, from)),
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
                there.min_by_key(|(p, r)| {
                    (
                        !p.is_list() && self.focus.is_list() && matches!(side, Side::Left | Side::Right),
                        !lies(*r, side, from),
                        r.x.abs_diff(from.x) + r.y.abs_diff(from.y),
                        r.y,
                    )
                })
            }
        };
        let found = found.map(|(pane, _)| *pane).or_else(|| match to {
            PaneMove::Across(side) => self.shut_beside(side, &lists),
            _ => None,
        });
        if let Some(pane) = found {
            self.focus = pane;
            self.sync_phone_page();
        }
    }

    /// The list on that side which the window has shut: a drawer, or the page
    /// before or after this one.
    fn shut_beside(&self, side: Side, visible: &[(Pane, Rect)]) -> Option<Pane> {
        let all = self.lists(None);
        if self.is_phone_view() {
            let pages: Vec<_> = all.into_iter().filter(|(pane, _)| pane.is_list()).collect();
            let here = pages.iter().position(|(pane, _)| *pane == self.focus)?;
            let there = match side {
                Side::Left => here.checked_sub(1)?,
                Side::Right => here + 1,
                Side::Up | Side::Down => return None,
            };
            return pages.get(there).map(|(pane, _)| *pane);
        }
        let from = all.iter().find(|(pane, _)| *pane == self.focus)?.1;
        let shut = |pane: Pane| pane.is_list() && visible.iter().all(|(other, _)| *other != pane);
        let beside = all.iter().filter(|(pane, area)| shut(*pane) && lies(*area, side, from));
        beside
            .min_by_key(|(_, area)| distance(*area, side, from))
            .map(|(pane, _)| *pane)
    }

    /// Whether the view on screen shows one page at a time. That takes a bar to
    /// change them with, so any view without one keeps all of its panes.
    pub fn is_phone_view(&self) -> bool {
        self.placed.area(Pane::Nav).is_some()
    }

    fn sync_phone_page(&mut self) {
        match self.focus {
            Pane::Index => self.phone_page = PhonePage::Places,
            Pane::Records => self.phone_page = PhonePage::Library,
            Pane::Queue => self.phone_page = PhonePage::Queue,
            _ => {}
        }
    }

    fn set_phone_page(&mut self, page: PhonePage) {
        self.help = None;
        self.menu = None;
        if self.browser.search.is_some() {
            self.end_search(false);
        }
        self.phone_page = page;
        self.focus = match page {
            PhonePage::Places => Pane::Index,
            PhonePage::Library => Pane::Records,
            PhonePage::Queue => Pane::Queue,
        };
    }

    /// Keep the cursor in a list that is on screen, and out of one that is not.
    pub fn settle_focus(&mut self) {
        let lists: Vec<Pane> = self.placed.focusable().map(|spot| spot.pane).collect();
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
                self.leave_song();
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
            None => self.complain(format!("This screen has no {name}")),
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
        // Of a sound that is left alone there is nothing to show.
        let mut extra = Vec::new();
        if !self.tuning.is_on {
            extra.push(Pane::Tuning.name());
        }
        // What the lists need depends on it, and it is known only afterwards.
        let mut is_phone = self.is_phone_view();
        let mut whole = self.arrange(tab, hidden, &extra, cursor, is_phone);
        if whole.area(Pane::Nav).is_some() != is_phone {
            is_phone = !is_phone;
            whole = self.arrange(tab, hidden, &extra, cursor, is_phone);
        }
        if cursor.is_some() && whole.area(Pane::Nav).is_some() {
            if self.song.is_some() {
                // On the phone song screen, lyrics take the cover's full center
                // slot while active instead of squeezing both panes.
                if !hidden.contains(Pane::Lyrics.name()) {
                    extra.push(Pane::Cover.name());
                }
            } else {
                let page = if self.browser.search.is_some() {
                    PhonePage::Library
                } else {
                    self.phone_page
                };
                match page {
                    PhonePage::Places => {
                        extra.extend([Pane::Records.name(), Pane::Queue.name()]);
                    }
                    PhonePage::Library => {
                        extra.extend([Pane::Index.name(), Pane::Queue.name()]);
                    }
                    PhonePage::Queue => {
                        extra.extend([Pane::Index.name(), Pane::Records.name()]);
                    }
                }
            }
            return self.arrange(tab, hidden, &extra, cursor, is_phone);
        }
        whole
    }

    fn arrange(&self, tab: usize, hidden: &Hidden, more: &[&str], cursor: Option<Pane>, is_phone: bool) -> Placed {
        let more = more.iter().filter(|pane| !hidden.contains(**pane));
        let hidden = &hidden
            .iter()
            .cloned()
            .chain(more.map(|pane| pane.to_string()))
            .collect();
        let room = Room {
            area: self.screen,
            cell: self.cell,
            hidden,
            cursor,
            is_framed: false,
            rows: &|pane, name, room, is_framed| ui::rows(self, pane, name, room, is_framed, is_phone),
            columns: &|name, is_framed| ui::columns(self, name, is_framed),
        };
        let view = match self.song {
            Some(_) if tab == self.tab => config::SONG,
            _ => &self.settings.tabs[tab],
        };
        self.settings.views.place(view, &room)
    }

    /// Open the first view that has a pane, unless this one does.
    fn show_pane(&mut self, pane: Pane) {
        if self.placed.area(pane).is_none() {
            self.leave_song();
        }
        let shows = |tab: &usize| self.place(*tab, &self.hidden, None).area(pane).is_some();
        let tabs = std::iter::once(self.tab).chain(0..self.settings.tabs.len());
        if let Some(tab) = { tabs }.find(shows) {
            self.tab = tab;
        }
        self.focus = pane;
        self.sync_phone_page();
    }

    /// Open the screen of the song that plays, or close it.
    fn turn_song(&mut self) {
        if self.song.is_some() {
            self.leave_song();
        } else if self.queue.current().is_none() {
            self.say("Nothing plays");
        } else {
            self.end_search(false);
            self.song = Some(std::mem::replace(&mut self.focus, Pane::About));
        }
    }

    /// Without a song its screen has nothing to show.
    pub fn settle_song(&mut self) {
        if self.queue.current().is_none() {
            self.leave_song();
        }
    }

    fn leave_song(&mut self) {
        if let Some(focus) = self.song.take() {
            self.focus = focus;
        }
    }

    fn locate(&mut self) {
        if let Some(song) = self.queue.current().cloned() {
            self.browser.browsing.scroll.free = false;
            self.browser.locate(&song);
            self.index_row = IndexRow::Album;
            self.show_pane(Pane::Records);
        }
    }

    // ── Input ──────────────────────────────────────────────────────────────

    fn input(&mut self, event: Event) -> Next {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => self.mouse(mouse),
            Event::Paste(text) => {
                if let Some(form) = &mut self.form {
                    form.rows[form.at].typed.put(&text);
                } else if let Some((_, typed)) = &mut self.typing {
                    typed.put(&text);
                    self.typed();
                }
                Next::Go
            }
            _ => Next::Go,
        }
    }

    fn key(&mut self, key: KeyEvent) -> Next {
        if self.blind.is_some() {
            return self.blind_key(key);
        }
        let command = self.keys().command(key).cloned();
        if self.menu.is_some() {
            self.catch_up();
            self.settle_menu();
            // The letters that seek go along its columns, while the arrows still seek.
            if let (KeyCode::Char('h' | 'l'), Some(Command::Seek(Seek::By(secs)))) = (key.code, &command)
                && let Some(menu) = &mut self.menu
            {
                menu.go_beside(*secs > 0.0);
                return Next::Go;
            }
            return self.run_in_menu(command.as_ref());
        }
        if self.form.is_some() {
            self.type_form(key);
            return Next::Go;
        }
        if self.typing.is_some() {
            return self.type_key(key);
        }
        let Some(command) = command else {
            return Next::Go;
        };
        let was_marked = !self.marked.is_empty();
        let valid = !matches!(self.action(&command), Action::Unavailable(_));
        let next = self.run(&command);
        // One key after the other adds or marks one song after the other.
        let goes_on = match command {
            Command::Add(Scope::Chosen) | Command::AddNext(Scope::Chosen) => !was_marked && self.focus != Pane::Queue,
            Command::Mark(Scope::Chosen) => true,
            _ => false,
        };
        if valid && goes_on && self.help.is_none() {
            self.step(1);
        }
        next
    }

    fn type_key(&mut self, key: KeyEvent) -> Next {
        let Some((kind, mut text)) = self.typing.take() else {
            return Next::Go;
        };
        let mut by = 0;
        match key.code {
            KeyCode::Enter => {
                return match kind {
                    Typing::Search => {
                        self.end_search(true);
                        Next::Go
                    }
                    Typing::Command => self.obey_typed(text.text()),
                };
            }
            KeyCode::Esc => {
                self.cancel_search();
                return Next::Go;
            }
            // An empty line closes, as in vi.
            KeyCode::Backspace if text.text().is_empty() => {
                self.cancel_search();
                return Next::Go;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.cancel_search();
                return Next::Go;
            }
            KeyCode::Tab if kind == Typing::Command => {
                let row = self.choices(text.text()).nth(self.choice);
                text = row.map_or(text, |row| row.line.into());
            }
            _ => {
                let moving = kind == Typing::Search
                    && (!matches!(key.code, KeyCode::Char(_)) || key.modifiers.contains(KeyModifiers::CONTROL));
                by = match self.keys().command(key).filter(|_| moving) {
                    Some(Command::Pages(pages)) => self.page() * pages,
                    Some(Command::Top) => i32::MIN,
                    Some(Command::Bottom) => i32::MAX,
                    _ => stepped(key).unwrap_or_else(|| {
                        text.key(key);
                        0
                    }),
                };
            }
        }
        if by != 0 {
            self.typing = Some((kind, text));
            self.step_typing(by);
            return Next::Go;
        }
        self.typing = Some((kind, text));
        self.typed();
        Next::Go
    }

    /// Move the cursor of the list below what is typed.
    fn step_typing(&mut self, by: i32) {
        match &self.typing {
            Some((Typing::Command, text)) => {
                let count = self.choices(text.text()).count();
                self.choice = browser::step(self.choice, by, count);
            }
            _ => self.step(by),
        }
    }

    /// The commands that go with what was typed.
    fn choices(&self, typed: &str) -> impl Iterator<Item = Choice> {
        prompt::choices(self, typed).into_iter().flat_map(|(_, rows)| rows)
    }

    /// Run what was typed if it is whole, else the row of the list that the
    /// cursor is on. One that takes a word more waits for it.
    fn obey_typed(&mut self, text: &str) -> Next {
        let row = self.choices(text).nth(self.choice);
        let typed: Result<Command, String> = text.parse();
        let command = match (typed, row) {
            (Ok(command), _) if self.choice == 0 => command,
            (_, Some(row)) if row.example.is_some() => {
                self.typing = Some((Typing::Command, row.line.into()));
                self.choice = 0;
                return Next::Go;
            }
            (_, Some(row)) => match row.line.parse() {
                Ok(command) => command,
                Err(_) => return Next::Go,
            },
            (Ok(command), None) => command,
            (Err(why), None) => {
                self.complain(why);
                return Next::Go;
            }
        };
        self.run(&command)
    }

    /// The first key that runs a command.
    pub fn key_of(&self, command: &Command) -> Option<String> {
        let bound = self.keys().bound(|bound| bound == command);
        bound.into_iter().next().map(|(key, _)| key)
    }

    /// The words a command takes, with the names that there are now.
    pub fn takes(&self, spec: &Spec) -> Vec<String> {
        match spec.name {
            // With one there is no other to go to.
            "view" if self.settings.tabs.len() == 1 => Vec::new(),
            "view" => self.settings.tabs.clone(),
            "focus" => Focus::ALL
                .into_iter()
                .filter(|to| match to {
                    Focus::Phone => self.phone.state.is_some(),
                    Focus::Playlists => self.browser.places().iter().any(|row| row.place.is_playlist()),
                    Focus::Queue => self.has_rows(Pane::Queue),
                    Focus::Song => self.queue.current().is_some(),
                    Focus::Tuning => self.tuning.is_on && self.placed.area(Pane::Tuning).is_some(),
                    _ => true,
                })
                .map(|to| to.label().to_lowercase())
                .collect(),
            "theme" => config::theme_names(),
            "headphones" => tuning::HEADPHONES
                .iter()
                .map(|s| (*s).to_string())
                .chain(["off".into()])
                .collect(),
            "playlist" | "append" => self
                .browser
                .places()
                .iter()
                .filter(|row| row.place.is_playlist())
                .map(|row| row.label.clone())
                .collect(),
            "toggle" => {
                // The views they stand in go by names of their own, which mean
                // little to anyone who has not read the settings.
                let names = Pane::ALL.iter().map(|pane| pane.name());
                let mut names: Vec<_> = names.filter(|name| self.toggled(name).is_some()).collect();
                names.sort_unstable();
                names.into_iter().map(String::from).collect()
            }
            _ => spec.takes.iter().map(|t| t.to_string()).collect(),
        }
    }

    fn typed(&mut self) {
        self.choice = 0;
        if let Some((Typing::Search, text)) = &self.typing
            && self
                .browser
                .search
                .as_ref()
                .is_none_or(|search| search.text() != text.text())
        {
            self.browser.look_for(text.text());
        }
    }

    /// Go back to the records, on the song that was found or where they were.
    fn end_search(&mut self, go: bool) {
        self.search_origin = None;
        self.typing = None;
        let search = self.browser.search.take();
        if let Some(song) = search.and_then(|search| search.hit()).filter(|_| go) {
            self.browser.browsing.scroll.free = false;
            self.browser.go_to(song);
        }
    }

    fn cancel_search(&mut self) {
        if let Some((tab, focus, song)) = self.search_origin.take() {
            self.tab = tab.min(self.settings.tabs.len() - 1);
            self.focus = focus;
            self.song = song.filter(|_| self.queue.current().is_some());
        }
        self.end_search(false);
    }

    fn tap_nav(&mut self, nav: PhoneNav) {
        match nav {
            PhoneNav::Places => {
                self.leave_song();
                self.set_phone_page(PhonePage::Places);
            }
            PhoneNav::Library => {
                self.leave_song();
                self.set_phone_page(PhonePage::Library);
            }
            PhoneNav::Queue => {
                self.leave_song();
                self.set_phone_page(PhonePage::Queue);
            }
            PhoneNav::Search => {
                if self.browser.search.is_some() {
                    self.cancel_search();
                } else {
                    self.run(&Command::Search);
                }
            }
            PhoneNav::Back => self.leave_song(),
            PhoneNav::Lyrics => {
                self.toggle_lyrics(false);
                if !self.hidden.contains(Pane::Lyrics.name()) {
                    self.focus = Pane::Lyrics;
                }
            }
            PhoneNav::Compare => {
                if self.tuning.is_on {
                    self.compare();
                } else {
                    self.tune();
                }
            }
        }
    }

    fn tap_control(&mut self, control: PhoneControl) {
        match control {
            PhoneControl::Previous => self.skip(Step::Previous),
            PhoneControl::PlayPause => self.pause(),
            PhoneControl::Next => self.skip(Step::Next),
            PhoneControl::Tune => self.tune(),
            PhoneControl::Favorite => self.favorite_subject(),
            PhoneControl::Menu => self.open_phone_menu(),
        }
    }

    fn mouse(&mut self, mouse: MouseEvent) -> Next {
        let at = Position::new(mouse.column, mouse.row);
        let hit = self.hits.iter().find(|(r, _)| r.contains(at)).copied();
        if self.blind.is_some() {
            match (mouse.kind, hit) {
                (MouseEventKind::Down(MouseButton::Left), Some((_, Hit::Blind(part)))) => self.in_blind(part),
                (MouseEventKind::ScrollDown, _) => self.scroll_blind(1),
                (MouseEventKind::ScrollUp, _) => self.scroll_blind(-1),
                _ => {}
            }
            return Next::Go;
        }
        if let Some(menu) = &mut self.menu {
            match mouse.kind {
                MouseEventKind::Down(_) => {
                    self.catch_up();
                    self.settle_menu();
                    return match hit {
                        Some((_, Hit::Item(row))) => self.choose(row),
                        _ => {
                            self.menu = None;
                            Next::Go
                        }
                    };
                }
                MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                    let count = menu.items().count();
                    let by = if mouse.kind == MouseEventKind::ScrollDown {
                        1
                    } else {
                        -1
                    };
                    menu.at = browser::step(menu.at, by, count);
                    return Next::Go;
                }
                _ => return Next::Go,
            }
        }
        if let Some(form) = &mut self.form {
            if let (MouseEventKind::Down(MouseButton::Left), Some((_, Hit::Item(row)))) = (mouse.kind, hit) {
                match row.checked_sub(form.rows.len()) {
                    None => form.at = row,
                    Some(0) => self.save_form(),
                    Some(_) => self.form = None,
                }
            }
            return Next::Go;
        }
        if matches!(self.typing, Some((Typing::Command, _))) {
            match (mouse.kind, hit) {
                (MouseEventKind::Down(MouseButton::Left), Some((_, Hit::Choice(row)))) => {
                    let typed = self.typing.take();
                    let row = typed.and_then(|(_, text)| self.choices(text.text()).nth(row));
                    self.choice = 0;
                    return row.map_or(Next::Go, |row| self.obey_typed(&row.line));
                }
                (MouseEventKind::Down(_), _) => self.typing = None,
                (MouseEventKind::ScrollDown, _) => self.step_typing(if self.settings.touch.is_on() { 1 } else { 3 }),
                (MouseEventKind::ScrollUp, _) => self.step_typing(if self.settings.touch.is_on() { -1 } else { -3 }),
                _ => {}
            }
            return Next::Go;
        }
        let touch = self.settings.touch.is_on();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Right) if self.help.is_none() => {
                // On its own screen the cover stands for the song.
                let hit = match hit {
                    Some((area, Hit::Cover)) if self.song.is_some() => Some((area, Hit::About)),
                    hit => hit,
                };
                if let Some((_, hit)) = hit.filter(|(_, hit)| hit.is_row()) {
                    if !matches!(hit, Hit::Found(_)) {
                        self.end_search(false);
                    }
                    self.go_to_row(hit);
                    self.open_menu();
                    if let Some(menu) = &mut self.menu {
                        menu.pointer = Some(at.x);
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => match hit {
                Some((area, Hit::Timeline)) => {
                    let share = f64::from(at.x - area.x) / f64::from(area.width.max(1));
                    self.seek(Seek::Share(share));
                }
                Some((_, Hit::Lyric(ms))) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                    self.lyric_row = None;
                    self.focus = Pane::Lyrics;
                    self.seek(Seek::To(f64::from(ms) / 1000.0));
                }
                Some((_, Hit::Phone)) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                    self.end_search(false);
                    self.focus = Pane::Index;
                    self.index_row = IndexRow::Phone;
                    self.toggle_phone(false);
                }
                Some((_, Hit::Tab(tab))) => self.open_view(&ViewChoice::Number(tab + 1)),
                Some((_, Hit::Nav(nav))) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => self.tap_nav(nav),
                Some((_, Hit::Control(control))) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                    self.tap_control(control)
                }
                Some((_, Hit::SongMenu(song))) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                    self.end_search(false);
                    self.go_to_row(Hit::Song(song));
                    self.open_menu();
                }
                Some((_, Hit::FoundMenu(row))) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                    self.go_to_row(Hit::Found(row));
                    self.open_menu();
                }
                Some((_, Hit::QueuedMenu(id))) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                    self.end_search(false);
                    self.go_to_row(Hit::Queued(id));
                    self.open_menu();
                }
                Some((_, Hit::Cover)) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => self.turn_song(),
                Some((_, Hit::Title)) if !matches!(mouse.kind, MouseEventKind::Drag(_)) && touch => {
                    self.turn_song();
                }
                Some((_, hit)) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                    if touch {
                        self.clicked = None;
                        match hit {
                            Hit::Place(_) | Hit::Record(_) => {
                                self.go_to_row(hit);
                                if self.is_phone_view() {
                                    self.set_phone_page(PhonePage::Library);
                                }
                            }
                            Hit::Found(row) => {
                                let is_artist = self
                                    .browser
                                    .search
                                    .as_ref()
                                    .is_some_and(|s| s.artists.get(row).is_some());
                                self.go_to_row(Hit::Found(row));
                                if is_artist {
                                    self.end_search(true);
                                } else {
                                    self.play_row();
                                }
                            }
                            Hit::Song(_) | Hit::Queued(_) => {
                                self.end_search(false);
                                self.go_to_row(hit);
                                self.play_row();
                            }
                            _ => self.go_to_row(hit),
                        }
                    } else {
                        // The first click may have moved the page. The second is
                        // meant for the row that the first one chose.
                        let before = self.clicked.replace((at, Instant::now(), hit));
                        let again = before
                            .filter(|(place, when, _)| *place == at && when.elapsed() < DOUBLE)
                            .map(|(_, _, row)| row);
                        match again {
                            Some(row) => {
                                self.clicked = None;
                                if matches!(row, Hit::Found(_)) {
                                    self.go_to_row(row);
                                    self.end_search(true);
                                } else {
                                    self.end_search(false);
                                    self.go_to_row(row);
                                    self.play_row();
                                }
                            }
                            None => self.go_to_row(hit),
                        }
                    }
                }
                _ => {}
            },
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if self.menu.is_none() => {
                let step = if touch { 1 } else { 3 };
                let by = if mouse.kind == MouseEventKind::ScrollDown {
                    step
                } else {
                    -step
                };
                if let Some(top) = self.help {
                    self.help = Some(top.saturating_add_signed(by as isize));
                    return Next::Go;
                }
                let below = self
                    .placed
                    .focusable()
                    .filter(|spot| spot.pane.is_list() || spot.pane == Pane::Lyrics)
                    .find(|spot| spot.area.contains(at))
                    .map(|spot| spot.pane);
                match below {
                    // A search has the cursor until it ends.
                    Some(pane) if self.browser.search.is_some() && pane != Pane::Records => {}
                    Some(pane) if !self.has_rows(pane) => {}
                    Some(Pane::Records) if touch && self.browser.search.is_none() => {
                        self.focus = Pane::Records;
                        self.browser.browsing.scroll.free = true;
                        self.browser.browsing.scroll.top = (self.browser.browsing.scroll.top + by).max(0);
                    }
                    Some(Pane::Index) if touch => {
                        self.focus = Pane::Index;
                        self.index_free = true;
                        self.index_scroll = (self.index_scroll + by).max(0);
                    }
                    Some(Pane::Queue) if touch => {
                        self.focus = Pane::Queue;
                        self.queue_free = true;
                        self.queue_scroll = (self.queue_scroll + by).max(0);
                    }
                    Some(pane) => {
                        self.focus = pane;
                        self.step(by);
                    }
                    None if touch => {}
                    None => self.turn_volume(Volume::By(f64::from(-by))),
                }
            }
            _ => {}
        }
        Next::Go
    }

    /// Put the cursor on a row. One outside of what a search has found ends the
    /// search, except for a place, which is searched next.
    fn go_to_row(&mut self, hit: Hit) {
        self.help = None;
        if matches!(hit, Hit::Record(_) | Hit::Song(_) | Hit::Queued(_)) {
            self.end_search(false);
        }
        self.focus = match hit {
            Hit::Found(row) => {
                if let Some(search) = &mut self.browser.search {
                    search.at = row;
                }
                return;
            }
            Hit::Place(row) => {
                self.open_place(row);
                match self.browser.search {
                    Some(_) => Pane::Records,
                    None => Pane::Index,
                }
            }
            Hit::Record(row) => {
                self.open_record(row);
                Pane::Index
            }
            Hit::Song(song) => {
                self.browser.go_to(song);
                Pane::Records
            }
            Hit::Queued(id) => {
                self.queue_at = id;
                Pane::Queue
            }
            Hit::About => Pane::About,
            Hit::Tab(_)
            | Hit::Nav(_)
            | Hit::Control(_)
            | Hit::SongMenu(_)
            | Hit::FoundMenu(_)
            | Hit::QueuedMenu(_)
            | Hit::Item(_)
            | Hit::Choice(_)
            | Hit::Cover
            | Hit::Title
            | Hit::Timeline
            | Hit::Lyric(_)
            | Hit::Phone
            | Hit::Blind(_) => {
                return;
            }
        };
        self.sync_phone_page();
    }

    /// The page of keys covers the lists, so commands for them turn the page or
    /// do nothing. True when that was all.
    fn run_in_help(&mut self, command: &Command, top: usize) -> bool {
        let line = |by: i32| Some(top.saturating_add_signed(by as isize));
        self.help = match command {
            Command::Rows(by) => line(*by),
            Command::Pages(by) => line(by * 10),
            Command::Pane(
                PaneMove::To(Side::Right) | PaneMove::Across(Side::Right | Side::Down) | PaneMove::Cycle(Step::Next),
            ) => line(10),
            Command::Pane(
                PaneMove::To(Side::Left) | PaneMove::Across(Side::Left | Side::Up) | PaneMove::Cycle(Step::Previous),
            ) => line(-10),
            Command::Top => Some(0),
            Command::Bottom => Some(usize::MAX),
            Command::Help | Command::Back => None,
            Command::Play(_)
            | Command::Add(_)
            | Command::AddNext(_)
            | Command::Remove
            | Command::Clear
            | Command::Move(_)
            | Command::Mark(_)
            | Command::Favorite
            | Command::Artist(_)
            | Command::Album(_)
            | Command::Append(_)
            | Command::PlaylistName(_)
            | Command::TrashPlaylist
            | Command::Unlist
            | Command::Collection(_)
            | Command::Show(_)
            | Command::Menu
            | Command::Undo
            | Command::Rename(_)
            | Command::Trash(_)
            | Command::Verify(_)
            | Command::Locate
            | Command::Song
            | Command::GoTo(_)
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
            | Command::Tune
            | Command::Compare
            | Command::Headphones(_)
            | Command::Turn(..)
            | Command::Blind
            | Command::Playlist(_)
            | Command::Save(_)
            | Command::Phone(_)
            | Command::PhoneFiles
            | Command::Shuffle
            | Command::Repeat
            | Command::View(_)
            | Command::Toggle(_)
            | Command::Lyrics(_)
            | Command::ShiftLyrics(_)
            | Command::Theme(_)
            | Command::Rescan
            | Command::Suspend
            | Command::Quit => return false,
        };
        true
    }

    fn run(&mut self, command: &Command) -> Next {
        let next = self.obey(command);
        // When the last song that waited begins by itself, the cursor stays, so
        // that a key pressed just then does not play something else.
        if !self.has_rows(self.focus) {
            let lists = self.lists(None);
            let records = lists.iter().find(|(pane, _)| *pane == Pane::Records);
            self.focus = records.or(lists.first()).map_or(self.focus, |(pane, _)| *pane);
        }
        next
    }

    fn obey(&mut self, command: &Command) -> Next {
        if let Some(top) = self.help
            && self.run_in_help(command, top)
        {
            return Next::Go;
        }
        if let Action::Unavailable(why) = self.action(command) {
            self.say(why);
            return Next::Go;
        }
        // What a command is about depends on the song that plays by now.
        self.catch_up();
        match command {
            Command::Rows(by) => self.step(*by),
            Command::Pages(by) => self.step(by * self.page()),
            Command::Artist(step) | Command::Album(step) => {
                self.browser.browsing.scroll.free = false;
                self.browser.jump(*step, matches!(command, Command::Artist(_)));
            }
            Command::Top => self.step(i32::MIN),
            Command::Bottom => self.step(i32::MAX),
            Command::Pane(to) => self.move_focus(*to),
            Command::GoTo(to) => self.focus_on(*to),
            Command::View(choice) => self.open_view(choice),
            Command::Toggle(name) => self.toggle(name),
            Command::Lyrics(reload) => self.toggle_lyrics(*reload),
            Command::ShiftLyrics(by) => self.shift_lyrics(*by),
            Command::Play(Scope::Chosen) => match self.context() {
                Focus::Phone => self.toggle_phone(false),
                Focus::Lyrics => self.seek_lyric(),
                Focus::Player => self.pause(),
                Focus::Tuning => self.compare(),
                _ => self.play(Scope::Chosen),
            },
            Command::Play(scope) => self.play(*scope),
            Command::Add(scope) => self.add(*scope, false),
            Command::AddNext(scope) => self.add(*scope, true),
            Command::Remove => self.remove(),
            Command::Clear => self.clear(),
            Command::Move(_) if self.editing_playlist() => self.edit_playlist(command),
            Command::Append(_) | Command::Unlist | Command::PlaylistName(_) | Command::TrashPlaylist => {
                self.edit_playlist(command)
            }
            Command::Move(by) => self.carry(if *by > 0 { Step::Next } else { Step::Previous }),
            Command::Mark(scope) => self.mark(*scope),
            Command::Show(scope) => self.show(*scope),
            Command::Menu
                if matches!(
                    self.context(),
                    Focus::Phone | Focus::Lyrics | Focus::Tuning | Focus::Player
                ) =>
            {
                return self.obey(&Command::Prompt);
            }
            Command::Menu => self.open_menu(),
            Command::Undo => self.undo(),
            Command::Rename(scope) => self.rename(*scope),
            Command::Trash(scope) => self.ask_to_trash(*scope),
            Command::Verify(all) => self.start_verify(*all),
            Command::Locate => self.locate(),
            Command::Song => self.turn_song(),
            Command::Pause => self.pause(),
            Command::Skip(step) => self.skip(*step),
            Command::Seek(seek) => self.seek(*seek),
            Command::Volume(volume) => self.turn_volume(*volume),
            Command::Mute => self.mute(),
            Command::Tune => self.tune(),
            Command::Compare => self.compare(),
            Command::Headphones(spec) => self.set_headphones(spec),
            Command::Turn(knob, to) => self.turn(*knob, *to),
            Command::Blind => self.start_blind(),
            Command::Playlist(name) => self.open_playlist_by_name(name),
            Command::Favorite => self.favorite(),
            Command::Collection(kind) => self.collection(*kind),
            Command::Save(name) => self.save_queue(name),
            Command::Phone(stop_only) => self.toggle_phone(*stop_only),
            Command::PhoneFiles => self.phone_files(),
            Command::Shuffle => {
                self.alter("shuffle".into(), None, Queue::toggle_shuffle);
                self.say(if self.queue.shuffled { "Shuffled" } else { "In order" });
            }
            Command::Repeat => self.reorder(|queue| queue.repeat = queue.repeat.cycle()),
            Command::Search => {
                self.search_origin = Some((self.tab, self.focus, self.song));
                self.show_pane(Pane::Records);
                self.browser.look_for("");
                self.typing = Some((Typing::Search, Typed::default()));
            }
            Command::Prompt => {
                self.typing = Some((Typing::Command, Typed::default()));
                self.choice = 0;
            }
            Command::Help => self.help = Some(0),
            Command::Back if self.focus == Pane::Lyrics && self.lyric_row.is_some() => self.lyric_row = None,
            Command::Back => {
                self.message = None;
                if self.marked.is_empty() {
                    self.leave_song();
                }
                self.marked.clear();
            }
            Command::Theme(name) => match self.source.load_with(Some(name)) {
                Ok(settings) => {
                    self.settings.theme = settings.theme;
                    self.source.theme = None;
                    self.chosen_theme = (name != &self.settings.theme_name).then(|| name.clone());
                }
                Err(e) => self.complain(format!("{e:#}")),
            },
            Command::Rescan if self.reading.is_empty() => {
                self.say("Reading the music folders again");
                self.scan();
                self.arts.found.retain(|path, _| !path.is_absolute());
                return Next::ReadCovers;
            }
            Command::Rescan => {}
            Command::Suspend => return Next::Suspend,
            Command::Quit => return self.leave(),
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

/// Which way a key goes in the rows that belong to a line while it is typed.
fn stepped(key: KeyEvent) -> Option<i32> {
    let is_held = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Down => Some(1),
        KeyCode::Up => Some(-1),
        KeyCode::Char('n' | 'j') if is_held => Some(1),
        KeyCode::Char('p' | 'k') if is_held => Some(-1),
        _ => None,
    }
}

fn paths<'a>(songs: impl IntoIterator<Item = &'a Arc<Song>>) -> HashSet<&'a Path> {
    songs.into_iter().map(|song| song.path.as_path()).collect()
}

/// Songs by their files. What has not been read yet knows less than what is
/// there already.
fn read(songs: &[Arc<Song>]) -> HashMap<&Path, &Arc<Song>> {
    let read = songs.iter().filter(|song| song.secs > 0.0);
    read.map(|song| (song.path.as_path(), song)).collect()
}

/// Some songs by the name that says the most about them.
fn told(songs: &[Arc<Song>]) -> String {
    let share = |same: fn(&Song, &Song) -> bool| songs.iter().all(|song| same(song, &songs[0]));
    let count = format!("{} songs", songs.len());
    match songs {
        [] => String::new(),
        [song] => song.title.clone(),
        [first, ..] if share(Song::shares_record) && !first.album.is_empty() => format!("{}, {count}", first.album),
        [first, ..] if share(|a, b| a.owner() == b.owner()) => format!("{}, {count}", first.album_artist),
        _ => count,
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

/// Prefer the nearest edge, then the pane sharing most of that edge.
fn distance(r: Rect, side: Side, from: Rect) -> (u16, std::cmp::Reverse<u16>, u32) {
    let (gap, a, b, c, d) = match side {
        Side::Left => (from.x - r.right(), r.y, r.bottom(), from.y, from.bottom()),
        Side::Right => (r.x - from.right(), r.y, r.bottom(), from.y, from.bottom()),
        Side::Up => (from.y - r.bottom(), r.x, r.right(), from.x, from.right()),
        Side::Down => (r.y - from.bottom(), r.x, r.right(), from.x, from.right()),
    };
    (
        gap,
        std::cmp::Reverse(b.min(d) - a.max(c)),
        (u32::from(a) + u32::from(b)).abs_diff(u32::from(c) + u32::from(d)),
    )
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
pub fn cache_file(folder: &Path) -> PathBuf {
    let mut name = folder.strip_prefix("/").unwrap_or(folder).as_os_str().to_owned();
    name.push(".songs");
    cache_folder().join(name)
}

pub fn cache_folder() -> PathBuf {
    config::base_dir("XDG_CACHE_HOME", ".cache").join("mutty")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::Folder;
    use crate::library::by_place;

    /// Whatever a player keeps goes by the environment, which a test can only have to
    /// itself in a process of its own. Whether this is that one.
    fn is_apart(test: &str) -> bool {
        if std::env::var_os("MUTTY_APART").is_some() {
            return true;
        }
        let home = Folder::new(&format!("mutty-{test}"));
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", &format!("app::tests::{test}"), "--nocapture"]);
        for name in ["HOME", "MUTTY_APART"] {
            command.env(name, &*home);
        }
        for name in ["CONFIG", "CACHE", "STATE", "DATA"] {
            command.env(format!("XDG_{name}_HOME"), home.join(name));
        }
        command
            .env("XDG_RUNTIME_DIR", &*home)
            .env("ANDROID_ADB_SERVER_PORT", "1");
        // Without the name of a test it runs none, and is content.
        let ran = command.output().unwrap();
        let told = String::from_utf8_lossy(&ran.stdout);
        assert!(ran.status.success() && told.contains("1 passed"), "{ran:?}");
        false
    }

    /// A player with these settings, and what its workers tell it.
    fn player(home: &Path, settings: &str) -> (App, std::sync::mpsc::Receiver<Msg>) {
        let source = Source {
            path: home.join("settings.toml"),
            theme: None,
        };
        std::fs::write(&source.path, format!("folders = [{home:?}]\n{settings}")).unwrap();
        let settings = source.load().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let engine = Engine::start(&settings.audio, tx.clone()).unwrap();
        let covers = Arc::new(Store::new(home.join("covers")));
        let app = App::new(settings, source, None, engine, covers, Arc::default(), tx);
        (app, rx)
    }

    #[test]
    fn tuned_sound_gets_no_gain_when_the_tuning_ends_as_a_song_opens() {
        use std::io::Read;
        use std::process::Command;
        if !is_apart("tuned_sound_gets_no_gain_when_the_tuning_ends_as_a_song_opens") {
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        std::env::set_current_dir(&home).unwrap();
        // Raw, and raised by its tags, it goes up to 0.8. Tuned it is louder already.
        let file = home.join("song.flac");
        let wave = "aevalsrc=0.1*sin(2*PI*75*t)+0.1*sin(2*PI*1000*t):s=48000:d=240:c=stereo";
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", wave])
            .args(["-metadata", "REPLAYGAIN_TRACK_GAIN=12 dB"])
            .args(["-metadata", "REPLAYGAIN_TRACK_PEAK=0.2"])
            .arg(&file)
            .status();
        assert!(made.unwrap().success());
        // The output waits for whoever reads the pipe, so there is sound in mpv that
        // has not been played.
        assert!(Command::new("mkfifo").arg("audiodump.wav").status().unwrap().success());
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = heard.clone();
        std::thread::spawn(move || {
            while let Ok(mut pipe) = std::fs::File::open("audiodump.wav") {
                let mut block = [0; 3840];
                while pipe.read_exact(&mut block).is_ok() {
                    let samples = block.as_chunks::<4>().0.iter().map(|v| f32::from_le_bytes(*v).abs());
                    // As numbers the letters of a header are far larger than any sound.
                    let peak = samples.filter(|v| *v < 100.0).fold(0f32, f32::max);
                    kept.lock().unwrap().push(peak);
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        let last = |count: usize| {
            let heard = heard.lock().unwrap();
            let last = &heard[heard.len().saturating_sub(count)..];
            last.iter().copied().fold(0f32, f32::max)
        };
        let (mut app, rx) = player(
            &home,
            "[tuning]\non = true\n[audio]\noutput = \"pcm\"\nvolume = 100\nreplaygain = \"track\"",
        );
        let song = Arc::new(crate::library::read_alone(&file));
        let go_on = |app: &mut App, what: &str, until: &dyn Fn(&App) -> bool| {
            let start = Instant::now();
            while !until(app) {
                assert!(start.elapsed() < Duration::from_secs(30), "{what}: {}", last(10));
                app.tend_tuning();
                while let Ok(msg) = rx.recv_timeout(Duration::from_millis(5)) {
                    app.update(msg);
                }
            }
        };
        app.play_songs(vec![song.clone()], 0);
        go_on(&mut app, "tuned", &|app| app.recipe().is_some() && last(10) > 0.3);
        app.play_songs(vec![song], 0);
        let start = Instant::now();
        // A second and a half into it mpv has all ready that it ever has.
        while app.engine.entry() != app.playback.entry || app.engine.position().is_none_or(|at| at < 1.5) {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(1));
        }
        // It sounds, and nobody here knows yet.
        assert!(app.playback.phase == Phase::Asked && last(10) > 0.3);
        app.set_tuning(false);
        go_on(&mut app, "the gain of its tags", &|_| last(10) > 0.72);
        let most = last(usize::MAX);
        assert!(most < 0.95, "{most}");
    }

    #[test]
    fn the_next_song_may_begin_while_the_queue_is_changed() {
        if !is_apart("the_next_song_may_begin_while_the_queue_is_changed") {
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let songs = [0.2, 60.0].map(|secs| {
            let file = home.join(format!("{secs}.wav"));
            std::fs::write(&file, engine::tests::wave(secs)).unwrap();
            Arc::new(crate::library::read_alone(&file))
        });
        let (mut app, _rx) = player(&home, "[audio]\noutput = \"null\"");
        let changes: [fn(&mut App); 3] = [
            |app| app.add(Scope::Chosen, true),
            App::remove,
            |app| app.carry(Step::Previous),
        ];
        for change in changes {
            app.play_songs(songs.to_vec(), 0);
            app.focus = Pane::Queue;
            let first = app.playback.entry;
            // mpv goes on, and nothing of that has been heard here.
            let start = Instant::now();
            // Asked once at a time: between two answers the first song can open.
            while app.engine.entry().is_none_or(|entry| Some(entry) == first) {
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!((app.queue.at(), app.coming_at().is_some()), (Some(0), true));
            change(&mut app);
            assert_eq!((app.queue.at(), app.queue.len()), (Some(1), 2));
        }
    }

    #[test]
    fn an_output_that_does_not_work_keeps_the_song_that_was_asked_for() {
        if !is_apart("an_output_that_does_not_work_keeps_the_song_that_was_asked_for") {
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let songs = ["a", "b"].map(|name| {
            let file = home.join(name).with_extension("wav");
            std::fs::write(&file, engine::tests::wave(60.0)).unwrap();
            Arc::new(crate::library::read_alone(&file))
        });
        let (mut app, rx) = player(&home, "[audio]\noutput = \"nonsense\"");
        app.play_songs(songs.to_vec(), 0);
        // mpv tries the second one too before anything of that is heard here.
        let (mut news, mut count) = (Vec::new(), 0);
        while count < 2 {
            let msg = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            count += usize::from(matches!(msg, Msg::Engine(EngineEvent::NoSound(_))));
            news.push(msg);
        }
        app.settle();
        app.follow();
        for msg in news {
            app.update(msg);
        }
        assert_eq!((app.queue.at(), app.playback.is_playing()), (Some(0), false));
        assert!(app.message.unwrap().text.contains("does not work"));
    }

    #[test]
    fn a_song_can_be_edited_again_before_its_folder_is_read() {
        use crate::files::{Fact, To};
        if !is_apart("a_song_can_be_edited_again_before_its_folder_is_read") {
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let file = home.join("song.opus");
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=d=1",
                "-metadata",
                "title=Run",
            ])
            .arg(&file)
            .status();
        assert!(made.unwrap().success());
        let (mut app, rx) = player(&home, "[audio]\noutput = \"null\"");
        let size = |app: &App| app.folders[&home][0].size;
        app.folders
            .insert(home.clone(), vec![crate::library::read_alone(&file).into()]);
        for title in ["A longer title", "One that is longer still"] {
            let (song, before) = (app.folders[&home][0].clone(), size(&app));
            let told = vec![(Fact::Title, To::Be(title.into()))];
            app.change(vec![Change::Tell(song, told)], Then::Keep("Told".into()));
            while app.at_work.is_some() {
                // The news of the scan are held back, as by another folder that comes first.
                if let Msg::Filed(news) = rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                    app.filed(news);
                }
            }
            assert_eq!(app.message.as_ref().unwrap().text, "Told");
            assert!(size(&app) != before && size(&app) == file.metadata().unwrap().len());
        }
    }

    #[test]
    fn what_has_not_been_read_tells_nothing() {
        let song = |name: &str, secs| {
            let song = by_place(Path::new(name), Path::new("/"));
            Arc::new(Song { secs, ..song })
        };
        let songs = [song("/a", 0.0), song("/b", 9.0)];
        assert_eq!(Vec::from_iter(read(&songs).into_keys()), [Path::new("/b")]);
    }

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
