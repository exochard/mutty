//! Playback. mpv holds the song that plays and the one after it, so the change
//! between them has no gap; the order of everything else belongs to the queue.

use std::os::fd::{AsRawFd, OwnedFd};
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
    Update(EntryId, Update),
}

#[derive(Clone, Debug)]
pub enum Update {
    /// Sound is running again, after a start or a seek.
    Running,
    Length(f64),
    Codec(String),
    SampleRate(f64),
}

#[derive(Clone, Copy)]
enum Watched {
    Length,
    Codec,
    SampleRate,
}

const WATCHED: [(Watched, &str, PropKind); 3] = [
    (Watched::Length, "duration", PropKind::Double),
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

/// Default audio output when the user leaves `audio.output` empty.
pub fn default_output(configured: &str) -> &str {
    if !configured.is_empty() {
        return configured;
    }
    #[cfg(target_os = "android")]
    {
        "aaudio,opensles"
    }
    #[cfg(not(target_os = "android"))]
    {
        ""
    }
}

/// Play a moment of silence through one of mpv's outputs, or through the one it
/// chooses when the name is empty.
pub fn check_output(name: &str) -> Result<()> {
    let resolved = default_output(name);
    let core = core(&[("ao", resolved)])?;
    core.load(Path::new("av://lavfi:anullsrc=d=0.05"), Load::Now, &[])?;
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

/// What to load into mpv for a song.
pub struct Play<'a> {
    pub file: &'a Path,
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub filter: Option<&'a str>,
}

pub struct Engine {
    mpv: Arc<Mpv>,
    pipe: Option<OwnedFd>,
    replaygain: ReplayGain,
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
            ("gapless-audio", "yes"),
            ("volume-max", "100"),
            ("volume", &volume),
            ("replaygain", audio.replaygain.name()),
        ];
        let output = default_output(&audio.output);
        if !output.is_empty() {
            extra.push(("ao", output));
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
            pipe: None,
            replaygain: audio.replaygain,
            stop,
            thread: Some(thread),
        })
    }

    /// Open a file at some second and through a filter, in place of the song that
    /// plays. A paused player stays so.
    pub fn open(&mut self, play: Play<'_>) -> Result<EntryId, mpv::Error> {
        let start = play.start.filter(|s| *s > 0.0).map(|s| s.to_string());
        let end = play.end.map(|e| e.to_string());
        let options = [
            ("start", start.as_deref()),
            ("end", end.as_deref()),
            ("af", play.filter),
            ("replaygain", Some(self.replaygain.name())),
        ];
        let entry = self.mpv.load(play.file, Load::Now, &given(options))?;
        self.pipe = None;
        Ok(entry)
    }

    /// Keep ownership until the entry is replaced or stopped. mpv opens
    /// its own descriptor and may discard the entry without opening it.
    pub fn open_fd(&mut self, fd: OwnedFd, filter: Option<&str>) -> Result<EntryId, mpv::Error> {
        let uri = format!("/proc/self/fd/{}", fd.as_raw_fd());
        let options = [
            ("af", filter),
            ("cache", Some("no")),
            ("demuxer-lavf-o", Some("probesize=32768")),
        ];
        let entry = self.mpv.load(Path::new(&uri), Load::Now, &given(options))?;
        self.pipe = Some(fd);
        Ok(entry)
    }

    /// The entry mpv has reached, which its events may still be on their way
    /// to say.
    pub fn entry(&self) -> Option<EntryId> {
        self.mpv.playing()
    }

    /// Take back what comes next. mpv keeps the song it has reached, and has
    /// nothing to go on to after it, so the answer stays true.
    pub fn clear_next(&self) -> Result<Option<EntryId>, mpv::Error> {
        self.mpv.command(&["playlist-clear"])?;
        Ok(self.mpv.chosen())
    }

    /// Line up what follows the song that plays, once nothing else does.
    pub fn follow_with(&self, next: Option<Play<'_>>) -> Result<Option<EntryId>, mpv::Error> {
        next.map(|play| {
            let start = play.start.filter(|s| *s > 0.0).map(|s| s.to_string());
            let end = play.end.map(|e| e.to_string());
            let options = [
                ("start", start.as_deref()),
                ("end", end.as_deref()),
                ("af", play.filter),
                ("replaygain", Some(self.replaygain.name())),
            ];
            self.mpv.load(play.file, Load::After, &given(options))
        })
        .transpose()
    }

    /// Set or clear where the song that plays ends, for gapless trimming.
    pub fn end(&self, secs: Option<f64>) -> Result<(), mpv::Error> {
        let value = secs.map_or_else(|| "none".to_string(), |s| s.to_string());
        self.mpv.command(&["set", "file-local-options/end", &value])
    }

    /// Put a filter in the way of the song that plays, or take it out. The song
    /// after it brings its own.
    pub fn filter(&self, filter: Option<&str>) -> Result<(), mpv::Error> {
        self.mpv
            .command(&["set", "file-local-options/af", filter.unwrap_or_default()])
    }

    /// One serial selects the complete recipe published to the running filter.
    pub fn adjust(&self, label: &str, serial: f32) -> Result<(), mpv::Error> {
        let place = format!("c{}", mutty_filter::SENT);
        let serial = serial.to_string();
        let command = ["af-command", label, &place, &serial, "ladspa"];
        // mpv before 0.37 has no word for the target and asks every filter in the
        // chain. That fails for the others, which nobody is told of here.
        self.mpv.send(&command).or_else(|_| self.mpv.send(&command[..4]))
    }

    pub fn stop(&mut self) -> Result<(), mpv::Error> {
        self.mpv.command(&["stop"])?;
        self.pipe = None;
        Ok(())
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

    pub fn replaygain(&mut self, how: ReplayGain) -> Result<(), mpv::Error> {
        self.mpv.command(&["set", "replaygain", how.name()])?;
        self.replaygain = how;
        if self.entry().is_some() && self.pipe.is_none() {
            self.mpv
                .command(&["set", "file-local-options/replaygain", how.name()])?;
        }
        Ok(())
    }
}

/// The options that have a value.
fn given<'a>(options: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Vec<(&'a str, &'a str)> {
    let given = options.into_iter();
    given.filter_map(|(name, value)| Some((name, value?))).collect()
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
    // Property events have no entry number. Associate them here, in mpv's
    // event order, before a queued seek or Undo can change the active song.
    let mut current = None;
    while !stop.load(Ordering::SeqCst) {
        let next = mpv.wait_event(-1.0);
        if let mpv::Event::EndFile(entry, _) = &next {
            current.take_if(|id| id == entry);
        }
        let event = match next {
            mpv::Event::Shutdown => return,
            mpv::Event::StartFile(entry) => {
                current = Some(entry);
                EngineEvent::Started(entry)
            }
            mpv::Event::Running => match current {
                Some(id) => EngineEvent::Update(id, Update::Running),
                None => continue,
            },
            mpv::Event::EndFile(entry, EndReason::Eof) => EngineEvent::Ended(entry, Ok(())),
            mpv::Event::EndFile(entry, EndReason::NoSound) => EngineEvent::NoSound(entry),
            mpv::Event::EndFile(entry, EndReason::Error(why)) => EngineEvent::Ended(entry, Err(why)),
            mpv::Event::Property { id, value } => match (current, property(id, value)) {
                (Some(entry), Some(change)) => EngineEvent::Update(entry, change),
                _ => continue,
            },
            mpv::Event::EndFile(_, EndReason::Stopped) | mpv::Event::Other | mpv::Event::Nothing => continue,
        };
        if tx.send(event.into()).is_err() {
            return;
        }
    }
}

fn property(id: u64, value: PropValue) -> Option<Update> {
    let (watched, _, _) = WATCHED.get(id as usize)?;
    Some(match (watched, value) {
        (Watched::Length, PropValue::Double(secs)) => Update::Length(secs),
        (Watched::Codec, PropValue::Text(name)) => Update::Codec(name),
        (Watched::SampleRate, PropValue::Double(rate)) => Update::SampleRate(rate),
        // Between files the properties have no value.
        _ => return None,
    })
}
