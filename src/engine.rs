//! Playback. mpv holds the song that plays and the one after it, so the change
//! between them has no gap; the order of everything else belongs to the queue.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use anyhow::{Context, Result, bail, ensure};

use crate::config::{Audio, ReplayGain};
use crate::mpv::{self, EndReason, EntryId, Load, Mpv, PropKind, PropValue};

/// What mpv reports, in its own time.
#[derive(Clone, Debug)]
pub enum EngineEvent {
    Started(EntryId),
    /// A song ran out, or could not be played.
    Ended(EntryId, Result<(), String>),
    /// The song could not be heard: the audio output does not work.
    NoSound(EntryId),
    /// Sound is running again, after a start or a seek.
    Running,
    Length(f64),
    Paused(bool),
    Codec(String),
    SampleRate(f64),
}

#[derive(Clone, Copy)]
enum Watched {
    Length,
    Paused,
    Codec,
    SampleRate,
}

const WATCHED: [(Watched, &str, PropKind); 4] = [
    (Watched::Length, "duration", PropKind::Double),
    (Watched::Paused, "pause", PropKind::Flag),
    (Watched::Codec, "audio-codec-name", PropKind::Text),
    (Watched::SampleRate, "audio-params/samplerate", PropKind::Double),
];

/// No configuration, scripts, input or pictures from outside: mutty decides.
const QUIET: &[(&str, &str)] = &[
    ("config", "no"),
    ("load-scripts", "no"),
    ("osc", "no"),
    ("input-default-bindings", "no"),
    ("terminal", "no"),
    ("ytdl", "no"),
    ("vid", "no"),
    ("sid", "no"),
    ("audio-display", "no"),
    ("cover-art-auto", "no"),
    ("idle", "yes"),
];

fn options(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    QUIET
        .iter()
        .chain(extra)
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect()
}

/// A core of its own, apart from the one that plays.
pub fn core(extra: &[(&str, &str)]) -> Result<Mpv, mpv::Error> {
    Mpv::new(&options(extra))
}

/// Play a moment of silence through one of mpv's outputs, or through the one it
/// chooses when the name is empty.
pub fn check_output(name: &str) -> Result<()> {
    let core = core(&[("ao", name)])?;
    core.load(Path::new("av://lavfi:anullsrc=d=0.05"), Load::Now)?;
    loop {
        match core.wait_event(-1.0) {
            mpv::Event::EndFile(_, EndReason::Eof) => return Ok(()),
            mpv::Event::EndFile(_, EndReason::NoSound) => bail!("{}", no_sound(name)),
            mpv::Event::EndFile(_, EndReason::Error(why)) => bail!("mpv plays no silence: {why}"),
            mpv::Event::EndFile(_, EndReason::Stopped) | mpv::Event::Shutdown => bail!("mpv stopped"),
            _ => {}
        }
    }
}

/// What to say when an audio output does not work.
pub fn no_sound(output: &str) -> String {
    if output.is_empty() {
        "mpv finds no audio output that works".into()
    } else {
        format!("audio.output: {output:?} does not work")
    }
}

/// The library this was written against speaks version 2 of the client API.
pub fn check_version() -> Result<()> {
    let (major, minor) = mpv::client_api_version();
    ensure!(
        major == 2,
        "libmpv speaks client API {major}.{minor}; mutty needs version 2, from mpv 0.35 or later"
    );
    Ok(())
}

pub struct Engine {
    mpv: Arc<Mpv>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start<T: From<EngineEvent> + Send + 'static>(audio: &Audio, tx: Sender<T>) -> Result<Self> {
        check_version()?;
        let volume = audio.volume.to_string();
        let mut extra = vec![
            ("audio-client-name", "mutty"),
            ("prefetch-playlist", "yes"),
            ("volume-max", "100"),
            ("volume", &volume),
            ("replaygain", audio.replaygain.name()),
        ];
        if !audio.output.is_empty() {
            extra.push(("ao", &audio.output));
        }
        let mpv = Arc::new(Mpv::new(&options(&extra)).context("mpv did not start")?);
        for (id, (_, name, kind)) in WATCHED.iter().enumerate() {
            mpv.observe(id as u64, name, *kind)?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (mpv, stop) = (mpv.clone(), stop.clone());
            std::thread::Builder::new()
                .name("mpv-events".into())
                .spawn(move || listen(&mpv, &stop, &tx))?
        };
        Ok(Engine {
            mpv,
            stop,
            thread: Some(thread),
        })
    }

    /// Open a file at some second, in place of the song that plays. A paused
    /// player stays so.
    pub fn open(&self, file: &Path, from: f64) -> Result<EntryId, mpv::Error> {
        let how = if from > 0.0 { Load::From(from) } else { Load::Now };
        self.mpv.load(file, how)
    }

    /// The entry mpv has reached, which its events may still be on their way
    /// to say.
    pub fn entry(&self) -> Option<EntryId> {
        self.mpv.playing()
    }

    /// Replace what follows the song that plays.
    pub fn follow_with(&self, file: Option<&Path>) -> Result<Option<EntryId>, mpv::Error> {
        self.mpv.command(&["playlist-clear"])?;
        file.map(|f| self.mpv.load(f, Load::After)).transpose()
    }

    pub fn stop(&self) -> Result<(), mpv::Error> {
        self.mpv.command(&["stop"])
    }

    pub fn pause(&self, on: bool) -> Result<(), mpv::Error> {
        self.mpv.command(&["set", "pause", if on { "yes" } else { "no" }])
    }

    pub fn seek(&self, secs: f64) -> Result<(), mpv::Error> {
        self.mpv.command(&["seek", &secs.to_string(), "absolute+exact"])
    }

    /// Seconds into the song, while one is open.
    pub fn position(&self) -> Option<f64> {
        self.mpv.number(c"time-pos")
    }

    pub fn volume(&self, level: f64) -> Result<(), mpv::Error> {
        self.mpv.command(&["set", "volume", &level.to_string()])
    }

    pub fn mute(&self, on: bool) -> Result<(), mpv::Error> {
        self.mpv.command(&["set", "mute", if on { "yes" } else { "no" }])
    }

    /// Play through another of mpv's outputs; an empty name lets mpv choose.
    pub fn output(&self, name: &str) -> Result<(), mpv::Error> {
        self.mpv.command(&["set", "ao", name])
    }

    pub fn replaygain(&self, how: ReplayGain) -> Result<(), mpv::Error> {
        self.mpv.command(&["set", "replaygain", how.name()])
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.mpv.wakeup();
        if let Some(thread) = self.thread.take() {
            // A panic there has already been reported by the panic hook.
            let _ = thread.join();
        }
    }
}

fn listen<T: From<EngineEvent>>(mpv: &Mpv, stop: &AtomicBool, tx: &Sender<T>) {
    while !stop.load(Ordering::SeqCst) {
        let event = match mpv.wait_event(-1.0) {
            mpv::Event::Shutdown => return,
            mpv::Event::StartFile(entry) => EngineEvent::Started(entry),
            mpv::Event::Running => EngineEvent::Running,
            mpv::Event::EndFile(entry, EndReason::Eof) => EngineEvent::Ended(entry, Ok(())),
            mpv::Event::EndFile(entry, EndReason::NoSound) => EngineEvent::NoSound(entry),
            mpv::Event::EndFile(entry, EndReason::Error(why)) => EngineEvent::Ended(entry, Err(why)),
            mpv::Event::Property { id, value } => match property(id, value) {
                Some(event) => event,
                None => continue,
            },
            mpv::Event::EndFile(_, EndReason::Stopped) | mpv::Event::Other => continue,
        };
        if tx.send(event.into()).is_err() {
            return;
        }
    }
}

fn property(id: u64, value: PropValue) -> Option<EngineEvent> {
    let (watched, _, _) = WATCHED.get(id as usize)?;
    Some(match (watched, value) {
        (Watched::Length, PropValue::Double(secs)) => EngineEvent::Length(secs),
        (Watched::Paused, PropValue::Flag(on)) => EngineEvent::Paused(on),
        (Watched::Codec, PropValue::Text(name)) => EngineEvent::Codec(name),
        (Watched::SampleRate, PropValue::Double(rate)) => EngineEvent::SampleRate(rate),
        // Between files the properties have no value.
        _ => return None,
    })
}
