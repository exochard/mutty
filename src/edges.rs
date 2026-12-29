//! Where the sound of a song actually begins and ends, so consecutive tracks on
//! a record join without the trailing encoder silence or leading pad that
//! re-encoded files often carry.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::analysis::listen;
use crate::library::{Song, read_kept};

const VERSION: u32 = 2;
const RATE: usize = 48_000;
/// 5 ms per RMS bin.
const BIN: usize = RATE / 200;
const BIN_SECS: f64 = BIN as f64 / RATE as f64;
/// Allow about two MPEG-1 frames of encoder delay at 48 kHz.
const MAX_PADDING: f64 = 0.050;

/// The encoder can leave noise below -56 dBFS even before the first note.
const PADDING_SILENCE: f64 = 0.0015;
/// Reference level required to count the end of a track as sustained audio
/// rather than a fade-out (-36 dBFS).
const SUSTAINED: f64 = 0.015;
/// Minimum trim worth applying, in seconds.
const MIN_TRIM: f64 = 0.010;

/// Boundary facts for one song, in mpv's own clock.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    /// Leading silence before sound starts, in seconds (0 when < 10 ms).
    pub lead: f64,
    /// Second at which sustained sound ends before trailing encoder silence or
    /// drop-off; `None` when the file plays to EOF.
    pub cut_end: Option<f64>,
    /// True when the song ends on sustained sound (e.g. a medley/gapless track).
    pub loud_end: bool,
}

/// Whether two tracks are consecutive songs on the same record.
pub fn are_consecutive(before: &Song, after: &Song) -> bool {
    if before.path == after.path || before.album.is_empty() || before.record() != after.record() {
        return false;
    }
    before.disc == after.disc && before.no > 0 && before.no.checked_add(1) == Some(after.no)
}

fn can_inspect(file: &Path) -> bool {
    !crate::library::phone_path(file) && file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
}

/// Only an MP3 without a gapless header needs a padding estimate. Check the
/// first frame after ID3, including the optional ID3v2.4 footer.
fn needs_trim(file: &Path) -> Result<bool> {
    if !can_inspect(file) {
        return Ok(false);
    }
    let mut input = File::open(file)?;
    let mut header = [0; 10];
    input.read_exact(&mut header)?;
    let Some(offset) = crate::tags::id3_span(&header) else {
        return Ok(false);
    };
    input.seek(SeekFrom::Start(offset as u64))?;
    let mut first = [0; 64];
    input.read_exact(&mut first)?;
    Ok(first[0] == 0xff
        && first[1] & 0xe6 == 0xe2
        && !first.windows(4).any(|id| matches!(id, b"Xing" | b"Info" | b"VBRI")))
}

/// Count the decoded frames. A VBR file without a Xing header can report a
/// duration based on the bitrate of its first packet.
fn measure(file: &Path, cancelled: &AtomicBool) -> Result<Edge> {
    if !needs_trim(file)? {
        return Ok(Edge {
            lead: 0.0,
            cut_end: None,
            loud_end: false,
        });
    }
    let mut bins = Vec::new();
    let mut sum = 0.0;
    let mut frames = 0usize;
    listen(file, RATE, cancelled, |samples| {
        for &[l, r] in samples {
            let (l, r) = (f64::from(l), f64::from(r));
            sum += l * l + r * r;
            frames += 1;
            if frames.is_multiple_of(BIN) {
                bins.push((sum / (2 * BIN) as f64).sqrt());
                sum = 0.0;
            }
        }
    })?;
    if !frames.is_multiple_of(BIN) {
        bins.push((sum / (2 * (frames % BIN)) as f64).sqrt());
    }
    Ok(analyze(&bins, frames))
}

/// A partial final bin counts only its own frames.
fn analyze(bins: &[f64], frames: usize) -> Edge {
    let lead_bins = bins.iter().take_while(|&&rms| rms < PADDING_SILENCE).count();
    let lead = lead_bins as f64 * BIN_SECS;
    let lead = if (MIN_TRIM..=MAX_PADDING).contains(&lead) {
        lead
    } else {
        0.0
    };
    let trailing = bins.iter().rev().take_while(|&&rms| rms < PADDING_SILENCE).count();
    let last = bins.len() - trailing;
    let ref_slice = &bins[last.saturating_sub(50)..last];
    let loud_end = !ref_slice.is_empty()
        && (ref_slice.iter().map(|v| v * v).sum::<f64>() / ref_slice.len() as f64).sqrt() >= SUSTAINED;
    let end = (last * BIN).min(frames);
    let trim = (frames - end) as f64 / RATE as f64;
    let cut_end =
        (loud_end && (MIN_TRIM..=MAX_PADDING).contains(&trim) && end > RATE / 2).then_some(end as f64 / RATE as f64);
    Edge {
        lead,
        cut_end,
        loud_end,
    }
}

/// Background edge inspector and cache for consecutive-track joins.
pub struct Edges {
    writer: crate::cache::Writer<Vec<(Vec<u8>, u64, Edge)>>,
    known: HashMap<PathBuf, (u64, Option<Edge>)>,
    at_work: Option<Arc<Worker>>,
}

struct Worker {
    file: PathBuf,
    size: u64,
    cancelled: AtomicBool,
    found: OnceLock<Option<Edge>>,
}

impl Edges {
    pub fn new(kept: PathBuf) -> Self {
        let saved: Vec<(Vec<u8>, u64, Edge)> = read_kept(&kept, VERSION).unwrap_or_default();
        let known = saved
            .into_iter()
            .map(|(path, size, edge)| (PathBuf::from(OsString::from_vec(path)), (size, Some(edge))))
            .collect();
        Edges {
            writer: crate::cache::Writer::new(kept, VERSION),
            known,
            at_work: None,
        }
    }

    /// Cached edge for a song, if known and matching its current size.
    pub fn edge(&self, song: &Song) -> Option<Edge> {
        let (size, edge) = self.known.get(&song.path)?;
        (*size == song.size).then_some(*edge).flatten()
    }

    /// Inspect the first unknown song in `wanted` on a background thread.
    pub fn inspect<'a>(&mut self, wanted: impl IntoIterator<Item = &'a Song>, tell: impl Fn() + Send + 'static) {
        let is_unknown = |song: &&Song| !self.known.get(&song.path).is_some_and(|(size, _)| *size == song.size);
        let wanted: Vec<&Song> = wanted
            .into_iter()
            .filter(|song| can_inspect(&song.path))
            .filter(is_unknown)
            .collect();
        if let Some(old) = &self.at_work {
            if wanted.iter().any(|song| old.file == song.path && old.size == song.size) {
                return;
            }
            old.cancelled.store(true, Ordering::Relaxed);
            self.at_work = None;
        }
        let Some(song) = wanted.first().copied() else {
            return;
        };
        let worker = Arc::new(Worker {
            file: song.path.clone(),
            size: song.size,
            cancelled: AtomicBool::new(false),
            found: OnceLock::new(),
        });
        let ours = worker.clone();
        let spawned = std::thread::Builder::new().name("edges".into()).spawn(move || {
            let edge = measure(&ours.file, &ours.cancelled).ok();
            if !ours.cancelled.load(Ordering::Relaxed) {
                let _ = ours.found.set(edge);
                tell();
            }
        });
        if spawned.is_ok() {
            self.at_work = Some(worker);
        }
    }

    /// Take in a completed measurement and persist the cache.
    pub fn ready(&mut self) -> Option<PathBuf> {
        let done = self.at_work.take_if(|w| w.found.get().is_some())?;
        let edge = *done.found.get().unwrap_or(&None);
        self.known.insert(done.file.clone(), (done.size, edge));
        if edge.is_some() {
            let saved: Vec<(Vec<u8>, u64, Edge)> = self
                .known
                .iter()
                .filter(|(path, _)| path.is_absolute())
                .filter_map(|(path, (size, edge))| Some((path.as_os_str().as_bytes().to_vec(), *size, (*edge)?)))
                .collect();
            self.writer.save(saved);
        }
        Some(done.file.clone())
    }

    /// Retry files that previously failed once their disk returns.
    pub fn come_back(&mut self) {
        self.known.retain(|_, (_, edge)| edge.is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_join_needs_two_real_consecutive_track_numbers() {
        let song = |name: &str, no| Song {
            no,
            album: "Album".into(),
            ..crate::library::by_place(Path::new(name), Path::new(""))
        };
        for (first, next) in [(0, 0), (0, 1), (1, 0), (u16::MAX, 1)] {
            assert!(!are_consecutive(&song("first", first), &song("next", next)));
        }
        assert!(are_consecutive(&song("first", 1), &song("next", 2)));
    }

    #[test]
    fn a_phone_track_needs_no_padding_probe() {
        let file = Path::new("mutty-phone://1/2.mp3");
        let edge = measure(file, &AtomicBool::new(false)).unwrap();
        assert_eq!((edge.lead, edge.cut_end), (0.0, None));
    }

    #[test]
    fn sample_accurate_formats_keep_their_opening_and_closing_silence() {
        let dir = std::env::temp_dir().join(format!("mutty-precise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut edges = Vec::new();
        for ext in ["flac", "wav", "opus", "mp3"] {
            let file = dir.join(format!("song.{ext}"));
            let ok = std::process::Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "aevalsrc=if(between(t\\,0.03\\,1.9)\\,0.2*sin(2*PI*440*t)\\,0):s=48000:d=1.94:c=stereo",
                ])
                .arg(&file)
                .status()
                .unwrap()
                .success();
            assert!(ok);
            edges.push((ext, measure(&file, &AtomicBool::new(false)).unwrap()));
        }
        std::fs::remove_dir_all(&dir).unwrap();
        for (ext, edge) in edges {
            assert_eq!((edge.lead, edge.cut_end), (0.0, None), "{ext} {edge:?}");
        }
    }

    #[test]
    fn trim_only_silence_and_count_the_final_partial_bin() {
        let mut bins = vec![0.1; 100];
        bins.extend([0.01; 5]);
        bins.extend([0.0; 7]);
        let frames = 111 * BIN + 7;
        let edge = analyze(&bins, frames);
        assert!(edge.loud_end);
        assert_eq!(edge.lead, 0.0);
        assert_eq!(edge.cut_end, Some(105.0 * BIN_SECS));
        *bins.last_mut().unwrap() = 0.1;
        assert_eq!(analyze(&bins, frames).cut_end, None);
    }

    #[test]
    fn fade_out_is_not_trimmed() {
        let tail: Vec<f64> = (0..100).map(|i| 0.004 * (1.0 - i as f64 / 100.0)).collect();
        let edge = analyze(&tail, tail.len() * BIN);
        assert!(!edge.loud_end);
        assert_eq!(edge.cut_end, None);
    }

    #[test]
    fn leading_silence_is_measured_without_clipping_soft_sound() {
        for count in [6, 120] {
            let mut bins = vec![0.0; count];
            bins.extend([0.002; 80]);
            let edge = analyze(&bins, bins.len() * BIN);
            assert_eq!(edge.lead, if count == 6 { 0.030 } else { 0.0 });
        }
    }

    #[test]
    fn mp3_without_xing_uses_decoded_length() {
        let dir = std::env::temp_dir().join(format!("mutty-edge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("song.mp3");
        let ok = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=if(lt(t\\,2.0)\\,0.2*sin(2*PI*440*t)\\,0):s=48000:d=2.015:c=stereo",
                "-q:a",
                "4",
                "-write_xing",
                "0",
            ])
            .arg(&file)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let no = AtomicBool::new(false);
        let edge = measure(&file, &no).unwrap();
        let mut decoded = Vec::new();
        listen(&file, RATE, &no, |samples| decoded.extend_from_slice(samples)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(edge.loud_end, "{edge:?}");
        let cut = edge.cut_end.expect("expected padding trim");
        let last = decoded.iter().rposition(|pair| pair[0].abs() > 0.015).unwrap();
        assert!(
            (cut - last as f64 / RATE as f64).abs() <= BIN_SECS,
            "cut={cut} {edge:?}"
        );
        assert!((decoded.len() as f64 / RATE as f64 - cut) <= MAX_PADDING);
    }
}
