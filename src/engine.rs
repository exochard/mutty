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
    /// What was lined up last to bring the end of a song out of its filter.
    silence: Option<EntryId>,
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
            silence: None,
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

    /// Take back what was lined up after the song `on`, so that mpv has nothing to
    /// go on to. Whether it had gone on to it before, and maybe through it.
    pub fn take_back(&self, on: Option<EntryId>, next: Option<EntryId>) -> Result<bool, mpv::Error> {
        // Nothing but the next song can come after this one, so with this one gone
        // it has begun, unless it still waits for the silence behind this one.
        let now = self.mpv.clear_others()?;
        let is_silence = now.is_some() && now == self.silence;
        Ok(now != on && next.is_some() && !is_silence)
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

    /// Line up silence after the song that plays, where nothing else follows.
    pub fn follow_with_silence(&mut self, silence: Play<'_>) -> Result<(), mpv::Error> {
        // mpv can have gone on to it while its news are on their way.
        if self.silence.is_none() || self.entry() != self.silence {
            self.silence = self.follow_with(Some(silence))?;
        }
        Ok(())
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

    /// Only for the songs that are opened from now on.
    pub fn replaygain_next(&mut self, how: ReplayGain) {
        self.replaygain = how;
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

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::Folder;
    use std::time::{Duration, Instant};

    /// So many seconds of silence.
    pub fn wave(secs: f64) -> Vec<u8> {
        let size = (secs * 8000.0) as u32 * 2;
        let mut wave = Vec::from(*b"RIFF");
        wave.extend((36 + size).to_le_bytes());
        wave.extend(b"WAVEfmt ");
        wave.extend(16u32.to_le_bytes());
        wave.extend([1, 0, 1, 0]);
        wave.extend(8000u32.to_le_bytes());
        wave.extend(16000u32.to_le_bytes());
        wave.extend([2, 0, 16, 0]);
        wave.extend(b"data");
        wave.extend(size.to_le_bytes());
        wave.resize(wave.len() + size as usize, 0);
        wave
    }

    /// Silence of this length, and what plays it.
    fn songs(name: &str, lengths: [f64; 3]) -> (Folder, [std::path::PathBuf; 3], Engine) {
        let folder = Folder::new(name);
        let files = [0, 1, 2].map(|at| {
            let file = folder.join(format!("{at}.wav"));
            std::fs::write(&file, wave(lengths[at])).unwrap();
            file
        });
        let audio = Audio {
            volume: 100.0,
            replaygain: ReplayGain::No,
            output: "null".into(),
        };
        let engine = Engine::start(&audio, std::sync::mpsc::channel::<EngineEvent>().0).unwrap();
        (folder, files, engine)
    }

    fn play(file: &Path) -> Play<'_> {
        Play {
            file,
            start: None,
            end: None,
            filter: None,
        }
    }

    fn until(engine: &Engine, entry: Option<EntryId>) {
        let start = Instant::now();
        while engine.entry() != entry {
            assert!(start.elapsed() < Duration::from_secs(10), "{:?}", engine.entry());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn mpv_does_not_go_on_to_what_was_taken_back() {
        let (_folder, [a, b, c], mut engine) = songs("mutty-taken-back", [60.0; 3]);
        let on = Some(engine.open(play(&a)).unwrap());
        let next = engine.follow_with(Some(play(&b))).unwrap();
        until(&engine, on);
        assert!(!engine.take_back(on, next).unwrap());
        // To its end, once it is open.
        let start = Instant::now();
        while engine.entry() == on {
            assert!(start.elapsed() < Duration::from_secs(10));
            let _ = engine.seek(100.0);
            std::thread::sleep(Duration::from_millis(5));
        }
        until(&engine, None);
        // However late it comes, it is what plays.
        let next = engine.follow_with(Some(play(&c))).unwrap();
        until(&engine, next);
    }

    #[test]
    fn a_song_that_has_begun_is_not_taken_back() {
        let (_folder, [a, b, _], mut engine) = songs("mutty-begun", [0.1, 60.0, 0.1]);
        let on = Some(engine.open(play(&a)).unwrap());
        let next = engine.follow_with(Some(play(&b))).unwrap();
        until(&engine, next);
        assert!(engine.take_back(on, next).unwrap());
        assert_eq!(engine.entry(), next);
    }

    #[test]
    fn a_song_behind_the_silence_has_not_begun() {
        let (_folder, [a, silence, b], mut engine) = songs("mutty-silence", [0.1, 60.0, 60.0]);
        let on = Some(engine.open(play(&a)).unwrap());
        engine.follow_with_silence(play(&silence)).unwrap();
        until(&engine, engine.silence);
        assert!(!engine.take_back(on, None).unwrap());
        // One silence is enough, and a second would hide the first.
        engine.follow_with_silence(play(&silence)).unwrap();
        let next = engine.follow_with(Some(play(&b))).unwrap();
        assert!(!engine.take_back(on, next).unwrap());
    }

    #[test]
    fn a_song_that_is_over_already_had_begun() {
        let (_folder, [a, _, b], mut engine) = songs("mutty-over", [0.1, 60.0, 0.5]);
        let on = Some(engine.open(play(&a)).unwrap());
        let next = engine.follow_with(Some(play(&b))).unwrap();
        until(&engine, next);
        until(&engine, None);
        assert!(engine.take_back(on, next).unwrap());
    }
}
