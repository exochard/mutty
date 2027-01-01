//! MediaStore supplies labels. Only the sync service sees a remote file name.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, ensure};

use super::adb;
use crate::library::{Song, by_place};
use crate::text::clean;

#[derive(Default)]
pub struct Catalog {
    pub songs: Vec<Arc<Song>>,
    pub paths: HashMap<PathBuf, String>,
}

pub fn read(addr: SocketAddr, serial: &str, attempt: u64, stop: &AtomicBool) -> Result<Catalog> {
    index(attempt, |column| {
        ensure!(!stop.load(Ordering::Acquire), "Phone disconnected");
        // exec: signals both a normal exit and a broken connection with EOF.
        let cmd = format!(
            "content query --uri content://media/external/audio/media --projection _id:{column} --where 'is_music=1' && echo mutty-done"
        );
        let raw = adb::exec(addr, serial, &cmd)?;
        rows(column, std::str::from_utf8(&raw)?)
    })
}

type Column = HashMap<u64, String>;

fn rows(column: &str, raw: &str) -> Result<Column> {
    let page = raw
        .strip_suffix("mutty-done\n")
        .context("Phone music list interrupted")?;
    if page.trim() == "No result found." {
        return Ok(Column::new());
    }
    let mut rows = Column::new();
    let mut last = None;
    let mut next = 0;
    let separator = format!(", {column}=");
    for line in page.lines() {
        let header = line.strip_prefix("Row: ").and_then(|s| s.split_once(" _id="));
        if let Some((number, fields)) = header {
            ensure!(number.parse::<usize>()? == next, "Incomplete phone music list");
            next += 1;
            last = None;
            let Some((id, value)) = fields.split_once(&separator) else {
                continue;
            };
            let Ok(id) = id.parse::<u64>() else {
                continue;
            };
            ensure!(rows.insert(id, value.to_owned()).is_none(), "Repeated phone song ID");
            last = Some(id);
        } else if let Some(value) = last.and_then(|id| rows.get_mut(&id)) {
            value.push('\n');
            value.push_str(line);
        } else if next == 0 {
            anyhow::bail!("Cannot read phone music. Check media access on the phone");
        }
    }
    ensure!(next > 0, "Phone music list interrupted");
    Ok(rows)
}

fn index(attempt: u64, mut query: impl FnMut(&'static str) -> Result<Column>) -> Result<Catalog> {
    let paths = query("_data")?;
    let mut catalog = Catalog::default();
    if paths.is_empty() {
        return Ok(catalog);
    }
    let sizes = query("_size")?;
    let titles = query("title")?;
    let artists = query("artist")?;
    // Not every phone has this one, and without it each song goes by its artist.
    let owners = query("album_artist").unwrap_or_default();
    let albums = query("album")?;
    let durations = query("duration")?;
    let tracks = query("track")?;
    let label = |value: &str| match value {
        "NULL" | "<unknown>" => String::new(),
        _ => clean(value),
    };
    for (id, remote) in paths {
        let path = Path::new(&remote);
        if !(path.starts_with("/storage") || path.starts_with("/sdcard"))
            || remote.contains('\0')
            || path.components().any(|c| c == Component::ParentDir)
            || path.parent() == Some(Path::new("/"))
        {
            continue;
        }
        // A song can disappear between queries. Only join complete rows by ID.
        let (Some(size), Some(title), Some(artist), Some(album), Some(duration), Some(track)) = (
            sizes
                .get(&id)
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&n| n > 0 && n <= i64::MAX as u64),
            titles.get(&id),
            artists.get(&id),
            albums.get(&id),
            durations.get(&id),
            tracks.get(&id),
        ) else {
            continue;
        };
        let mut song = by_place(path, Path::new("/"));
        song.path = format!("mutty-phone://{attempt}/{id}").into();
        song.size = size;
        let title = label(title);
        if !title.is_empty() {
            song.title = title;
        }
        song.artist = label(artist);
        let owner = owners
            .get(&id)
            .map(|owner| label(owner))
            .filter(|owner| !owner.is_empty());
        song.album_artist = owner.unwrap_or_else(|| song.artist.clone());
        song.album = label(album);
        song.format = clean(&path.extension().unwrap_or_default().to_string_lossy()).to_ascii_uppercase();
        song.secs = duration.parse::<u64>().unwrap_or_default() as f64 / 1000.0;
        if let Ok(track) = track.parse::<u32>() {
            song.no = (track % 1000) as u16;
            song.disc = u16::try_from(track / 1000).unwrap_or_default().max(1);
        }
        catalog.paths.insert(song.path.clone(), remote);
        catalog.songs.push(Arc::new(song));
    }
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_keeps_punctuation_and_line_breaks_cannot_reach_the_terminal() {
        let data = "Row: 0 _id=9, title=One, artist=A\nSecond\u{1b}🍎\nRow: 1 _id=4, title=B\nmutty-done\n";
        let titles = rows("title", data).unwrap();
        assert_eq!(clean(&titles[&9]), "One, artist=A Second🍎");
        assert_eq!(titles[&4], "B");
        assert!(rows("title", "No result found.\nmutty-done\n").unwrap().is_empty());
        assert!(rows("title", "SecurityException\nmutty-done\n").is_err());
        assert!(rows("title", "Row: 0 _id=9, title=One\n").is_err());
        assert!(
            rows(
                "title",
                "Row: 0 _id=9, title=One\nRow: 1 _id=9, title=Two\nmutty-done\n"
            )
            .is_err()
        );
    }

    #[test]
    fn a_malformed_id_does_not_spoil_the_rest_of_a_page() {
        let parsed = rows(
            "title",
            "Row: 0 _id=9, title=One\nRow: 1 _id=NULL, title=Gone\nignored\nRow: 2 _id=4, title=Two\nmutty-done\n",
        )
        .unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[&9], "One");
        assert_eq!(parsed[&4], "Two");
    }

    #[test]
    fn query_order_does_not_change_song_identity() {
        let data = |col| {
            Ok(match col {
                "_data" => [(9, "/sdcard/A"), (4, "/storage/0/B")],
                "title" => [(4, "Bee"), (9, "Ay")],
                _ => [(9, "1001"), (4, "1002")],
            }
            .map(|(id, v)| (id, v.to_owned()))
            .into())
        };
        let list = index(7, data).unwrap();
        let bee = list.songs.iter().find(|s| s.title == "Bee").unwrap();
        assert_eq!(list.paths[&bee.path], "/storage/0/B");
        assert_eq!(bee.no, 2);
        assert!(
            index(8, |col| if col == "title" { Ok(Column::new()) } else { data(col) })
                .unwrap()
                .songs
                .is_empty()
        );
        let list = index(9, |col| {
            if col == "_data" {
                Ok([(9, "/sdcard/../data/x".into()), (4, "/sdcard/x".into())].into())
            } else {
                data(col)
            }
        })
        .unwrap();
        assert_eq!(list.songs.len(), 1);
        assert_eq!(list.songs[0].title, "Bee");
    }

    #[test]
    fn a_record_of_several_artists_stays_one() {
        let list = |has_owner: bool| {
            index(3, |column| {
                // Older phones do not have it.
                ensure!(has_owner || column != "album_artist", "no such column");
                let value = |id| match (column, id) {
                    ("_data", _) => "/sdcard/x.mp3",
                    ("artist", 1) => "Mina",
                    ("artist", _) => "Otto",
                    ("album_artist", 3) => "NULL",
                    ("album_artist", _) => "Several",
                    _ => "1001",
                };
                Ok((1..=3).map(|id| (id, value(id).to_owned())).collect())
            })
            .unwrap()
        };
        let owners = |list: Catalog| {
            let mut all: Vec<_> = list
                .songs
                .iter()
                .map(|s| (s.artist.clone(), s.album_artist.clone()))
                .collect();
            all.sort();
            all
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            owners(list(true)),
            [pair("Mina", "Several"), pair("Otto", "Otto"), pair("Otto", "Several")]
        );
        assert_eq!(list(false).songs.len(), 3);
    }

    #[test]
    fn bad_or_disappearing_rows_do_not_hide_the_rest_of_the_phone() {
        let list = index(13, |column| {
            let mut rows = Column::new();
            for id in 1..=8 {
                let value = match (column, id) {
                    ("_data", 4) => "/private/x.mp3",
                    ("_data", 8) => continue,
                    ("_data", _) => "/storage/0/Music/track.mp3",
                    ("_size", 2) => "NULL",
                    ("_size", 3) => "0",
                    ("_size", 5) => "18446744073709551615",
                    ("title", 6) | ("_size", 7) => continue,
                    ("title", 1) => "Survivor",
                    _ => "1024",
                };
                rows.insert(id, value.into());
            }
            Ok(rows)
        })
        .unwrap();
        assert_eq!(list.songs.len(), 1);
        assert_eq!(list.songs[0].title, "Survivor");
        assert_eq!(list.songs[0].path, Path::new("mutty-phone://13/1"));
        assert_eq!(list.paths.len(), 1);
    }
}
