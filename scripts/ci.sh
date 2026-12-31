#!/usr/bin/env bash
# All that CI does, on whichever system it starts: install what mutty needs, then
# run the checks. The workflows only say where. As root or with sudo.
set -euo pipefail
cd "$(dirname "$0")/.."

# Newer ones bring new lints, so it changes here and not by itself.
RUST=1.101.0
as_root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo "$@"; fi; }

if command -v apt-get; then
  export DEBIAN_FRONTEND=noninteractive
  as_root apt-get update
  as_root apt-get install -y --no-install-recommends build-essential curl dbus ffmpeg libmpv-dev
elif command -v pacman; then
  as_root pacman -Syu --noconfirm --needed base-devel curl dbus ffmpeg mpv
elif command -v dnf; then
  as_root dnf -y install --setopt=install_weak_deps=False curl dbus-daemon ffmpeg-free gcc make mpv-devel
elif command -v zypper; then
  as_root zypper -n install --no-recommends curl dbus-1-daemon ffmpeg gcc make mpv-devel
fi

export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
command -v rustup || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
rustup toolchain install "$RUST" --profile minimal --component clippy --component rustfmt
export RUSTUP_TOOLCHAIN=$RUST

if [ "${1:-}" = --oldest-rust ]; then
  # The one that Cargo.toml and the README name.
  oldest=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml)
  rustup toolchain install "$oldest" --profile minimal
  RUSTUP_TOOLCHAIN=$oldest cargo check --locked --target-dir target/oldest
fi

make check
