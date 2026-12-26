//! Builds the sound filter in `filter/` as a library of its own, which mutty
//! carries inside and hands to mpv.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=filter/src");
    println!("cargo::rerun-if-env-changed=RUSTC_LINKER");
    println!("cargo::rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    let var = |name: &str| env::var(name).unwrap_or_else(|_| panic!("cargo sets {name}"));
    let made = PathBuf::from(var("OUT_DIR")).join("filter.so");
    // What the system asks of all that is built for it.
    let flags = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    let mut rustc = Command::new(var("RUSTC"));
    rustc
        .args(flags.split('\x1f').filter(|flag| !flag.is_empty()))
        .args(["--crate-name=mutty_filter", "--crate-type=cdylib", "--edition=2024"])
        .args(["-Copt-level=3", "-Cpanic=abort", "-Cstrip=symbols"])
        // It stays loaded, and with it the end of a song that the next one goes
        // on from.
        .arg("-Clink-arg=-Wl,-z,nodelete")
        .arg(format!("--target={}", var("TARGET")))
        .arg("-o")
        .arg(&made)
        .arg("filter/src/lib.rs");
    if let Ok(linker) = env::var("RUSTC_LINKER") {
        rustc.arg(format!("-Clinker={linker}"));
    }
    let status = rustc.status().expect("rustc runs");
    assert!(status.success(), "the sound filter does not build");
}
