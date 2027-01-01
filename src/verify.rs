//! Check installed songs against official album releases (Deezer, iTunes, and
//! MusicBrainz fallback) to catch non-official rips: combined tracks like
//! Parabol+Parabola, music videos with long intros/outros, radio edits, or
//! mismatched tracks.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use ureq::Agent;

use crate::library::{Song, pack, read_kept, write_whole};
use crate::text::{clock, fold};

const VERSION: u32 = 1;
const DEEZER_URL: &str = "https://api.deezer.com";
const ITUNES_URL: &str = "https://itunes.apple.com";
const MUSICBRAINZ_URL: &str = "https://musicbrainz.org/ws/2";
const USER_AGENT: &str = concat!(
    "mutty/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/exochard/mutty)"
);
/// Polite delay between requests to fast public catalogs (Deezer / iTunes).
const FAST_PACE: Duration = Duration::from_millis(180);
/// MusicBrainz asks anonymous clients to stay at or under 1 request per second.
const MB_PACE: Duration = Duration::from_millis(1100);
/// Normal mastering / remastering / index-boundary length tolerance, in seconds.
const TOLERANCE: f64 = 10.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OfficialTrack {
    pub disc: u16,
    pub no: u16,
    pub title: String,
    /// Duration in seconds (`0.0` when MusicBrainz has no length).
    pub secs: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OfficialAlbum {
    pub release_id: String,
    pub title: String,
    pub date: String,
    pub tracks: Vec<OfficialTrack>,
}

/// How one local file compares with its official release track.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Official {
        official_secs: f64,
    },
    /// Local file appears to contain this track plus an adjacent one (e.g.
    /// Parabol + Parabola combined into one file).
    Merged {
        official_secs: f64,
        with_title: String,
        combined_secs: f64,
    },
    Longer {
        official_secs: f64,
        delta: f64,
    },
    Shorter {
        official_secs: f64,
        delta: f64,
    },
    Unmatched {
        release_title: String,
    },
    Unknown,
}

impl Verdict {
    pub fn is_suspect(&self) -> bool {
        matches!(
            self,
            Verdict::Merged { .. } | Verdict::Longer { .. } | Verdict::Shorter { .. } | Verdict::Unmatched { .. }
        )
    }

    /// Concise explanation of how `local_secs` compares to the official release.
    pub fn summary(&self, local_secs: f64) -> String {
        match self {
            Verdict::Official { official_secs } => format!("matches {}", clock(*official_secs)),
            Verdict::Merged {
                official_secs,
                with_title,
                combined_secs,
            } => {
                let delta = (local_secs - official_secs).max(0.0);
                format!(
                    "{} vs {} (+{}, likely includes {} — {} combined)",
                    clock(local_secs),
                    clock(*official_secs),
                    clock(delta),
                    with_title,
                    clock(*combined_secs),
                )
            }
            Verdict::Longer { official_secs, delta } => {
                format!(
                    "{} vs {} (+{}, video or extended)",
                    clock(local_secs),
                    clock(*official_secs),
                    clock(*delta)
                )
            }
            Verdict::Shorter { official_secs, delta } => {
                format!(
                    "{} vs {} (-{}, edit or cut)",
                    clock(local_secs),
                    clock(*official_secs),
                    clock(*delta)
                )
            }
            Verdict::Unmatched { release_title } => format!("not on official {release_title}"),
            Verdict::Unknown => "no official release found".into(),
        }
    }
}

/// News sent back from a background verification run.
pub struct VerifyNews {
    pub album: String,
    pub results: Vec<(PathBuf, Verdict)>,
    pub done: usize,
    pub total: usize,
    pub error: Option<String>,
}

type CacheKey = (String, String);
pub type AlbumGroup = ((String, String), Vec<Arc<Song>>);

/// Endpoints used by `Checker`, overridable in tests.
pub struct Sources {
    pub deezer: Option<String>,
    pub itunes: Option<String>,
    pub musicbrainz: Option<String>,
    pub fast_pace: Duration,
    pub mb_pace: Duration,
}

impl Default for Sources {
    fn default() -> Self {
        Sources {
            deezer: Some(DEEZER_URL.to_string()),
            itunes: Some(ITUNES_URL.to_string()),
            musicbrainz: Some(MUSICBRAINZ_URL.to_string()),
            fast_pace: FAST_PACE,
            mb_pace: MB_PACE,
        }
    }
}

/// Looks up official releases across Deezer, iTunes, and MusicBrainz (fallback),
/// caching fetched album tracklists on disk.
pub struct Checker {
    cache_path: PathBuf,
    sources: Sources,
    agent: Agent,
    last_fast: Option<Instant>,
    last_mb: Option<Instant>,
    cache: HashMap<CacheKey, Vec<OfficialAlbum>>,
}

impl Checker {
    pub fn new(cache_path: PathBuf) -> Self {
        Self::with_sources(cache_path, Sources::default())
    }

    pub fn with_sources(cache_path: PathBuf, sources: Sources) -> Self {
        let config = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(12)))
            .user_agent(USER_AGENT)
            .build();
        let saved: Vec<(CacheKey, Vec<OfficialAlbum>)> = read_kept(&cache_path, VERSION).unwrap_or_default();
        Checker {
            cache_path,
            sources,
            agent: config.into(),
            last_fast: None,
            last_mb: None,
            cache: saved.into_iter().filter(|(_, albums)| !albums.is_empty()).collect(),
        }
    }

    /// Evaluate all songs whose albums are already in the local cache, with no
    /// network traffic.
    pub fn cached_verdicts(&self, songs: &[Arc<Song>]) -> HashMap<PathBuf, Verdict> {
        let mut out = HashMap::new();
        for ((artist, album), group) in group_by_album(songs) {
            let key = cache_key(&artist, &album);
            if let Some(releases) = self.cache.get(&key) {
                for (path, verdict) in evaluate_against(&group, releases) {
                    out.insert(path, verdict);
                }
            }
        }
        out
    }

    /// Verify one album's songs, querying online catalogs only if not already cached.
    pub fn verify_album(&mut self, artist: &str, album: &str, songs: &[Arc<Song>]) -> Result<Vec<(PathBuf, Verdict)>> {
        let key = cache_key(artist, album);
        let releases = match self.cache.get(&key) {
            Some(cached) => cached.clone(),
            None => {
                let fetched = self.fetch_releases(artist, album, songs.len())?;
                if !fetched.is_empty() {
                    self.cache.insert(key, fetched.clone());
                    self.save_cache();
                }
                fetched
            }
        };
        Ok(evaluate_against(songs, &releases))
    }

    fn save_cache(&self) {
        let entries: Vec<(&CacheKey, &Vec<OfficialAlbum>)> = self.cache.iter().collect();
        // A cache write failure leaves verification results intact.
        let _ = pack(VERSION, &entries).and_then(|bytes| write_whole(&self.cache_path, &bytes));
    }

    fn pace(last: &mut Option<Instant>, gap: Duration) {
        if let Some(prev) = *last
            && let Some(wait) = gap.checked_sub(prev.elapsed())
        {
            std::thread::sleep(wait);
        }
        *last = Some(Instant::now());
    }

    fn get_json(&mut self, url: &str, slow_mb: bool) -> Result<serde_json::Value> {
        let mut last_err = None;
        for attempt in 0..3 {
            if slow_mb {
                Self::pace(&mut self.last_mb, self.sources.mb_pace);
            } else {
                Self::pace(&mut self.last_fast, self.sources.fast_pace);
            }
            if attempt > 0 {
                let backoff = if slow_mb { 1500 * attempt } else { 400 * attempt };
                std::thread::sleep(Duration::from_millis(backoff));
            }
            match self.agent.get(url).header("Accept", "application/json").call() {
                Ok(mut response) => {
                    let text = response.body_mut().read_to_string()?;
                    return serde_json::from_str(&text).context("invalid catalog JSON");
                }
                Err(ureq::Error::StatusCode(503 | 429)) if attempt < 2 => {
                    last_err = Some("catalog rate limit (503/429)".to_string());
                    continue;
                }
                Err(e) => bail!("catalog request failed for {url}: {e}"),
            }
        }
        bail!(
            "catalog request failed for {url}: {}",
            last_err.unwrap_or_else(|| "unavailable".into())
        )
    }

    fn push_unique(out: &mut Vec<OfficialAlbum>, album: OfficialAlbum) {
        if !album.tracks.is_empty() && !out.iter().any(|prev| prev.tracks == album.tracks) {
            out.push(album);
        }
    }

    fn fetch_releases(&mut self, artist: &str, album: &str, local_count: usize) -> Result<Vec<OfficialAlbum>> {
        let mut out = Vec::new();
        let mut errors = Vec::new();

        if let Some(base) = self.sources.deezer.clone() {
            match self.fetch_deezer(&base, artist, album, local_count) {
                Ok(found) => {
                    for rel in found {
                        Self::push_unique(&mut out, rel);
                    }
                }
                Err(e) => errors.push(format!("Deezer: {e:#}")),
            }
        }
        if let Some(base) = self.sources.itunes.clone() {
            match self.fetch_itunes(&base, artist, album, local_count) {
                Ok(found) => {
                    for rel in found {
                        Self::push_unique(&mut out, rel);
                    }
                }
                Err(e) => errors.push(format!("iTunes: {e:#}")),
            }
        }
        if out.is_empty()
            && let Some(base) = self.sources.musicbrainz.clone()
        {
            match self.fetch_musicbrainz(&base, artist, album, local_count) {
                Ok(found) => {
                    for rel in found {
                        Self::push_unique(&mut out, rel);
                    }
                }
                Err(e) => errors.push(format!("MusicBrainz: {e:#}")),
            }
        }
        if out.is_empty() && !errors.is_empty() {
            bail!("{}", errors.join("; "));
        }
        Ok(out)
    }

    fn fetch_deezer(
        &mut self,
        base: &str,
        artist: &str,
        album: &str,
        local_count: usize,
    ) -> Result<Vec<OfficialAlbum>> {
        let query = format!("{artist} {album}");
        let url = format!("{base}/search/album?q={}&limit=10", percent_encode(&query));
        let found = self.get_json(&url, false)?;
        let Some(items) = found.get("data").and_then(|v| v.as_array()) else {
            return Ok(Vec::new());
        };
        let mut candidates: Vec<(i32, u64, String)> = items
            .iter()
            .filter_map(|item| {
                let id = item.get("id")?.as_u64()?;
                let title = item.get("title")?.as_str()?;
                let cand_artist = item
                    .get("artist")
                    .and_then(|a| a.get("name"))
                    .and_then(|v| v.as_str())?;
                if !artist_matches(cand_artist, artist) || !album_matches(title, album) {
                    return None;
                }
                let count = item.get("nb_tracks").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                Some((rank_candidate(title, album, count, local_count), id, title.to_string()))
            })
            .collect();
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut out = Vec::new();
        for (_, id, title) in candidates.into_iter().take(2) {
            let tracks_url = format!("{base}/album/{id}/tracks?limit=200");
            if let Ok(detail) = self.get_json(&tracks_url, false)
                && let Some(parsed) = parse_deezer_tracks(id, &title, &detail)
            {
                Self::push_unique(&mut out, parsed);
            }
        }
        Ok(out)
    }

    fn fetch_itunes(
        &mut self,
        base: &str,
        artist: &str,
        album: &str,
        local_count: usize,
    ) -> Result<Vec<OfficialAlbum>> {
        let query = format!("{artist} {album}");
        let url = format!("{base}/search?term={}&entity=album&limit=10", percent_encode(&query));
        let found = self.get_json(&url, false)?;
        let Some(items) = found.get("results").and_then(|v| v.as_array()) else {
            return Ok(Vec::new());
        };
        let mut candidates: Vec<(i32, u64, String, String)> = items
            .iter()
            .filter_map(|item| {
                let id = item.get("collectionId")?.as_u64()?;
                let title = item.get("collectionName")?.as_str()?;
                let cand_artist = item.get("artistName")?.as_str()?;
                if !artist_matches(cand_artist, artist) || !album_matches(title, album) {
                    return None;
                }
                let count = item.get("trackCount").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let date = item
                    .get("releaseDate")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .chars()
                    .take(10)
                    .collect();
                Some((
                    rank_candidate(title, album, count, local_count),
                    id,
                    title.to_string(),
                    date,
                ))
            })
            .collect();
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut out = Vec::new();
        for (_, id, title, date) in candidates.into_iter().take(1) {
            let lookup_url = format!("{base}/lookup?id={id}&entity=song&limit=200");
            if let Ok(detail) = self.get_json(&lookup_url, false)
                && let Some(parsed) = parse_itunes_tracks(id, &title, &date, &detail)
            {
                Self::push_unique(&mut out, parsed);
            }
        }
        Ok(out)
    }

    fn fetch_musicbrainz(
        &mut self,
        base: &str,
        artist: &str,
        album: &str,
        local_count: usize,
    ) -> Result<Vec<OfficialAlbum>> {
        let artist_q = escape_lucene(artist);
        let album_q = escape_lucene(album);
        let query = format!("artist:\"{artist_q}\" AND release:\"{album_q}\" AND status:official");
        let url = format!("{base}/release/?query={}&fmt=json&limit=10", percent_encode(&query));
        let found = self.get_json(&url, true)?;
        let Some(releases) = found.get("releases").and_then(|v| v.as_array()) else {
            return Ok(Vec::new());
        };
        let mut candidates: Vec<(i32, String)> = releases
            .iter()
            .filter_map(|rel| {
                let id = rel.get("id")?.as_str()?.to_string();
                let title = rel.get("title").and_then(|v| v.as_str()).unwrap_or_default();
                let count = rel.get("track-count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                Some((rank_candidate(title, album, count, local_count), id))
            })
            .collect();
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut out = Vec::new();
        for (_, id) in candidates.into_iter().take(2) {
            let detail_url = format!("{base}/release/{id}?inc=recordings&fmt=json");
            if let Ok(detail) = self.get_json(&detail_url, true)
                && let Some(parsed) = parse_musicbrainz_release(&detail)
            {
                Self::push_unique(&mut out, parsed);
            }
        }
        Ok(out)
    }
}

/// Group songs into `(artist, album)` buckets, skipping songs without both tags.
pub fn group_by_album(songs: &[Arc<Song>]) -> Vec<AlbumGroup> {
    let mut map: BTreeMap<(String, String), Vec<Arc<Song>>> = BTreeMap::new();
    for song in songs {
        let artist = if !song.album_artist.is_empty() {
            &song.album_artist
        } else {
            &song.artist
        };
        if artist.is_empty() || song.album.is_empty() {
            continue;
        }
        map.entry((artist.clone(), song.album.clone()))
            .or_default()
            .push(song.clone());
    }
    map.into_iter().collect()
}

/// Run verification for one or more albums in the background, reporting each
/// album as it completes.
pub fn start(
    cache_path: PathBuf,
    albums: Vec<AlbumGroup>,
    cancelled: Arc<AtomicBool>,
    tell: impl Fn(VerifyNews) + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new().name("verify".into()).spawn(move || {
        let mut checker = Checker::new(cache_path);
        let total = albums.len();
        for (i, ((artist, album), songs)) in albums.into_iter().enumerate() {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let (results, error) = match checker.verify_album(&artist, &album, &songs) {
                Ok(results) => (results, None),
                Err(e) => (Vec::new(), Some(format!("{e:#}"))),
            };
            tell(VerifyNews {
                album,
                results,
                done: i + 1,
                total,
                error,
            });
        }
    })?;
    Ok(())
}

/// CLI report: verify all albums in `songs`, writing progress to stderr and the
/// table of suspect tracks to stdout.
pub fn cli_report(cache_path: PathBuf, songs: &[Arc<Song>]) -> Result<()> {
    let albums = group_by_album(songs);
    if albums.is_empty() {
        bail!("no tagged albums found to verify");
    }
    let mut checker = Checker::new(cache_path);
    let mut official = 0usize;
    let mut suspect = 0usize;
    let mut unverified = 0usize;
    let total = albums.len();
    for (i, ((artist, album), group)) in albums.iter().enumerate() {
        if total > 1 {
            eprint!("\rChecking {}/{total}: {} — {}...        ", i + 1, artist, album);
        }
        let results = match checker.verify_album(artist, album, group) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("\nerror checking {artist} — {album}: {e:#}");
                unverified += group.len();
                continue;
            }
        };
        let by_path: HashMap<&Path, &Arc<Song>> = group.iter().map(|s| (s.path.as_path(), s)).collect();
        for (path, verdict) in results {
            let Some(song) = by_path.get(path.as_path()) else {
                continue;
            };
            match &verdict {
                Verdict::Official { .. } => official += 1,
                Verdict::Unknown => unverified += 1,
                _ => {
                    suspect += 1;
                    if total > 1 {
                        eprintln!();
                    }
                    println!(
                        "SUSPECT  {} — {} / {:02} {}  [{}]",
                        artist,
                        album,
                        song.no,
                        song.title,
                        verdict.summary(song.secs)
                    );
                }
            }
        }
    }
    if total > 1 {
        eprintln!();
    }
    println!(
        "Checked {} songs across {} albums: {} official, {} suspect, {} unverified",
        official + suspect + unverified,
        total,
        official,
        suspect,
        unverified
    );
    Ok(())
}

/// Pick the best-matching official pressing and classify every song in `songs`.
pub fn evaluate_against(songs: &[Arc<Song>], releases: &[OfficialAlbum]) -> Vec<(PathBuf, Verdict)> {
    if releases.is_empty() {
        return songs.iter().map(|s| (s.path.clone(), Verdict::Unknown)).collect();
    }
    releases
        .iter()
        .map(|rel| evaluate_release(songs, rel))
        .max_by_key(|res| {
            let exact = res
                .iter()
                .filter(|(_, v)| matches!(v, Verdict::Official { .. }))
                .count();
            let matched = res
                .iter()
                .filter(|(_, v)| !matches!(v, Verdict::Unmatched { .. }))
                .count();
            (exact, matched)
        })
        .unwrap_or_default()
}

fn evaluate_release(songs: &[Arc<Song>], release: &OfficialAlbum) -> Vec<(PathBuf, Verdict)> {
    songs
        .iter()
        .map(|song| {
            let verdict = match find_track(song, &release.tracks) {
                Some(idx) => classify_track(song, &release.tracks, idx),
                None => Verdict::Unmatched {
                    release_title: release.title.clone(),
                },
            };
            (song.path.clone(), verdict)
        })
        .collect()
}

fn find_track(song: &Song, tracks: &[OfficialTrack]) -> Option<usize> {
    let want_raw = norm_title(&song.title);
    let want_core = strip_edition(&want_raw);
    // Several discs can have the same title. Prefer the tagged position
    // among equally good matches, even when the pressings differ in length.
    let numbered = |t: &OfficialTrack| song.no > 0 && t.disc == song.disc && t.no == song.no;
    let matched = tracks.iter().enumerate().filter_map(|(i, t)| {
        let title = norm_title(&t.title);
        let exact = title == want_raw;
        (exact || !want_core.is_empty() && strip_edition(&title) == want_core).then_some((!exact, !numbered(t), i))
    });
    if let Some((_, _, i)) = matched.min() {
        return Some(i);
    }
    // 3. Same disc + track number (when the track number is present and titles
    //    aren't completely unrelated, or when no other title matched).
    if let Some(i) = tracks.iter().position(numbered) {
        let cand = strip_edition(&norm_title(&tracks[i].title));
        if cand == want_core || cand.contains(&want_core) || want_core.contains(&cand) || tracks.len() == 1 {
            return Some(i);
        }
    }
    // 4. Prefix/substring match for titles like "Breathe" vs "Breathe (In the Air)".
    if want_core.len() >= 4 {
        tracks.iter().position(|t| {
            let cand = strip_edition(&norm_title(&t.title));
            cand.len() >= 4 && (cand.contains(&want_core) || want_core.contains(&cand))
        })
    } else {
        None
    }
}

/// What was found out about one album, as an error where a track is suspect.
pub fn told(album: &str, results: &[(PathBuf, Verdict)]) -> Result<String, String> {
    let suspects: Vec<_> = { results.iter().filter(|(_, verdict)| verdict.is_suspect()) }
        .map(|(path, _)| path.file_stem().and_then(|name| name.to_str()).unwrap_or("?"))
        .collect();
    let unknown = { results.iter() }
        .filter(|(_, verdict)| matches!(verdict, Verdict::Unknown))
        .count();
    if unknown == results.len() {
        Ok(format!("{album}: no official release found"))
    } else if !suspects.is_empty() {
        let more = if unknown > 0 {
            format!(", {unknown} unknown")
        } else {
            String::new()
        };
        Err(format!(
            "{album}: {} suspect ({}){more}",
            suspects.len(),
            suspects.join(", ")
        ))
    } else if unknown > 0 {
        let known = results.len() - unknown;
        Ok(format!(
            "{album}: {known} of {} tracks match official release, {unknown} unknown",
            results.len()
        ))
    } else {
        Ok(format!("{album}: all tracks match official release"))
    }
}

fn classify_track(song: &Song, tracks: &[OfficialTrack], idx: usize) -> Verdict {
    let official = &tracks[idx];
    if official.secs <= 0.0 {
        return Verdict::Unknown;
    }
    let delta = song.secs - official.secs;
    if delta.abs() <= TOLERANCE {
        return Verdict::Official {
            official_secs: official.secs,
        };
    }
    if delta > TOLERANCE {
        // Check whether this file contains an adjacent official track too
        // (for example Tool's "Parabola" containing both Parabol and Parabola).
        let neighbors = [idx.checked_sub(1), (idx + 1 < tracks.len()).then_some(idx + 1)];
        for neighbor in neighbors.into_iter().flatten() {
            let other = &tracks[neighbor];
            if other.disc == official.disc && other.secs >= 30.0 {
                let combined = official.secs + other.secs;
                // Allow -10s to +70s around the combined length to cover music
                // video intros/outros on top of merged tracks.
                if song.secs >= combined - 10.0 && song.secs <= combined + 70.0 {
                    return Verdict::Merged {
                        official_secs: official.secs,
                        with_title: other.title.clone(),
                        combined_secs: combined,
                    };
                }
            }
        }
        return Verdict::Longer {
            official_secs: official.secs,
            delta,
        };
    }
    Verdict::Shorter {
        official_secs: official.secs,
        delta: -delta,
    }
}

fn rank_candidate(title: &str, wanted_album: &str, count: usize, local_count: usize) -> i32 {
    let exact = norm_title(title) == norm_title(wanted_album);
    let diff = count.abs_diff(local_count) as i32;
    (if exact { 100 } else { 0 }) - diff * 5
}

fn artist_matches(candidate: &str, wanted: &str) -> bool {
    let a = norm_title(candidate);
    let b = norm_title(wanted);
    let a = a.strip_prefix("the ").unwrap_or(&a);
    let b = b.strip_prefix("the ").unwrap_or(&b);
    !a.is_empty() && a == b
}

fn album_matches(candidate: &str, wanted: &str) -> bool {
    let cand_norm = norm_title(candidate);
    let want_norm = norm_title(wanted);
    // Do not match live albums, tributes, or karaoke against a studio album.
    for disqualifier in [" live", "karaoke", "tribute", "instrumental", "cover"] {
        if cand_norm.contains(disqualifier) && !want_norm.contains(disqualifier) {
            return false;
        }
    }
    let cand_core = strip_edition(&cand_norm);
    let want_core = strip_edition(&want_norm);
    !want_core.is_empty() && cand_core == want_core
}

fn parse_deezer_tracks(id: u64, title: &str, json: &serde_json::Value) -> Option<OfficialAlbum> {
    let list = json.get("data")?.as_array()?;
    let mut tracks = Vec::with_capacity(list.len());
    for (idx, item) in list.iter().enumerate() {
        let disc = item.get("disk_number").and_then(|v| v.as_u64()).unwrap_or(1) as u16;
        let no = item
            .get("track_position")
            .and_then(|v| v.as_u64())
            .unwrap_or((idx + 1) as u64) as u16;
        let name = item
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let secs = item.get("duration").and_then(|v| v.as_u64()).unwrap_or(0) as f64;
        tracks.push(OfficialTrack {
            disc,
            no,
            title: name,
            secs,
        });
    }
    Some(OfficialAlbum {
        release_id: format!("deezer:{id}"),
        title: title.to_string(),
        date: String::new(),
        tracks,
    })
}

fn parse_itunes_tracks(id: u64, title: &str, date: &str, json: &serde_json::Value) -> Option<OfficialAlbum> {
    let list = json.get("results")?.as_array()?;
    let mut tracks = Vec::new();
    for item in list {
        if item.get("wrapperType").and_then(|v| v.as_str()) != Some("track") {
            continue;
        }
        let disc = item.get("discNumber").and_then(|v| v.as_u64()).unwrap_or(1) as u16;
        let no = item.get("trackNumber").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
        let name = item
            .get("trackName")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let ms = item.get("trackTimeMillis").and_then(|v| v.as_u64()).unwrap_or(0);
        tracks.push(OfficialTrack {
            disc,
            no,
            title: name,
            secs: ms as f64 / 1000.0,
        });
    }
    Some(OfficialAlbum {
        release_id: format!("itunes:{id}"),
        title: title.to_string(),
        date: date.to_string(),
        tracks,
    })
}

fn parse_musicbrainz_release(json: &serde_json::Value) -> Option<OfficialAlbum> {
    let release_id = json.get("id")?.as_str()?.to_string();
    let title = json.get("title")?.as_str()?.to_string();
    let date = json
        .get("date")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let media = json.get("media")?.as_array()?;
    let mut tracks = Vec::new();
    for (disc_idx, medium) in media.iter().enumerate() {
        let disc = medium
            .get("position")
            .and_then(|v| v.as_u64())
            .map_or((disc_idx + 1) as u16, |p| p as u16);
        let Some(list) = medium.get("tracks").and_then(|v| v.as_array()) else {
            continue;
        };
        for track in list {
            let no = track.get("position").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
            let title = track
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let ms = track
                .get("length")
                .and_then(|v| v.as_u64())
                .or_else(|| {
                    track
                        .get("recording")
                        .and_then(|r| r.get("length"))
                        .and_then(|v| v.as_u64())
                })
                .unwrap_or(0);
            tracks.push(OfficialTrack {
                disc,
                no,
                title,
                secs: ms as f64 / 1000.0,
            });
        }
    }
    Some(OfficialAlbum {
        release_id,
        title,
        date,
        tracks,
    })
}

fn cache_key(artist: &str, album: &str) -> CacheKey {
    (norm_title(artist), norm_title(album))
}

fn norm_title(text: &str) -> String {
    let folded = fold(text);
    let mut out = String::with_capacity(folded.len());
    let mut prev_space = true;
    for ch in folded.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// Remove trailing edition words ("remastered", "2011 remaster", "deluxe",
/// "50th anniversary", "feat ...") so studio releases match remastered tags.
fn strip_edition(norm: &str) -> String {
    let mut text = norm.to_string();
    for marker in [
        " remastered",
        " remaster",
        " deluxe",
        " expanded",
        " anniversary",
        " special edition",
        " bonus track",
        " album version",
        " feat ",
        " ft ",
    ] {
        if let Some(pos) = text.find(marker)
            && pos >= 3
        {
            text.truncate(pos);
        }
    }
    // Trim a trailing year or ordinal left behind by e.g. "(2011 Remaster)" or "(50th Anniversary)".
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() >= 2
        && let Some(&last) = words.last()
        && ((last.len() == 4 && last.chars().all(|c| c.is_ascii_digit()))
            || ["st", "nd", "rd", "th"].iter().any(|suffix| {
                last.strip_suffix(suffix)
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            }))
    {
        return words[..words.len() - 1].join(" ");
    }
    text.trim().to_string()
}

fn escape_lucene(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push_str("%20"),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;
    use crate::folder::Folder;

    #[test]
    fn a_track_nobody_knows_is_not_said_to_match() {
        let official = || Verdict::Official { official_secs: 60.0 };
        let results = [("1.flac".into(), official()), ("2.flac".into(), Verdict::Unknown)];
        assert_eq!(
            told("Tides", &results).unwrap(),
            "Tides: 1 of 2 tracks match official release, 1 unknown"
        );
        assert_eq!(
            told("Tides", &results[..1]).unwrap(),
            "Tides: all tracks match official release"
        );
        assert_eq!(
            told("Tides", &results[1..]).unwrap(),
            "Tides: no official release found"
        );
    }

    #[test]
    fn an_empty_catalog_result_is_retryable_even_from_an_old_cache() {
        let folder = Folder::new("mutty-verify-empty");
        let path = folder.join("albums");
        let key = cache_key("TOOL", "Lateralus");
        let old = vec![(key.clone(), Vec::<OfficialAlbum>::new())];
        write_whole(&path, &pack(VERSION, &old).unwrap()).unwrap();
        let sources = Sources {
            deezer: None,
            itunes: None,
            musicbrainz: None,
            ..Sources::default()
        };
        let mut checker = Checker::with_sources(path.clone(), sources);
        std::fs::remove_file(&path).unwrap();
        assert!(!checker.cache.contains_key(&key));
        checker
            .verify_album("TOOL", "Lateralus", &[fake_song(1, "First", 1.0)])
            .unwrap();
        assert!(!checker.cache.contains_key(&key));
        assert!(!path.exists());
    }

    #[test]
    fn catalog_requests_accept_ipv6() {
        let checker = Checker::new(PathBuf::new());
        assert!(matches!(
            checker.agent.config().ip_family(),
            ureq::config::IpFamily::Any
        ));
    }

    fn fake_song(no: u16, title: &str, secs: f64) -> Arc<Song> {
        Arc::new(Song {
            title: title.into(),
            artist: "TOOL".into(),
            album_artist: "TOOL".into(),
            album: "Lateralus".into(),
            date: None,
            genre: String::new(),
            disc: 1,
            no,
            secs,
            format: "OPUS".into(),
            kbps: 128,
            hertz: 48_000,
            size: 1000,
            art: None,
            path: PathBuf::from(format!("/music/{no:02} {title}.opus")),
        })
    }

    #[test]
    fn a_repeated_title_uses_its_disc_and_track_number_even_in_other_scripts() {
        let tracks = [(1, 1, 80.), (1, 2, 120.), (2, 2, 160.)].map(|(disc, no, secs)| OfficialTrack {
            disc,
            no,
            secs,
            title: "Night 東京".into(),
        });
        let release = OfficialAlbum {
            release_id: "fixture".into(),
            title: "Evening".into(),
            date: String::new(),
            tracks: tracks.to_vec(),
        };
        let mut song = fake_song(2, "Night 東京", 160.);
        Arc::make_mut(&mut song).disc = 2;
        let results = evaluate_against(&[song], &[release]);
        assert_eq!(results[0].1, Verdict::Official { official_secs: 160. });
    }

    #[test]
    fn parabol_and_merged_parabola_are_flagged_against_official_release() {
        let release = OfficialAlbum {
            release_id: "mbid-lateralus".into(),
            title: "Lateralus".into(),
            date: "2001-05-15".into(),
            tracks: vec![
                OfficialTrack {
                    disc: 1,
                    no: 5,
                    title: "Schism".into(),
                    secs: 407.0,
                },
                OfficialTrack {
                    disc: 1,
                    no: 6,
                    title: "Parabol".into(),
                    secs: 184.0,
                },
                OfficialTrack {
                    disc: 1,
                    no: 7,
                    title: "Parabola".into(),
                    secs: 363.7,
                },
                OfficialTrack {
                    disc: 1,
                    no: 8,
                    title: "Ticks & Leeches".into(),
                    secs: 490.0,
                },
            ],
        };
        let songs = vec![
            fake_song(5, "Schism", 446.4),          // +39s music video
            fake_song(6, "Parabol", 184.6),         // exact match
            fake_song(7, "Parabola", 607.6),        // Parabol + Parabola music video!
            fake_song(8, "Ticks & Leeches", 420.0), // -70s shortened rip
            fake_song(9, "Random Fan Upload", 200.0),
        ];
        let results = evaluate_against(&songs, &[release]);
        assert!(matches!(results[0].1, Verdict::Longer { .. }), "{:?}", results[0]);
        assert!(matches!(results[1].1, Verdict::Official { .. }), "{:?}", results[1]);
        assert!(
            matches!(&results[2].1, Verdict::Merged { with_title, .. } if with_title == "Parabol"),
            "{:?}",
            results[2]
        );
        assert!(matches!(results[3].1, Verdict::Shorter { .. }), "{:?}", results[3]);
        assert!(matches!(results[4].1, Verdict::Unmatched { .. }), "{:?}", results[4]);
    }

    #[test]
    fn checker_queries_deezer_and_caches_locally() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                hits_srv.fetch_add(1, Ordering::Relaxed);
                let mut stream = stream;
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("/search/album") {
                    r#"{"data":[
                        {"id":999,"title":"Lateralus (Live)","nb_tracks":2,"artist":{"name":"TOOL"}},
                        {"id":105,"title":"Lateralus","nb_tracks":2,"artist":{"name":"TOOL"}},
                        {"id":200,"title":"Lateralus","nb_tracks":2,"artist":{"name":"Vitamin String Quartet"}}
                    ]}"#
                } else {
                    r#"{"data":[
                        {"disk_number":1,"track_position":6,"title":"Parabol","duration":184},
                        {"disk_number":1,"track_position":7,"title":"Parabola","duration":364}
                    ]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let folder = Folder::new("mutty-verify-dz");
        let cache = folder.join("albums");
        let songs = vec![fake_song(6, "Parabol", 184.6), fake_song(7, "Parabola", 607.6)];
        let sources = Sources {
            deezer: Some(format!("http://{addr}")),
            itunes: None,
            musicbrainz: None,
            fast_pace: Duration::ZERO,
            mb_pace: Duration::ZERO,
        };
        let mut checker = Checker::with_sources(cache.clone(), sources);
        let first = checker.verify_album("TOOL", "Lateralus", &songs).unwrap();
        assert!(matches!(first[0].1, Verdict::Official { .. }));
        assert!(matches!(first[1].1, Verdict::Merged { .. }));
        assert_eq!(hits.load(Ordering::Relaxed), 2);

        // Second checker reads from disk cache with zero HTTP calls.
        let mut again = Checker::with_sources(
            cache.clone(),
            Sources {
                deezer: Some(format!("http://{addr}")),
                itunes: None,
                musicbrainz: None,
                fast_pace: Duration::ZERO,
                mb_pace: Duration::ZERO,
            },
        );
        let second = again.verify_album("TOOL", "Lateralus", &songs).unwrap();
        assert_eq!(first, second);
        assert_eq!(hits.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn checker_falls_back_to_musicbrainz_when_streaming_catalogs_miss() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("/search/album") {
                    r#"{"data":[]}"#
                } else if req.contains("/release/?") {
                    r#"{"releases":[{"id":"rel-1","title":"Lateralus","track-count":2}]}"#
                } else {
                    r#"{"id":"rel-1","title":"Lateralus","date":"2001","media":[{"position":1,"tracks":[
                        {"position":6,"title":"Parabol","length":184000},
                        {"position":7,"title":"Parabola","length":363700}
                    ]}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let folder = Folder::new("mutty-verify-mb");
        let cache = folder.join("albums");
        let songs = vec![fake_song(6, "Parabol", 184.6), fake_song(7, "Parabola", 607.6)];
        let mut checker = Checker::with_sources(
            cache.clone(),
            Sources {
                deezer: Some(format!("http://{addr}")),
                itunes: None,
                musicbrainz: Some(format!("http://{addr}")),
                fast_pace: Duration::ZERO,
                mb_pace: Duration::ZERO,
            },
        );
        let res = checker.verify_album("TOOL", "Lateralus", &songs).unwrap();
        assert!(matches!(res[0].1, Verdict::Official { .. }));
        assert!(matches!(res[1].1, Verdict::Merged { .. }));
    }
}
