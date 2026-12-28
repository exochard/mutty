//! Opt-in lyrics: sidecar `.lrc` files first, local cache next, and LRCLIB
//! (`/api/get` then `/api/search`) only when the lyrics pane is turned on.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use ureq::Agent;
use ureq::config::IpFamily;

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
            base_url,
            retry_until: None,
        }
    }

    /// Look up lyrics for `song`: sidecar `.lrc` first, then cache, then LRCLIB.
    /// Returns `(lyrics, is_local)`.
    pub fn fetch(&mut self, song: &Song, force_refresh: bool) -> Result<(Lyrics, bool)> {
        if !song.on_phone()
            && let Some(local) = read_sidecar(&song.path)
        {
            return Ok((local, true));
        }
        let key = cache_key(song);
        let mut cache = self.load_cache();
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
        cache.insert(key, fetched.clone());
        let _ = self.save_cache(&cache);
        Ok((fetched, false))
    }

    fn load_cache(&self) -> HashMap<CacheKey, Lyrics> {
        let entries: Vec<(CacheKey, Lyrics)> = read_kept(&self.cache, VERSION).unwrap_or_default();
        entries.into_iter().collect()
    }

    fn save_cache(&self, cache: &HashMap<CacheKey, Lyrics>) -> Result<()> {
        let entries: Vec<(&CacheKey, &Lyrics)> = cache.iter().collect();
        write_whole(&self.cache, &pack(VERSION, &entries)?)
    }

    fn agent(&self) -> Agent {
        Agent::config_builder()
            .ip_family(IpFamily::Ipv4Only)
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
    let text = fs::read_to_string(&lrc).ok()?;
    let synced = parse_lrc(&text);
    if !synced.is_empty() {
        return Some(Lyrics::Synced(synced));
    }
    let plain = parse_plain(&text);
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
            if let Ok(ms) = inner.trim().parse::<f64>() {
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
    Some(mins * 60.0 + secs)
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
    use crate::library::by_place;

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
