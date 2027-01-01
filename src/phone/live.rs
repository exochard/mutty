//! Wired Android live audio via scrcpy's `raw_stream` PCM socket, metadata
//! from `dumpsys`, and remote keys via `cmd media_session dispatch`.

use std::collections::VecDeque;
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rustix::fs::{OFlags, fcntl_setfl};
use rustix::pipe::pipe;

use super::{Cleanup, adb};
use crate::text::clean;

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const BITS_PER_SAMPLE: u16 = 16;
/// 20 ms of 48 kHz stereo s16le = 3840 bytes.
const CHUNK_BYTES: usize = 3840;
/// Recent RMS bars retained for the live waveform (~5 seconds at 50 Hz).
const LEVEL_BARS: usize = 250;

pub type LiveLevels = Arc<Mutex<VecDeque<f32>>>;

/// Which Android audio source scrcpy captures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioSource {
    /// Captures all device audio and mutes phone speakers (Android 11+).
    #[default]
    Output,
    /// Duplicates app playback while keeping the phone playing aloud (Android 13+).
    Playback,
}

impl AudioSource {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "output" => Ok(AudioSource::Output),
            "playback" => Ok(AudioSource::Playback),
            other => bail!("phone.audio_source: expected \"output\" or \"playback\", got {other:?}"),
        }
    }

    fn scrcpy_args(self) -> (&'static str, &'static str) {
        match self {
            AudioSource::Output => ("output", "false"),
            AudioSource::Playback => ("playback", "true"),
        }
    }
}

/// Safe, fixed set of remote media actions sent to `cmd media_session dispatch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKey {
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
}

impl MediaKey {
    fn word(self) -> &'static str {
        match self {
            MediaKey::PlayPause => "play-pause",
            MediaKey::Play => "play",
            MediaKey::Pause => "pause",
            MediaKey::Next => "next",
            MediaKey::Previous => "previous",
        }
    }
}

/// What the phone reports as playing right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PhoneTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    pub position_secs: f64,
    pub playing: bool,
}

/// Streaming 44-byte RIFF/WAV header for 48 kHz stereo signed 16-bit PCM.
pub fn wav_header_48k_stereo_s16le() -> [u8; 44] {
    let byte_rate = SAMPLE_RATE * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE / 8);
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&CHANNELS.to_le_bytes());
    h[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    h
}

/// Detect installed scrcpy version (`scrcpy X.Y`) because the server rejects mismatches.
pub fn detect_scrcpy_version() -> Result<String> {
    let out = Command::new("scrcpy")
        .arg("--version")
        .output()
        .context("scrcpy is not installed (needed for wired phone live audio)")?;
    let text = String::from_utf8_lossy(&out.stdout);
    parse_scrcpy_version(&text).context("could not parse scrcpy version")
}

fn parse_scrcpy_version(text: &str) -> Option<String> {
    let line = text.lines().next()?.trim();
    let rest = line.strip_prefix("scrcpy ")?;
    let ver = rest.split_whitespace().next()?;
    (!ver.is_empty() && ver.bytes().all(|b| b.is_ascii_digit() || b == b'.')).then(|| ver.to_string())
}

/// Send a remote media key to the phone.
pub fn dispatch(addr: SocketAddr, serial: &str, key: MediaKey) -> Result<()> {
    let _ = adb::exec(addr, serial, &format!("cmd media_session dispatch {}", key.word()))?;
    Ok(())
}

/// Read the phone's device model name cleanly.
pub fn model_name(addr: SocketAddr, serial: &str) -> String {
    adb::exec(addr, serial, "getprop ro.product.model")
        .ok()
        .map(|b| clean(&String::from_utf8_lossy(&b)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Android phone".into())
}

/// Query current track metadata from `dumpsys media_session` (fast, ~50 ms).
pub fn query_track(addr: SocketAddr, serial: &str) -> Option<PhoneTrack> {
    let raw = adb::exec(addr, serial, "dumpsys media_session").ok()?;
    let mut track = parse_media_session(&String::from_utf8_lossy(&raw))?;
    if (track.artist.is_empty() || track.album.is_empty() || track.duration_secs <= 0.0)
        && let Ok(bt_raw) = adb::exec(addr, serial, "dumpsys bluetooth_manager")
        && let Some(bt) = parse_bluetooth_manager(&String::from_utf8_lossy(&bt_raw))
    {
        complete(&mut track, bt);
    }
    Some(track)
}

/// Take from Bluetooth what the session leaves open, as long as that is about the
/// same song. It can still be about the one before.
fn complete(track: &mut PhoneTrack, bt: PhoneTrack) {
    /// What follows a name at the start of a description.
    fn after<'a>(text: &'a str, name: &str) -> Option<&'a str> {
        let rest = text.strip_prefix(name)?;
        if rest.is_empty() {
            Some(rest)
        } else {
            rest.strip_prefix(", ")
        }
    }
    let told = [&track.title, &track.artist, &track.album].map(String::as_str);
    let told = told
        .into_iter()
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let rest = if told.is_empty() {
        Some("")
    } else {
        after(&told, &bt.title)
    };
    let album = rest.and_then(|rest| {
        if rest.is_empty() {
            Some(rest)
        } else {
            after(rest, &bt.artist)
        }
    });
    let Some(album) = album else { return };
    *track = PhoneTrack {
        album: if album.is_empty() { bt.album } else { album.to_string() },
        title: bt.title,
        artist: bt.artist,
        duration_secs: bt.duration_secs,
        ..*track
    };
}

/// Title, artist and album as Android joins them, with "null" for what is not known.
/// With more commas than that nobody says whose they are. Several artists are the
/// usual reason.
fn described(text: &str) -> [String; 3] {
    let parts: Vec<&str> = text.split(", ").collect();
    let name = |parts: &[&str]| {
        Some(clean(&parts.join(", ")))
            .filter(|name| name != "null")
            .unwrap_or_default()
    };
    match &parts[..] {
        [title @ .., "null", album] if !title.is_empty() => [name(title), String::new(), name(&[album])],
        [title, artist @ .., album] if !artist.is_empty() => [name(&[title]), name(artist), name(&[album])],
        [title, artist @ ..] => [name(&[title]), name(artist), String::new()],
        [] => Default::default(),
    }
}

/// Parse untrusted `dumpsys media_session` output for active session state & description.
pub fn parse_media_session(raw: &str) -> Option<PhoneTrack> {
    let mut best: Option<PhoneTrack> = None;
    let mut in_active = false;
    let mut current = PhoneTrack::default();
    let mut has_data = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.contains("active=true") {
            if has_data && best.as_ref().is_none_or(|b| !b.playing && current.playing) {
                best = Some(current);
            }
            in_active = true;
            current = PhoneTrack::default();
            has_data = false;
            continue;
        }
        if trimmed.contains("active=false") {
            if in_active && has_data && best.as_ref().is_none_or(|b| !b.playing && current.playing) {
                best = Some(std::mem::take(&mut current));
            }
            in_active = false;
            has_data = false;
            continue;
        }
        if !in_active {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("state=PlaybackState {") {
            if let Some(state_str) = field_between(rest, "state=", ",") {
                current.playing = state_str.contains("PLAYING") || state_str == "3";
                has_data = true;
            }
            if let Some(pos_str) = field_between(rest, "position=", ",")
                && let Ok(ms) = pos_str.trim().parse::<i64>()
                && ms >= 0
            {
                current.position_secs = ms as f64 / 1000.0;
            }
        } else if let Some(desc) = trimmed.strip_prefix("metadata:")
            && let Some((_, rest)) = desc.split_once("description=")
        {
            [current.title, current.artist, current.album] = described(rest);
            has_data |= !current.title.is_empty();
        }
    }
    if in_active && has_data && best.as_ref().is_none_or(|b| !b.playing && current.playing) {
        best = Some(current);
    }
    best
}

/// Parse `dumpsys bluetooth_manager` metadata fields as fallback enrichment.
pub fn parse_bluetooth_manager(raw: &str) -> Option<PhoneTrack> {
    let mut track = PhoneTrack::default();
    let mut found = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed
            .strip_prefix("Title:")
            .or_else(|| trimmed.strip_prefix("title="))
        {
            let v = clean(v);
            if !v.is_empty() {
                track.title = v;
                found = true;
            }
        } else if let Some(v) = trimmed
            .strip_prefix("Artist:")
            .or_else(|| trimmed.strip_prefix("artist="))
        {
            let v = clean(v);
            if !v.is_empty() {
                track.artist = v;
                found = true;
            }
        } else if let Some(v) = trimmed
            .strip_prefix("Album:")
            .or_else(|| trimmed.strip_prefix("album="))
        {
            let v = clean(v);
            if !v.is_empty() {
                track.album = v;
                found = true;
            }
        } else if let Some(v) = trimmed
            .strip_prefix("Duration:")
            .or_else(|| trimmed.strip_prefix("duration="))
            && let Ok(ms) = v.trim().trim_end_matches("ms").trim().parse::<u64>()
        {
            track.duration_secs = ms as f64 / 1000.0;
        }
    }
    found.then_some(track)
}

fn field_between<'a>(text: &'a str, key: &str, end: &str) -> Option<&'a str> {
    let (_, after) = text.split_once(key)?;
    Some(after.split(end).next().unwrap_or(after).trim())
}

/// A running live PCM stream from a wired Android phone into an OS pipe (`OwnedFd`).
pub struct LiveSession {
    addr: SocketAddr,
    pub(super) serial: String,
    jar: String,
    cleanup: Cleanup,
    stop: Arc<AtomicBool>,
    pause: bool,
    server_thread: Option<JoinHandle<()>>,
    pump_thread: Option<JoinHandle<()>>,
}

impl LiveSession {
    /// Push scrcpy server, start raw audio capture, and return `(session, read_fd, levels)`.
    pub(super) fn start(
        addr: SocketAddr,
        serial: &str,
        scrcpy_server_path: &Path,
        version: &str,
        source: AudioSource,
        stop: Arc<AtomicBool>,
        cleanup: Cleanup,
    ) -> Result<(Self, OwnedFd, LiveLevels)> {
        let jar = fs::read(scrcpy_server_path)
            .with_context(|| format!("could not read scrcpy server at {}", scrcpy_server_path.display()))?;
        let scid = format!("{:08x}", (RandomState::new().hash_one(0) as u32) & 0x7FFF_FFFF);
        if stop.load(Ordering::Relaxed) {
            bail!("connection cancelled");
        }
        // A cancelled start may still be cleaning up when the next one begins.
        let remote = format!("/data/local/tmp/mutty-{scid}.jar");
        let mut session = Self {
            addr,
            serial: serial.to_string(),
            jar: remote.clone(),
            cleanup,
            stop: stop.clone(),
            pause: false,
            server_thread: None,
            pump_thread: None,
        };
        adb::push_bytes(addr, serial, &jar, &remote, 0o644)?;
        if stop.load(Ordering::Relaxed) {
            bail!("connection cancelled");
        }
        let (audio_source, audio_dup) = source.scrcpy_args();
        let cmd = format!(
            "CLASSPATH={remote} app_process / com.genymobile.scrcpy.Server {version} \
             scid={scid} log_level=error raw_stream=true tunnel_forward=true \
             video=false control=false audio_codec=raw audio_source={audio_source} \
             audio_dup={audio_dup} cleanup=false"
        );
        let server_stream = adb::spawn_exec(addr, serial, &cmd)?;
        let stop_server = stop.clone();
        session.server_thread = Some(
            thread::Builder::new()
                .name("phone-scrcpy".into())
                .spawn(move || drain_until_stop(server_stream, &stop_server))?,
        );

        let socket_name = format!("scrcpy_{scid}");
        let audio_sock = connect_audio_socket(addr, serial, &socket_name, &stop)?;
        audio_sock.set_read_timeout(Some(Duration::from_millis(250)))?;

        let (read_fd, write_fd) = pipe().context("could not create PCM pipe")?;
        fcntl_setfl(&write_fd, OFlags::NONBLOCK)?;
        let levels: LiveLevels = Arc::new(Mutex::new(VecDeque::with_capacity(LEVEL_BARS)));
        let levels_pump = levels.clone();
        let stop_pump = stop.clone();
        session.pump_thread = Some(
            thread::Builder::new()
                .name("phone-pcm".into())
                .spawn(move || pump_pcm(audio_sock, write_fd, levels_pump, &stop_pump))?,
        );

        Ok((session, read_fd, levels))
    }

    pub fn stop_and_pause(mut self) {
        self.pause = true;
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let addr = self.addr;
        let serial = std::mem::take(&mut self.serial);
        let jar = std::mem::take(&mut self.jar);
        let pause = self.pause;
        let workers = [self.pump_thread.take(), self.server_thread.take()];
        let cleanup = move || {
            // A disconnected phone may reject either request. Still release
            // both local workers and try to remove this session's helper.
            if pause {
                let _ = dispatch(addr, &serial, MediaKey::Pause);
            }
            let _ = adb::exec(addr, &serial, &format!("rm -f {jar}"));
            for worker in workers.into_iter().flatten() {
                // A worker that panicked has already reported through the panic hook.
                let _ = worker.join();
            }
        };
        if let Ok(worker) = thread::Builder::new().name("phone-cleanup".into()).spawn(cleanup) {
            self.cleanup.track(worker);
        }
    }
}

fn connect_audio_socket(addr: SocketAddr, serial: &str, name: &str, stop: &AtomicBool) -> Result<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
        if let Ok(sock) = adb::open_abstract(addr, serial, name) {
            return Ok(sock);
        }
        thread::sleep(Duration::from_millis(80));
    }
    bail!("timed out waiting for phone audio socket {name}")
}

fn drain_until_stop(mut stream: TcpStream, stop: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buf = [0u8; 1024];
    while !stop.load(Ordering::Relaxed) {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
}

fn pump_pcm(mut sock: impl Read, write_fd: OwnedFd, levels: LiveLevels, stop: &AtomicBool) {
    let mut writer = fs::File::from(write_fd);
    if writer.write_all(&wav_header_48k_stereo_s16le()).is_err() {
        return;
    }
    let mut buf = [0u8; CHUNK_BYTES];
    let mut carry = 0;
    while !stop.load(Ordering::Relaxed) {
        match sock.read(&mut buf[carry..]) {
            Ok(0) => break,
            Ok(n) => {
                let filled = carry + n;
                let n = filled - filled % 2;
                carry = filled - n;
                if n == 0 {
                    continue;
                }
                let rms = pcm_rms(&buf[..n]);
                if let Ok(mut guard) = levels.lock() {
                    if guard.len() >= LEVEL_BARS {
                        guard.pop_front();
                    }
                    guard.push_back(rms);
                }
                // mpv can stop reading before it closes the fd. Never wait
                // indefinitely on a full pipe while the player joins this thread.
                let mut left = &buf[..n];
                while !left.is_empty() && !stop.load(Ordering::Relaxed) {
                    match writer.write(left) {
                        Ok(0) => return,
                        Ok(wrote) => left = &left[wrote..],
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                        Err(_) => return,
                    }
                }
                if carry != 0 {
                    buf[0] = buf[n];
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(_) => break,
        }
    }
}

fn pcm_rms(bytes: &[u8]) -> f32 {
    let samples = bytes.len() / 2;
    if samples == 0 {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for pair in bytes.as_chunks::<2>().0 {
        let s = i16::from_le_bytes(*pair) as f64 / 32768.0;
        sum_sq += s * s;
    }
    ((sum_sq / samples as f64).sqrt() as f32 * 2.2).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;
    use crate::folder::Folder;

    fn read_req(stream: &mut TcpStream) -> String {
        let mut len = [0u8; 4];
        stream.read_exact(&mut len).unwrap();
        let n = usize::from_str_radix(std::str::from_utf8(&len).unwrap(), 16).unwrap();
        let mut buf = vec![0u8; n];
        stream.read_exact(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn parses_media_session_and_bluetooth_metadata_safely() {
        let sample = "\
Sessions Stack - have 2 sessions:
  com.qobuz.music (userId=0)
    active=true
    state=PlaybackState {state=PLAYING(3), position=92500, buffered position=0, speed=1.0}
    metadata: size=4, description=Culling Voices\u{1b}[31m, TOOL, Fear Inoculum
  com.other.app (userId=0)
    active=false
    state=PlaybackState {state=PAUSED(2), position=0}
";
        let track = parse_media_session(sample).unwrap();
        assert!(track.playing);
        assert!((track.position_secs - 92.5).abs() < 1e-6);
        assert_eq!(track.title, "Culling Voices[31m");
        assert_eq!(track.artist, "TOOL");
        assert_eq!(track.album, "Fear Inoculum");

        let bt =
            parse_bluetooth_manager("Title: Pneuma\nArtist: TOOL\nAlbum: Fear Inoculum\nDuration: 713000ms\n").unwrap();
        assert_eq!(bt.title, "Pneuma");
        assert!((bt.duration_secs - 713.0).abs() < 1e-6);
    }

    /// What is shown while the phone tells these two things.
    fn shown(description: &str, bluetooth: &'static str) -> [String; 3] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let session = format!(
            "active=true\nstate=PlaybackState {{state=3, position=0}}\nmetadata: size=3, description={description}\n"
        );
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let phone = thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                if done.load(Ordering::Acquire) {
                    return;
                }
                read_req(&mut socket);
                socket.write_all(b"OKAY").unwrap();
                let is_session = read_req(&mut socket).ends_with("media_session");
                let told = if is_session { &session } else { bluetooth };
                socket.write_all(format!("OKAY{told}").as_bytes()).unwrap();
            }
        });
        let track = query_track(addr, "FAKE1").unwrap();
        stop.store(true, Ordering::Release);
        drop(TcpStream::connect(addr).unwrap());
        phone.join().unwrap();
        [track.title, track.artist, track.album]
    }

    #[test]
    fn a_comma_in_a_title_ends_nothing() {
        let bluetooth = "Title: Hello, Goodbye\nArtist: Beatles\nAlbum: Magical, Mystery\n";
        assert_eq!(
            shown("Hello, Goodbye, Beatles, Magical, Mystery", bluetooth),
            ["Hello, Goodbye", "Beatles", "Magical, Mystery"]
        );
        // Nobody says where the title ends, and nothing of it gets lost.
        assert_eq!(shown("Run, Mina, Otto, Tides", ""), ["Run", "Mina, Otto", "Tides"]);
        assert_eq!(shown("Hello, Goodbye, null, null", ""), ["Hello, Goodbye", "", ""]);
    }

    #[test]
    fn the_song_before_lends_nothing_to_this_one() {
        let bluetooth = "Title: Run\nArtist: Mina\nAlbum: Tides\nDuration: 9000ms\n";
        assert_eq!(shown("Hide, null, null", bluetooth), ["Hide", "", ""]);
        assert_eq!(shown("Run, null, null", bluetooth), ["Run", "Mina", "Tides"]);
        assert_eq!(shown("Run, Otto, null", bluetooth), ["Run", "Otto", ""]);
    }

    #[test]
    fn parses_scrcpy_version_and_wav_header() {
        assert_eq!(
            parse_scrcpy_version("scrcpy 5.2 <https://github.com/Genymobile/scrcpy>\n"),
            Some("5.2".into())
        );
        let h = wav_header_48k_stereo_s16le();
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(&h[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), 48_000);
    }

    #[test]
    fn odd_tcp_reads_keep_sample_boundaries_for_audio_and_meter() {
        let samples = [0x00, 0x20, 0x00, 0x20, 0x00, 0x20, 0x00, 0x20];
        let input = samples[..1].chain(&samples[1..3]).chain(&samples[3..]);
        let (reader, writer) = pipe().unwrap();
        let levels: LiveLevels = Arc::default();
        pump_pcm(input, writer, levels.clone(), &AtomicBool::new(false));
        let mut wav = Vec::new();
        fs::File::from(reader).read_to_end(&mut wav).unwrap();
        assert_eq!(&wav[44..], &samples);
        assert_eq!(*levels.lock().unwrap(), VecDeque::from([pcm_rms(&samples); 2]));
    }

    #[test]
    fn stop_and_drop_return_while_adb_and_the_pump_are_blocked() {
        for pause in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let (release, blocked) = std::sync::mpsc::channel();
            let (started, request) = std::sync::mpsc::channel();
            let adb = thread::spawn(move || {
                for _ in 0..(1 + usize::from(pause)) {
                    let (mut socket, _) = listener.accept().unwrap();
                    assert_eq!(read_req(&mut socket), "host:transport:FAKE1");
                    socket.write_all(b"OKAY").unwrap();
                    let command = read_req(&mut socket);
                    started.send(command).unwrap();
                    socket.write_all(b"OKAY").unwrap();
                    if pause {
                        blocked.recv().unwrap();
                    }
                }
            });
            let (finish, pump) = std::sync::mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let session = LiveSession {
                addr,
                serial: "FAKE1".into(),
                jar: "/data/local/tmp/mutty-test.jar".into(),
                cleanup: Cleanup::default(),
                stop: stop.clone(),
                pause: false,
                server_thread: None,
                pump_thread: Some(thread::spawn(move || pump.recv().unwrap())),
            };
            let (done, returned) = std::sync::mpsc::channel();
            let ui = thread::spawn(move || {
                if pause {
                    session.stop_and_pause();
                } else {
                    drop(session);
                }
                done.send(()).unwrap();
            });
            let first = request.recv_timeout(Duration::from_secs(2)).unwrap();
            let result = returned.recv_timeout(Duration::from_millis(500));
            finish.send(()).unwrap();
            if pause {
                release.send(()).unwrap();
                assert_eq!(first, "exec:cmd media_session dispatch pause");
                assert_eq!(
                    request.recv_timeout(Duration::from_secs(2)).unwrap(),
                    "exec:rm -f /data/local/tmp/mutty-test.jar"
                );
                release.send(()).unwrap();
            } else {
                assert_eq!(first, "exec:rm -f /data/local/tmp/mutty-test.jar");
            }
            ui.join().unwrap();
            adb.join().unwrap();
            assert!(stop.load(Ordering::Acquire));
            result.unwrap();
        }
    }

    #[test]
    fn stopping_with_a_full_pcm_pipe_releases_the_writer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (sock, _) = listener.accept().unwrap();
        let (reader, writer) = pipe().unwrap();
        fcntl_setfl(&writer, OFlags::NONBLOCK).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let levels: LiveLevels = Arc::default();
        let history = levels.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let pump = thread::spawn(move || {
            pump_pcm(sock, writer, history, &flag);
            tx.send(()).unwrap();
        });
        sender.write_all(&[0; 128 * 1024]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while levels.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        stop.store(true, Ordering::SeqCst);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(reader);
        pump.join().unwrap();
    }

    #[test]
    fn fake_adb_streams_live_pcm_into_wav_pipe_with_rms_levels() {
        let dir = Folder::new("mutty-phone-live");
        let fake_jar = dir.join("scrcpy-server");
        fs::write(&fake_jar, b"fake-server-jar").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            // 1. sync push
            let (mut s, _) = listener.accept().unwrap();
            assert_eq!(read_req(&mut s), "host:transport:FAKE1");
            s.write_all(b"OKAY").unwrap();
            assert_eq!(read_req(&mut s), "sync:");
            s.write_all(b"OKAY").unwrap();
            let mut hdr = [0u8; 8];
            s.read_exact(&mut hdr).unwrap();
            let spec_len = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
            let mut spec = vec![0u8; spec_len];
            s.read_exact(&mut spec).unwrap();
            loop {
                let mut cmd = [0u8; 8];
                s.read_exact(&mut cmd).unwrap();
                if &cmd[..4] == b"DATA" {
                    let n = u32::from_le_bytes(cmd[4..8].try_into().unwrap()) as usize;
                    let mut chunk = vec![0u8; n];
                    s.read_exact(&mut chunk).unwrap();
                } else {
                    break;
                }
            }
            s.write_all(b"OKAY\0\0\0\0").unwrap();
            drop(s);

            // 2. exec scrcpy server
            let (mut s_srv, _) = listener.accept().unwrap();
            assert_eq!(read_req(&mut s_srv), "host:transport:FAKE1");
            s_srv.write_all(b"OKAY").unwrap();
            let exec_cmd = read_req(&mut s_srv);
            assert!(exec_cmd.contains("raw_stream=true"));
            assert!(exec_cmd.contains("audio_source=output"));
            s_srv.write_all(b"OKAY").unwrap();

            // 3. localabstract audio stream (send 40 ms of 1 kHz tone)
            let (mut s_pcm, _) = listener.accept().unwrap();
            assert_eq!(read_req(&mut s_pcm), "host:transport:FAKE1");
            s_pcm.write_all(b"OKAY").unwrap();
            let abs = read_req(&mut s_pcm);
            assert!(abs.starts_with("localabstract:scrcpy_"));
            s_pcm.write_all(b"OKAY").unwrap();
            let mut pcm = Vec::with_capacity(CHUNK_BYTES * 2);
            for i in 0..(CHUNK_BYTES / 2) {
                let sample = ((i as f64 * 0.1).sin() * 16000.0) as i16;
                pcm.extend_from_slice(&sample.to_le_bytes());
                pcm.extend_from_slice(&sample.to_le_bytes());
            }
            s_pcm.write_all(&pcm).unwrap();
            drop(s_pcm);

            // 4. pause + cleanup exec calls on stop_and_pause
            for _ in 0..2 {
                if let Ok((mut s, _)) = listener.accept() {
                    let _ = read_req(&mut s);
                    let _ = s.write_all(b"OKAY");
                    let _ = read_req(&mut s);
                    let _ = s.write_all(b"OKAY");
                }
            }
            drop(s_srv);
        });

        let (session, read_fd, levels) = LiveSession::start(
            addr,
            "FAKE1",
            &fake_jar,
            "5.2",
            AudioSource::Output,
            Arc::default(),
            Cleanup::default(),
        )
        .unwrap();
        let mut reader = fs::File::from(read_fd);
        let mut wav = [0u8; 44];
        reader.read_exact(&mut wav).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        let mut pcm = vec![0u8; CHUNK_BYTES];
        reader.read_exact(&mut pcm).unwrap();
        assert!(levels.lock().unwrap().iter().any(|&v| v > 0.1));

        session.stop_and_pause();
        server.join().unwrap();
    }
}
