//! Where a test keeps its files. `tests/pty.rs` includes this file too.
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};

/// A folder for one test, which goes with it, however the test ends. What still
/// writes into it is declared after it, and so ends before it.
pub struct Folder(PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        // Cargo names a place for the files of integration tests only.
        let place = option_env!("CARGO_TARGET_TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let folder = Folder(place.join(format!("{name}-{}", std::process::id())));
        fs::create_dir_all(&folder.0).unwrap();
        folder
    }
}

impl Deref for Folder {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let gone = fs::remove_dir_all(&self.0);
        // A second panic would hide why the test failed.
        if !std::thread::panicking() {
            gone.unwrap();
        }
    }
}
