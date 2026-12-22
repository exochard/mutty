# Architecture

mutty is one process. libmpv decodes and plays inside it, and ratatui draws the screen. Settings decide what the screen looks like: the program knows panes, and every view is a drawing made of them.

## Threads and who owns what

| Thread | Owns | Sends to main |
| --- | --- | --- |
| main (`main.rs`, `app.rs`) | all state, and every byte written to the terminal | |
| `mpv-events` (`engine.rs`) | waiting for the events of the playing core | `EngineEvent` |
| `input` | crossterm's reader | keys, clicks, pastes, sizes |
| `scan` (`library.rs`) | the walk through the music folders; reads tags on all processors | `Scanned` |
| `covers` (`cover.rs`) | finding, decoding and scaling pictures | `Picture` |
| `analysis` (`analysis.rs`) | a second, silent mpv core for one song | nothing; the drawing reads its `Shape` |
| `settings`, `signals` | watching the settings file; SIGTERM, SIGINT, SIGHUP | `Settings`, `End` |

Workers report through one channel. The main loop draws, waits for a message or the next moment that changes the picture, applies everything that has arrived, and draws again. With nothing playing it sleeps.

## Codemap

- `command.rs`: every command, how it is typed and what the help says about it. Keys are bound to the same words.
- `config.rs`: `default.toml` with the user's file merged over it, then checked. Themes are in `themes.toml`.
- `layout.rs`: views drawn as text, turned into rectangles.
- `template.rs`: lines of text with `{fields}` and marks for bold, quiet and accent.
- `browser.rs`: the way through the songs: place, artist, album, search. `queue.rs`: what plays, in which order.
- `library.rs`: songs, their sorting, the scan and its cache.
- `app.rs`: what each key, click and message does.
- `ui.rs`: how each pane looks, and what a click on it would mean. `ui/list.rs` has the lists and shares out their columns, `ui/sound.rs` the wave and the spectrum, `ui/help.rs` the page of keys.
- `mpv.rs`: the libmpv FFI. `engine.rs`: options and typed events over it.
- `analysis.rs`: loudness and 64 frequency bands, 30 times a second.
- `term.rs`: terminal modes, the window background, Ctrl-Z, and giving the terminal back.
- `text.rs`: cleaning, measuring and cutting text; clock times.

## Invariants

- mpv's playlist holds the song that plays and the one after it. That is what makes the change between them gapless. Everything else about order belongs to `Queue`. Changes to what comes next go through `App::reorder`, which first catches up with mpv and then tells it.
- mpv owns the clock. Between readings `Playback::position` counts on by itself and is set right once a second.
- Text from tags and file names goes through `text::clean` when it is read, so nothing in a title can reach the terminal as an order.
- The sound that is heard is never touched. The waveform and the spectrum come from the second core, which writes samples into a pipe.
- The scan stays on the disk of the folder it was given. It skips hidden folders and links.
- Settings are data and start no programs. A file with a mistake changes nothing, and the message names the setting or the line.
- `unsafe` is in `mpv.rs`, in `term.rs`, and around the pipe in `analysis.rs`.
- Reading a damaged file may panic inside a library. `term::contain` keeps that to the song or cover it concerns; any other panic ends the program.
- Whatever ends the program, `term::leave` runs once: on return, on a signal and in the panic hook, before the message is printed.
