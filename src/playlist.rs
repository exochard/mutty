//! Playlists in `.m3u8` and `.m3u` files: parsing entries, resolving relative
//! paths without touching the disk, and keeping track order intact.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::text::clean;

/// A playlist read from a `.m3u8` or `.m3u` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playlist {
    pub path: PathBuf,
    pub name: String,
    /// Resolved song paths in playlist order.
    pub tracks: Vec<PathBuf>,
}

/// Whether a path has a supported playlist extension (`.m3u8` or `.m3u`).
pub fn is_playlist(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("m3u8") || e.eq_ignore_ascii_case("m3u"))
}

pub fn parse(path: &Path) -> anyhow::Result<Playlist> {
    use anyhow::Context;
    let bytes = fs::read(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(parse_text(path, &text))
}

/// Parse playlist text as if it lived at `path`.
pub fn parse_text(path: &Path, text: &str) -> Playlist {
    let base = path.parent().unwrap_or_else(|| Path::new(""));
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut name: Option<String> = None;
    let mut tracks = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#PLAYLIST:") {
            let trimmed = clean(rest);
            if !trimmed.is_empty() {
                name = Some(trimmed);
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some(resolved) = resolve_entry(base, line) {
            tracks.push(resolved);
        }
    }
    let name = name.unwrap_or_else(|| {
        path.file_stem()
            .map(|s| clean(&s.to_string_lossy()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Playlist".into())
    });
    Playlist {
        path: path.to_path_buf(),
        name,
        tracks,
    }
}

fn resolve_entry(base: &Path, line: &str) -> Option<PathBuf> {
    if let Some(rest) = line.strip_prefix("file://") {
        let raw = rest.strip_prefix("localhost").unwrap_or(rest);
        if !raw.starts_with('/') {
            return None;
        }
        let decoded = percent_decode(raw);
        return Some(normalize(Path::new(&decoded)));
    }
    // Skip remote streams (http://, https://, rtsp://, etc.); mutty plays local files.
    if let Some((scheme, _)) = line.split_once("://")
        && !scheme.is_empty()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
    {
        return None;
    }
    let candidate = Path::new(line);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else if line.contains('\\') && !base.join(candidate).exists() {
        base.join(line.replace('\\', "/"))
    } else {
        base.join(candidate)
    };
    Some(normalize(&joined))
}

/// Lexically normalize `.` and `..` components without hitting the filesystem.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extm3u_with_relative_paths_and_unicode_name() {
        let text = "\u{feff}#EXTM3U\r\n\
            #PLAYLIST:⚘\r\n\
            #EXTINF:211,Mac DeMarco - Heart to Heart\r\n\
            ../Mac DeMarco/Here Comes the Cowboy/08 Heart to Heart.opus\r\n\
            \r\n\
            #EXTINF:300,The Neighbourhood - Afraid\r\n\
            ../The Neighbourhood/I Love You/02 Afraid.opus\r\n\
            https://example.com/stream.mp3\r\n\
            file:///home/me/Music/Extra%20Track.flac\r\n";
        let pl = parse_text(Path::new("/home/me/Music/Playlists/⚘.m3u8"), text);
        assert_eq!(pl.name, "⚘");
        assert_eq!(
            pl.tracks,
            vec![
                PathBuf::from("/home/me/Music/Mac DeMarco/Here Comes the Cowboy/08 Heart to Heart.opus"),
                PathBuf::from("/home/me/Music/The Neighbourhood/I Love You/02 Afraid.opus"),
                PathBuf::from("/home/me/Music/Extra Track.flac"),
            ]
        );
    }

    #[test]
    fn falls_back_to_file_stem_and_normalizes_paths() {
        let text = "./sub/../a.opus\n/abs/x/../y.flac\n";
        let pl = parse_text(Path::new("/music/playlists/Late Night.m3u"), text);
        assert_eq!(pl.name, "Late Night");
        assert_eq!(
            pl.tracks,
            vec![PathBuf::from("/music/playlists/a.opus"), PathBuf::from("/abs/y.flac")]
        );
    }

    #[test]
    fn recognizes_playlist_extensions_case_insensitively() {
        assert!(is_playlist(Path::new("a.m3u8")));
        assert!(is_playlist(Path::new("a.M3U8")));
        assert!(is_playlist(Path::new("a.m3u")));
        assert!(!is_playlist(Path::new("a.opus")));
    }
}
