//! Wired Android phone support: passive USB/ADB detection, live audio capture,
//! current track metadata, remote media controls and read-only music files.

pub mod adb;
pub mod copy;
pub mod live;
mod songs;

use std::net::SocketAddr;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Result, bail};

use crate::mpv::EntryId;
use adb::{AdbDevice, DeviceState};
pub use live::{AudioSource, LiveLevels, LiveSession, MediaKey, PhoneTrack};

/// A disconnected device can still have a blocked ADB transport. Only the
/// current connection should hold up exit while its helper is removed.
#[derive(Clone, Default)]
struct Cleanup(Arc<Mutex<Vec<JoinHandle<()>>>>);

impl Cleanup {
    fn track(&self, worker: JoinHandle<()>) {
        let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|t| !t.is_finished());
        pending.push(worker);
    }

    fn finish(&self) {
        // A cancelled start can drop a session and enqueue its cleanup.
        loop {
            let workers = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
            if workers.is_empty() {
                break;
            }
            for worker in workers {
                // A worker that panicked has already reported through the panic hook.
                let _ = worker.join();
            }
        }
    }
}

/// Status of the wired Android phone, if one is attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneState {
    Ready { serial: String, model: String },
    Unauthorized { serial: String },
    Offline { serial: String },
    AdbUnavailable,
}

impl PhoneState {
    pub fn label(&self) -> &str {
        match self {
            PhoneState::Ready { model, .. } => model,
            PhoneState::Unauthorized { .. } | PhoneState::Offline { .. } | PhoneState::AdbUnavailable => {
                "Android phone"
            }
        }
    }

    pub fn badge(&self, is_live: bool) -> &'static str {
        match self {
            PhoneState::Ready { .. } if is_live => "live",
            PhoneState::Ready { .. } => "ready",
            PhoneState::Unauthorized { .. } => "allow on phone",
            PhoneState::Offline { .. } => "offline",
            PhoneState::AdbUnavailable => "start adb",
        }
    }

    pub fn serial(&self) -> Option<&str> {
        match self {
            PhoneState::Ready { serial, .. } => Some(serial),
            _ => None,
        }
    }
}

/// Messages sent from phone background workers back to `App`.
pub enum PhoneEvent {
    State(Option<PhoneState>),
    Songs(Arc<AtomicBool>, Result<songs::Catalog, String>),
    File(Arc<AtomicBool>, PathBuf, Result<crate::art::Art, String>),
    Track(Arc<AtomicBool>, PhoneTrack),
    LiveReady {
        stop: Arc<AtomicBool>,
        session: Box<LiveSession>,
        fd: OwnedFd,
        levels: LiveLevels,
    },
    LiveFailed(Arc<AtomicBool>, String),
}

/// Manages passive USB/ADB watching and live audio sessions.
pub struct Phone {
    addr: Option<SocketAddr>,
    stop: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
    pub state: Option<PhoneState>,
    pub catalog: songs::Catalog,
    pub music_error: Option<String>,
    pub indexing: bool,
    connection: Arc<AtomicBool>,
    attempt: u64,
    pub track: PhoneTrack,
    pub levels: Option<LiveLevels>,
    session: Option<LiveSession>,
    capture: Option<Arc<AtomicBool>>,
    cleanup: Cleanup,
    pub entry: Option<EntryId>,
}

impl Phone {
    /// Start watching for a wired Android phone without spawning `adb` unless
    /// an ADB server is already listening or `ANDROID_ADB_SERVER_PORT` is set.
    pub fn start<T: From<PhoneEvent> + Send + 'static>(tx: Sender<T>) -> Self {
        let addr = adb::server_addr();
        let stop = Arc::new(AtomicBool::new(false));
        let watcher = addr.and_then(|addr| {
            let stop_watch = stop.clone();
            thread::Builder::new()
                .name("phone-watch".into())
                .spawn(move || watch_loop(addr, &stop_watch, tx))
                .ok()
        });
        Phone {
            addr,
            stop,
            watcher,
            state: None,
            catalog: songs::Catalog::default(),
            music_error: None,
            indexing: false,
            connection: Arc::new(AtomicBool::new(false)),
            attempt: 0,
            track: PhoneTrack::default(),
            levels: None,
            session: None,
            capture: None,
            cleanup: Cleanup::default(),
            entry: None,
        }
    }

    pub fn connected(&self, flag: &Arc<AtomicBool>) -> bool {
        Arc::ptr_eq(&self.connection, flag)
    }

    pub fn read_music<T: From<PhoneEvent> + Send + 'static>(&mut self, tx: Sender<T>) {
        self.connection.store(true, Ordering::Release);
        copy::disconnect();
        self.connection = Arc::new(AtomicBool::new(false));
        self.catalog = songs::Catalog::default();
        self.music_error = None;
        self.indexing = false;
        let (Some(addr), Some(serial)) = (self.addr, self.state.as_ref().and_then(PhoneState::serial)) else {
            return;
        };
        let serial = serial.to_owned();
        let flag = self.connection.clone();
        self.attempt += 1;
        let attempt = self.attempt;
        match thread::Builder::new().name("phone-music".into()).spawn(move || {
            let result = songs::read(addr, &serial, attempt, &flag).map_err(|e| crate::text::clean(&format!("{e:#}")));
            drop(tx.send(PhoneEvent::Songs(flag, result).into()));
        }) {
            Ok(_) => self.indexing = true,
            Err(error) => self.music_error = Some(error.to_string()),
        }
    }

    pub fn prepare<T: From<PhoneEvent> + Send + 'static>(
        &self,
        song: &crate::library::Song,
        covers: &Arc<crate::art::Store>,
        tx: Sender<T>,
    ) -> Result<()> {
        let Some(remote) = self.catalog.paths.get(&song.path) else {
            if song.on_phone() && !copy::complete(&song.path) {
                bail!("Phone disconnected");
            }
            return Ok(());
        };
        let (Some(addr), Some(serial)) = (self.addr, self.state.as_ref().and_then(PhoneState::serial)) else {
            bail!("Phone disconnected");
        };
        let flag = self.connection.clone();
        let file = song.path.clone();
        let covers = covers.clone();
        copy::start(song, addr, serial, remote, flag.clone(), move |result| {
            let art = result
                .map(|copy| covers.embedded(copy, &file))
                .map_err(|why| crate::text::clean(&format!("{why:#}")));
            drop(tx.send(PhoneEvent::File(flag, file, art).into()));
        })
    }

    pub fn is_live(&self) -> bool {
        self.session.is_some()
    }

    pub fn connecting(&self) -> bool {
        self.capture.is_some() && !self.is_live()
    }

    /// The stop flag belongs to exactly one attempt, even on a quick reconnect.
    pub fn accepts(&self, stop: &Arc<AtomicBool>) -> bool {
        self.capture.as_ref().is_some_and(|active| Arc::ptr_eq(active, stop))
    }

    /// Begin live audio capture on a background thread (so the UI never blocks).
    pub fn begin_live<T: From<PhoneEvent> + Send + 'static>(
        &mut self,
        scrcpy_server: PathBuf,
        source: AudioSource,
        tx: Sender<T>,
    ) -> Result<()> {
        let Some(serial) = self.state.as_ref().and_then(PhoneState::serial) else {
            match &self.state {
                Some(PhoneState::Unauthorized { .. }) => bail!("allow USB debugging on the phone first"),
                Some(PhoneState::AdbUnavailable) => bail!("start the ADB server with adb start-server"),
                Some(PhoneState::Offline { .. }) => bail!("phone is offline; reconnect the cable"),
                _ => bail!("no Android phone connected"),
            }
        };
        let Some(addr) = self.addr else {
            bail!("ADB is disabled (ANDROID_ADB_SERVER_PORT=0)");
        };
        let serial = serial.to_string();
        let cleanup = self.cleanup.clone();
        let flag = Arc::new(AtomicBool::new(false));
        let stop = flag.clone();
        let worker = thread::Builder::new().name("phone-start".into()).spawn(move || {
            let start = || -> Result<(LiveSession, OwnedFd, LiveLevels)> {
                let version = live::detect_scrcpy_version()?;
                LiveSession::start(addr, &serial, &scrcpy_server, &version, source, stop.clone(), cleanup)
            };
            let ev = match start() {
                Ok((session, fd, levels)) => PhoneEvent::LiveReady {
                    stop,
                    session: Box::new(session),
                    fd,
                    levels,
                },
                Err(e) => PhoneEvent::LiveFailed(stop, format!("{e:#}")),
            };
            let _ = tx.send(ev.into());
        })?;
        self.cleanup.track(worker);
        self.capture = Some(flag);
        Ok(())
    }

    /// Attach a started live session and launch background track metadata polling.
    pub fn attach_live<T: From<PhoneEvent> + Send + 'static>(
        &mut self,
        entry: EntryId,
        session: LiveSession,
        levels: LiveLevels,
        tx: Sender<T>,
    ) {
        let serial = session.serial.clone();
        self.entry = Some(entry);
        self.session = Some(session);
        self.levels = Some(levels);
        if let (Some(addr), Some(stop_ref)) = (self.addr, self.capture.clone()) {
            // Metadata only serves this capture. Its stop flag and the receiver
            // ending both let it exit without holding up shutdown.
            let _ = thread::Builder::new().name("phone-meta".into()).spawn(move || {
                while !stop_ref.load(Ordering::Relaxed) {
                    if let Some(track) = live::query_track(addr, &serial)
                        && tx.send(PhoneEvent::Track(stop_ref.clone(), track).into()).is_err()
                    {
                        return;
                    }
                    for _ in 0..10 {
                        if stop_ref.load(Ordering::Relaxed) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(200));
                    }
                }
            });
        }
    }

    /// Pending work keeps its old connection even if the same serial returns.
    pub fn disconnected(&mut self) {
        self.cleanup = Cleanup::default();
    }

    /// Stop live playback, optionally pausing the phone first.
    pub fn stop_live(&mut self, pause_phone: bool) {
        if let Some(stop) = self.capture.take() {
            stop.store(true, Ordering::SeqCst);
        }
        self.entry = None;
        self.track = PhoneTrack::default();
        if let Some(session) = self.session.take() {
            if pause_phone {
                session.stop_and_pause();
            } else {
                drop(session);
            }
        }
        self.levels = None;
    }

    /// Send a media key to the phone without blocking the UI thread.
    pub fn dispatch(&self, key: MediaKey) {
        let Some(addr) = self.addr else {
            return;
        };
        let Some(serial) = self.session.as_ref().map(|session| session.serial.clone()) else {
            return;
        };
        let _ = thread::Builder::new().name("phone-key".into()).spawn(move || {
            let _ = live::dispatch(addr, &serial, key);
        });
    }

    /// Snapshot recent RMS loudness bars for the live waveform.
    pub fn waveform_levels(&self, count: usize) -> Vec<f32> {
        let Some(levels) = &self.levels else {
            return vec![0.0; count];
        };
        let Ok(guard) = levels.lock() else {
            return vec![0.0; count];
        };
        let mut out = vec![0.0; count];
        let take = guard.len().min(count);
        let offset = count - take;
        for (dst, &val) in out[offset..].iter_mut().zip(guard.iter().rev().take(take).rev()) {
            *dst = val;
        }
        out
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.connection.store(true, Ordering::Release);
        copy::retain(None, None);
        self.stop_live(true);
        self.stop.store(true, Ordering::SeqCst);
        self.cleanup.finish();
        // Passive watcher thread checks `stop` and exits cleanly without delaying quit.
        let _ = self.watcher.take();
    }
}

fn watch_loop<T: From<PhoneEvent>>(addr: SocketAddr, stop: &AtomicBool, tx: Sender<T>) {
    let mut last: Option<PhoneState> = None;
    let mut send = |next: Option<PhoneState>| -> bool {
        if next != last {
            last = next.clone();
            tx.send(PhoneEvent::State(next).into()).is_ok()
        } else {
            true
        }
    };

    while !stop.load(Ordering::Relaxed) {
        let mut reported = false;
        let tracked = adb::track_devices(addr, stop, |devices| {
            reported = true;
            let next = classify(addr, &devices);
            let _ = send(next);
        });
        if tracked.is_err() && !stop.load(Ordering::Relaxed) {
            // ADB server not running: check if an Android USB ADB device is present.
            let next = if adb::usb_adb_present() {
                Some(PhoneState::AdbUnavailable)
            } else {
                None
            };
            if !send(next) {
                return;
            }
            for _ in 0..10 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(250));
            }
        } else if !reported && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(500));
        }
    }
}

fn classify(addr: SocketAddr, devices: &[AdbDevice]) -> Option<PhoneState> {
    let dev = devices
        .iter()
        .find(|d| d.state == DeviceState::Device)
        .or_else(|| devices.first())?;
    Some(match dev.state {
        DeviceState::Device => PhoneState::Ready {
            serial: dev.serial.clone(),
            model: live::model_name(addr, &dev.serial),
        },
        DeviceState::Unauthorized => PhoneState::Unauthorized {
            serial: dev.serial.clone(),
        },
        DeviceState::Offline | DeviceState::Other(_) => PhoneState::Offline {
            serial: dev.serial.clone(),
        },
    })
}
