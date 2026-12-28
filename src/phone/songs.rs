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
    let separator = format!(", {column}=");
    for line in page.lines() {
        let header = line.strip_prefix("Row: ").and_then(|s| s.split_once(" _id="));
        if let Some((number, fields)) = header {
            ensure!(number.parse::<usize>()? == rows.len(), "Incomplete phone music list");
            let (id, value) = fields.split_once(&separator).context("Unexpected phone music column")?;
            let id = id.parse::<u64>()?;
            ensure!(rows.insert(id, value.to_owned()).is_none(), "Repeated phone song ID");
            last = Some(id);
        } else if let Some(value) = last.and_then(|id| rows.get_mut(&id)) {
            value.push('\n');
            value.push_str(line);
        } else {
            anyhow::bail!("Cannot read phone music. Check media access on the phone");
        }
    }
    ensure!(!rows.is_empty(), "Phone music list interrupted");
    Ok(rows)
}

fn index(attempt: u64, mut query: impl FnMut(&'static str) -> Result<Column>) -> Result<Catalog> {
    let paths = query("_data")?;
    let mut catalog = Catalog::default();
    if paths.is_empty() {
        return Ok(catalog);
    }
    let mut column = |field| {
        let values = query(field)?;
        ensure!(
            values.len() == paths.len() && paths.keys().all(|id| values.contains_key(id)),
            "Phone music changed while reading"
        );
        Ok::<_, anyhow::Error>(values)
    };
    let sizes = column("_size")?;
    let titles = column("title")?;
    let artists = column("artist")?;
    let albums = column("album")?;
    let durations = column("duration")?;
    let tracks = column("track")?;
    let label = |value: &str| match value {
        "NULL" | "<unknown>" => String::new(),
        _ => clean(value),
    };
    for (id, remote) in paths {
        let path = Path::new(&remote);
        ensure!(
            (path.starts_with("/storage") || path.starts_with("/sdcard"))
                && !remote.contains('\0')
                && !path.components().any(|c| c == Component::ParentDir),
            "Phone music path unavailable"
        );
        let mut song = by_place(path, Path::new("/"));
        song.path = format!("mutty-phone://{attempt}/{id}").into();
        song.size = sizes[&id].parse()?;
        ensure!(song.size > 0 && song.size <= i64::MAX as u64, "Invalid phone song size");
        let title = label(&titles[&id]);
        if !title.is_empty() {
            song.title = title;
        }
        song.artist = label(&artists[&id]);
        song.album_artist.clone_from(&song.artist);
        song.album = label(&albums[&id]);
        song.format = clean(&path.extension().unwrap_or_default().to_string_lossy()).to_ascii_uppercase();
        song.secs = durations[&id].parse::<u64>().unwrap_or_default() as f64 / 1000.0;
        if let Ok(track) = tracks[&id].parse::<u32>() {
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
        assert!(index(8, |col| if col == "title" { Ok(Column::new()) } else { data(col) }).is_err());
        assert!(
            index(9, |col| if col == "_data" {
                Ok([(9, "/sdcard/../data/x".into()), (4, "/sdcard/x".into())].into())
            } else {
                data(col)
            })
            .is_err()
        );
    }
}
