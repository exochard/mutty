//! Headphone frequency-response correction from AutoEq (MIT, Jaakko Pasanen).
//! Supports built-in profiles and any AutoEq `GraphicEQ.txt` or
//! `ParametricEQ.txt` file on disk.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use mutty_filter::chain::{Band, CENTRES, Shape};

use super::measure::{RATE, STEPS, frequency};

/// A headphone correction curve sampled at each `measure::frequency(step)`,
/// normalised so 1 kHz sits at 0 dB.
#[derive(Clone, Debug, PartialEq)]
pub struct Headphones {
    pub curve: [f64; STEPS],
    /// Stable hash of `curve`, kept in recipe caches instead of the array.
    pub id: u64,
    pub filters: Vec<(Band, f32)>,
    pub preamp: f32,
}

/// Built-in headphone profiles.
pub const BUILTIN: &[&str] = &["cmf-buds-pro-2"];

/// CMF by Nothing Buds Pro 2 (derived from RTINGS Brüel & Kjær 5128 measurement
/// via AutoEq, MIT licence, shaped to a Harman-warm in-ear preference shelf so
/// deep sub-bass stays authoritative while the 120–260 Hz upper-bass bloat is
/// cleaned, the 3.5 kHz vocal dip is restored, and the 7 kHz spike is smoothed).
const CMF_BUDS_PRO_2: &[(f64, f64)] = &[
    (20.0, -1.8),
    (32.0, -1.6),
    (50.0, -2.2),
    (78.0, -2.6),
    (115.0, -3.5),
    (155.0, -4.0),
    (210.0, -3.4),
    (290.0, -2.2),
    (400.0, -1.0),
    (565.0, -0.3),
    (800.0, -0.1),
    (1000.0, 0.0),
    (1400.0, 0.5),
    (2000.0, 1.2),
    (2800.0, 2.0),
    (3600.0, 3.0),
    (4400.0, 2.0),
    (5400.0, -0.6),
    (6500.0, -2.2),
    (7500.0, -2.6),
    (9000.0, -1.8),
    (11000.0, -0.4),
    (13500.0, 1.0),
    (16860.0, 1.8),
    (19871.0, 1.5),
];

// Joint least-squares fit to the points above at 44.1, 48 and 96 kHz.
// Only the two outer filters are shelves. The dense response test checks
// the cascade at playback strengths against the original interpolation.
const CMF_FILTERS: [(f32, f32, f32); CENTRES.len()] = [
    (26.15, 1.0529, -1.1169),
    (49.40, 0.6623, -1.7758),
    (114.77, 1.1535, -1.1598),
    (154.09, 4.0000, -0.3245),
    (194.19, 0.7752, -2.8313),
    (510.15, 1.1446, 0.2543),
    (973.07, 2.5926, -0.1140),
    (1928.06, 1.1881, 0.5411),
    (2382.57, 3.7912, 0.1501),
    (3846.32, 1.2704, 3.6398),
    (6156.92, 1.2879, -1.9282),
    (7776.90, 1.3664, -1.8848),
    (13366.33, 1.5200, 1.2211),
    (14819.02, 1.1617, 1.3720),
];

#[cfg(test)]
pub(super) fn cmf_target(hz: f64) -> f64 {
    interpolate(CMF_BUDS_PRO_2, hz)
}

impl Headphones {
    /// Load a built-in profile by name or parse an AutoEq file from disk.
    pub fn load(spec: &str) -> Result<Self> {
        let spec = spec.trim();
        match spec.to_ascii_lowercase().as_str() {
            "cmf-buds-pro-2" => {
                let mut hp = Self::from_points(CMF_BUDS_PRO_2);
                hp.filters = CMF_FILTERS
                    .iter()
                    .enumerate()
                    .map(|(i, &(hz, q, gain))| {
                        let kind = match i {
                            0 => Shape::Low,
                            _ if i + 1 == CMF_FILTERS.len() => Shape::High,
                            _ => Shape::Peak,
                        };
                        (Band { hz, q, kind }, gain)
                    })
                    .collect();
                Ok(hp.with_filter_id())
            }
            _ => {
                let path = expand_home(spec);
                let text = std::fs::read_to_string(&path).with_context(|| {
                    format!(
                        "tuning.headphones: {spec:?} is neither a built-in profile ({}) nor a readable AutoEq file",
                        BUILTIN.join(", ")
                    )
                })?;
                Self::parse(&text, &path)
            }
        }
    }

    /// Parse either an AutoEq `GraphicEQ.txt` or `ParametricEQ.txt` document.
    pub fn parse(text: &str, name: &Path) -> Result<Self> {
        if let Some(rest) = text.lines().find_map(|line| line.trim().strip_prefix("GraphicEQ:")) {
            let points = parse_graphic(rest).with_context(|| name.display().to_string())?;
            ensure!(
                points.len() >= 2,
                "{}: GraphicEQ has fewer than two points",
                name.display()
            );
            return Ok(Self::from_points(&points));
        }
        let (filters, preamp) = parse_parametric(text).with_context(|| name.display().to_string())?;
        ensure!(
            !filters.is_empty(),
            "{}: expected an AutoEq GraphicEQ.txt or ParametricEQ.txt file",
            name.display()
        );
        let mut hp = Self::from_filters(&filters);
        // Keep exact biquads when they fit. Larger profiles use the
        // combined response of every filter, like a graphic EQ.
        if filters.len() <= CENTRES.len() {
            hp.filters = filters;
        }
        hp.preamp = preamp;
        Ok(hp.with_filter_id())
    }

    fn with_filter_id(mut self) -> Self {
        for (band, gain) in &self.filters {
            for v in [band.hz, band.q, band.kind as u8 as f32, *gain] {
                self.id = (self.id ^ u64::from(v.to_bits())).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        self.id = (self.id ^ u64::from(self.preamp.to_bits())).max(1);
        self
    }

    fn from_points(points: &[(f64, f64)]) -> Self {
        let at = |freq: f64| interpolate(points, freq);
        let anchor = at(1000.0);
        let curve = std::array::from_fn(|step| (at(frequency(step)) - anchor).clamp(-15.0, 15.0));
        Self::new(curve)
    }

    fn from_filters(filters: &[(Band, f32)]) -> Self {
        let rate = RATE as f64;
        let at = |freq: f64| {
            filters
                .iter()
                .map(|(band, g)| band.filter(rate, 0, (*g).into()).gain(rate, freq))
                .sum::<f64>()
        };
        let anchor = at(1000.0);
        let curve = std::array::from_fn(|step| (at(frequency(step)) - anchor).clamp(-15.0, 15.0));
        Self::new(curve)
    }

    fn new(curve: [f64; STEPS]) -> Self {
        // FNV-1a 64-bit over quantised millidecibels so cache keys are stable
        // across runs and platforms.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &db in &curve {
            let q = (db * 1000.0).round() as i64;
            for b in q.to_le_bytes() {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        // 0 is reserved for "no headphone correction".
        Headphones {
            curve,
            id: hash.max(1),
            filters: Vec::new(),
            preamp: 0.,
        }
    }
}

fn expand_home(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::home_dir()
    {
        return home.join(rest);
    }
    std::path::PathBuf::from(path)
}

fn interpolate(points: &[(f64, f64)], freq: f64) -> f64 {
    if freq <= points[0].0 {
        return points[0].1;
    }
    let last = points[points.len() - 1];
    if freq >= last.0 {
        return last.1;
    }
    let next = points.partition_point(|(f, _)| *f < freq).clamp(1, points.len() - 1);
    let [(f0, g0), (f1, g1)] = [points[next - 1], points[next]];
    let way = ((freq / f0).log2() / (f1 / f0).log2()).clamp(0.0, 1.0);
    g0 + (g1 - g0) * way
}

fn parse_graphic(rest: &str) -> Result<Vec<(f64, f64)>> {
    let mut points = Vec::new();
    for pair in rest.split(';') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.split_whitespace();
        let (Some(f), Some(g), None) = (parts.next(), parts.next(), parts.next()) else {
            bail!("bad GraphicEQ pair {pair:?}");
        };
        let freq: f64 = f.parse().with_context(|| format!("bad frequency {f:?}"))?;
        let gain: f64 = g.parse().with_context(|| format!("bad gain {g:?}"))?;
        ensure!(
            freq > 0.0 && freq.is_finite() && gain.is_finite(),
            "out-of-range GraphicEQ pair {pair:?}"
        );
        points.push((freq, gain));
    }
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(points)
}

fn parse_parametric(text: &str) -> Result<(Vec<(Band, f32)>, f32)> {
    let mut preamp = 0f32;
    let rate = RATE as f64;
    let mut filters = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("Preamp:") {
            preamp = value
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches("dB")
                .parse()
                .context("invalid Preamp")?;
            ensure!(
                preamp.is_finite() && mutty_filter::chain::factor(preamp.into()).is_normal(),
                "invalid Preamp"
            );
            continue;
        }
        if !line.starts_with("Filter ") {
            continue;
        }
        let Some((_, rest)) = line.split_once(':') else {
            continue;
        };
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if tokens.first().copied() != Some("ON") {
            continue;
        }
        let Some(&kind) = tokens.get(1) else { continue };
        let value = |key: &str| -> Option<f64> {
            let pos = tokens.iter().position(|t| *t == key)?;
            tokens
                .get(pos + 1)?
                .trim_end_matches("Hz")
                .trim_end_matches("dB")
                .parse()
                .ok()
        };
        let Some(fc) = value("Fc").filter(|f| *f > 0.0 && *f < rate / 2.0) else {
            bail!("missing or invalid Fc in {line:?}");
        };
        let Some(gain) = value("Gain").filter(|g| g.is_finite()) else {
            bail!("missing or invalid Gain in {line:?}");
        };
        let q = if tokens.contains(&"Q") {
            value("Q").context("invalid Q")?
        } else {
            std::f64::consts::FRAC_1_SQRT_2
        };
        ensure!(q > 0.0 && q.is_finite(), "invalid Q in {line:?}");
        let kind = match kind {
            "PK" | "PEQ" => Shape::Peak,
            "LSC" | "LS" | "LSQ" => Shape::Low,
            "HSC" | "HS" | "HSQ" => Shape::High,
            _ => continue,
        };
        let band = Band {
            hz: fc as f32,
            q: q as f32,
            kind,
        };
        ensure!(
            band.hz.is_normal()
                && band.q.is_normal()
                && band.filter(rate, 0, gain).gain(rate, fc).is_finite()
                && mutty_filter::chain::factor(gain).is_normal(),
            "invalid filter in {line:?}"
        );
        filters.push((band, gain as f32));
    }
    Ok((filters, preamp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_and_graphic_fits_of_the_same_curve_use_distinct_recipes() {
        let native = Headphones::load("cmf-buds-pro-2").unwrap();
        let graphic = Headphones::from_points(CMF_BUDS_PRO_2);
        assert_eq!(native.curve, graphic.curve);
        assert_ne!(native.id, graphic.id);
    }

    #[test]
    fn cmf_buds_pro_2_cuts_bloated_bass_and_lifts_presence() {
        let hp = Headphones::load("cmf-buds-pro-2").unwrap();
        let step_near = |hz: f64| {
            (0..STEPS)
                .min_by(|&a, &b| (frequency(a) - hz).abs().total_cmp(&(frequency(b) - hz).abs()))
                .unwrap()
        };
        // Normalised at 1 kHz.
        assert!(hp.curve[step_near(1000.0)].abs() < 0.3);
        // Preserves sub-bass weight (~ -2.2 dB at 50 Hz), cleans upper-bass bloat
        // (~ -4.0 dB at 155 Hz), lifts vocal presence (~ +3 dB at 3.6 kHz),
        // and smooths 7.5 kHz sibilance (~ -2.6 dB).
        assert!(
            (-3.5..-1.0).contains(&hp.curve[step_near(50.0)]),
            "50Hz: {}",
            hp.curve[step_near(50.0)]
        );
        assert!(
            hp.curve[step_near(155.0)] < -3.0,
            "155Hz: {}",
            hp.curve[step_near(155.0)]
        );
        assert!(
            hp.curve[step_near(3600.0)] > 2.2,
            "3.6kHz: {}",
            hp.curve[step_near(3600.0)]
        );
        assert!(
            hp.curve[step_near(7500.0)] < -2.0,
            "7.5kHz: {}",
            hp.curve[step_near(7500.0)]
        );
    }

    #[test]
    fn autoeq_graphic_and_parametric_files_parse_cleanly() {
        let graphic = "GraphicEQ: 50 -6.0; 1000 0.0; 4000 4.0; 16000 2.0\n";
        let g = Headphones::parse(graphic, Path::new("test.txt")).unwrap();
        assert!(g.curve[4] < -4.0 && g.id != 0);

        let peq = "\
Preamp: -6.1 dB
Filter 1: ON LSC Fc 105 Hz Gain -7.7 dB Q 0.70
Filter 2: ON PK Fc 4401 Hz Gain 20.0 dB Q 0.64
Filter 3: ON PK Fc 5570 Hz Gain -17.1 dB Q 0.64
Filter 4: ON HSC Fc 10000 Hz Gain 3.4 dB Q 0.70
";
        let p = Headphones::parse(peq, Path::new("peq.txt")).unwrap();
        assert!(p.id != 0);
        assert!(Headphones::parse("nonsense", Path::new("bad.txt")).is_err());
    }
}
