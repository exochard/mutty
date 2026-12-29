//! Local Unix-socket control channel for headless control, Termux shortcuts,
//! and companion media-session bridges. Reuses the same `Wish` and `Facts`
//! contract as MPRIS.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::command::Step;
use crate::config;
use crate::desktop::{Clock, Facts, Status, Wish};
use crate::queue::Repeat;

const TIMEOUT: Duration = Duration::from_secs(2);

pub fn socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return dir.join("mutty.sock");
    }
    config::base_dir("XDG_STATE_HOME", ".local/state").join("mutty/control.sock")
}

struct State {
    facts: Facts,
    clock: Clock,
}

/// Best-effort local control listener. Failure to bind (e.g. restricted sandbox
/// or another running instance) is non-fatal and leaves playback unaffected.
pub struct Server {
    path: PathBuf,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn start(ask: Arc<dyn Fn(Wish) + Send + Sync>) -> Option<Self> {
        let path = socket_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if path.exists() {
            // Do not hijack a socket held by an already-running player.
            if UnixStream::connect(&path).is_ok() {
                return None;
            }
            let _ = fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path).ok()?;
        let state = Arc::new(Mutex::new(State {
            facts: Facts::default(),
            clock: Clock::stopped(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let shared = state.clone();
        let stopped = stop.clone();
        let thread = thread::Builder::new()
            .name("control".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let _ = handle(stream, &shared, &*ask);
                }
            })
            .ok()?;
        Some(Server {
            path,
            state,
            stop,
            thread: Some(thread),
        })
    }

    pub fn update(&self, facts: Facts, clock: Clock) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = State { facts, clock };
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Unblock `listener.incoming()` cleanly.
        let _ = UnixStream::connect(&self.path);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

fn handle(mut stream: UnixStream, state: &Mutex<State>, ask: &(dyn Fn(Wish) + Send + Sync)) -> Result<()> {
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let cmd = line.trim();
    if cmd.is_empty() {
        return Ok(());
    }
    let reply = if cmd.eq_ignore_ascii_case("status") {
        let guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        status_json(&guard.facts, &guard.clock)
    } else {
        let guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        let parsed = parse_wish(cmd, &guard.facts);
        drop(guard);
        match parsed {
            Ok(wish) => {
                ask(wish);
                "ok".into()
            }
            Err(err) => format!("err: {err}"),
        }
    };
    writeln!(stream, "{reply}")?;
    Ok(())
}

fn status_json(facts: &Facts, clock: &Clock) -> String {
    let (title, artist, album) = if let Some(phone) = &facts.phone {
        (phone.title.as_str(), phone.artist.as_str(), phone.album.as_str())
    } else if let Some((_, song)) = &facts.song {
        (song.title.as_str(), song.artist.as_str(), song.album.as_str())
    } else {
        ("", "", "")
    };
    let status = match facts.status {
        Status::Playing => "Playing",
        Status::Paused => "Paused",
        Status::Stopped => "Stopped",
    };
    let repeat = match facts.repeat {
        Repeat::Off => "off",
        Repeat::All => "all",
        Repeat::One => "one",
    };
    json!({
        "status": status,
        "title": title,
        "artist": artist,
        "album": album,
        "position": clock.now(),
        "length": facts.length,
        "volume": facts.volume,
        "cover": facts.cover.as_ref().map(|p| p.display().to_string()),
        "can_play": facts.can_play,
        "has_next": facts.has_next,
        "has_previous": facts.has_previous,
        "shuffled": facts.is_shuffled,
        "repeat": repeat,
    })
    .to_string()
}

fn parse_wish(cmd: &str, facts: &Facts) -> Result<Wish> {
    let mut parts = cmd.split_whitespace();
    let head = parts.next().unwrap_or_default().to_ascii_lowercase();
    let arg = parts.next();
    match head.as_str() {
        "play" => Ok(Wish::Play),
        "pause" => Ok(Wish::Pause),
        "toggle" | "play-pause" | "playpause" => Ok(Wish::PlayPause),
        "stop" => Ok(Wish::Stop),
        "next" => Ok(Wish::Skip(Step::Next)),
        "previous" | "prev" => Ok(Wish::Skip(Step::Previous)),
        "tune" => Ok(Wish::Tune),
        "quit" => Ok(Wish::Quit),
        "seek" => {
            let raw = arg.context("seek needs seconds, e.g. +10, -10, or 1:30")?;
            if raw.starts_with('+') || raw.starts_with('-') {
                let delta: f64 = raw.parse().context("invalid relative seek")?;
                Ok(Wish::SeekBy(delta))
            } else {
                let secs = parse_clock(raw).context("invalid seek time")?;
                let entry = facts.song.as_ref().map(|(id, _)| *id).context("nothing playing")?;
                Ok(Wish::SeekTo(entry, secs))
            }
        }
        "volume" => {
            let raw = arg.context("volume needs 0..100 or +/-delta")?;
            let current = facts.volume * 100.0;
            let next = if raw.starts_with('+') || raw.starts_with('-') {
                current + raw.parse::<f64>().context("invalid volume delta")?
            } else {
                raw.parse::<f64>().context("invalid volume level")?
            };
            Ok(Wish::Volume((next / 100.0).clamp(0.0, 1.0)))
        }
        "shuffle" => match arg.map(str::to_ascii_lowercase).as_deref() {
            Some("on" | "true" | "1") => Ok(Wish::Shuffle(true)),
            Some("off" | "false" | "0") => Ok(Wish::Shuffle(false)),
            None => Ok(Wish::Shuffle(!facts.is_shuffled)),
            _ => bail!("shuffle expects on or off"),
        },
        "repeat" => match arg.map(str::to_ascii_lowercase).as_deref() {
            Some("off" | "none") => Ok(Wish::Repeat(Repeat::Off)),
            Some("all" | "playlist") => Ok(Wish::Repeat(Repeat::All)),
            Some("one" | "track") => Ok(Wish::Repeat(Repeat::One)),
            _ => bail!("repeat expects off, all, or one"),
        },
        _ => bail!("unknown control command {cmd:?}"),
    }
}

fn parse_clock(raw: &str) -> Result<f64> {
    if let Some((min, sec)) = raw.split_once(':') {
        let m: f64 = min.parse()?;
        let s: f64 = sec.parse()?;
        Ok(m * 60.0 + s)
    } else {
        Ok(raw.parse()?)
    }
}

/// Send one control command to a running `mutty` instance over its local socket.
pub fn send(cmd: &str) -> Result<String> {
    send_to(&socket_path(), cmd)
}

fn send_to(path: &Path, cmd: &str) -> Result<String> {
    let mut stream =
        UnixStream::connect(path).with_context(|| format!("mutty is not listening at {}", path.display()))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    writeln!(stream, "{cmd}")?;
    stream.flush()?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    let reply = reply.trim_end().to_string();
    if let Some(err) = reply.strip_prefix("err: ") {
        bail!("{err}");
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_control_commands() {
        let facts = Facts {
            volume: 0.5,
            is_shuffled: false,
            ..Facts::default()
        };
        assert!(matches!(parse_wish("toggle", &facts).unwrap(), Wish::PlayPause));
        assert!(matches!(parse_wish("next", &facts).unwrap(), Wish::Skip(Step::Next)));
        assert!(matches!(parse_wish("seek +15", &facts).unwrap(), Wish::SeekBy(d) if (d - 15.0).abs() < 1e-6));
        assert!(matches!(parse_wish("volume +10", &facts).unwrap(), Wish::Volume(v) if (v - 0.6).abs() < 1e-6));
        assert!(matches!(parse_wish("shuffle", &facts).unwrap(), Wish::Shuffle(true)));
        assert!(matches!(
            parse_wish("repeat one", &facts).unwrap(),
            Wish::Repeat(Repeat::One)
        ));
        assert!(matches!(parse_wish("tune", &facts).unwrap(), Wish::Tune));
    }
}
