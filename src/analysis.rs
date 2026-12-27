//! How loud a song is from start to end. A second, silent mpv decodes the file
//! far faster than it plays, so looking never touches the sound and is ahead of
//! it.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail};

use crate::engine;
use crate::mpv::{EndReason, Event, Load, PropKind, PropValue};

pub const RATE: usize = 22_050;
/// Moments per second.
pub const MOMENTS: usize = 30;
const HOP: usize = RATE / MOMENTS;

pub struct Analysis {
    pub file: PathBuf,
    /// The power of each moment, 0 to 1. It grows from the start of the song.
    powers: Mutex<Vec<f32>>,
    cancelled: AtomicBool,
    done: AtomicBool,
}

impl Analysis {
    /// Begin in the background.
    pub fn start(file: &Path) -> io::Result<Arc<Self>> {
        let analysis = Arc::new(Analysis {
            file: file.to_path_buf(),
            powers: Mutex::default(),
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

    /// Whether all of the song has been heard.
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub fn powers(&self) -> MutexGuard<'_, Vec<f32>> {
        self.powers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) -> Result<()> {
        let (mut sum, mut count) = (0.0, 0);
        listen(&self.file, RATE, &self.cancelled, |samples| {
            let mut moments = Vec::new();
            for [left, right] in samples {
                sum += ((left + right) / 2.0).powi(2);
                count += 1;
                if count == HOP {
                    moments.push(sum / HOP as f32);
                    (sum, count) = (0.0, 0);
                }
            }
            self.powers().append(&mut moments);
        })
    }
}

/// Hear a whole file, left and right, as fast as it can be decoded, with so many
/// samples a second.
pub fn listen(file: &Path, rate: usize, cancelled: &AtomicBool, heard: impl FnMut(&[[f32; 2]]) + Send) -> Result<()> {
    listen_range(file, rate, None, None, cancelled, heard).map(|_| ())
}

/// Hear a range of a file (`start` and `end` in mpv syntax) and return mpv's
/// duration of the file if known.
pub fn listen_range(
    file: &Path,
    rate: usize,
    start: Option<&str>,
    end: Option<&str>,
    cancelled: &AtomicBool,
    heard: impl FnMut(&[[f32; 2]]) + Send,
) -> Result<Option<f64>> {
    let (samples, sink) = pipe()?;
    std::thread::scope(|scope| {
        // Ends when the decoder below closes its side of the pipe.
        scope.spawn(|| receive(samples, cancelled, heard));
        decode(file, rate, start, end, cancelled, sink)
    })
}

fn decode(
    file: &Path,
    rate: usize,
    start: Option<&str>,
    end: Option<&str>,
    cancelled: &AtomicBool,
    sink: OwnedFd,
) -> Result<Option<f64>> {
    // `sink` outlives the core below, so the number keeps its meaning.
    let path = format!("/proc/self/fd/{}", sink.as_raw_fd());
    let rate = rate.to_string();
    let core = engine::core(&[
        ("ao", "pcm"),
        ("ao-pcm-file", &path),
        ("ao-pcm-waveheader", "no"),
        ("audio-samplerate", &rate),
        ("audio-channels", "stereo"),
        ("audio-format", "float"),
        // It goes through the song once and never back.
        ("demuxer-max-bytes", "4MiB"),
        ("demuxer-max-back-bytes", "0"),
    ])?;
    let mut opts = Vec::new();
    if let Some(start) = start {
        opts.push(("start", start));
    }
    if let Some(end) = end {
        opts.push(("end", end));
    }
    core.observe(0, "duration", PropKind::Double)?;
    core.load(file, Load::Now, &opts)?;
    let mut duration = None;
    while !cancelled.load(Ordering::Relaxed) {
        match core.wait_event(0.1) {
            Event::Property {
                id: 0,
                value: PropValue::Double(secs),
            } => duration = Some(secs),
            Event::EndFile(_, EndReason::Eof | EndReason::NoSound) | Event::Shutdown => break,
            Event::EndFile(_, EndReason::Error(why)) => bail!(why),
            _ => {}
        }
    }
    Ok(duration)
}

fn receive(mut samples: File, cancelled: &AtomicBool, mut heard: impl FnMut(&[[f32; 2]])) {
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
        let (pairs, _) = bytes[..read].as_chunks::<8>();
        both.clear();
        both.extend(pairs.iter().map(|[a, b, c, d, e, f, g, h]| {
            [
                f32::from_ne_bytes([*a, *b, *c, *d]),
                f32::from_ne_bytes([*e, *f, *g, *h]),
            ]
        }));
        heard(&both);
        // A pair can be cut in two; its beginning waits for the rest.
        let whole = read - read % 8;
        bytes.copy_within(whole..read, 0);
        held = read - whole;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_song_is_heard_from_start_to_end() {
        let file = std::env::temp_dir().join(format!("mutty-heard-{}.wav", std::process::id()));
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
        std::fs::write(&file, wav).unwrap();
        let analysis = Analysis::start(&file).unwrap();
        while !analysis.is_done() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let powers = analysis.powers();
        assert!((MOMENTS - 1..=MOMENTS).contains(&powers.len()), "{}", powers.len());
        // One channel is spread over two at the same power.
        assert!(
            (powers[5] - 0.125).abs() < 0.02 && powers[MOMENTS - 2] < 0.001,
            "{powers:?}"
        );
        std::fs::remove_file(&file).unwrap();
    }
}
