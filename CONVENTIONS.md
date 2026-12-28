# Conventions

These apply to every change in this repository.

## Code

- Start from something a listener can do and see, and carry it through from the key to the sound or the screen.
- Give every fact one owner. mpv owns playback time, `Queue` the order, `Settings` what the user chose.
- Model choices as enums and match them in full. Give a type of its own to anything that could be mixed up with a neighbour, as `EntryId` does.
- Use functions and concrete types. A trait needs two implementations, and a module needs a job that its name states.
- Comment what the code cannot say: a reason, an owner, a precondition. Leave out what the next line shows.
- A new look or key belongs in `default.toml`. A new ability is a command first, and a key then runs it.
- Before adding a dependency, say what it does here and what the tree already has. Remove what a change leaves unused in the same change.

## Failure

- Files, tags, settings and terminals are outside input. Handle what they get wrong without a panic, and name the file or the line in the message.
- A song that does not play is named and passed over. A worker that fails costs its own feature and leaves the music on.
- Explain every ignored error where it is ignored.
- Each `unsafe` block states why it is sound.

## Verification

`make check` runs the formatter, clippy with warnings as errors, the tests and a release build. The tests need ffmpeg, which makes the songs, and dbus-daemon, which stands in for the desktop.

`tests/pty.rs` runs the real program in a fake terminal and reads the screen back. A change to behaviour comes with a case there or beside the code it concerns. For a bug, write the case that fails first.

A fake terminal does not tell how a screen looks. After a visible change, look at it in a real one: a full screen, half of one, and a small window. Claims about speed need a measurement from before and after.

### Wired Android tests

These interactive tests play through the desktop speakers. Follow the [Android setup](docs/guide.md#android-over-usb), including scrcpy. Connect one authorised USB phone on the default ADB port and start a playlist on it. Put a song in shared storage to exercise file playback too.

Use a PulseAudio server or PipeWire's PulseAudio service with `parec` available. Lower the desktop volume and silence other apps first. The timer listens to the default output monitor, so a notification can count as the start of a song.

Run one test at a time and follow the prompts to unplug the cable. The listening test checks live sound and stored music. The full test also exercises media keys, reconnection and resuming a local song.

```sh
cargo test --locked --test pty wired::wired_listening -- --exact --ignored --nocapture
cargo test --locked --test pty wired::wired_android -- --exact --ignored --nocapture
```

With an empty Android music library, both tests skip file playback and seeking.
