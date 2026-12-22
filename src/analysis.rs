//! The shape of a song: how loud it is over time, and which notes sound when.
//! A second, silent mpv decodes the file far faster than it plays, so the
//! picture never touches the sound and is ready ahead of it.

use std::f32::consts::PI;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Result;

use crate::engine;
use crate::mpv::{EndReason, Event, Load};

const RATE: usize = 22_050;
/// Moments per second.
pub const MOMENTS: usize = 30;
const HOP: usize = RATE / MOMENTS;
/// Samples each moment looks at; long enough to tell bass notes apart.
const WINDOW: usize = 2048;
pub const BANDS: usize = 64;
const LOWEST: f32 = 40.0;
const HIGHEST: f32 = 10_000.0;
/// Decibels between silence and full scale on the stored 0 to 255.
pub const RANGE: f32 = 80.0;

#[derive(Default)]
pub struct Shape {
    /// The peak of each moment, 0 to 255.
    pub peaks: Vec<u8>,
    /// Bands from bass to treble, in decibels scaled to 0 to 255.
    pub bands: Vec<[u8; BANDS]>,
    /// The loudest band so far, which the picture is measured against.
    pub loudest: u8,
}

pub struct Analysis {
    pub file: PathBuf,
    shape: Mutex<Shape>,
    cancelled: AtomicBool,
}

impl Analysis {
    /// Begin in the background; the shape fills from the start of the song.
    pub fn start(file: &Path) -> io::Result<Arc<Self>> {
        let analysis = Arc::new(Analysis {
            file: file.to_path_buf(),
            shape: Mutex::default(),
            cancelled: AtomicBool::new(false),
        });
        let ours = analysis.clone();
        std::thread::Builder::new().name("analysis".into()).spawn(move || {
            // Without a picture the song still plays, so a failure stays quiet.
            let _ = ours.run();
        })?;
        Ok(analysis)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn shape(&self) -> MutexGuard<'_, Shape> {
        self.shape.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) -> Result<()> {
        let (samples, sink) = pipe()?;
        std::thread::scope(|scope| {
            // Ends when the decoder below closes its side of the pipe.
            scope.spawn(|| self.measure(samples));
            self.decode(sink)
        })
    }

    fn decode(&self, sink: OwnedFd) -> Result<()> {
        // `sink` outlives the core below, so the number keeps its meaning.
        let path = format!("/proc/self/fd/{}", sink.as_raw_fd());
        let rate = RATE.to_string();
        let core = engine::core(&[
            ("ao", "pcm"),
            ("ao-pcm-file", &path),
            ("ao-pcm-waveheader", "no"),
            ("audio-samplerate", &rate),
            ("audio-channels", "mono"),
            ("audio-format", "s16"),
        ])?;
        core.load(&self.file, Load::Now)?;
        while !self.cancelled.load(Ordering::Relaxed) {
            if let Event::EndFile(_, EndReason::Eof | EndReason::NoSound | EndReason::Error(_)) | Event::Shutdown =
                core.wait_event(0.1)
            {
                break;
            }
        }
        Ok(())
    }

    fn measure(&self, mut samples: File) {
        let mut spectrum = Spectrum::new();
        // Half a window of silence centres each moment on its own time.
        let mut heard = vec![0.0f32; WINDOW / 2];
        let mut bytes = vec![0u8; 1 << 16];
        let mut odd = 0;
        while !self.cancelled.load(Ordering::Relaxed) {
            let read = match samples.read(&mut bytes[odd..]) {
                Ok(0) => break,
                Ok(n) => odd + n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            let whole = read & !1;
            let samples = bytes[..whole].as_chunks().0;
            heard.extend(samples.iter().map(|b| f32::from(i16::from_ne_bytes(*b)) / 32768.0));
            odd = read - whole;
            if odd == 1 {
                bytes[0] = bytes[whole];
            }
            self.add(&mut heard, &mut spectrum);
        }
        heard.extend([0.0; WINDOW / 2]);
        self.add(&mut heard, &mut spectrum);
    }

    /// Turn every full window into a moment and keep the rest for later.
    fn add(&self, heard: &mut Vec<f32>, spectrum: &mut Spectrum) {
        let mut at = 0;
        let mut peaks = Vec::new();
        let mut bands = Vec::new();
        while at + WINDOW <= heard.len() {
            let window = &heard[at..at + WINDOW];
            let middle = &window[(WINDOW - HOP) / 2..(WINDOW + HOP) / 2];
            peaks.push((middle.iter().fold(0.0f32, |top, s| top.max(s.abs())) * 255.0) as u8);
            bands.push(spectrum.bands(window));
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

    fn bands(&mut self, samples: &[f32]) -> [u8; BANDS] {
        let shift = usize::BITS - WINDOW.trailing_zeros();
        for (i, (sample, weight)) in samples.iter().zip(&self.window).enumerate() {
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
            let tone: Vec<f32> = (0..WINDOW)
                .map(|i| (2.0 * PI * hertz * i as f32 / RATE as f32).sin() * 0.5)
                .collect();
            let bands = Spectrum::new().bands(&tone);
            let loudest = (0..BANDS).max_by_key(|&b| bands[b]).unwrap();
            let place = (hertz / LOWEST).ln() / (HIGHEST / LOWEST).ln() * BANDS as f32;
            assert!(
                (loudest as f32 - place).abs() < 2.0,
                "{hertz} Hz fell in band {loudest}, not {place}"
            );
        }
    }

    #[test]
    fn silence_is_empty() {
        assert_eq!(Spectrum::new().bands(&[0.0; WINDOW]), [0; BANDS]);
    }
}
