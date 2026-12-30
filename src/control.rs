//! Local Unix-socket control channel for headless control, Termux shortcuts,
//! and companion media-session bridges. Reuses the same `Wish` and `Facts`
//! contract as MPRIS.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::json;

use crate::command::Step;
use crate::config;
use crate::desktop::{Clock, Facts, Status, Wish};
use crate::queue::Repeat;

const TIMEOUT: Duration = Duration::from_secs(2);
/// Longer than any command.
const LONGEST: u64 = 1024;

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
    /// Tells our socket from one that another player has put in its place.
    file: Option<(u64, u64)>,
    /// The listening socket once more, to wake the thread that waits on it.
    waker: UnixStream,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl Server {
    pub fn start(ask: Arc<dyn Fn(Wish) + Send + Sync>) -> Option<Self> {
        Self::start_at(socket_path(), ask)
    }

    fn start_at(path: PathBuf, ask: Arc<dyn Fn(Wish) + Send + Sync>) -> Option<Self> {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _turn = turn(&path);
        if path.exists() {
            // Do not hijack a socket held by an already-running player.
            if UnixStream::connect(&path).is_ok() {
                return None;
            }
            let _ = fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path).ok()?;
        let waker = UnixStream::from(OwnedFd::from(listener.try_clone().ok()?));
        let state = Arc::new(Mutex::new(State {
            facts: Facts::default(),
            clock: Clock::stopped(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let shared = state.clone();
        let stopped = stop.clone();
        thread::Builder::new()
            .name("control".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = stream else {
                        // Out of descriptors, for one, which asking again at
                        // once would not mend.
                        thread::sleep(Duration::from_millis(100));
                        continue;
                    };
                    // Whoever asked has gone away. The next one may not have.
                    let _ = handle(stream, &shared, &*ask);
                }
            })
            .ok()?;
        Some(Server {
            file: inode(&path),
            path,
            waker,
            state,
            stop,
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
        // The path may be gone, or lead to another player by now. The thread is
        // not waited for, since a client that says nothing could hold it.
        let _ = self.waker.shutdown(Shutdown::Both);
        let _turn = turn(&self.path);
        if self.file.is_some() && inode(&self.path) == self.file {
            // The next player also takes away one that is left behind.
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Players look at the socket and replace it one after the other, for as long
/// as this is kept. Where there can be no lock, two at once are a rare matter.
fn turn(path: &Path) -> Option<fs::File> {
    let file = fs::File::create(path.with_extension("lock")).ok()?;
    file.lock().ok()?;
    Some(file)
}

fn inode(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

fn handle(mut stream: UnixStream, state: &Mutex<State>, ask: &(dyn Fn(Wish) + Send + Sync)) -> Result<()> {
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let mut line = String::new();
    BufReader::new(stream.try_clone()?.take(LONGEST)).read_line(&mut line)?;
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
                let delta = number(raw).context("invalid relative seek")?;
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
                current + number(raw).context("invalid volume delta")?
            } else {
                number(raw).context("invalid volume level")?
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
    let secs = match raw.split_once(':') {
        Some((min, sec)) => number(min)? * 60.0 + number(sec)?,
        None => number(raw)?,
    };
    ensure!(secs.is_finite(), "{raw:?} is not a time");
    Ok(secs)
}

/// Rust also reads `nan` and `inf` as numbers, and no volume or place is that.
fn number(raw: &str) -> Result<f64> {
    let number: f64 = raw.parse()?;
    ensure!(number.is_finite(), "{raw:?} is not a number");
    Ok(number)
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
    use crate::folder::Folder;

    #[test]
    fn parses_control_commands() {
        assert!(parse_clock("1e307:0").is_err());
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
        for no_number in [
            "volume nan",
            "volume +nan",
            "volume inf",
            "seek +nan",
            "seek -inf",
            "seek 1:nan",
        ] {
            assert!(parse_wish(no_number, &facts).is_err(), "{no_number}");
        }
    }

    #[test]
    fn of_players_that_begin_at_once_one_gets_the_socket() {
        let folder = Folder::new("mutty-control-race");
        for _ in 0..20 {
            let path = folder.join("sock");
            // Left behind by one that was killed.
            drop(UnixListener::bind(&path).unwrap());
            let players: Vec<_> = (0..8)
                .map(|_| {
                    let path = path.clone();
                    thread::spawn(move || Server::start_at(path, Arc::new(|_| {})))
                })
                .collect();
            let players: Vec<_> = players.into_iter().filter_map(|p| p.join().unwrap()).collect();
            assert_eq!(players.len(), 1);
            assert!(send_to(&path, "status").is_ok());
        }
    }

    #[test]
    fn a_player_takes_away_no_socket_but_its_own() {
        let folder = Folder::new("mutty-control");
        let path = folder.join("sock");
        let start = || Server::start_at(path.clone(), Arc::new(|_| {})).unwrap();
        let first = start();
        fs::remove_file(&path).unwrap();
        let second = start();
        drop(first);
        assert!(send_to(&path, "status").unwrap().contains("Stopped"));
        drop(second);
        assert!(!path.exists());
    }
}
