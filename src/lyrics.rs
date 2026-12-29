//! Opt-in lyrics: sidecar `.lrc` files first, local cache next, and LRCLIB
//! (`/api/get` then `/api/search`) only when the lyrics pane is turned on.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::TaggedFileExt;
use lofty::id3::v2::{Frame, Id3v2Tag, SyncTextContentType, SynchronizedTextFrame, TimestampFormat};
use lofty::tag::{ItemKey, TagType};
use serde::{Deserialize, Serialize};
use ureq::Agent;

use crate::library::{Song, pack, read_kept, write_whole};
use crate::text::{clean, fold};

const VERSION: u32 = 1;
const LRCLIB_URL: &str = "https://lrclib.net";
const USER_AGENT: &str = concat!("mutty/", env!("CARGO_PKG_VERSION"));
const TIMEOUT: Duration = Duration::from_secs(8);
const DURATION_TOLERANCE: f64 = 15.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LyricLine {
    pub at: f64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Lyrics {
    Synced(Vec<LyricLine>),
    Plain(Vec<String>),
    Instrumental,
    NotFound,
}

impl Lyrics {
    pub fn line_count(&self) -> usize {
        match self {
            Self::Synced(lines) => lines.len(),
            Self::Plain(lines) => lines.len(),
            Self::Instrumental | Self::NotFound => 0,
        }
    }

    /// Index of the active line at `secs` for synced lyrics.
    pub fn active(&self, secs: f64) -> Option<usize> {
        let Lyrics::Synced(lines) = self else { return None };
        let after = lines.partition_point(|line| line.at <= secs + 0.05);
        after.checked_sub(1)
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Lyrics::Synced(_) => "synced",
            Lyrics::Plain(_) => "plain",
            Lyrics::Instrumental => "instrumental",
            Lyrics::NotFound => "none",
        }
    }
}

#[derive(Clone, Debug)]
pub enum State {
    Loading,
    Ready { data: Lyrics, local: bool },
    Error(String),
}

type CacheKey = (String, String, u32);

/// Fetches and caches lyrics on demand.
pub struct Fetcher {
    cache: PathBuf,
    known: Option<HashMap<CacheKey, Lyrics>>,
    base_url: String,
    retry_until: Option<Instant>,
}

impl Fetcher {
    /// One writer owns both the cache and the server's retry deadline.
    pub fn worker(
        mut self,
        tell: impl Fn(PathBuf, Result<(Lyrics, bool)>) + Send + 'static,
    ) -> std::io::Result<mpsc::Sender<(Arc<Song>, bool)>> {
        let (send, requests) = mpsc::channel::<(Arc<Song>, bool)>();
        std::thread::Builder::new().name("lyrics".into()).spawn(move || {
            for (song, force) in requests {
                tell(song.path.clone(), self.fetch(&song, force));
            }
        })?;
        Ok(send)
    }

    pub fn new(cache: PathBuf) -> Self {
        Self::with_url(cache, LRCLIB_URL.to_string())
    }

    pub fn with_url(cache: PathBuf, base_url: String) -> Self {
        Fetcher {
            cache,
            known: None,
            base_url,
            retry_until: None,
        }
    }

    /// Look up lyrics for `song`: sidecar `.lrc` first, then cache, then LRCLIB.
    /// Returns `(lyrics, is_local)`.
    pub fn fetch(&mut self, song: &Song, force_refresh: bool) -> Result<(Lyrics, bool)> {
        if !song.on_phone()
            && let Some(local) = read_sidecar(&song.path).or_else(|| embedded(song))
        {
            return Ok((local, true));
        }
        let key = cache_key(song);
        let cache = self.known.get_or_insert_with(|| {
            let entries: Vec<(CacheKey, Lyrics)> = read_kept(&self.cache, VERSION).unwrap_or_default();
            entries
                .into_iter()
                .filter(|(_, lyrics)| *lyrics != Lyrics::NotFound)
                .collect()
        });
        if !force_refresh && let Some(cached) = cache.get(&key) {
            return Ok((cached.clone(), false));
        }
        if let Some(until) = self.retry_until {
            let now = Instant::now();
            if until > now {
                let wait = (until - now).as_secs().max(1);
                bail!("rate limited (retry in {wait}s)");
            }
        }
        let fetched = self.query_lrclib(song)?;
        if fetched != Lyrics::NotFound {
            let cache = self.known.get_or_insert_with(HashMap::new);
            cache.insert(key, fetched.clone());
            let entries: Vec<_> = cache.iter().collect();
            // A failed write leaves this worker's copy available.
            let _ = pack(VERSION, &entries).and_then(|bytes| write_whole(&self.cache, &bytes));
        }
        Ok((fetched, false))
    }

    fn agent(&self) -> Agent {
        Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .build()
            .into()
    }

    fn query_lrclib(&mut self, song: &Song) -> Result<Lyrics> {
        let agent = self.agent();
        let artist = song.artist.trim();
        let title = song.title.trim();
        if title.is_empty() {
            return Ok(Lyrics::NotFound);
        }

        // 1. Exact `/api/get` lookup.
        let mut url = format!(
            "{}/api/get?track_name={}&artist_name={}",
            self.base_url.trim_end_matches('/'),
            encode_query(title),
            encode_query(artist),
        );
        if !song.album.trim().is_empty() {
            url.push_str("&album_name=");
            url.push_str(&encode_query(song.album.trim()));
        }
        if song.secs > 1.0 {
            url.push_str(&format!("&duration={}", song.secs.round() as u32));
        }
        let mut resp = agent.get(&url).call().context("LRCLIB request failed")?;
        let status = resp.status().as_u16();
        if status == 429 {
            self.note_retry_after(&resp);
            bail!("LRCLIB rate limited");
        }
        if status == 200 {
            let body = resp.body_mut().read_to_string().context("invalid LRCLIB response")?;
            if let Ok(item) = serde_json::from_str::<LrcLibItem>(&body)
                && let Some(parsed) = parse_lrclib_item(&item)
            {
                return Ok(parsed);
            }
        }

        // 2. Fallback `/api/search?q=...`.
        let query = if artist.is_empty() {
            title.to_string()
        } else {
            format!("{artist} {title}")
        };
        let search_url = format!(
            "{}/api/search?q={}",
            self.base_url.trim_end_matches('/'),
            encode_query(&query)
        );
        let mut resp = agent.get(&search_url).call().context("LRCLIB search failed")?;
        let status = resp.status().as_u16();
        if status == 429 {
            self.note_retry_after(&resp);
            bail!("LRCLIB rate limited");
        }
        if status == 200 {
            let body = resp.body_mut().read_to_string().context("invalid LRCLIB search")?;
            if let Ok(items) = serde_json::from_str::<Vec<LrcLibItem>>(&body)
                && let Some(best) = pick_best(&items, song)
                && let Some(parsed) = parse_lrclib_item(best)
            {
                return Ok(parsed);
            }
        }

        Ok(Lyrics::NotFound)
    }

    fn note_retry_after<T>(&mut self, resp: &ureq::http::Response<T>) {
        let secs = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(30)
            .min(300);
        self.retry_until = Some(Instant::now() + Duration::from_secs(secs));
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcLibItem {
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    synced_lyrics: Option<String>,
    #[serde(default)]
    plain_lyrics: Option<String>,
}

fn parse_lrclib_item(item: &LrcLibItem) -> Option<Lyrics> {
    if item.instrumental {
        return Some(Lyrics::Instrumental);
    }
    if let Some(synced) = item.synced_lyrics.as_deref().filter(|s| !s.trim().is_empty()) {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            return Some(Lyrics::Synced(lines));
        }
    }
    if let Some(plain) = item.plain_lyrics.as_deref().filter(|s| !s.trim().is_empty()) {
        let lines = parse_plain(plain);
        if !lines.is_empty() {
            return Some(Lyrics::Plain(lines));
        }
    }
    None
}

fn pick_best<'a>(items: &'a [LrcLibItem], song: &Song) -> Option<&'a LrcLibItem> {
    let want_title = fold(&song.title);
    let want_artist = fold(&song.artist);
    items
        .iter()
        .filter(|item| {
            item.instrumental
                || item.synced_lyrics.as_deref().is_some_and(|s| !s.trim().is_empty())
                || item.plain_lyrics.as_deref().is_some_and(|s| !s.trim().is_empty())
        })
        .filter(|item| {
            song.secs <= 1.0
                || item
                    .duration
                    .is_none_or(|d| (d - song.secs).abs() <= DURATION_TOLERANCE)
        })
        .max_by_key(|item| {
            let mut score = 0i32;
            let got_title = fold(&item.track_name);
            let got_artist = fold(&item.artist_name);
            if got_title == want_title {
                score += 100;
            } else if got_title.contains(&want_title) || want_title.contains(&got_title) {
                score += 40;
            }
            if !want_artist.is_empty() {
                if got_artist == want_artist {
                    score += 80;
                } else if got_artist.contains(&want_artist) || want_artist.contains(&got_artist) {
                    score += 30;
                }
            }
            if item.synced_lyrics.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                score += 20;
            }
            if let Some(d) = item.duration
                && song.secs > 1.0
            {
                score -= (d - song.secs).abs().round() as i32;
            }
            score
        })
}

fn cache_key(song: &Song) -> CacheKey {
    (fold(&song.artist), fold(&song.title), song.secs.round() as u32)
}

/// Read a sidecar `.lrc` file beside `audio_path` if present.
pub fn read_sidecar(audio_path: &Path) -> Option<Lyrics> {
    let lrc = audio_path.with_extension("lrc");
    let text = fs::read_to_string(&lrc).ok().or_else(|| {
        let name = lrc.file_name()?.as_encoded_bytes();
        fs::read_dir(lrc.parent()?).ok()?.flatten().find_map(|entry| {
            let path = entry.path();
            let base = path.file_name()?.as_encoded_bytes();
            if base.eq_ignore_ascii_case(name) && path.file_stem() == lrc.file_stem() {
                return fs::read_to_string(path).ok();
            }
            None
        })
    })?;
    parse_text(&text)
}

fn embedded(song: &Song) -> Option<Lyrics> {
    let options = ParseOptions::new().read_cover_art(false).read_properties(false);
    let file = crate::library::tags(&song.path, options, &crate::disk::Disk::default()).ok()??;
    let mut plain = None;
    for tag in file.tags() {
        if tag.tag_type() == TagType::Id3v2 {
            // Lofty keeps SYLT in the original frames alongside the generic tag.
            for frame in Id3v2Tag::from(tag.clone()) {
                if let Frame::Binary(binary) = frame
                    && binary.id().as_str() == "SYLT"
                    && let Ok(frame) = SynchronizedTextFrame::parse(&binary.data, ParsingMode::Relaxed, binary.flags())
                    && frame.content_type == SyncTextContentType::Lyrics
                    && !frame.content.is_empty()
                {
                    let seconds = match frame.timestamp_format {
                        TimestampFormat::MS => 0.001,
                        TimestampFormat::MPEG if song.format == "MP3" => {
                            let samples = match song.hertz {
                                32_000 | 44_100 | 48_000 => 1152.0,
                                8_000 | 11_025 | 12_000 | 16_000 | 22_050 | 24_000 => 576.0,
                                _ => continue,
                            };
                            samples / f64::from(song.hertz)
                        }
                        TimestampFormat::MPEG => continue,
                    };
                    let mut lines: Vec<_> = frame
                        .content
                        .into_iter()
                        .map(|(stamp, text)| LyricLine {
                            at: f64::from(stamp) * seconds,
                            text: clean(&text),
                        })
                        .collect();
                    lines.sort_by(|a, b| a.at.total_cmp(&b.at));
                    return Some(Lyrics::Synced(lines));
                }
            }
        }
        for item in tag.items() {
            if matches!(item.key(), ItemKey::Lyrics | ItemKey::UnsyncLyrics)
                && let Some(lyrics) = item.value().text().and_then(parse_text)
            {
                if matches!(lyrics, Lyrics::Synced(_)) {
                    return Some(lyrics);
                }
                plain.get_or_insert(lyrics);
            }
        }
    }
    plain
}

fn parse_text(text: &str) -> Option<Lyrics> {
    let synced = parse_lrc(text);
    if !synced.is_empty() {
        return Some(Lyrics::Synced(synced));
    }
    let plain = parse_plain(text);
    (!plain.is_empty()).then_some(Lyrics::Plain(plain))
}

/// Parse standard LRC `[mm:ss.xx]` timestamps, expanding multi-timestamp lines
/// and applying `[offset:ms]` when present.
pub fn parse_lrc(text: &str) -> Vec<LyricLine> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut offset_secs = 0.0f64;
    let mut lines = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        if rest.is_empty() {
            continue;
        }
        if let Some(inner) = rest.strip_prefix("[offset:").and_then(|s| s.strip_suffix(']')) {
            if let Ok(ms) = inner.trim().parse::<f64>()
                && ms.is_finite()
            {
                offset_secs = ms / 1000.0;
            }
            continue;
        }
        let mut stamps = Vec::new();
        while let Some(after_open) = rest.strip_prefix('[') {
            let Some((tag, after_close)) = after_open.split_once(']') else {
                break;
            };
            if let Some(secs) = parse_timestamp(tag) {
                stamps.push(secs);
                rest = after_close;
            } else {
                // Metadata tag like [ti:...], [ar:...]; skip the whole line if no stamps preceded it.
                if stamps.is_empty() {
                    rest = "";
                }
                break;
            }
        }
        if stamps.is_empty() {
            continue;
        }
        let lyric = clean(rest);
        for at in stamps {
            lines.push(LyricLine {
                at: (at - offset_secs).max(0.0),
                text: lyric.clone(),
            });
        }
    }
    lines.sort_by(|a, b| a.at.total_cmp(&b.at));
    lines
}

fn parse_timestamp(tag: &str) -> Option<f64> {
    let (min, sec) = tag.trim().split_once(':')?;
    let mins: f64 = min.parse().ok()?;
    let secs: f64 = sec.parse().ok()?;
    if mins < 0.0 || !(0.0..60.0).contains(&secs) {
        return None;
    }
    let at = mins * 60.0 + secs;
    at.is_finite().then_some(at)
}

fn parse_plain(text: &str) -> Vec<String> {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .map(clean)
        .collect()
}

fn encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            b => {
                use std::fmt::Write;
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;
    use crate::folder::Folder;
    use crate::library::by_place;

    #[test]
    fn lyric_requests_accept_ipv6() {
        let fetcher = Fetcher::new(PathBuf::new());
        assert!(matches!(
            fetcher.agent().config().ip_family(),
            ureq::config::IpFamily::Any
        ));
    }

    #[test]
    fn timestamps_and_offsets_must_be_finite() {
        for tag in ["NaN:01", "inf:05", "1e308:02", "01:NaN", "01:inf"] {
            assert_eq!(parse_timestamp(tag), None, "{tag}");
        }
        for offset in ["NaN", "inf", "-inf"] {
            let lines = parse_lrc(&format!("[offset:{offset}]\n[00:03]Line"));
            assert_eq!(lines[0].at, 3.0);
        }
    }

    #[test]
    fn mixed_case_sidecars_and_embedded_tags_are_local() {
        let dir = std::env::temp_dir().join(format!("mutty-embedded-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("song.flac");
        assert!(
            std::process::Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=d=1",
                    "-metadata",
                    "LYRICS=[00:00.5]One"
                ])
                .arg(&audio)
                .status()
                .unwrap()
                .success()
        );
        let mut fetcher = Fetcher::with_url(dir.join("cache"), "http://127.0.0.1:1".into());
        let song = by_place(&audio, &dir);
        let embedded = fetcher.fetch(&song, false);
        fs::write(dir.join("song.LrC"), "Sidecar").unwrap();
        let sidecar = fetcher.fetch(&song, false);
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            embedded.unwrap(),
            (
                Lyrics::Synced(vec![LyricLine {
                    at: 0.5,
                    text: "One".into()
                }]),
                true
            )
        );
        assert_eq!(sidecar.unwrap(), (Lyrics::Plain(vec!["Sidecar".into()]), true));
    }

    #[test]
    fn id3_lyrics_prefer_synchronised_lines_to_the_plain_text() {
        let dir = std::env::temp_dir().join(format!("mutty-id3-lyrics-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("song.mp3");
        assert!(
            std::process::Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=d=1",
                    "-id3v2_version",
                    "0"
                ])
                .arg(&audio)
                .status()
                .unwrap()
                .success()
        );
        let song = by_place(&audio, &dir);
        let mut fetcher = Fetcher::with_url(dir.join("cache"), "http://127.0.0.1:1".into());
        let original = fs::read(&audio).unwrap();
        let make_frame = |id: &[u8], data: &[u8]| {
            let mut frame = id.to_vec();
            frame.extend((data.len() as u32).to_be_bytes());
            frame.extend([0, 0]);
            frame.extend(data);
            frame
        };
        let mut frames = make_frame(b"USLT", b"\x03eng\0Plain lyrics");
        let write_file = |frames: &[u8]| {
            let mut bytes = b"ID3\x03\0\0\0\0\0".to_vec();
            bytes.push(frames.len() as u8);
            bytes.extend(frames);
            bytes.extend(&original);
            fs::write(&audio, bytes).unwrap();
        };
        write_file(&frames);
        let plain = fetcher.fetch(&song, false);
        frames.extend(make_frame(b"SYLT", b"\x03eng\x02\x01\0First line\0\0\0\x01\xf4"));
        write_file(&frames);
        let timed = fetcher.fetch(&song, false);
        write_file(&make_frame(b"SYLT", b"\x03eng\x01\x01\0Frame\0\0\0\0\x01"));
        let mpeg = fetcher.fetch(&crate::library::read_alone(&audio), false);
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            mpeg.unwrap(),
            (
                Lyrics::Synced(vec![LyricLine {
                    at: 1152.0 / 44100.0,
                    text: "Frame".into()
                }]),
                true
            )
        );
        assert_eq!(plain.unwrap(), (Lyrics::Plain(vec!["Plain lyrics".into()]), true));
        assert_eq!(
            timed.unwrap(),
            (
                Lyrics::Synced(vec![LyricLine {
                    at: 0.5,
                    text: "First line".into()
                }]),
                true
            )
        );
    }

    #[test]
    fn misses_are_retried_and_hits_survive_cache_removal() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for body in ["{}", "[]", r#"{"plainLyrics":"Found"}"#] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0; 2048];
                let _ = stream.read(&mut buf);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let folder = Folder::new("mutty-lyrics-retry");
        let cache = folder.join("lyrics");
        let song = by_place(Path::new("/nowhere/song.flac"), Path::new("/"));
        let mut fetcher = Fetcher::with_url(cache.clone(), format!("http://{addr}"));
        assert_eq!(fetcher.fetch(&song, false).unwrap().0, Lyrics::NotFound);
        let found = fetcher.fetch(&song, false).unwrap().0;
        assert_eq!(found, Lyrics::Plain(vec!["Found".into()]));
        server.join().unwrap();
        fs::remove_file(cache).unwrap();
        assert_eq!(fetcher.fetch(&song, false).unwrap().0, found);
    }

    #[test]
    fn parses_synced_lrc_with_multi_timestamps_and_offset() {
        let lrc = "\u{feff}[ti:Sample]\n\
            [offset:500]\n\
            [00:10.50][01:00.50]Chorus line\n\
            [00:05.50]First verse\n";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "First verse");
        assert!((lines[0].at - 5.0).abs() < 1e-6);
        assert_eq!(lines[1].text, "Chorus line");
        assert!((lines[1].at - 10.0).abs() < 1e-6);
        assert_eq!(lines[2].text, "Chorus line");
        assert!((lines[2].at - 60.0).abs() < 1e-6);
        let synced = Lyrics::Synced(lines);
        assert_eq!(synced.active(2.0), None);
        assert_eq!(synced.active(5.0), Some(0));
        assert_eq!(synced.active(15.0), Some(1));
        assert_eq!(synced.active(65.0), Some(2));
    }

    #[test]
    fn reads_sidecar_lrc_without_network() {
        let dir = std::env::temp_dir().join(format!("mutty-lrc-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("track.opus");
        fs::write(&audio, b"").unwrap();
        fs::write(dir.join("track.lrc"), "[00:01.00]Hello sidecar\n").unwrap();
        let song = Song {
            title: "Track".into(),
            artist: "Artist".into(),
            secs: 180.0,
            ..by_place(&audio, &dir)
        };
        let mut fetcher = Fetcher::with_url(dir.join("cache"), "http://127.0.0.1:1".into());
        let (lyrics, local) = fetcher.fetch(&song, false).unwrap();
        assert!(local);
        assert_eq!(
            lyrics,
            Lyrics::Synced(vec![LyricLine {
                at: 1.0,
                text: "Hello sidecar".into(),
            }])
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn queries_lrclib_caches_result_and_honours_retry_after() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                if i == 0 {
                    let body = r#"{"trackName":"Butter","artistName":"A Tribe Called Quest","duration":220,"syncedLyrics":"[00:04.00]Check out the vibe\n[00:08.00]Second line"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    let resp = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 5\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    stream.write_all(resp.as_bytes()).unwrap();
                }
            }
        });

        let dir = std::env::temp_dir().join(format!("mutty-lrclib-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let cache = dir.join("lyrics");
        let song = Song {
            title: "Butter".into(),
            artist: "A Tribe Called Quest".into(),
            album: "The Low End Theory".into(),
            secs: 220.0,
            ..by_place(Path::new("/nowhere/butter.opus"), Path::new("/"))
        };
        let mut fetcher = Fetcher::with_url(cache.clone(), format!("http://{addr}"));
        let (lyrics, local) = fetcher.fetch(&song, false).unwrap();
        assert!(!local);
        assert!(matches!(lyrics, Lyrics::Synced(ref l) if l.len() == 2));

        // Second call hits disk cache (no HTTP call).
        let mut fetcher2 = Fetcher::with_url(cache.clone(), "http://127.0.0.1:1".into());
        let (cached, _) = fetcher2.fetch(&song, false).unwrap();
        assert_eq!(cached, lyrics);

        // A forced refresh gets 429. Another request on the same worker must
        // honour the deadline even after the test server has gone away.
        let (tx, rx) = mpsc::channel();
        let worker = fetcher.worker(move |_, result| tx.send(result).unwrap()).unwrap();
        let song = Arc::new(song);
        worker.send((song.clone(), true)).unwrap();
        assert!(rx.recv().unwrap().unwrap_err().to_string().contains("rate limited"));
        server.join().unwrap();
        worker.send((song.clone(), true)).unwrap();
        assert!(rx.recv().unwrap().unwrap_err().to_string().contains("retry in"));
        worker.send((song, false)).unwrap();
        assert_eq!(rx.recv().unwrap().unwrap().0, lyrics);
        let _ = fs::remove_dir_all(dir);
    }
}
