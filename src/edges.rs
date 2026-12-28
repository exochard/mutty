//! Where the sound of a song actually begins and ends, so consecutive tracks on
//! a record join without the trailing encoder silence or leading pad that
//! re-encoded files often carry.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::analysis::listen_range;
use crate::library::{Song, pack, read_kept, write_whole};

const VERSION: u32 = 1;
const RATE: usize = 48_000;
/// 5 ms per RMS bin.
const BIN: usize = RATE / 200;
const BIN_SECS: f64 = BIN as f64 / RATE as f64;
/// How much of each end to inspect, in seconds.
const SPAN: &str = "2.5";
const TAIL_FROM: &str = "-2.5";

/// Digital silence threshold for leading silence (-66 dBFS).
const LEAD_SILENCE: f64 = 0.0005;
/// Trailing silence threshold (-56 dBFS).
const TRAIL_SILENCE: f64 = 0.0015;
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
    if before.no == 0 || after.no == 0 {
        return true;
    }
    before.disc == after.disc && after.no == before.no + 1
}

/// Measure the head and tail of a song without decoding the middle.
pub fn measure(file: &Path, cancelled: &AtomicBool) -> Result<Edge> {
    let mut head = Vec::new();
    let mut tail = Vec::new();
    let collect = |out: &mut Vec<f64>, sum: &mut f64, count: &mut usize, samples: &[[f32; 2]]| {
        for &[l, r] in samples {
            let (l, r) = (f64::from(l), f64::from(r));
            *sum += l * l + r * r;
            *count += 1;
            if *count == BIN {
                out.push((*sum / (2 * BIN) as f64).sqrt());
                (*sum, *count) = (0.0, 0);
            }
        }
    };
    let (mut h_sum, mut h_count) = (0.0, 0);
    let dur_head = listen_range(file, RATE, None, Some(SPAN), cancelled, |s| {
        collect(&mut head, &mut h_sum, &mut h_count, s)
    })?;
    if cancelled.load(Ordering::Relaxed) {
        return Ok(Edge {
            lead: 0.0,
            cut_end: None,
            loud_end: false,
        });
    }
    let (mut t_sum, mut t_count) = (0.0, 0);
    let dur_tail = listen_range(file, RATE, Some(TAIL_FROM), None, cancelled, |s| {
        collect(&mut tail, &mut t_sum, &mut t_count, s)
    })?;
    let duration = dur_tail.or(dur_head).unwrap_or(0.0);
    Ok(analyze(&head, &tail, duration))
}

/// Compute `Edge` from 5 ms RMS bins of the head and tail of a track.
fn analyze(head: &[f64], tail: &[f64], duration: f64) -> Edge {
    // Leading digital silence, up to 2.0 s.
    let lead_bins = head.iter().take(400).take_while(|&&rms| rms < LEAD_SILENCE).count();
    let lead = lead_bins as f64 * BIN_SECS;
    let lead = if lead >= MIN_TRIM { lead } else { 0.0 };

    // Trailing silence up to 200 ms (40 bins).
    let trail_bins = tail
        .iter()
        .rev()
        .take(40)
        .take_while(|&&rms| rms < TRAIL_SILENCE)
        .count();
    let ref_end_idx = tail.len().saturating_sub(trail_bins);
    let ref_start = ref_end_idx.saturating_sub(50); // 250 ms before trailing silence
    let ref_slice = &tail[ref_start..ref_end_idx];
    let ref_end = if ref_slice.is_empty() {
        0.0
    } else {
        (ref_slice.iter().map(|v| v * v).sum::<f64>() / ref_slice.len() as f64).sqrt()
    };
    let loud_end = ref_end >= SUSTAINED;
    let mut trim_bins = trail_bins;
    if loud_end {
        // Also trim sharp encoder drop-off in the last 80 ms (16 bins).
        let drop_extra = tail[..ref_end_idx]
            .iter()
            .rev()
            .take(16)
            .take_while(|&&rms| rms < ref_end * 0.25)
            .count();
        trim_bins += drop_extra;
        // One extra bin (5 ms) steps cleanly past a partial boundary bin into
        // sustained sound.
        if trim_bins > 0 {
            trim_bins += 1;
        }
    }
    let trim_tail = trim_bins as f64 * BIN_SECS;
    let cut_end = (loud_end && trim_tail >= MIN_TRIM && duration > trim_tail + 0.5).then_some(duration - trim_tail);
    Edge {
        lead,
        cut_end,
        loud_end,
    }
}

/// Background edge inspector and cache for consecutive-track joins.
pub struct Edges {
    kept: PathBuf,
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
            kept,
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
        let wanted: Vec<&Song> = wanted.into_iter().filter(is_unknown).collect();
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
            // A cache that cannot be written leaves playback unaffected.
            let _ = pack(VERSION, &saved).and_then(|bytes| write_whole(&self.kept, &bytes));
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
    fn sustained_end_with_encoder_silence_and_drop_is_trimmed() {
        // 500ms sustained at 0.1, 25ms drop to 0.01, 35ms silence.
        let mut tail = vec![0.1; 100];
        tail.extend(vec![0.01; 5]);
        tail.extend(vec![0.0; 7]);
        let edge = analyze(&vec![0.1; 100], &tail, 10.0);
        assert!(edge.loud_end);
        assert_eq!(edge.lead, 0.0);
        assert!((edge.cut_end.unwrap() - (10.0 - 0.065)).abs() < 1e-6, "{edge:?}");
    }

    #[test]
    fn fade_out_is_not_trimmed() {
        let tail: Vec<f64> = (0..100).map(|i| 0.004 * (1.0 - i as f64 / 100.0)).collect();
        let edge = analyze(&vec![0.1; 100], &tail, 10.0);
        assert!(!edge.loud_end);
        assert_eq!(edge.cut_end, None);
    }

    #[test]
    fn leading_silence_is_measured_without_clipping_soft_sound() {
        let mut head = vec![0.0; 120]; // 600ms digital silence
        head.extend(vec![0.002; 80]); // soft opening
        let edge = analyze(&head, &vec![0.1; 100], 10.0);
        assert!((edge.lead - 0.600).abs() < 1e-6, "{edge:?}");
    }

    #[test]
    fn opus_encoder_silence_is_detected_by_mpv() {
        let dir = std::env::temp_dir().join(format!("mutty-edge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("1.opus");
        let f2 = dir.join("2.opus");
        for (file, expr) in [
            (
                &f1,
                "aevalsrc=if(lt(t\\,2.0)\\,0.2*sin(2*PI*440*t)\\,0):s=48000:d=2.06:c=stereo",
            ),
            (
                &f2,
                "aevalsrc=if(gt(t\\,0.2)\\,0.2*sin(2*PI*440*t)\\,0):s=48000:d=2.2:c=stereo",
            ),
        ] {
            let ok = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", expr])
                .arg(file)
                .status()
                .unwrap()
                .success();
            assert!(ok);
        }
        let no = AtomicBool::new(false);
        let e1 = measure(&f1, &no).unwrap();
        let e2 = measure(&f2, &no).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(e1.loud_end, "{e1:?}");
        let cut = e1.cut_end.expect("expected trailing silence trim");
        assert!((cut - 2.0).abs() < 0.025, "cut={cut} {e1:?}");
        assert!((e2.lead - 0.2).abs() < 0.025, "{e2:?}");
    }
}
