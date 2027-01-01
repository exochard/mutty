//! Opt-in lyrics: sidecar `.lrc` files first, local cache next, and LRCLIB
//! (`/api/get` then `/api/search`) only when the lyrics pane is turned on.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::ffi::OsStrExt;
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

use crate::config;
use crate::library::{Song, UNKNOWN, lock, pack, read_kept, unpack, write_whole};
use crate::text::{clean, fold};

/// Up to 1 lyrics of other songs were kept as well.
const VERSION: u32 = 2;
const SHIFT_VERSION: u32 = 1;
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

    /// Seconds from `secs` until another line is the active one.
    pub fn next_change(&self, secs: f64) -> Option<f64> {
        let Lyrics::Synced(lines) = self else { return None };
        let next = lines.get(self.active(secs).map_or(0, |line| line + 1))?;
        Some(next.at - 0.05 - secs)
    }

    /// Have every line come `ms` later, or sooner when negative.
    pub fn shift(&mut self, ms: i32) {
        if let Lyrics::Synced(lines) = self {
            for line in lines {
                line.at += f64::from(ms) / 1000.0;
            }
        }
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
    Ready {
        /// With the shift already in its times.
        data: Lyrics,
        local: bool,
        /// By how many milliseconds the lines come later than they are marked.
        shift: i32,
    },
    Error(String),
}

/// Songs whose lines were shifted by hand, by the bytes of their paths.
type Shifts = HashMap<Vec<u8>, i32>;

fn shifts_file() -> PathBuf {
    config::base_dir("XDG_STATE_HOME", ".local/state").join("mutty/lyric-shifts")
}

fn read_shifts(file: &Path) -> Result<Shifts> {
    match fs::read(file) {
        Ok(bytes) => unpack(SHIFT_VERSION, &bytes).with_context(|| format!("cannot read {}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Shifts::new()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", file.display())),
    }
}

/// The shift that was kept for a song.
pub fn shift_of(song: &Path) -> Result<i32> {
    let shifts = read_shifts(&shifts_file())?;
    Ok(shifts.get(song.as_os_str().as_bytes()).copied().unwrap_or(0))
}

pub fn keep_shift(song: &Path, ms: i32) -> Result<()> {
    keep_shift_in(&shifts_file(), song, ms)
}

/// Another player may have shifted other songs since, so they are read again.
fn keep_shift_in(file: &Path, song: &Path, ms: i32) -> Result<()> {
    fs::create_dir_all(file.parent().context("no state folder")?)?;
    let _turn = lock(&file.with_extension("lock"))?;
    let mut shifts = read_shifts(file)?;
    let song = song.as_os_str().as_bytes();
    if ms == 0 {
        shifts.remove(song);
    } else {
        shifts.insert(song.to_vec(), ms);
    }
    write_whole(file, &pack(SHIFT_VERSION, &shifts)?)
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
        // Without an artist nothing tells one "Home" from another.
        if title.is_empty() || artist.is_empty() || artist == UNKNOWN {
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
                && is_same(&item, song)
                && let Some(parsed) = parse_lrclib_item(&item)
            {
                return Ok(parsed);
            }
        }

        // 2. Fallback `/api/search?q=...`, which finds only what has every word:
        // first with all artists, then with the first of several.
        let title = plain_title(title);
        for name in names(artist).iter().take(2) {
            let search_url = format!(
                "{}/api/search?q={}",
                self.base_url.trim_end_matches('/'),
                encode_query(&format!("{name} {title}"))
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

/// The letters and digits of a text as folded words, without "and", which is
/// often "&". A text of signs alone stays as it is.
fn words(text: &str) -> String {
    let folded = fold(text)
        .replace('\'', "")
        .replace('ß', "ss")
        .replace('æ', "ae")
        .replace('œ', "oe");
    let words: Vec<_> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && *word != "and")
        .collect();
    if words.is_empty() {
        folded.trim().to_string()
    } else {
        words.join(" ")
    }
}

/// Whether a word introduces guests.
fn is_guest_word(word: &str) -> bool {
    matches!(word, "feat" | "ft" | "featuring")
}

/// The words of a title without its guests and, in brackets or after a dash,
/// without what tells only of a release. "Live", "Remix" and "Acoustic" stay, so
/// they match only themselves: another recording has other times, and a remix
/// often other words.
fn plain_title(title: &str) -> String {
    let parts = fold(title)
        .replace(" - ", "(")
        .replace(" – ", "(")
        .replace("re-master", "remaster");
    let mut kept: Vec<String> = Vec::new();
    for (at, part) in parts.split(['(', ')', '[', ']']).enumerate() {
        let part = words(part);
        let mut own: Vec<&str> = part.split_whitespace().collect();
        // "Ft. Worth" begins with one, and "No Small Feat" ends with one.
        if let Some(guests) = own.iter().position(|word| is_guest_word(word))
            && at + guests > 0
            && guests + 1 < own.len()
        {
            own.truncate(guests);
        }
        if at > 0 && own.first() == Some(&"with") {
            continue;
        }
        let tells_release = |word: &&str| {
            matches!(
                *word,
                "remaster" | "remastered" | "official" | "video" | "audio" | "lyric" | "lyrics" | "visualizer"
            ) || matches!(
                *word,
                "explicit"
                    | "hd"
                    | "hq"
                    | "4k"
                    | "mono"
                    | "stereo"
                    | "album"
                    | "bonus"
                    | "deluxe"
                    | "expanded"
                    | "anniversary"
                    | "edition"
            )
        };
        if at > 0 && own.iter().any(tells_release) {
            // "2011", or "50th" before an anniversary.
            let is_year = |word: &str| {
                let number = word.strip_suffix("th").unwrap_or(word);
                (word.len() == 4 || number != word) && number.bytes().all(|b| b.is_ascii_digit())
            };
            own.retain(|word| {
                !tells_release(word)
                    && !is_year(word)
                    && !matches!(*word, "music" | "version" | "track" | "digital" | "digitally")
            });
        }
        kept.extend(own.into_iter().map(String::from));
    }
    if kept.is_empty() { words(title) } else { kept.join(" ") }
}

/// What an artist tag can mean: all of it, then each one it names, and "Cash,
/// Johnny" the other way round.
fn names(artist: &str) -> Vec<String> {
    let name = |text: &str| {
        let name = words(text);
        name.strip_prefix("the ").map(String::from).unwrap_or(name)
    };
    let mut names = vec![name(artist)];
    let folded = fold(artist);
    let apart: Vec<_> = folded
        .split_whitespace()
        .map(|word| match word.trim_matches(|c: char| !c.is_alphanumeric()) {
            "and" | "with" | "x" | "vs" => ";",
            guest if is_guest_word(guest) => ";",
            _ => word,
        })
        .collect();
    for one in apart.join(" ").split([';', '/', '&', '+']) {
        names.extend(one.split(',').map(name));
        if let Some((last, first)) = one.split_once(',') {
            names.push(name(&format!("{first} {last}")));
        }
    }
    let mut seen = HashSet::new();
    names.retain(|name| !name.is_empty() && seen.insert(name.clone()));
    names
}

/// Whether LRCLIB speaks of this song: the same title, and an artist in common.
/// Spaces do not count, as in "AC/DC" and "ACDC".
fn is_same(item: &LrcLibItem, song: &Song) -> bool {
    let close = |text: &str| text.replace(' ', "");
    let theirs: Vec<_> = names(&item.artist_name).iter().map(|name| close(name)).collect();
    close(&plain_title(&item.track_name)) == close(&plain_title(&song.title))
        && song.artist != UNKNOWN
        && names(&song.artist).iter().any(|name| theirs.contains(&close(name)))
}

fn pick_best<'a>(items: &'a [LrcLibItem], song: &Song) -> Option<&'a LrcLibItem> {
    let is_synced = |item: &LrcLibItem| item.synced_lyrics.as_deref().is_some_and(|s| !s.trim().is_empty());
    items
        .iter()
        .filter(|item| {
            item.instrumental || is_synced(item) || item.plain_lyrics.as_deref().is_some_and(|s| !s.trim().is_empty())
        })
        .filter(|item| {
            song.secs <= 1.0
                || item
                    .duration
                    .is_none_or(|d| (d - song.secs).abs() <= DURATION_TOLERANCE)
        })
        .filter(|item| is_same(item, song))
        .max_by_key(|item| {
            let mut score = if is_synced(item) { 20 } else { 0 };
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
    let bytes = fs::read(&lrc).ok().or_else(|| {
        let name = lrc.file_name()?.as_encoded_bytes();
        fs::read_dir(lrc.parent()?).ok()?.flatten().find_map(|entry| {
            let path = entry.path();
            let base = path.file_name()?.as_encoded_bytes();
            if base.eq_ignore_ascii_case(name) && path.file_stem() == lrc.file_stem() {
                return fs::read(path).ok();
            }
            None
        })
    })?;
    parse_text(&decode(&bytes))
}

/// The text of a lyrics file: UTF-8, UTF-16, or else the letters of Windows,
/// which has those of Latin-1 and some where that has none.
fn decode(bytes: &[u8]) -> String {
    const WINDOWS: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
    let wide = |bytes: &[u8], read: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks().0.iter().map(|two| read(*two)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        // Without a mark the zero beside the first bracket or letter tells.
        [_, 0, ..] => wide(bytes, u16::from_le_bytes),
        [0, _, ..] => wide(bytes, u16::from_be_bytes),
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => bytes
                .iter()
                .map(|&byte| match byte {
                    0x80..=0x9f => WINDOWS.chars().nth(usize::from(byte) - 0x80).unwrap_or_default(),
                    _ => char::from(byte),
                })
                .collect(),
        },
    }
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
        if let Some((tag, inner)) = rest.split_once(':')
            && tag.eq_ignore_ascii_case("[offset")
            && let Some(inner) = inner.strip_suffix(']')
        {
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
        let lyric = clean(&without_marks(rest));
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

/// A line without the times of its single words, `<00:12.60>`. Anything else in
/// angle brackets belongs to the text.
fn without_marks(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((before, after)) = rest.split_once('<') {
        text.push_str(before);
        rest = match after.split_once('>') {
            Some((tag, after)) if parse_timestamp(tag).is_some() => {
                // A space on either side of the mark was one between words.
                let is_apart = text.is_empty() || text.ends_with(' ');
                if is_apart { after.trim_start() } else { after }
            }
            _ => {
                text.push('<');
                after
            }
        };
    }
    text + rest
}

/// `mm:ss`, `mm:ss.xx` or `mm:ss:xx`.
fn parse_timestamp(tag: &str) -> Option<f64> {
    let (min, sec) = tag.trim().split_once(':')?;
    let mins: f64 = min.parse().ok()?;
    let secs: f64 = sec.replacen(':', ".", 1).parse().ok()?;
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
        .map(|line| clean(&without_marks(line)))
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
        let dir = Folder::new("mutty-embedded");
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
        let dir = Folder::new("mutty-id3-lyrics");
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
            for body in [
                "{}",
                "[]",
                r#"{"trackName":"Song","artistName":"Nowhere","plainLyrics":"Found"}"#,
            ] {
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
        let song = by_place(Path::new("/nowhere/else/song.flac"), Path::new("/"));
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
        let dir = Folder::new("mutty-lrc");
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

        let dir = Folder::new("mutty-lrclib");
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
    }

    fn is_taken(song: (&str, &str), item: (&str, &str)) -> bool {
        let song = Song {
            artist: song.0.into(),
            title: song.1.into(),
            secs: 200.0,
            ..by_place(Path::new("/a/b/c.flac"), Path::new("/"))
        };
        let item = LrcLibItem {
            artist_name: item.0.into(),
            track_name: item.1.into(),
            duration: Some(201.0),
            instrumental: false,
            synced_lyrics: Some("[00:01]Line".into()),
            plain_lyrics: None,
        };
        pick_best(&[item], &song).is_some()
    }

    #[test]
    fn lyrics_of_another_song_are_not_taken() {
        for (song, item) in [
            (("Moby", "Play"), ("Moby", "Honey")),
            (("Moby", "Play"), ("Moby", "02 - Find My Baby - Moby - Play")),
            (("Adele", "Hello"), ("Lionel Richie", "Hello")),
            (("Kate Bush", "Home"), ("Bush", "Home")),
            (("Moby", "No Small Feat"), ("Moby", "No Small")),
            (("", "Home"), ("", "Home")),
            (("Unknown artist", "Home"), ("Unknown Artist", "Home")),
            (("Sigur Rós", "( )"), ("Sigur Rós", "???")),
            // Another recording has other times, and a remix often other words.
            (("Radiohead", "Creep"), ("Radiohead", "Creep (Acoustic)")),
            (("Queen", "Love of My Life (Live)"), ("Queen", "Love of My Life")),
            (("Moby", "Go (Woodtick Remix)"), ("Moby", "Go (Rainforest Remix)")),
            (
                ("Queen", "Jealousy (Live / 2011 Remaster)"),
                ("Queen", "Jealousy (2011 Remaster)"),
            ),
            (("Taylor Swift", "Style"), ("Taylor Swift", "Style (Taylor's Version)")),
        ] {
            assert!(!is_taken(song, item), "{song:?} took {item:?}");
        }
    }

    #[test]
    fn lyrics_match_however_title_and_artist_are_written() {
        for (song, item) in [
            (("Beyoncé", "Halo"), ("BEYONCE", "halo")),
            (("Dvořák", "Píseň"), ("Dvorak", "Pisen")),
            (("David Bowie", "Heroes (2017 Remaster)"), ("David Bowie", "Heroes")),
            (("AC/DC", "Back in Black"), ("ACDC", "Back in Black - Remastered 2003")),
            (("a-ha", "Take On Me (Official Video) [4K]"), ("A-ha", "Take on Me")),
            (
                ("Beyoncé", "Crazy in Love ft. Jay-Z"),
                ("Beyoncé feat. JAY-Z", "Crazy In Love"),
            ),
            (
                ("Queen; David Bowie", "Under Pressure"),
                ("David Bowie & Queen", "Under Pressure"),
            ),
            (("Queen, David Bowie", "Under Pressure"), ("Queen", "Under Pressure")),
            (("Cash, Johnny", "Hurt"), ("Johnny Cash", "Hurt")),
            (("The Beatles", "Don't Let Me Down"), ("Beatles", "Don’t Let Me Down")),
            (
                ("Florence and the Machine", "Cosmic Love"),
                ("Florence + The Machine", "Cosmic Love"),
            ),
            (
                ("Queen", "Jealousy - Live"),
                ("Queen", "Jealousy (Live) [2011 Remaster]"),
            ),
            (("!!!", "???"), ("!!!", "???")),
            (("Nirvana", "Lithium (Deluxe Edition)"), ("Nirvana", "Lithium")),
            (
                ("Eagles", "Desperado (50th Anniversary Edition)"),
                ("Eagles", "Desperado"),
            ),
            (("Toto", "Africa (Re-Mastered)"), ("Toto", "Africa")),
            (
                ("The Kid LAROI", "STAY (with Justin Bieber)"),
                ("The Kid LAROI", "Stay"),
            ),
            (("Rammstein", "Weißes Fleisch"), ("Rammstein", "Weisses Fleisch")),
            (("Ry Cooder", "Ft. Worth"), ("Ry Cooder", "Ft Worth")),
        ] {
            assert!(is_taken(song, item), "{song:?} did not take {item:?}");
        }
    }

    #[test]
    fn an_exact_lookup_that_answers_with_another_song_is_not_taken() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for body in [
                r#"{"trackName":"Honey","artistName":"Nowhere","plainLyrics":"Wrong"}"#,
                "[]",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0; 2048]);
                let length = body.len();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
                )
                .unwrap();
            }
        });
        let dir = Folder::new("mutty-lyrics-exact");
        let song = by_place(Path::new("/nowhere/else/song.flac"), Path::new("/"));
        let mut fetcher = Fetcher::with_url(dir.join("lyrics"), format!("http://{addr}"));
        // Before joining: a wrong song that is taken leaves the server waiting.
        assert_eq!(fetcher.fetch(&song, false).unwrap().0, Lyrics::NotFound);
        server.join().unwrap();
    }

    #[test]
    fn a_cache_from_before_the_match_was_strict_is_read_anew() {
        let dir = Folder::new("mutty-lyrics-old");
        let song = by_place(Path::new("/nowhere/else/song.flac"), Path::new("/"));
        let wrong = Lyrics::Plain(vec!["Wrong".into()]);
        let cache = dir.join("lyrics");
        write_whole(&cache, &pack(1, &[(cache_key(&song), wrong)][..]).unwrap()).unwrap();
        let mut fetcher = Fetcher::with_url(cache, "http://127.0.0.1:1".into());
        assert!(fetcher.fetch(&song, false).is_err(), "it has to ask again");
    }

    #[test]
    fn time_marks_of_words_are_left_out() {
        let text = |line: &str| parse_lrc(line)[0].text.clone();
        assert_eq!(text("[00:12.00]<00:12.00>Hello <00:12.60>world"), "Hello world");
        assert_eq!(
            text("[00:12.00] <00:12.00> Hello <00:12:60> world <00:13>"),
            "Hello world"
        );
        assert_eq!(
            text("[00:12]I <3 you <softly> <00:13.00>now > then <"),
            "I <3 you <softly> now > then <"
        );
        assert_eq!(parse_plain("<00:12.00>Hello"), ["Hello"]);
    }

    #[test]
    fn lyrics_files_of_every_encoding_and_stamp_are_read() {
        let dir = Folder::new("mutty-lrc-bytes");
        let text = "[Offset: +500]\r\n[00:02:50]Perché no\r\n";
        let wide = |mark: &[u8], bytes: fn(u16) -> [u8; 2]| {
            [mark, &text.encode_utf16().flat_map(bytes).collect::<Vec<_>>()].concat()
        };
        let files = [
            text.as_bytes().to_vec(),
            text.chars().map(|c| c as u8).collect(),
            wide(b"\xff\xfe", u16::to_le_bytes),
            wide(b"\xfe\xff", u16::to_be_bytes),
            wide(b"", u16::to_le_bytes),
            wide(b"", u16::to_be_bytes),
        ];
        for (i, bytes) in files.iter().enumerate() {
            fs::write(dir.join("song.lrc"), bytes).unwrap();
            let line = LyricLine {
                at: 2.0,
                text: "Perché no".into(),
            };
            assert_eq!(
                read_sidecar(&dir.join("song.mp3")),
                Some(Lyrics::Synced(vec![line])),
                "{i}"
            );
        }
        // What Windows writes where Latin-1 has nothing.
        fs::write(dir.join("song.lrc"), b"Don\x92t").unwrap();
        assert_eq!(
            read_sidecar(&dir.join("song.mp3")),
            Some(Lyrics::Plain(vec!["Don’t".into()]))
        );
    }

    #[test]
    fn a_shift_moves_lines_and_when_the_next_one_comes() {
        let mut lyrics = Lyrics::Synced(parse_lrc("[00:01]One\n[00:02]Two"));
        assert_eq!(lyrics.active(1.8), Some(0));
        assert!((lyrics.next_change(1.8).unwrap() - 0.15).abs() < 1e-6);
        lyrics.shift(-250);
        assert_eq!(lyrics.active(1.8), Some(1));
        assert_eq!(lyrics.next_change(1.8), None);
        assert!((lyrics.next_change(0.0).unwrap() - 0.7).abs() < 1e-6);
    }

    #[test]
    fn a_shift_is_kept_for_its_song_until_it_is_zero() {
        let dir = Folder::new("mutty-shifts");
        let file = dir.join("state/lyric-shifts");
        let [one, two] = ["/a/1.mp3", "/a/2.mp3"].map(Path::new);
        keep_shift_in(&file, one, -250).unwrap();
        keep_shift_in(&file, two, 500).unwrap();
        keep_shift_in(&file, one, 0).unwrap();
        let kept = Shifts::from([(b"/a/2.mp3".to_vec(), 500)]);
        assert_eq!(read_shifts(&file).unwrap(), kept);
        // What a later mutty wrote is not replaced.
        fs::write(&file, pack(SHIFT_VERSION + 1, &7).unwrap()).unwrap();
        let before = fs::read(&file).unwrap();
        assert!(keep_shift_in(&file, one, 250).is_err());
        assert_eq!(fs::read(&file).unwrap(), before);
    }
}
