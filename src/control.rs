//! Local Unix-socket control channel for headless control, Termux shortcuts,
//! and companion media-session bridges. Reuses the same `Wish` and `Facts`
//! contract as MPRIS.

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rustix::process::geteuid;
use serde_json::json;

use crate::command::Step;
use crate::config;
use crate::desktop::{Clock, Facts, Status, Wish};
use crate::library::lock;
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
        // Also a link that leads nowhere, which would be in the way.
        if fs::symlink_metadata(&path).is_ok() {
            // Do not hijack a socket held by an already-running player.
            if is_answered(&path) {
                return None;
            }
            let _ = fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path).ok()?;
        // Whatever the umask lets others do, the player is its owner's alone.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).ok()?;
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
    lock(&path.with_extension("lock")).ok()
}

fn inode(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// The process at the other end. Not through rustix, whose type for the number of a
/// process has no room for the zero that one in another container has.
fn peer(stream: &UnixStream) -> std::io::Result<libc::ucred> {
    let mut peer = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut size = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the descriptor is open, and the kernel writes no more than `size`
    // bytes, all of them plain numbers.
    let done = unsafe {
        let peer = (&raw mut peer).cast();
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, peer, &mut size)
    };
    match done {
        0 => Ok(peer),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Whether the one at the other end is the user who runs this player.
fn is_ours(stream: &UnixStream) -> Result<bool> {
    Ok(peer(stream)?.uid == geteuid().as_raw())
}

fn handle(mut stream: UnixStream, state: &Mutex<State>, ask: &(dyn Fn(Wish) + Send + Sync)) -> Result<()> {
    // Between the making of the socket and its closing to others, one of them may
    // have come in.
    ensure!(is_ours(&stream)?, "not from the owner of this player");
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let mut line = Vec::new();
    // Without a descriptor more: a player that has none left answers all the same,
    // or the next one would take it for dead.
    BufReader::new((&stream).take(LONGEST + 1)).read_until(b'\n', &mut line)?;
    if line.len() as u64 > LONGEST {
        // Its beginning may well be another command.
        writeln!(stream, "err: longer than any command")?;
        return Ok(());
    }
    let line = String::from_utf8_lossy(&line);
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
    let takes = usize::from(matches!(head.as_str(), "seek" | "volume" | "shuffle" | "repeat"));
    let given = cmd.split_whitespace().skip(1).count();
    let wish = match head.as_str() {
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
            if raw.starts_with('+') || raw.starts_with('-') {
                // From what it is by then, which these facts may not tell yet.
                Ok(Wish::VolumeBy(number(raw).context("invalid volume delta")?))
            } else {
                let level = number(raw).context("invalid volume level")?;
                Ok(Wish::Volume((level / 100.0).clamp(0.0, 1.0)))
            }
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
    };
    ensure!(wish.is_err() || given <= takes, "{cmd:?} says more than {head} takes");
    wish
}

fn parse_clock(raw: &str) -> Result<f64> {
    let secs = match raw.split_once(':') {
        Some((min, sec)) => {
            let (min, sec) = (number(min)?, number(sec)?);
            ensure!(min >= 0.0 && sec >= 0.0, "{raw:?} is not a time");
            min * 60.0 + sec
        }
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

/// Whether a player listens there. A connection alone does not tell: a child that
/// a player was starting when it was killed keeps the socket open for a moment.
fn is_answered(path: &Path) -> bool {
    match send_to(path, "status") {
        Ok(reply) => !reply.is_empty(),
        // One that is busy has only not answered yet.
        Err(why) => why
            .downcast_ref::<std::io::Error>()
            .is_none_or(|why| matches!(why.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)),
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
        assert!(matches!(
            parse_wish("volume +10", &facts).unwrap(),
            Wish::VolumeBy(10.0)
        ));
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
        for too_much in ["quit nothing", "next 3", "volume 50 60", "repeat one two"] {
            assert!(parse_wish(too_much, &facts).is_err(), "{too_much}");
        }
        assert_eq!(parse_clock("1:30").unwrap(), 90.0);
        assert!(parse_clock("1:-30").is_err());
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
    fn a_socket_that_nobody_answers_is_not_in_the_way() {
        let folder = Folder::new("mutty-control-child");
        let path = folder.join("sock");
        // As a child has it that a player was starting when it was killed.
        let listener = UnixListener::bind(&path).unwrap();
        let child = thread::spawn(move || {
            // It is gone once somebody has asked, whoever that is.
            let asked = listener.accept();
            drop(listener);
            drop(asked);
        });
        let player = Server::start_at(path.clone(), Arc::new(|_| {}));
        child.join().unwrap();
        assert!(player.is_some());
        assert!(send_to(&path, "status").is_ok());
        assert!(Server::start_at(path, Arc::new(|_| {})).is_none());
    }

    #[test]
    fn a_command_cut_short_is_no_command() {
        let folder = Folder::new("mutty-control-long");
        let path = folder.join("sock");
        let (tx, asked) = std::sync::mpsc::channel();
        let ask = Arc::new(move |_| tx.send(()).unwrap());
        let _player = Server::start_at(path.clone(), ask).unwrap();
        let long = format!("volume {}50", " ".repeat(LONGEST as usize - 8));
        assert!(send_to(&path, &long).is_err());
        assert!(asked.try_recv().is_err());
        assert_eq!(send_to(&path, "volume 50").unwrap(), "ok");
        assert!(asked.try_recv().is_ok());
    }

    #[test]
    fn a_link_that_leads_nowhere_is_not_in_the_way_and_nobody_else_gets_in() {
        let folder = Folder::new("mutty-control-link");
        let path = folder.join("sock");
        std::os::unix::fs::symlink(folder.join("gone"), &path).unwrap();
        let _player = Server::start_at(path.clone(), Arc::new(|_| {})).unwrap();
        assert!(send_to(&path, "status").is_ok());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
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
