//! Replaceable snapshots for caches that the player can rebuild.
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;

use serde::Serialize;

use crate::library::{pack, write_whole};

/// A busy writer needs only the latest complete snapshot. Dropping the
/// sender drains the last one before the process exits.
pub struct Writer<T> {
    next: Arc<Mutex<Option<T>>>,
    wake: Option<mpsc::SyncSender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl<T: Serialize + Send + 'static> Writer<T> {
    pub fn new(path: PathBuf, version: u32) -> Self {
        let next = Arc::new(Mutex::new(None));
        let waiting = next.clone();
        let (wake, rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("cache".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let snapshot = waiting.lock().unwrap_or_else(PoisonError::into_inner).take();
                    if let Some(snapshot) = snapshot {
                        // A missing cache is measured again next time.
                        let _ = pack(version, &snapshot).and_then(|bytes| write_whole(&path, &bytes));
                    }
                }
            })
            .ok();
        Self {
            next,
            wake: Some(wake),
            worker,
        }
    }

    pub fn save(&self, value: T) {
        *self.next.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
        if let Some(wake) = &self.wake {
            // A full channel already has a wakeup for this snapshot.
            let _ = wake.try_send(());
        }
    }
}

impl<T> Drop for Writer<T> {
    fn drop(&mut self) {
        self.wake.take();
        if let Some(worker) = self.worker.take() {
            // The panic hook already reports a failed worker.
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn closing_drains_the_newest_snapshot() {
        let path = std::env::temp_dir().join(format!("mutty-save-{}", std::process::id()));
        let writer = super::Writer::new(path.clone(), 3);
        for i in 0..100u32 {
            writer.save(i);
        }
        drop(writer);
        assert_eq!(crate::library::read_kept::<u32>(&path, 3), Some(99));
        std::fs::remove_file(path).unwrap();
    }
}
