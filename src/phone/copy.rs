//! The playing and upcoming tracks have one growing file apiece. Each decoder
//! has its own cursor. Seeking past the copy waits for data, never a false EOF.

use std::collections::HashMap;
use std::fs::File;
use std::net::SocketAddr;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};

use anyhow::{Result, ensure};
use rustix::fs::{Mode, OFlags, open};

use super::adb;
use crate::library::Song;

static ACTIVE: LazyLock<Mutex<HashMap<PathBuf, Arc<Copy>>>> = LazyLock::new(Mutex::default);

struct Copy {
    size: u64,
    file: std::sync::OnceLock<File>,
    written: Mutex<Result<u64, ()>>,
    changed: Condvar,
    abandoned: AtomicBool,
}

/// Wake readers immediately when the cable is pulled, even if a sync read
/// is stuck. A finished file is still usable by its open decoders.
pub fn disconnect() {
    for copy in ACTIVE.lock().unwrap_or_else(PoisonError::into_inner).values() {
        copy.fail();
    }
}

pub fn complete(path: &Path) -> bool {
    ACTIVE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(path)
        .is_some_and(|copy| *copy.written.lock().unwrap_or_else(PoisonError::into_inner) == Ok(copy.size))
}

pub fn retain(current: Option<&Song>, next: Option<&Song>) {
    ACTIVE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|path, copy| {
            let keep = [current, next].into_iter().flatten().any(|song| song.path == *path);
            if !keep {
                copy.abandoned.store(true, Ordering::Release);
                copy.fail();
            }
            keep
        });
}

pub fn start(
    song: &Song,
    addr: SocketAddr,
    serial: &str,
    path: &str,
    stop: Arc<AtomicBool>,
    report: impl FnOnce(Result<&File>) + Send + 'static,
) -> Result<()> {
    let mut active = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
    if active
        .get(&song.path)
        .is_some_and(|copy| copy.written.lock().unwrap_or_else(PoisonError::into_inner).is_ok())
    {
        return Ok(());
    }
    let copy = Arc::new(Copy {
        size: song.size,
        file: Default::default(),
        written: Mutex::new(Ok(0)),
        changed: Condvar::new(),
        abandoned: AtomicBool::new(false),
    });
    let worker = copy.clone();
    let (serial, path) = (serial.to_owned(), path.to_owned());
    std::thread::Builder::new().name("phone-file".into()).spawn(move || {
        let result = worker.fetch(addr, &serial, &path, &stop);
        if result.is_err() {
            worker.fail();
        }
        if !worker.abandoned.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
            report(result);
        }
    })?;
    active.insert(song.path.clone(), copy);
    Ok(())
}

impl Copy {
    fn fail(&self) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if *written != Ok(self.size) {
            *written = Err(());
        }
        self.changed.notify_all();
    }

    fn fetch(&self, addr: SocketAddr, serial: &str, remote: &str, stop: &AtomicBool) -> Result<&File> {
        let dir = crate::app::cache_folder();
        std::fs::create_dir_all(&dir)?;
        let file = open(
            &dir,
            OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?;
        let file = self.file.get_or_init(|| File::from(file));
        let mut offset = 0;
        let wanted = || !stop.load(Ordering::Acquire) && !self.abandoned.load(Ordering::Acquire);
        ensure!(wanted(), "Phone disconnected");
        adb::receive(addr, serial, remote, |bytes| {
            ensure!(wanted(), "Phone disconnected");
            ensure!(bytes.len() as u64 <= self.size - offset, "Phone song changed size");
            file.write_all_at(bytes, offset)?;
            offset += bytes.len() as u64;
            // Publish the last bytes only after the sync DONE frame.
            if offset < self.size {
                let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
                ensure!(written.is_ok(), "Transfer cancelled");
                *written = Ok(offset);
                self.changed.notify_all();
            }
            Ok(())
        })?;
        ensure!(offset == self.size, "Incomplete phone song");
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        ensure!(written.is_ok() && wanted(), "Transfer cancelled");
        *written = Ok(offset);
        self.changed.notify_all();
        Ok(file)
    }
}

pub struct Reader {
    copy: Arc<Copy>,
    offset: AtomicU64,
    cancelled: AtomicBool,
}

impl Reader {
    pub fn open(path: &Path) -> Option<Self> {
        let copy = ACTIVE.lock().ok()?.get(path)?.clone();
        Some(Self {
            copy,
            offset: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
        })
    }

    pub fn size(&self) -> i64 {
        self.copy.size as i64
    }

    pub fn seek(&self, offset: i64) -> i64 {
        if !(0..=self.size()).contains(&offset) || self.cancelled.load(Ordering::Acquire) {
            return -1;
        }
        self.offset.store(offset as u64, Ordering::Release);
        offset
    }

    pub fn cancel(&self) {
        // Pair with the wait below. No I/O takes place with this lock held.
        let _guard = self.copy.written.lock().unwrap_or_else(PoisonError::into_inner);
        self.cancelled.store(true, Ordering::Release);
        self.copy.changed.notify_all();
    }

    pub fn read(&self, out: &mut [u8]) -> Option<i64> {
        let pos = self.offset.load(Ordering::Acquire);
        if pos == self.copy.size || out.is_empty() {
            return Some(0);
        }
        let written = self.copy.written.lock().ok()?;
        let written = self
            .copy
            .changed
            .wait_while(written, |n| {
                n.as_ref().is_ok_and(|&n| n <= pos) && !self.cancelled.load(Ordering::Acquire)
            })
            .ok()?;
        if self.cancelled.load(Ordering::Acquire) {
            return None;
        }
        let len = out.len().min(((*written).ok()? - pos) as usize);
        drop(written);
        let n = self.copy.file.get()?.read_at(&mut out[..len], pos).ok()?;
        self.offset.store(pos + n as u64, Ordering::Release);
        Some(n as i64)
    }
}
