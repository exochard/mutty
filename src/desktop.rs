//! Media keys, the desktop's panel and other programs: they ask over D-Bus,
//! where a player is found by the name MPRIS gives it, and are told what plays.

use std::collections::HashMap;
use std::fmt::Write;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use zbus::blocking::{Connection, connection};
use zbus::fdo::{self, RequestNameFlags};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, Value};

use crate::command::Step;
use crate::config;
use crate::cover;
use crate::library::Song;
use crate::queue::Repeat;

const NAME: &str = "org.mpris.MediaPlayer2.mutty";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// What the paths of songs begin with, before their entry in the queue.
const ENTRY: &str = "/mutty/entry/";
/// Seconds by which a song may be elsewhere than its clock says.
const DRIFT: f64 = 1.0;

/// What is asked for from there.
#[derive(Clone, Copy, Debug)]
pub enum Wish {
    Play,
    Pause,
    PlayPause,
    Stop,
    Skip(Step),
    /// So many seconds on, which may be into the next song.
    SeekBy(f64),
    /// To a second of the song with this entry in the queue.
    SeekTo(u32, f64),
    /// From 0 to 1.
    Volume(f64),
    Shuffle(bool),
    Repeat(Repeat),
    Quit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    #[default]
    Stopped,
}

/// What is told there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The song with its entry in the queue.
    pub song: Option<(u32, Arc<Song>)>,
    pub length: f64,
    pub status: Status,
    /// Whether there is something to play, and a song on either side.
    pub can_play: bool,
    pub has_next: bool,
    pub has_previous: bool,
    pub volume: f64,
    pub is_shuffled: bool,
    pub repeat: Repeat,
    /// Songs of its record, to tell the cover by.
    pub cover: Option<Vec<PathBuf>>,
}

/// Where a song was at some moment, and whether it has gone on since.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub secs: f64,
    pub at: Instant,
    pub runs: bool,
}

impl Clock {
    fn now(&self) -> f64 {
        self.secs
            + if self.runs {
                self.at.elapsed().as_secs_f64()
            } else {
                0.0
            }
    }
}

enum News {
    Now(Facts, Clock),
    /// The picture that these songs have, if they have one.
    Cover(Vec<PathBuf>, Option<Vec<u8>>),
    /// A disk is back, and there may be a cover where there was none.
    Again,
    End,
}

/// The way there. A thread keeps the connection, since the bus may take its time.
pub struct Desktop {
    told: Option<(Facts, Clock)>,
    news: Sender<News>,
    /// Where the cover of the song that plays lies, for as long as this lives.
    covers: PathBuf,
}

impl Desktop {
    pub fn start<T: From<Wish> + Send + 'static>(wishes: Sender<T>) -> io::Result<Desktop> {
        let (news, told) = channel();
        // In memory where the system has a place for that.
        let covers = config::base_dir("XDG_RUNTIME_DIR", ".cache").join(format!("mutty-{}", std::process::id()));
        // Where this fails there are no covers. One that is found too late finds
        // no folder, and so leaves nothing behind.
        let _ = fs::create_dir_all(&covers);
        let covers_there = Covers {
            folder: covers.clone(),
            count: 0,
            is_seeking: false,
            news: news.clone(),
        };
        let serve = move || {
            // Once the main loop has ended there is nothing left to ask for.
            let ask = move |wish: Wish| drop(wishes.send(wish.into()));
            // Without a bus, as on a machine far away, there is nobody to talk to.
            let _ = serve(&told, covers_there, Box::new(ask));
        };
        std::thread::Builder::new().name("desktop".into()).spawn(serve)?;
        Ok(Desktop {
            told: None,
            news,
            covers,
        })
    }

    /// Tell what is new since the last time, if anything is.
    pub fn tell(&mut self, facts: Facts, clock: Clock) {
        let is_known = self.told.as_ref().is_some_and(|(told, before)| {
            *told == facts && before.runs == clock.runs && (before.now() - clock.now()).abs() < DRIFT
        });
        if !is_known {
            // Without a thread at the other end nobody wants to know.
            let _ = self.news.send(News::Now(facts.clone(), clock));
            self.told = Some((facts, clock));
        }
    }

    pub fn look_again(&self) {
        // As above.
        let _ = self.news.send(News::Again);
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // It may have ended before, or never had a cover to keep.
        let _ = self.news.send(News::End);
        let _ = fs::remove_dir_all(&self.covers);
    }
}

type Ask = Box<dyn Fn(Wish) + Send + Sync>;

/// What the bus reads while the player goes on.
struct Shared {
    facts: Facts,
    clock: Clock,
    /// The songs whose cover was looked for, and the address of what was found.
    cover: Option<(Vec<PathBuf>, Option<String>)>,
}

impl Shared {
    fn metadata(&self) -> HashMap<&'static str, Value<'static>> {
        let Some((entry, song)) = &self.facts.song else {
            return HashMap::new();
        };
        let mut data = HashMap::from([
            ("mpris:trackid", Value::from(track(Some(*entry)))),
            ("mpris:length", micros(self.facts.length).into()),
            ("xesam:title", song.title.clone().into()),
            ("xesam:url", address(&song.path).into()),
        ]);
        let mut put = |name, text: &str| {
            if !text.is_empty() {
                data.insert(name, text.to_string().into());
            }
        };
        put("xesam:album", &song.album);
        if let Some((of, Some(cover))) = &self.cover
            && self.facts.cover.as_ref() == Some(of)
        {
            put("mpris:artUrl", cover);
        }
        for (name, text) in [
            ("xesam:artist", &song.artist),
            ("xesam:albumArtist", &song.album_artist),
        ] {
            if !text.is_empty() {
                data.insert(name, vec![text.clone()].into());
            }
        }
        if song.no > 0 {
            data.insert("xesam:trackNumber", i32::from(song.no).into());
        }
        data
    }

    fn status(&self) -> &'static str {
        match self.facts.status {
            Status::Playing => "Playing",
            Status::Paused => "Paused",
            Status::Stopped => "Stopped",
        }
    }

    fn repeat(&self) -> &'static str {
        match self.facts.repeat {
            Repeat::Off => "None",
            Repeat::All => "Playlist",
            Repeat::One => "Track",
        }
    }

    /// The songs whose cover has yet to be looked for.
    fn missing(&self) -> Option<Vec<PathBuf>> {
        let found = self.cover.as_ref().map(|(songs, _)| songs);
        self.facts.cover.clone().filter(|songs| Some(songs) != found)
    }

    fn can_seek(&self) -> bool {
        self.facts.status != Status::Stopped && self.facts.length > 0.0
    }

    /// All that changes, but for the position, which nobody is told of.
    fn all(&self) -> [(&'static str, Value<'static>); 10] {
        let facts = &self.facts;
        [
            ("PlaybackStatus", self.status().into()),
            ("Metadata", self.metadata().into()),
            ("LoopStatus", self.repeat().into()),
            ("Shuffle", facts.is_shuffled.into()),
            ("Volume", facts.volume.into()),
            ("CanGoNext", facts.has_next.into()),
            ("CanGoPrevious", facts.has_previous.into()),
            ("CanPlay", facts.can_play.into()),
            ("CanPause", facts.can_play.into()),
            ("CanSeek", self.can_seek().into()),
        ]
    }
}

fn micros(secs: f64) -> i64 {
    (secs * 1e6) as i64
}

fn track(entry: Option<u32>) -> ObjectPath<'static> {
    let path = entry.map_or("/org/mpris/MediaPlayer2/TrackList/NoTrack".into(), |entry| {
        format!("{ENTRY}{entry}")
    });
    ObjectPath::try_from(path).expect("letters and numbers between slashes")
}

/// A file as an address, with everything written out that means something there.
fn address(file: &Path) -> String {
    let mut address = String::from("file://");
    for byte in file.as_os_str().as_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                address.push(char::from(*byte))
            }
            _ => drop(write!(address, "%{byte:02X}")),
        }
    }
    address
}

fn serve(news: &Receiver<News>, mut covers: Covers, ask: Ask) -> zbus::Result<()> {
    let Ok(News::Now(facts, clock)) = news.recv() else {
        return Ok(());
    };
    let shared = Arc::new(Mutex::new(Shared {
        facts,
        clock,
        cover: None,
    }));
    let ask = Arc::new(ask);
    let player = Player {
        shared: shared.clone(),
        ask: ask.clone(),
    };
    let bus = connection::Builder::session()?
        .serve_at(PATH, Root { ask })?
        .serve_at(PATH, player)?
        .build()?;
    let alone = RequestNameFlags::DoNotQueue.into();
    if bus.request_name_with_flags(NAME, alone).is_err() {
        // Another one is there already.
        bus.request_name_with_flags(format!("{NAME}.instance{}", std::process::id()), alone)?;
    }
    let shared = || shared.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let wanted = shared().missing();
        covers.seek(wanted);
        let news = news.recv();
        // Nobody is kept waiting for what is told meanwhile.
        let before = shared().all();
        let mut sought = None;
        match news {
            Ok(News::Now(facts, clock)) => {
                let mut shared = shared();
                let is_same = shared.facts.song == facts.song;
                let is_elsewhere = (shared.clock.now() - clock.now()).abs() >= DRIFT;
                sought = (is_same && is_elsewhere).then_some(clock.now());
                (shared.facts, shared.clock) = (facts, clock);
            }
            Ok(News::Cover(songs, picture)) => {
                covers.is_seeking = false;
                // Another song may be on by now.
                if shared().facts.cover.as_ref() == Some(&songs) {
                    let address = picture.and_then(|picture| covers.keep(&picture));
                    shared().cover = Some((songs, address));
                }
            }
            Ok(News::Again) => {
                let mut shared = shared();
                shared.cover.take_if(|(_, address)| address.is_none());
            }
            Ok(News::End) | Err(_) => return Ok(()),
        }
        let now = shared().all();
        changed(&bus, before, now)?;
        if let Some(secs) = sought {
            bus.emit_signal(None::<&str>, PATH, PLAYER, "Seeked", &micros(secs))?;
        }
    }
}

type All = [(&'static str, Value<'static>); 10];

/// Tell what is no longer as it was.
fn changed(bus: &Connection, before: All, now: All) -> zbus::Result<()> {
    let changes: HashMap<&str, Value> = now
        .into_iter()
        .zip(before)
        .filter(|(now, before)| now != before)
        .map(|(now, _)| now)
        .collect();
    if changes.is_empty() {
        return Ok(());
    }
    let gone: [&str; 0] = [];
    bus.emit_signal(
        None::<&str>,
        PATH,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        &(PLAYER, changes, gone.as_slice()),
    )
}

/// Covers as files, since others are told where one is and not what it shows.
struct Covers {
    folder: PathBuf,
    count: usize,
    is_seeking: bool,
    news: Sender<News>,
}

impl Covers {
    /// Look for the cover of a record, one at a time. It has a thread of its own,
    /// for a disk that is away can take minutes to say so.
    fn seek(&mut self, songs: Option<Vec<PathBuf>>) {
        let Some(songs) = songs.filter(|_| !self.is_seeking) else {
            return;
        };
        self.is_seeking = true;
        let news = self.news.clone();
        let look = move || {
            let picture = cover::of_record(&songs);
            // At the end of the program nobody waits for it any more.
            let _ = news.send(News::Cover(songs, picture));
        };
        // Without a thread for it there is no cover, and all else goes on.
        let _ = std::thread::Builder::new().name("panel-cover".into()).spawn(look);
    }

    /// Each under a new name, or what has shown the last one would not look again.
    fn keep(&mut self, picture: &[u8]) -> Option<String> {
        let last = self.folder.join(self.count.to_string());
        self.count += 1;
        let file = self.folder.join(self.count.to_string());
        fs::write(&file, picture).ok()?;
        // There is none before the first.
        let _ = fs::remove_file(last);
        Some(address(&file))
    }
}

struct Root {
    ask: Arc<Ask>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2", introspection_docs = false)]
impl Root {
    fn raise(&self) {}

    fn quit(&self) {
        (self.ask)(Wish::Quit);
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> &str {
        "mutty"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player {
    shared: Arc<Mutex<Shared>>,
    ask: Arc<Ask>,
}

impl Player {
    fn now(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wish(&self, wish: Wish) {
        (self.ask)(wish);
    }
}

// In the order they come, so that a seek after a skip is for the next song. What
// can be set is taken over at once, because the bus tells of it right away.
#[zbus::interface(name = "org.mpris.MediaPlayer2.Player", introspection_docs = false, spawn = false)]
impl Player {
    fn next(&self) {
        self.wish(Wish::Skip(Step::Next));
    }

    fn previous(&self) {
        self.wish(Wish::Skip(Step::Previous));
    }

    fn pause(&self) {
        self.wish(Wish::Pause);
    }

    fn play_pause(&self) {
        self.wish(Wish::PlayPause);
    }

    fn stop(&self) {
        self.wish(Wish::Stop);
    }

    fn play(&self) {
        self.wish(Wish::Play);
    }

    fn seek(&self, offset: i64) {
        self.wish(Wish::SeekBy(offset as f64 / 1e6));
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        // One that is no longer on is not sought.
        let entry = track_id.strip_prefix(ENTRY).and_then(|entry| entry.parse().ok());
        if let Some(entry) = entry {
            self.wish(Wish::SeekTo(entry, position as f64 / 1e6));
        }
    }

    fn open_uri(&self, _uri: &str) -> fdo::Result<()> {
        Err(fdo::Error::NotSupported("mutty plays what is in its folders".into()))
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &'static str {
        self.now().status()
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<&'static str, Value<'static>> {
        self.now().metadata()
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        let now = self.now();
        let secs = now.clock.now();
        let is_known = now.facts.length > 0.0;
        micros(if is_known { secs.min(now.facts.length) } else { secs })
    }

    #[zbus(property)]
    fn loop_status(&self) -> &'static str {
        self.now().repeat()
    }

    #[zbus(property)]
    fn set_loop_status(&self, status: &str) -> fdo::Result<()> {
        let repeat = match status {
            "None" => Repeat::Off,
            "Playlist" => Repeat::All,
            "Track" => Repeat::One,
            _ => return Err(fdo::Error::InvalidArgs("None, Track or Playlist".into())),
        };
        self.now().facts.repeat = repeat;
        self.wish(Wish::Repeat(repeat));
        Ok(())
    }

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.now().facts.is_shuffled
    }

    #[zbus(property)]
    fn set_shuffle(&self, on: bool) {
        self.now().facts.is_shuffled = on;
        self.wish(Wish::Shuffle(on));
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.now().facts.volume
    }

    #[zbus(property)]
    fn set_volume(&self, volume: f64) {
        if volume.is_nan() {
            return;
        }
        let volume = volume.clamp(0.0, 1.0);
        self.now().facts.volume = volume;
        self.wish(Wish::Volume(volume));
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn rate(&self) -> f64 {
        1.0
    }

    /// There is one speed, and none at all is a pause.
    #[zbus(property)]
    fn set_rate(&self, rate: f64) {
        if rate == 0.0 {
            self.wish(Wish::Pause);
        }
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.now().facts.has_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.now().facts.has_previous
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.now().facts.can_play
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.now().facts.can_play
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.now().can_seek()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_is_written_out_as_an_address() {
        let file = Path::new("/music/AC DC/50% \u{fc}.mp3");
        assert_eq!(address(file), "file:///music/AC%20DC/50%25%20%C3%BC.mp3");
    }
}
