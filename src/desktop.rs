//! Media keys, the desktop's panel, local socket control, and Termux wakelocks.
//! On Linux desktops this speaks MPRIS over D-Bus; on Android/Termux it serves
//! the local control socket and manages Termux wakelocks without D-Bus.

#[cfg(not(target_os = "android"))]
use std::collections::HashMap;
use std::io;
#[cfg(not(target_os = "android"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
#[cfg(not(target_os = "android"))]
use std::sync::mpsc::{Receiver, channel};
#[cfg(not(target_os = "android"))]
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

#[cfg(not(target_os = "android"))]
use zbus::blocking::{Connection, connection};
#[cfg(not(target_os = "android"))]
use zbus::fdo::{self, RequestNameFlags};
#[cfg(not(target_os = "android"))]
use zbus::object_server::SignalEmitter;
#[cfg(not(target_os = "android"))]
use zbus::zvariant::{ObjectPath, Value};

use crate::command::Step;
use crate::control;
use crate::library::Song;
use crate::phone::PhoneTrack;
use crate::queue::Repeat;
#[cfg(not(target_os = "android"))]
use crate::text::quoted;

#[cfg(not(target_os = "android"))]
const NAME: &str = "org.mpris.MediaPlayer2.mutty";
#[cfg(not(target_os = "android"))]
const PATH: &str = "/org/mpris/MediaPlayer2";
#[cfg(not(target_os = "android"))]
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// What the paths of songs begin with, before their entry in the queue.
#[cfg(not(target_os = "android"))]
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
    /// So many percent up or down.
    VolumeBy(f64),
    Shuffle(bool),
    ToggleShuffle,
    Repeat(Repeat),
    Tune,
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
    pub phone: Option<PhoneTrack>,
    pub length: f64,
    pub status: Status,
    /// Whether there is something to play, and a song on either side.
    pub can_play: bool,
    pub has_next: bool,
    pub has_previous: bool,
    pub volume: f64,
    pub is_shuffled: bool,
    pub repeat: Repeat,
    /// Where its cover lies.
    pub cover: Option<PathBuf>,
}

/// Where a song was at some moment, and whether it has gone on since.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub secs: f64,
    pub at: Instant,
    pub runs: bool,
}

impl Clock {
    pub fn stopped() -> Self {
        Clock {
            secs: 0.0,
            at: Instant::now(),
            runs: false,
        }
    }

    pub fn now(&self) -> f64 {
        self.secs
            + if self.runs {
                self.at.elapsed().as_secs_f64()
            } else {
                0.0
            }
    }
}

#[cfg(not(target_os = "android"))]
enum News {
    Now(Facts, Clock),
    End,
}

/// The way there. A thread keeps the connection, since the bus may take its time.
pub struct Desktop {
    told: Option<(Facts, Clock)>,
    #[cfg(not(target_os = "android"))]
    news: Sender<News>,
    control: Option<control::Server>,
    #[cfg(target_os = "android")]
    wake: WakeLock,
}

impl Desktop {
    pub fn start<T: From<Wish> + Send + 'static>(wishes: Sender<T>) -> io::Result<Desktop> {
        #[cfg(not(target_os = "android"))]
        let (news, told) = channel();
        let ask: Arc<dyn Fn(Wish) + Send + Sync> = Arc::new(move |wish: Wish| {
            // Once the main loop has ended there is nothing left to ask for.
            drop(wishes.send(wish.into()));
        });
        let control = control::Server::start(ask.clone());
        #[cfg(not(target_os = "android"))]
        {
            let serve = move || {
                // Without a bus, as on a machine far away, there is nobody to talk to.
                let _ = mpris::serve(&told, ask);
            };
            std::thread::Builder::new().name("desktop".into()).spawn(serve)?;
        }
        Ok(Desktop {
            told: None,
            #[cfg(not(target_os = "android"))]
            news,
            control,
            #[cfg(target_os = "android")]
            wake: WakeLock::start()?,
        })
    }

    /// Tell what is new since the last time, if anything is.
    pub fn tell(&mut self, facts: Facts, clock: Clock) {
        let is_known = self.told.as_ref().is_some_and(|(told, before)| {
            *told == facts && before.runs == clock.runs && (before.now() - clock.now()).abs() < DRIFT
        });
        if !is_known {
            if let Some(control) = &self.control {
                control.update(facts.clone(), clock);
            }
            #[cfg(target_os = "android")]
            self.wake.hold(facts.status == Status::Playing);
            #[cfg(not(target_os = "android"))]
            {
                // Without a thread at the other end nobody wants to know.
                let _ = self.news.send(News::Now(facts.clone(), clock));
            }
            self.told = Some((facts, clock));
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        #[cfg(not(target_os = "android"))]
        {
            // It may have ended before.
            let _ = self.news.send(News::End);
        }
    }
}

/// Keeps the phone awake while something plays. The programs for it take their
/// time, so a thread runs them, one after the other.
#[cfg(target_os = "android")]
struct WakeLock {
    is_held: bool,
    wanted: Option<Sender<bool>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "android")]
impl WakeLock {
    fn start() -> io::Result<Self> {
        let (wanted, told) = std::sync::mpsc::channel();
        let run = move || {
            for is_wanted in told {
                let program = if is_wanted {
                    "termux-wake-lock"
                } else {
                    "termux-wake-unlock"
                };
                // Without Termux's tools the music plays while the screen is on.
                let _ = std::process::Command::new(program)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        };
        let worker = std::thread::Builder::new().name("wake".into()).spawn(run)?;
        Ok(WakeLock {
            is_held: false,
            wanted: Some(wanted),
            worker: Some(worker),
        })
    }

    fn hold(&mut self, is_wanted: bool) {
        if std::mem::replace(&mut self.is_held, is_wanted) != is_wanted
            && let Some(wanted) = &self.wanted
        {
            // The thread lives as long as this does.
            let _ = wanted.send(is_wanted);
        }
    }
}

#[cfg(target_os = "android")]
impl Drop for WakeLock {
    fn drop(&mut self) {
        self.hold(false);
        self.wanted.take();
        if let Some(worker) = self.worker.take() {
            // The phone must not stay awake after mutty.
            crate::sync::wait_for(worker);
        }
    }
}

#[cfg(not(target_os = "android"))]
mod mpris {
    use super::*;

    type Ask = Arc<dyn Fn(Wish) + Send + Sync>;

    pub(super) fn serve(news: &Receiver<News>, ask: Ask) -> zbus::Result<()> {
        let Ok(News::Now(facts, clock)) = news.recv() else {
            return Ok(());
        };
        let shared = Arc::new(Mutex::new(Shared { facts, clock }));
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
            let Ok(News::Now(facts, clock)) = news.recv() else {
                return Ok(());
            };
            // Nobody is kept waiting while the others are told.
            let (before, now, sought) = {
                let mut shared = shared();
                let before = shared.all();
                let is_same = facts.phone.is_none() && shared.facts.phone.is_none() && shared.facts.song == facts.song;
                let is_elsewhere = (shared.clock.now() - clock.now()).abs() >= DRIFT;
                let sought = (is_same && is_elsewhere).then_some(clock.now());
                *shared = Shared { facts, clock };
                (before, shared.all(), sought)
            };
            changed(&bus, before, now)?;
            if let Some(secs) = sought {
                bus.emit_signal(None::<&str>, PATH, PLAYER, "Seeked", &micros(secs))?;
            }
        }
    }

    /// What the bus reads while the player goes on.
    pub(super) struct Shared {
        pub(super) facts: Facts,
        pub(super) clock: Clock,
    }

    impl Shared {
        fn metadata(&self) -> HashMap<&'static str, Value<'static>> {
            if let Some(phone) = &self.facts.phone {
                let mut data = HashMap::from([
                    (
                        "mpris:trackid",
                        Value::from(ObjectPath::from_static_str_unchecked("/mutty/phone")),
                    ),
                    ("mpris:length", micros(phone.duration_secs).into()),
                    ("xesam:title", phone.title.clone().into()),
                    ("xesam:album", phone.album.clone().into()),
                ]);
                if !phone.artist.is_empty() {
                    data.insert("xesam:artist", vec![phone.artist.clone()].into());
                }
                return data;
            }
            let Some((entry, song)) = &self.facts.song else {
                return HashMap::new();
            };
            let mut data = HashMap::from([
                ("mpris:trackid", Value::from(track(Some(*entry)))),
                ("mpris:length", micros(self.facts.length).into()),
                ("xesam:title", song.title.clone().into()),
                (
                    "xesam:url",
                    if song.on_phone() {
                        song.path.to_string_lossy().into_owned()
                    } else {
                        address(&song.path)
                    }
                    .into(),
                ),
            ]);
            let mut put = |name, text: &str| {
                if !text.is_empty() {
                    data.insert(name, text.to_string().into());
                }
            };
            put("xesam:album", &song.album);
            if let Some(cover) = &self.facts.cover {
                put("mpris:artUrl", &address(cover));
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

        fn can_seek(&self) -> bool {
            self.facts.phone.is_none() && self.facts.status != Status::Stopped && self.facts.length > 0.0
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

    fn address(file: &Path) -> String {
        format!("file://{}", quoted(file))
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

    struct Root {
        ask: Ask,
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
        ask: Ask,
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
        fn phone_metadata_uses_the_stream_uri_and_omits_unknown_artists() {
            let uri = "mutty-phone://7/42";
            let mut shared = Shared {
                facts: Facts {
                    song: Some((1, Arc::new(crate::library::by_place(Path::new(uri), Path::new("/"))))),
                    ..Facts::default()
                },
                clock: Clock {
                    secs: 0.0,
                    at: Instant::now(),
                    runs: false,
                },
            };
            assert_eq!(shared.metadata()["xesam:url"], Value::from(uri));
            shared.facts.phone = Some(PhoneTrack::default());
            assert!(!shared.metadata().contains_key("xesam:artist"));
            shared.facts.phone.as_mut().unwrap().artist = "Band".into();
            assert_eq!(shared.metadata()["xesam:artist"], Value::from(vec!["Band".to_owned()]));
        }

        #[test]
        fn a_file_name_is_written_out_as_an_address() {
            let file = Path::new("/music/AC DC/50% \u{fc}.mp3");
            assert_eq!(address(file), "file:///music/AC%20DC/50%25%20%C3%BC.mp3");
        }
    }
}
