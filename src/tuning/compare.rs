//! A blind comparison of the decoded source and the actual tuning chain.
//! Each excerpt has its own gain. The source bypasses even the limiter.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, ensure};
use mutty_filter::chain::{Chain, heard};

use super::measure::Loudness;
use super::{RATE, Taste, find};
use crate::analysis::listen_range;
const HEADER: u32 = 56;

struct Passage {
    meter: Loudness,
    peak: f64,
    audio: BufWriter<File>,
}

impl Passage {
    fn new(path: &Path) -> Result<Self> {
        let mut audio = BufWriter::new(File::create_new(path)?);
        audio.write_all(&[0; HEADER as usize])?;
        Ok(Self {
            meter: Loudness::new(),
            peak: 0.0,
            audio,
        })
    }

    fn push(&mut self, frame: [f64; 2]) -> Result<()> {
        self.meter.hear(frame);
        for sample in frame {
            ensure!(sample.is_finite(), "Non-finite audio in comparison");
            self.peak = self.peak.max(sample.abs());
            self.audio.write_all(&(sample as f32).to_le_bytes())?;
        }
        Ok(())
    }

    fn level(&self) -> Result<f64> {
        self.meter
            .total()
            .context("Choose a passage with at least 0.4 seconds of audible music")
    }

    /// Finalize in place so memory use stays bounded even for whole albums.
    fn finish(mut self, target: f64) -> Result<()> {
        let gain = 10_f32.powf(((target - self.level()?) / 20.0) as f32);
        self.audio.flush()?;
        let size = u32::try_from(self.audio.stream_position()? - u64::from(HEADER))?;
        self.audio.rewind()?;
        let mut out = self.audio;
        out.write_all(b"RIFF")?;
        out.write_all(&(size + HEADER - 8).to_le_bytes())?;
        out.write_all(b"WAVEfmt \x10\0\0\0\x03\0\x02\0")?;
        out.write_all(&(RATE as u32).to_le_bytes())?;
        out.write_all(&(RATE as u32 * 8).to_le_bytes())?;
        out.write_all(b"\x08\0\x20\0fact\x04\0\0\0")?;
        out.write_all(&(size / 8).to_le_bytes())?;
        out.write_all(b"data")?;
        out.write_all(&size.to_le_bytes())?;
        out.flush()?;
        // Positional reads leave the writer's offset alone.
        let mut offset = u64::from(HEADER);
        let mut bytes = [0; 65536];
        while offset < u64::from(size + HEADER) {
            let count = bytes.len().min((u64::from(size + HEADER) - offset) as usize);
            out.get_ref().read_exact_at(&mut bytes[..count], offset)?;
            for frame in bytes[..count].as_chunks_mut::<4>().0 {
                *frame = (f32::from_le_bytes(*frame) * gain).to_le_bytes();
            }
            out.write_all(&bytes[..count])?;
            offset += count as u64;
        }
        out.flush()?;
        Ok(())
    }
}

pub fn render(file: &Path, out: &Path, range: &str, taste: &Taste) -> Result<String> {
    let (a, b) = range
        .split_once("..")
        .context("Use a range in seconds, such as 30..45")?;
    let frame = |value: &str| -> Result<u64> {
        let secs: f64 = value.parse().context("Expected seconds")?;
        ensure!(secs.is_finite() && secs >= 0.0, "Invalid comparison time");
        Ok((secs * RATE as f64).round() as u64)
    };
    let (start, end) = (frame(a)?, frame(b)?);
    ensure!(
        start < end && end - start <= u64::from(u32::MAX - HEADER) / 8,
        "Invalid range for a stereo WAV file"
    );
    ensure!(file.is_file(), "Choose a local song");
    ensure!(!out.try_exists()?, "Choose a new comparison directory");
    let file = file.canonicalize()?;
    let staging = out.with_file_name(format!(".mutty-compare-{}", std::process::id()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .with_context(|| format!("Cannot prepare {}", out.display()))?;
    let result = trial(&file, &staging, start, end, taste).and_then(|report| {
        crate::files::rename_new(&staging, out)?;
        Ok(report)
    });
    if result.is_err() {
        // Only discard files created for this incomplete comparison.
        for name in ["A.wav", "B.wav", "key.txt"] {
            let _ = fs::remove_file(staging.join(name));
        }
        let _ = fs::remove_dir(staging);
    }
    result
}

fn trial(file: &Path, out: &Path, start: u64, end: u64, taste: &Taste) -> Result<String> {
    let cancel = AtomicBool::new(false);
    let recipe = find(file, taste, &cancel)?;
    let mut chain = Chain::new(RATE as f64, recipe);
    let delay = chain.latency() as u64;
    let mut bit = [0];
    File::open("/dev/urandom")?.read_exact(&mut bit)?;
    let names = if bit[0] & 1 == 0 { ["A", "B"] } else { ["B", "A"] };
    let mut raw = Passage::new(&out.join(format!("{}.wav", names[0])))?;
    let mut tuned = Passage::new(&out.join(format!("{}.wav", names[1])))?;
    let mut at = 0u64;
    let mut result = Ok(());
    let mut take = |input: [f64; 2], padding: bool| -> Result<()> {
        if !padding && (start..end).contains(&at) {
            raw.push(input)?;
        }
        let sound = chain.pass(input);
        if at >= delay && (start..end).contains(&(at - delay)) {
            tuned.push(sound)?;
        }
        at += 1;
        Ok(())
    };
    // Play in from the beginning so dynamics and filters are already warm.
    // mpv stops on packet boundaries. Decode beyond the requested window
    // and let the frame counters above select the exact interval.
    let until = (1. + (end as f64 + delay as f64) / RATE as f64).to_string();
    listen_range(file, RATE, None, Some(&until), &cancel, |pairs| {
        for &pair in pairs {
            if result.is_err() {
                break;
            }
            result = take(heard(pair), false);
        }
    })?;
    result?;
    for _ in 0..delay {
        take([0.0; 2], true)?;
    }
    ensure!(at - delay >= end, "The selected passage ends after the song");
    let levels = [raw.level()?, tuned.level()?];
    let mut target = levels[0].min(levels[1]);
    for passage in [&raw, &tuned] {
        target = target.min(passage.level()? - 20.0 * passage.peak.log10() - 1.0);
    }
    raw.finish(target)?;
    tuned.finish(target)?;
    let mut key = File::create_new(out.join("key.txt"))?;
    writeln!(
        key,
        "{} raw\n{} tuned\nBefore matching, raw {:.3} LUFS, tuned {:.3} LUFS",
        names[0], names[1], levels[0], levels[1]
    )?;
    Ok(format!("A.wav and B.wav  ·  {target:.2} LUFS  ·  reveal with key.txt"))
}
