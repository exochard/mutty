//! Playlists in `.m3u8` and `.m3u` files: parsing entries, resolving relative
//! paths, and keeping track order intact.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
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
    pub source: Arc<[u8]>,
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
    pub before: Arc<[u8]>,
    pub after: Arc<[u8]>,
    /// Visible rows before and after a move, including duplicate entries.
    pub moved: Option<(usize, usize)>,
}

impl Playlist {
    pub fn edit(&self, edit: Edit) -> Result<Revision> {
        let text = self.source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&self.source);
        let bom = &self.source[..self.source.len() - text.len()];
        let newline = if text.windows(2).any(|pair| pair == b"\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut lines: Vec<_> = text
            .split_inclusive(|&byte| byte == b'\n')
            .map(<[u8]>::to_vec)
            .collect();
        let track = |i: usize| -> Result<_> {
            let &line = self.lines.get(i).context("Choose a playlist song")?;
            let mut start = line;
            while start > 0 && trim(&lines[start - 1]).starts_with(b"#EXTINF:") {
                start -= 1;
            }
            Ok(start..line + 1)
        };
        match edit {
            Edit::Append(paths) => {
                ensure!(!paths.is_empty(), "Choose a song or a record");
                if let Some(last) = lines.last_mut().filter(|l| !l.ends_with(b"\n")) {
                    last.extend(newline.as_bytes());
                }
                let base = self.path.parent().unwrap_or_else(|| Path::new(""));
                for path in paths {
                    ensure!(path.is_absolute(), "Playlists need local files");
                    lines.push(format!("{}{newline}", format_entry(base, &path)?).into_bytes());
                }
            }
            Edit::Remove(at) => {
                lines.drain(track(at)?);
            }
            Edit::Swap(a, b) => {
                let (first, last) = (track(a.min(b))?, track(a.max(b))?);
                ensure!(first.end <= last.start, "Choose another playlist row");
                if let Some(end) = lines.last_mut().filter(|l| !l.ends_with(b"\n")) {
                    end.extend(newline.as_bytes());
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
                let title = format!("#PLAYLIST:{name}{newline}").into_bytes();
                if let Some(line) = lines
                    .iter_mut()
                    .rev()
                    .find(|line| trim(line).starts_with(b"#PLAYLIST:"))
                {
                    *line = title;
                } else {
                    let header = lines.first().is_some_and(|s| trim(s) == b"#EXTM3U");
                    if header && !lines[0].ends_with(b"\n") {
                        lines[0].extend(newline.as_bytes());
                    }
                    lines.insert(usize::from(header), title);
                }
            }
        }
        Ok(Revision {
            path: self.path.clone(),
            before: self.source.clone(),
            after: [bom, &lines.concat()].concat().into(),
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
    Ok(parse_text(path, bytes))
}

/// Publish only a complete file. An existing playlist, including one created
/// by another player during the write, always wins.
pub fn save(folder: &Path, name: String, tracks: Vec<PathBuf>) -> anyhow::Result<Playlist> {
    use anyhow::bail;
    use rustix::fs::{AtFlags, Mode, OFlags, open, openat, unlinkat};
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
            text.push_str(&format!("{}\n", format_entry(&dir, path)?));
        }
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        match crate::files::rename_new_at(&parent, Path::new(&part), Path::new(&file)) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => bail!("Playlist {name} already exists"),
            result => result?,
        }
        Ok(parse_text(&dir.join(&file), text))
    };
    write().inspect_err(|_| {
        // The publish failed. The original error is more useful than cleanup.
        let _ = unlinkat(&parent, &part, AtFlags::empty());
    })
}

/// Parse playlist text as if it lived at `path`.
pub fn parse_text(path: &Path, text: impl AsRef<[u8]>) -> Playlist {
    let text = text.as_ref();
    let source = Arc::from(text);
    let mut lines = Vec::new();
    let base = path.parent().unwrap_or_else(|| Path::new(""));
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
    let mut name: Option<String> = None;
    let mut tracks = Vec::new();
    for (number, raw) in text.split(|&byte| byte == b'\n').enumerate() {
        let line = trim(raw);
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix(b"#PLAYLIST:") {
            let trimmed = clean(&String::from_utf8_lossy(rest));
            if !trimmed.is_empty() {
                name = Some(trimmed);
            }
            continue;
        }
        if line.starts_with(b"#") {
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

fn trim(line: &[u8]) -> &[u8] {
    std::str::from_utf8(line).map_or_else(|_| line.trim_ascii(), |text| text.trim().as_bytes())
}

fn resolve_entry(base: &Path, line: &[u8]) -> Option<PathBuf> {
    if let Some(rest) = line.strip_prefix(b"file://") {
        let raw = rest.strip_prefix(b"localhost").unwrap_or(rest);
        if !raw.starts_with(b"/") {
            return None;
        }
        let decoded = percent_decode(raw);
        return Some(normalize(Path::new(&decoded)));
    }
    // Skip remote streams (http://, https://, rtsp://, etc.); mutty plays local files.
    if let Some(end) = line.windows(3).position(|part| part == b"://")
        && end > 0
        && line[..end]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let candidate = Path::new(OsStr::from_bytes(line));
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else if line.contains(&b'\\') && !base.join(candidate).exists() {
        let path = line.iter().map(|&b| if b == b'\\' { b'/' } else { b }).collect();
        base.join(OsString::from_vec(path))
    } else {
        base.join(candidate)
    };
    Some(normalize(&joined))
}

/// Write a portable relative path when `track` sits inside `playlist_dir` or
/// its parent library folder (e.g. `Playlists/Mix.m3u8` -> `../Artist/Track.opus`),
/// falling back to `file://` for external paths or names that M3U cannot hold raw.
fn format_entry(playlist_dir: &Path, track: &Path) -> Result<String> {
    let abs = normalize(&std::path::absolute(track)?);
    let dir = normalize(&std::path::absolute(playlist_dir)?);
    let candidate = if let Ok(rel) = abs.strip_prefix(&dir) {
        Some(rel.to_path_buf())
    } else if let Some(root) = dir.parent().filter(|p| p.parent().is_some() && !dir.is_symlink())
        && let Ok(rel) = abs.strip_prefix(root)
    {
        Some(Path::new("..").join(rel))
    } else {
        None
    };
    if let Some(rel) = candidate
        && let Some(text) = rel.to_str()
        && is_plain_m3u_line(text)
    {
        return Ok(text.to_string());
    }
    Ok(format!("file://{}", quoted(&abs)))
}

fn is_plain_m3u_line(text: &str) -> bool {
    !text.is_empty()
        && text.trim() == text
        && !text.starts_with('#')
        && !text.contains("://")
        && !text.contains('\\')
        && !text.chars().any(char::is_control)
}

/// Without `.` and `..`. The disk is only asked whether `..` stands behind a link,
/// since above that is the folder it leads to. All other links stay as they are, for
/// the songs of the library go by such paths too.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    if out.is_symlink() {
                        // Nobody knows where one goes that leads nowhere.
                        let Ok(there) = out.canonicalize() else {
                            return path.to_path_buf();
                        };
                        out = there;
                    }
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

fn percent_decode(bytes: &[u8]) -> OsString {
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
            parse_text(Path::new("x.m3u8"), format!("file://{}", quoted(&file))).tracks,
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
    fn a_folder_above_a_link_is_that_of_the_disk() {
        let folder = crate::folder::Folder::new("mutty-list-link");
        let root = folder.canonicalize().unwrap();
        fs::create_dir_all(root.join("disk/record")).unwrap();
        fs::create_dir(root.join("lists")).unwrap();
        for (at, to) in [("lists/link", "disk/record"), ("linked", "lists")] {
            std::os::unix::fs::symlink(root.join(to), root.join(at)).unwrap();
        }
        let tracks = |list: &str| parse_text(&root.join(list), "link/../song.flac\n../song.flac\n").tracks;
        let there = [root.join("disk/song.flac"), root.join("song.flac")];
        assert_eq!(tracks("lists/a.m3u"), there);
        assert_eq!(tracks("linked/a.m3u"), there);
        fs::remove_dir(root.join("disk/record")).unwrap();
        assert!(!tracks("lists/a.m3u")[0].exists() && tracks("lists/a.m3u")[0] != root.join("lists/song.flac"));
        // What is written from there leads back to the same song.
        fs::create_dir_all(root.join("away/lists")).unwrap();
        std::os::unix::fs::symlink(root.join("away/lists"), root.join("other")).unwrap();
        let entry = format_entry(&root.join("other"), &root.join("song.flac")).unwrap();
        assert_eq!(
            parse_text(&root.join("other/a.m3u"), entry).tracks,
            [root.join("song.flac")]
        );
    }

    #[test]
    fn recognizes_playlist_extensions_case_insensitively() {
        assert!(is_playlist(Path::new("a.m3u8")));
        assert!(is_playlist(Path::new("a.M3U8")));
        assert!(is_playlist(Path::new("a.m3u")));
        assert!(!is_playlist(Path::new("a.opus")));
    }

    #[test]
    fn portable_relative_entries_round_trip_across_music_roots() {
        let pc_dir = Path::new("/home/me/Music/Playlists");
        let pc_track = Path::new("/home/me/Music/TOOL/Lateralus/07 Parabola.opus");
        let entry = format_entry(pc_dir, pc_track).unwrap();
        assert_eq!(entry, "../TOOL/Lateralus/07 Parabola.opus");
        let phone_pl = parse_text(
            Path::new("/storage/emulated/0/Music/Playlists/Mix.m3u8"),
            format!("#EXTM3U\n#PLAYLIST:Mix\n{entry}\n"),
        );
        assert_eq!(
            phone_pl.tracks,
            vec![PathBuf::from(
                "/storage/emulated/0/Music/TOOL/Lateralus/07 Parabola.opus"
            )]
        );
        // Tracks outside the library root keep file:// URIs.
        let outside = format_entry(pc_dir, Path::new("/tmp/other/song.flac")).unwrap();
        assert!(outside.starts_with("file://"), "{outside}");
    }
}
