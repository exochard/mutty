//! The shape of a song: how loud it is over time, and which notes sound when.
//! A second, silent mpv decodes the file far faster than it plays, so the
//! picture never touches the sound and is ready ahead of it. The outline is the
//! small version, for many songs at once.

use std::f32::consts::PI;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail, ensure};

use crate::engine;
use crate::mpv::{EndReason, Event, Load};

const RATE: usize = 22_050;
/// Moments per second.
pub const MOMENTS: usize = 30;
const HOP: usize = RATE / MOMENTS;
/// Samples each moment looks at; long enough to tell bass notes apart.
const WINDOW: usize = 2048;
pub const BANDS: usize = 64;
/// Hertz at the lower end of the first band and at the upper end of the last.
pub const LOWEST: f32 = 40.0;
pub const HIGHEST: f32 = 10_000.0;
/// Decibels between silence and full scale on the stored 0 to 255.
pub const RANGE: f32 = 80.0;

#[derive(Default)]
pub struct Shape {
    /// The peak of each moment on the left and the right, 0 to 255.
    pub peaks: Vec<[u8; 2]>,
    /// Bands from bass to treble, in decibels scaled to 0 to 255.
    pub bands: Vec<[u8; BANDS]>,
    /// The loudest band so far, which the picture is measured against.
    pub loudest: u8,
}

pub struct Analysis {
    pub file: PathBuf,
    shape: Mutex<Shape>,
    cancelled: AtomicBool,
    done: AtomicBool,
}

impl Analysis {
    /// Begin in the background; the shape fills from the start of the song.
    pub fn start(file: &Path) -> io::Result<Arc<Self>> {
        let analysis = Arc::new(Analysis {
            file: file.to_path_buf(),
            shape: Mutex::default(),
            cancelled: AtomicBool::new(false),
            done: AtomicBool::new(false),
        });
        let ours = analysis.clone();
        std::thread::Builder::new().name("analysis".into()).spawn(move || {
            // Without a picture the song still plays, so a failure stays quiet.
            let _ = ours.run();
            ours.done.store(true, Ordering::Release);
        })?;
        Ok(analysis)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Whether the shape is as whole as it will get.
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub fn shape(&self) -> MutexGuard<'_, Shape> {
        self.shape.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) -> Result<()> {
        let mut spectrum = Spectrum::new();
        // Half a window of silence centres each moment on its own time.
        let mut heard = vec![[0.0f32; 2]; WINDOW / 2];
        let end = [[0.0; 2]; WINDOW / 2];
        listen(&self.file, &self.cancelled, |samples| {
            heard.extend(samples.unwrap_or(&end));
            self.add(&mut heard, &mut spectrum);
        })
    }

    /// Turn every full window into a moment and keep the rest for later.
    fn add(&self, heard: &mut Vec<[f32; 2]>, spectrum: &mut Spectrum) {
        let mut at = 0;
        let mut peaks = Vec::new();
        let mut bands = Vec::new();
        while at + WINDOW <= heard.len() {
            let window = &heard[at..at + WINDOW];
            let middle = &window[(WINDOW - HOP) / 2..(WINDOW + HOP) / 2];
            let peak = |side: usize| middle.iter().fold(0.0f32, |top, s| top.max(s[side].abs()));
            peaks.push([0, 1].map(|side| (peak(side) * 255.0) as u8));
            bands.push(spectrum.bands(window.iter().map(|[left, right]| (left + right) / 2.0)));
            at += HOP;
        }
        heard.drain(..at);
        let loudest = bands.iter().flatten().copied().max().unwrap_or(0);
        let mut shape = self.shape();
        shape.peaks.append(&mut peaks);
        shape.bands.append(&mut bands);
        shape.loudest = shape.loudest.max(loudest);
    }
}

/// How loud a song is from its start to its end, in this many steps from 0 to
/// 255. Empty when there is no sound in it.
pub fn outline(file: &Path, steps: usize, cancelled: &AtomicBool) -> Result<Vec<u8>> {
    let mut peaks: Vec<f32> = Vec::new();
    let (mut top, mut count) = (0.0f32, 0);
    listen(file, cancelled, |samples| {
        for [left, right] in samples.unwrap_or_default() {
            top = top.max((left.abs() + right.abs()) / 2.0);
            count += 1;
            if count == HOP {
                peaks.push(std::mem::take(&mut top));
                count = 0;
            }
        }
    })?;
    ensure!(!cancelled.load(Ordering::Relaxed), "cancelled");
    if peaks.is_empty() {
        return Ok(Vec::new());
    }
    let mean = |step: usize| {
        let from = step * peaks.len() / steps;
        let part = &peaks[from..((step + 1) * peaks.len() / steps).max(from + 1)];
        (part.iter().sum::<f32>() / part.len() as f32 * 255.0) as u8
    };
    Ok((0..steps).map(mean).collect())
}

/// Hear a whole file, left and right, as fast as it can be decoded. After the
/// last samples comes `None`.
fn listen(file: &Path, cancelled: &AtomicBool, heard: impl FnMut(Option<&[[f32; 2]]>) + Send) -> Result<()> {
    let (samples, sink) = pipe()?;
    std::thread::scope(|scope| {
        // Ends when the decoder below closes its side of the pipe.
        scope.spawn(|| receive(samples, cancelled, heard));
        decode(file, cancelled, sink)
    })
}

fn decode(file: &Path, cancelled: &AtomicBool, sink: OwnedFd) -> Result<()> {
    // `sink` outlives the core below, so the number keeps its meaning.
    let path = format!("/proc/self/fd/{}", sink.as_raw_fd());
    let rate = RATE.to_string();
    let core = engine::core(&[
        ("ao", "pcm"),
        ("ao-pcm-file", &path),
        ("ao-pcm-waveheader", "no"),
        ("audio-samplerate", &rate),
        ("audio-channels", "stereo"),
        ("audio-format", "s16"),
        // It goes through the song once and never back.
        ("demuxer-max-bytes", "4MiB"),
        ("demuxer-max-back-bytes", "0"),
    ])?;
    core.load(file, Load::Now)?;
    while !cancelled.load(Ordering::Relaxed) {
        match core.wait_event(0.1) {
            Event::EndFile(_, EndReason::Eof | EndReason::NoSound) | Event::Shutdown => break,
            Event::EndFile(_, EndReason::Error(why)) => bail!(why),
            _ => {}
        }
    }
    Ok(())
}

fn receive(mut samples: File, cancelled: &AtomicBool, mut heard: impl FnMut(Option<&[[f32; 2]]>)) {
    let mut bytes = vec![0u8; 1 << 16];
    let mut both = Vec::new();
    let mut held = 0;
    while !cancelled.load(Ordering::Relaxed) {
        let read = match samples.read(&mut bytes[held..]) {
            Ok(0) => break,
            Ok(n) => held + n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let (pairs, _) = bytes[..read].as_chunks::<4>();
        let level = |low, high| f32::from(i16::from_ne_bytes([low, high])) / 32768.0;
        both.clear();
        both.extend(pairs.iter().map(|[a, b, c, d]| [level(*a, *b), level(*c, *d)]));
        heard(Some(&both));
        // A pair can be cut in two; its beginning waits for the rest.
        let whole = read - read % 4;
        bytes.copy_within(whole..read, 0);
        held = read - whole;
    }
    heard(None);
}

fn pipe() -> io::Result<(File, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: pipe2 fills two descriptors, which are then owned here only.
    unsafe {
        if libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((File::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])))
    }
}

/// A radix-2 Fourier transform of one window, gathered into bands that are
/// evenly spaced to the ear.
struct Spectrum {
    window: Vec<f32>,
    turns: Vec<(f32, f32)>,
    /// First and last bin of each band, half open.
    bins: Vec<(usize, usize)>,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Spectrum {
    fn new() -> Self {
        let angle = |i: usize| 2.0 * PI * i as f32 / WINDOW as f32;
        let edge = |band: usize| {
            let hertz = LOWEST * (HIGHEST / LOWEST).powf(band as f32 / BANDS as f32);
            (hertz * WINDOW as f32 / RATE as f32) as usize
        };
        Spectrum {
            window: (0..WINDOW).map(|i| 0.5 - 0.5 * angle(i).cos()).collect(),
            turns: (0..WINDOW / 2).map(|i| (angle(i).cos(), -angle(i).sin())).collect(),
            bins: (0..BANDS).map(|b| (edge(b), edge(b + 1).max(edge(b) + 1))).collect(),
            re: vec![0.0; WINDOW],
            im: vec![0.0; WINDOW],
        }
    }

    fn bands(&mut self, samples: impl Iterator<Item = f32>) -> [u8; BANDS] {
        let shift = usize::BITS - WINDOW.trailing_zeros();
        for (i, (sample, weight)) in samples.zip(&self.window).enumerate() {
            self.re[i.reverse_bits() >> shift] = sample * weight;
        }
        self.im.fill(0.0);
        let mut half = 1;
        while half < WINDOW {
            let stride = WINDOW / (2 * half);
            for start in (0..WINDOW).step_by(2 * half) {
                for k in 0..half {
                    let (cos, sin) = self.turns[k * stride];
                    let (a, b) = (start + k, start + k + half);
                    let re = self.re[b] * cos - self.im[b] * sin;
                    let im = self.re[b] * sin + self.im[b] * cos;
                    (self.re[b], self.im[b]) = (self.re[a] - re, self.im[a] - im);
                    (self.re[a], self.im[a]) = (self.re[a] + re, self.im[a] + im);
                }
            }
            half *= 2;
        }
        std::array::from_fn(|band| {
            let (from, to) = self.bins[band];
            // All the power in the band: treble bands are wider, which makes up
            // for music growing fainter towards the treble.
            let power: f32 = (from..to).map(|i| self.re[i].powi(2) + self.im[i].powi(2)).sum();
            // A full-scale tone gives a quarter of the window through this one.
            let level = 10.0 * (power / (WINDOW as f32 / 4.0).powi(2)).max(1e-12).log10();
            ((level / RANGE + 1.0).clamp(0.0, 1.0) * 255.0) as u8
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_lights_up_its_own_band() {
        for hertz in [110.0f32, 440.0, 3000.0] {
            let tone = (0..WINDOW).map(|i| (2.0 * PI * hertz * i as f32 / RATE as f32).sin() * 0.5);
            let bands = Spectrum::new().bands(tone);
            let loudest = (0..BANDS).max_by_key(|&b| bands[b]).unwrap();
            let place = (hertz / LOWEST).ln() / (HIGHEST / LOWEST).ln() * BANDS as f32;
            assert!(
                (loudest as f32 - place).abs() < 2.0,
                "{hertz} Hz fell in band {loudest}, not {place}"
            );
        }
    }

    #[test]
    fn each_side_has_its_own_peaks() {
        let analysis = Analysis {
            file: PathBuf::new(),
            shape: Mutex::default(),
            cancelled: AtomicBool::new(false),
            done: AtomicBool::new(false),
        };
        let mut heard = vec![[1.0, -0.5]; WINDOW + HOP];
        analysis.add(&mut heard, &mut Spectrum::new());
        assert_eq!(analysis.shape().peaks, [[255, 127]; 2]);
        // What has not made a whole window yet waits for more.
        assert_eq!(heard.len(), WINDOW - HOP);
    }

    #[test]
    fn an_outline_follows_the_sound() {
        let file = std::env::temp_dir().join(format!("mutty-outline-{}.wav", std::process::id()));
        let outline_of = |bytes: &[u8]| {
            std::fs::write(&file, bytes).unwrap();
            outline(&file, 4, &AtomicBool::new(false))
        };
        // Half a second at half the loudness, then as long in silence.
        let samples = (0..RATE).map(|i| if i < RATE / 2 { [0, 64] } else { [0, 0] });
        let samples: Vec<u8> = samples.flatten().collect();
        let mut wav = b"RIFF\xff\xff\xff\x7fWAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        for number in [RATE as u32, RATE as u32 * 2] {
            wav.extend(number.to_le_bytes());
        }
        wav.extend(b"\x02\0\x10\0data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        let steps = outline_of(&wav).unwrap();
        assert!(steps[0] > 80 && steps[0].abs_diff(steps[1]) < 9, "{steps:?}");
        assert_eq!(steps[2..], [0, 0]);
        assert!(outline_of(b"no music at all").is_err());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn silence_is_empty() {
        assert_eq!(Spectrum::new().bands([0.0; WINDOW].into_iter()), [0; BANDS]);
    }
}
