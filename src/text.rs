//! Display text: untrusted strings cleaned for the terminal, widths and times.

use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use unicode_width::UnicodeWidthStr;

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
    for c in s.chars() {
        out.push(c);
        // Measured as a whole: a sign can widen the one before it.
        if width(&out) > budget {
            out.pop();
            break;
        }
    }
    if max > 0 {
        out.truncate(out.trim_end_matches([' ', '.']).len());
        out.push('…');
    }
    out
}

/// The same for a name that can end with a count, as in "Tides, 12 songs", which
/// stays.
pub fn fit_counted(name: &str, max: usize) -> String {
    let at = name.rfind(", ").filter(|_| name.ends_with(" songs"));
    let (name, count) = name.split_at(at.unwrap_or(name.len()));
    fit(name, max.saturating_sub(width(count))) + count
}

/// A path cut to at most `max` columns: the first folders go, the name stays.
pub fn fit_path(path: &str, max: usize) -> String {
    if width(path) <= max {
        return path.to_string();
    }
    let mut ends = path.match_indices('/').map(|(at, _)| &path[at..]);
    match ends.find(|end| width(end) < max) {
        Some(end) => format!("…{end}"),
        None => fit(path.rsplit('/').next().unwrap_or(path), max),
    }
}

/// A path as in an address, with everything written out that means something
/// there.
pub fn quoted(path: &Path) -> String {
    let mut quoted = String::new();
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                quoted.push(char::from(*byte))
            }
            _ => quoted.push_str(&format!("%{byte:02X}")),
        }
    }
    quoted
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

/// The letters of a text one by one, each with whether a search for these
/// folded words finds it.
pub fn found<'a>(text: &'a str, words: &[String]) -> Vec<(&'a str, bool)> {
    let mut folded = String::new();
    // Where each letter begins and ends once it is folded.
    let mut letters = Vec::new();
    for (at, c) in text.char_indices() {
        let from = folded.len();
        let letter = &text[at..at + c.len_utf8()];
        folded.push_str(&fold(letter));
        letters.push((letter, from..folded.len()));
    }
    let hits: Vec<_> = (words.iter())
        .flat_map(|word| folded.match_indices(word.as_str()))
        .map(|(at, word)| at..at + word.len())
        .collect();
    let is_hit = |at: &std::ops::Range<usize>| hits.iter().any(|hit| hit.start < at.end && at.start < hit.end);
    letters.into_iter().map(|(letter, at)| (letter, is_hit(&at))).collect()
}

/// The name of an artist without case, accents or a leading "the".
pub fn fold_artist(name: &str) -> String {
    let name = fold(name);
    name.strip_prefix("the ").unwrap_or(&name).to_string()
}

/// Lower case without accents on Latin letters, so "gravita" finds "gravità".
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
            'ď' | 'đ' => 'd',
            'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
            'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
            'ķ' => 'k',
            'ĺ' | 'ļ' | 'ľ' | 'ł' => 'l',
            'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
            'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
            'ŕ' | 'ŗ' | 'ř' => 'r',
            'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
            'ţ' | 'ť' | 'ț' => 't',
            'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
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
        assert_eq!(fit_path("/music/Air/01 Run.flac", 22), "/music/Air/01 Run.flac");
        assert_eq!(fit_path("/music/Air/01 Run.flac", 21), "…/Air/01 Run.flac");
        assert_eq!(fit_path("/music/Air/01 Run.flac", 12), "01 Run.flac");
        assert_eq!(fit_counted("Moon Safari, 10 songs", 18), "Moon Sa…, 10 songs");
        assert_eq!(fit_counted("Tomorrow, and the day after", 9), "Tomorrow…");
        // A sign that follows makes the heart two cells wide.
        for room in 0..9 {
            assert!(
                width(&fit(
                    "\u{2764}\u{fe0f}\u{2764}\u{fe0f}\u{2764}\u{fe0f}\u{2764}\u{fe0f}",
                    room
                )) <= room
            );
        }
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

    #[test]
    fn what_a_search_finds_is_marked_in_the_text_as_written() {
        let marked = |text: &str, words: &[&str]| -> String {
            let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
            let letters = found(text, &words).into_iter();
            letters
                .map(|(letter, hit)| if hit { letter.to_uppercase() } else { "-".into() })
                .collect()
        };
        assert_eq!(marked("La gravità è", &["vita"]), "------VITÀ--");
        assert_eq!(marked("on and on", &["on", "nd"]), "ON--ND-ON");
        assert_eq!(marked("Ten", &["x"]), "---");
        assert_eq!(marked("", &["x"]), "");
    }
}
