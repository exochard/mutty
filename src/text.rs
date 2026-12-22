//! Display text: untrusted strings cleaned for the terminal, widths and times.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Remove control characters (including ESC) so a tag cannot drive the
/// terminal. Tabs and newlines become spaces.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.trim().chars() {
        match c {
            '\t' | '\n' | '\r' => out.push(' '),
            c if c.is_control() => {}
            // Bidi overrides and isolates can reorder the text around them.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c => out.push(c),
        }
    }
    out
}

pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Cut to at most `max` columns, ending with an ellipsis when cut.
pub fn fit(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    let budget = max.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        out.push(c);
    }
    if max > 0 {
        out.truncate(out.trim_end().len());
        out.push('…');
    }
    out
}

/// 75 -> "1:15", 3725 -> "1:02:05".
pub fn clock(secs: f64) -> String {
    let t = secs.max(0.0).floor() as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A length to go by: "6 h 2 min", "12 min".
pub fn rough(secs: f64) -> String {
    let minutes = (secs / 60.0).ceil().max(0.0) as u64;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// Parse "90", "1:30", "1:02:03", "90.5".
pub fn parse_clock(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for (i, part) in parts.iter().enumerate() {
        let v: f64 = part.parse().ok().filter(|v: &f64| v.is_finite() && *v >= 0.0)?;
        if (i > 0 && v >= 60.0) || (i + 1 < parts.len() && v.fract() != 0.0) {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

/// Lower case without accents on Latin letters, so "gravita" finds "gravità".
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à'..='å' => 'a',
            'ç' => 'c',
            'è'..='ë' => 'e',
            'ì'..='ï' => 'i',
            'ñ' => 'n',
            'ò'..='ö' | 'ø' => 'o',
            'ù'..='ü' => 'u',
            'ý' | 'ÿ' => 'y',
            '’' => '\'',
            c => c,
        })
        // A capital with a dot above lowers to a letter and a combining mark.
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_cannot_carry_escape_codes_or_reorder_text() {
        assert_eq!(clean(" a\x1b]0;x\x07b\u{202e}c\nd "), "a]0;xbc d");
    }

    #[test]
    fn wide_letters_are_cut_whole() {
        assert_eq!(fit("デスロウ", 5), "デス…");
        assert_eq!(fit("デスロウ", 8), "デスロウ");
        assert_eq!(fit("Broke For Free", 11), "Broke For…");
        assert_eq!(fit("abc", 0), "");
    }

    #[test]
    fn times_read_back() {
        for (text, secs) in [("0:07", 7.0), ("4:15", 255.0), ("1:02:05", 3725.0)] {
            assert_eq!(clock(secs), text);
            assert_eq!(parse_clock(text), Some(secs));
        }
        for bad in ["", "1:", "1:60", "1.5:00", "1:2:3:4", "-1"] {
            assert_eq!(parse_clock(bad), None, "{bad}");
        }
    }

    #[test]
    fn search_ignores_case_and_accents() {
        assert_eq!(fold("Centro di GRAVITÀ"), "centro di gravita");
        assert_eq!(fold("İstanbul"), "istanbul");
    }
}
