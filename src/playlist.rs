//! Playlists in `.m3u8` and `.m3u` files: parsing entries, resolving relative
//! paths without touching the disk, and keeping track order intact.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};

use crate::text::{clean, quoted};

/// A playlist read from a `.m3u8` or `.m3u` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playlist {
    pub path: PathBuf,
    pub name: String,
    /// Resolved song paths in playlist order.
    pub tracks: Vec<PathBuf>,
    pub source: Arc<str>,
    lines: Vec<usize>,
}

pub enum Edit {
    Append(Vec<PathBuf>),
    Remove(usize),
    Swap(usize, usize),
    Name(String),
}

/// Exact bytes are checked again by the file worker, including for Undo.
pub struct Revision {
    pub path: PathBuf,
    pub before: Arc<str>,
    pub after: Arc<str>,
    /// Visible rows before and after a move, including duplicate entries.
    pub moved: Option<(usize, usize)>,
}

impl Playlist {
    pub fn edit(&self, edit: Edit) -> Result<Revision> {
        let text = self.source.trim_start_matches('\u{feff}');
        let bom = &self.source[..self.source.len() - text.len()];
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let mut lines: Vec<_> = text.split_inclusive('\n').map(str::to_owned).collect();
        let track = |i: usize| -> Result<_> {
            let &line = self.lines.get(i).context("Choose a playlist song")?;
            let mut start = line;
            while start > 0 && lines[start - 1].trim_start().starts_with("#EXTINF:") {
                start -= 1;
            }
            Ok(start..line + 1)
        };
        match edit {
            Edit::Append(paths) => {
                ensure!(!paths.is_empty(), "Choose a song or a record");
                if let Some(last) = lines.last_mut().filter(|l| !l.ends_with('\n')) {
                    last.push_str(newline);
                }
                for path in paths {
                    ensure!(path.is_absolute(), "Playlists need local files");
                    lines.push(format!("file://{}{newline}", quoted(&path)));
                }
            }
            Edit::Remove(at) => {
                lines.drain(track(at)?);
            }
            Edit::Swap(a, b) => {
                let (first, last) = (track(a.min(b))?, track(a.max(b))?);
                ensure!(first.end <= last.start, "Choose another playlist row");
                if let Some(end) = lines.last_mut().filter(|l| !l.ends_with('\n')) {
                    end.push_str(newline);
                }
                let second: Vec<_> = lines.drain(last.clone()).collect();
                let first_len = first.len();
                let second_len = second.len();
                let original: Vec<_> = lines.splice(first, second).collect();
                let at = last.start - first_len + second_len;
                lines.splice(at..at, original);
            }
            Edit::Name(name) => {
                ensure!(
                    !name.trim().is_empty() && !name.contains(char::is_control),
                    "Choose a playlist name"
                );
                let title = format!("#PLAYLIST:{name}{newline}");
                if let Some(line) = lines
                    .iter_mut()
                    .rev()
                    .find(|line| line.trim_start().starts_with("#PLAYLIST:"))
                {
                    *line = title;
                } else {
                    let header = lines.first().is_some_and(|s| s.trim() == "#EXTM3U");
                    if header && !lines[0].ends_with('\n') {
                        lines[0].push_str(newline);
                    }
                    lines.insert(usize::from(header), title);
                }
            }
        }
        Ok(Revision {
            path: self.path.clone(),
            before: self.source.clone(),
            after: format!("{bom}{}", lines.concat()).into(),
            moved: None,
        })
    }
}

/// Whether a path has a supported playlist extension (`.m3u8` or `.m3u`).
pub fn is_playlist(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("m3u8") || e.eq_ignore_ascii_case("m3u"))
}

pub fn parse(path: &Path) -> anyhow::Result<Playlist> {
    let bytes = fs::read(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(parse_text(path, &text))
}

/// Publish only a complete file. An existing playlist, including one created
/// by another player during the write, always wins.
pub fn save(folder: &Path, name: String, tracks: Vec<PathBuf>) -> anyhow::Result<Playlist> {
    use anyhow::bail;
    use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, open, openat, renameat_with, unlinkat};
    ensure!(
        !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\']) && !name.contains(char::is_control),
        "Choose a playlist name without a path"
    );
    ensure!(!tracks.is_empty(), "The queue is empty");
    let dir = folder.join("Playlists");
    match fs::create_dir(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(e).context(format!("Cannot create {}", dir.display()));
        }
        _ => {}
    }
    let parent = open(
        &dir,
        OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .with_context(|| format!("Cannot open {}", dir.display()))?;
    let file = format!("{name}.m3u8");
    let part = format!(".mutty-{}.part", std::process::id());
    let fd = openat(
        &parent,
        &part,
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o644),
    )?;
    let write = || -> anyhow::Result<Playlist> {
        let mut out = fs::File::from(fd);
        let mut text = format!("#EXTM3U\n#PLAYLIST:{name}\n");
        for path in &tracks {
            text.push_str(&format!("file://{}\n", quoted(&std::path::absolute(path)?)));
        }
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        match renameat_with(&parent, &part, &parent, &file, RenameFlags::NOREPLACE) {
            Err(rustix::io::Errno::EXIST) => bail!("Playlist {name} already exists"),
            result => result?,
        }
        Ok(parse_text(&dir.join(&file), &text))
    };
    write().inspect_err(|_| {
        // The publish failed. The original error is more useful than cleanup.
        let _ = unlinkat(&parent, &part, AtFlags::empty());
    })
}

/// Parse playlist text as if it lived at `path`.
pub fn parse_text(path: &Path, text: &str) -> Playlist {
    let source = Arc::from(text);
    let mut lines = Vec::new();
    let base = path.parent().unwrap_or_else(|| Path::new(""));
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut name: Option<String> = None;
    let mut tracks = Vec::new();
    for (number, raw) in text.lines().enumerate() {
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
            lines.push(number);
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
        source,
        lines,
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

fn percent_decode(input: &str) -> OsString {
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
    OsString::from_vec(out)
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
    fn file_urls_keep_every_byte_of_a_local_name() {
        let file = PathBuf::from(OsString::from_vec(b"/music/one #\n%\xff.flac".to_vec()));
        assert_eq!(
            parse_text(Path::new("x.m3u8"), &format!("file://{}", quoted(&file))).tracks,
            [file]
        );
    }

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
