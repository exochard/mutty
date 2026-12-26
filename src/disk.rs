//! Who goes first on the disk with the music. It may be slow, or at the other end
//! of a network, and a song that was chosen would wait there behind dozens that
//! are only read for the lists.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The longest that the disk is left to one song. Few need a second.
const ALONE: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Disk {
    first: Mutex<Option<First>>,
    changed: Condvar,
}

/// The song that goes before all others.
struct First {
    song: PathBuf,
    since: Instant,
    /// It has had its time, and the others go on.
    is_over: bool,
}

impl Disk {
    /// Let one song go before all others, for as long as this is said again and
    /// again, or none. How long until it has had its time.
    pub fn leave_to(&self, song: Option<&Path>) -> Option<Duration> {
        let mut first = self.first();
        let before = first.take().filter(|first| Some(first.song.as_path()) == song);
        *first = before.or_else(|| {
            Some(First {
                song: song?.to_path_buf(),
                since: Instant::now(),
                is_over: false,
            })
        });
        let left = first.as_mut().and_then(|first| {
            let left = ALONE.checked_sub(first.since.elapsed());
            first.is_over = left.is_none();
            left
        });
        self.changed.notify_all();
        left
    }

    /// The song it is left to now.
    pub fn left_to(&self) -> Option<PathBuf> {
        let first = self.first();
        let first = first.as_ref().filter(|first| !first.is_over);
        first.map(|first| first.song.clone())
    }

    /// Open a song that waits before each time it is read, as long as the disk is
    /// left to another. To wait only here would be too late: on a busy disk the
    /// songs under way take seconds.
    pub fn open<'a>(&'a self, song: &'a Path) -> io::Result<Polite<'a>> {
        self.wait(song);
        Ok(Polite {
            file: File::open(song)?,
            song,
            disk: self,
        })
    }

    /// Read a file that is needed for a song.
    pub fn read(&self, file: &Path, song: &Path) -> io::Result<Vec<u8>> {
        self.wait(song);
        fs::read(file)
    }

    fn wait(&self, song: &Path) {
        let is_left = |first: &mut Option<First>| {
            let first = first.as_ref().filter(|first| !first.is_over);
            first.is_some_and(|first| first.song != song)
        };
        let _first = self.changed.wait_while(self.first(), is_left);
    }

    fn first(&self) -> MutexGuard<'_, Option<First>> {
        self.first.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Polite<'a> {
    file: File,
    song: &'a Path,
    disk: &'a Disk,
}

impl Read for Polite<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.disk.wait(self.song);
        self.file.read(bytes)
    }
}

impl Seek for Polite<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn a_file_waits_while_the_disk_is_left_to_another() {
        let [chosen, other] = ["chosen", "other"].map(|name| {
            let file = std::env::temp_dir().join(format!("mutty-disk-{name}-{}", std::process::id()));
            fs::write(&file, name).unwrap();
            file
        });
        let disk = Disk::default();
        let read = |mut file: Polite| {
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            text
        };
        let under_way = disk.open(&other).unwrap();
        disk.leave_to(Some(&chosen));
        assert_eq!(read(disk.open(&chosen).unwrap()), "chosen");
        // The cover beside it goes with it.
        assert_eq!(disk.read(&other, &chosen).unwrap(), b"other");
        let waited = std::thread::scope(|scope| {
            let (tx, rx) = channel();
            scope.spawn(move || tx.send(read(under_way)).unwrap());
            let early = rx.recv_timeout(Duration::from_millis(100));
            disk.leave_to(None);
            (early.is_err(), rx.recv_timeout(Duration::from_secs(10)))
        });
        assert_eq!(waited, (true, Ok("other".into())));
        for file in [chosen, other] {
            fs::remove_file(file).unwrap();
        }
    }

    #[test]
    fn a_song_has_the_disk_for_a_while_each_time_it_is_chosen() {
        let disk = Disk::default();
        let [a, b] = ["a", "b"].map(Path::new);
        let age = |by: Duration| disk.first().as_mut().unwrap().since -= by;
        assert!(disk.leave_to(Some(a)).is_some());
        age(ALONE / 2);
        assert!(disk.leave_to(Some(a)).unwrap() <= ALONE / 2);
        assert_eq!(disk.left_to().as_deref(), Some(a));
        age(ALONE / 2);
        assert_eq!(disk.leave_to(Some(a)), None);
        assert_eq!(disk.left_to(), None);
        disk.wait(b);
        // Another one, or the same once more, begins anew.
        assert!(disk.leave_to(Some(b)).is_some());
        assert_eq!(disk.leave_to(None), None);
        assert!(disk.leave_to(Some(a)).is_some());
    }
}
