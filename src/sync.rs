//! Conflict-free cross-device state sync (PC <-> phone over Syncthing).
//! Each device writes only its own files (`listening-<device>.json` and
//! `tuning-<device>.bin`) keyed by paths relative to the configured music
//! folders, and merges all peer files on load.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use mutty_filter::chain::NUMBERS;
use serde::{Deserialize, Serialize};

use crate::library::{pack, read_kept, write_whole};
use crate::tuning::{TasteKey, VERSION as TUNING_VERSION};

#[derive(Default, Serialize, Deserialize)]
struct ListeningLog {
    /// Relative track path -> (starred, unix_secs).
    favorites: BTreeMap<String, (bool, u64)>,
    /// (Relative track path, unix_secs).
    plays: Vec<(String, u64)>,
}

type TuningSnapshot = Vec<(String, u64, TasteKey, Vec<f32>)>;

fn device_id() -> String {
    #[cfg(target_os = "android")]
    {
        "android".into()
    }
    #[cfg(not(target_os = "android"))]
    {
        let raw = fs::read_to_string("/etc/hostname")
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok())
            .unwrap_or_else(|| "desktop".into());
        let clean: String = raw
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(32)
            .collect();
        if clean.is_empty() { "desktop".into() } else { clean }
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Convert an absolute track path into a portable relative key under one of
/// the configured library folders.
pub fn relative_to(path: &Path, folders: &[PathBuf]) -> Option<String> {
    for folder in folders {
        if let Ok(rel) = path.strip_prefix(folder) {
            return rel.to_str().map(str::to_owned);
        }
    }
    None
}

/// Resolve a portable relative key back onto the local library folder(s).
fn resolve(rel: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
        return None;
    }
    folders
        .iter()
        .map(|folder| folder.join(rel))
        .find(|candidate| candidate.exists())
        .or_else(|| folders.first().map(|folder| folder.join(rel)))
}

fn own_listening_path(dir: &Path) -> PathBuf {
    dir.join(format!("listening-{}.json", device_id()))
}

fn own_tuning_path(dir: &Path) -> PathBuf {
    dir.join(format!("tuning-{}.bin", device_id()))
}

fn read_log(path: &Path) -> ListeningLog {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Record a favorite toggle on this device's sync log.
pub fn record_favorites(dir: &Path, folders: &[PathBuf], paths: &[&Path], starred: bool) -> Result<()> {
    let ts = now_secs();
    let mut log = read_log(&own_listening_path(dir));
    let mut changed = false;
    for path in paths {
        if let Some(rel) = relative_to(path, folders) {
            log.favorites.insert(rel, (starred, ts));
            changed = true;
        }
    }
    if changed {
        write_whole(&own_listening_path(dir), &serde_json::to_vec_pretty(&log)?)?;
    }
    Ok(())
}

/// Record a song play on this device's sync log.
pub fn record_play(dir: &Path, folders: &[PathBuf], path: &Path) -> Result<()> {
    let Some(rel) = relative_to(path, folders) else {
        return Ok(());
    };
    let mut log = read_log(&own_listening_path(dir));
    log.plays.push((rel, now_secs()));
    write_whole(&own_listening_path(dir), &serde_json::to_vec_pretty(&log)?)?;
    Ok(())
}

/// Merged favorites (path -> starred) and plays across all device logs in `dir`.
pub fn load_listening(dir: &Path, folders: &[PathBuf]) -> (Vec<(PathBuf, bool)>, Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut favs: BTreeMap<String, (bool, u64)> = BTreeMap::new();
    let mut plays: Vec<(u64, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("listening-") || !name.ends_with(".json") {
            continue;
        }
        let log = read_log(&entry.path());
        for (rel, (star, ts)) in log.favorites {
            favs.entry(rel)
                .and_modify(|cur| {
                    if ts >= cur.1 {
                        *cur = (star, ts);
                    }
                })
                .or_insert((star, ts));
        }
        for (rel, ts) in log.plays {
            plays.push((ts, rel));
        }
    }
    plays.sort_by_key(|(ts, _)| *ts);
    let mut seen = HashSet::new();
    let resolved_plays = plays
        .into_iter()
        .filter(|item| seen.insert(item.clone()))
        .filter_map(|(_, rel)| resolve(&rel, folders))
        .collect();
    let resolved_favs = favs
        .into_iter()
        .filter_map(|(rel, (star, _))| Some((resolve(&rel, folders)?, star)))
        .collect();
    (resolved_favs, resolved_plays)
}

/// Export this device's tuning recipes keyed relative to `folders`.
pub fn export_tuning(
    dir: &Path,
    folders: &[PathBuf],
    entries: &[(PathBuf, u64, TasteKey, [f32; NUMBERS])],
) -> Result<()> {
    let snapshot: TuningSnapshot = entries
        .iter()
        .filter_map(|(path, size, taste, numbers)| Some((relative_to(path, folders)?, *size, *taste, numbers.to_vec())))
        .collect();
    if snapshot.is_empty() {
        return Ok(());
    }
    write_whole(&own_tuning_path(dir), &pack(TUNING_VERSION, &snapshot)?)
}

/// Import tuning recipes from all peer `tuning-*.bin` files in `dir`.
pub fn import_tuning(dir: &Path, folders: &[PathBuf]) -> Vec<(PathBuf, u64, TasteKey, [f32; NUMBERS])> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("tuning-") || !name.ends_with(".bin") {
            continue;
        }
        let Some(snapshot) = read_kept::<TuningSnapshot>(&entry.path(), TUNING_VERSION) else {
            continue;
        };
        for (rel, size, taste, numbers) in snapshot {
            if let Ok(arr) = <[f32; NUMBERS]>::try_from(numbers)
                && let Some(local) = resolve(&rel, folders)
            {
                out.push((local, size, taste, arr));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::Folder;

    #[test]
    fn merges_favorites_and_recipes_across_different_music_roots() {
        let sync = Folder::new("mutty-sync-test");
        let pc_root = PathBuf::from("/home/me/Music");
        let phone_root = PathBuf::from("/storage/emulated/0/Music");

        let song_pc = pc_root.join("TOOL/Lateralus/07 Parabola.opus");
        record_favorites(&sync, std::slice::from_ref(&pc_root), &[song_pc.as_path()], true).unwrap();
        record_play(&sync, std::slice::from_ref(&pc_root), &song_pc).unwrap();

        let (favs, plays) = load_listening(&sync, std::slice::from_ref(&phone_root));
        let song_phone = phone_root.join("TOOL/Lateralus/07 Parabola.opus");
        assert_eq!(favs, vec![(song_phone.clone(), true)]);
        assert_eq!(plays, vec![song_phone.clone()]);

        let taste = TasteKey {
            strength: 1.0,
            bass: 0.0,
            treble: 0.0,
            headphones: 42,
            headphones_strength: 0.85,
        };
        let nums = [0.25f32; NUMBERS];
        export_tuning(&sync, std::slice::from_ref(&pc_root), &[(song_pc, 12345, taste, nums)]).unwrap();
        // An older device can still have a recipe for the same file and taste.
        let old = vec![(
            "TOOL/Lateralus/07 Parabola.opus".to_string(),
            12345_u64,
            taste,
            nums.to_vec(),
        )];
        write_whole(&sync.join("tuning-previous.bin"), &pack(6, &old).unwrap()).unwrap();
        let imported = import_tuning(&sync, std::slice::from_ref(&phone_root));
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].0, song_phone);
        assert_eq!(imported[0].1, 12345);
        assert_eq!(imported[0].2, taste);
    }
}
