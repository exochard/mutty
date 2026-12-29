# Architecture

mutty is one process. libmpv decodes and plays inside it, and ratatui draws the screen. Settings decide what the screen looks like: the program knows panes, and every view is a drawing made of them.

## Threads and who owns what

| Thread | Owns | Sends to main |
| --- | --- | --- |
| main (`main.rs`, `app.rs`) | all state, and every byte written to the terminal | |
| `mpv-events` (`engine.rs`) | waiting for the events of the playing core | `EngineEvent` |
| `playlist` | a snapshot of the queue, written as a new M3U8 file | `Saved` |
| `verify` | release lookups and track matching for the selected albums | `Verified` after each album |
| `lyrics` | local lyrics, the cache and the LRCLIB retry deadline | `Lyrics` |
| `cache`, `resume` | pending tuning and padding snapshots, periodic playback saves | nothing, shutdown waits for writes |
| `phone-cleanup` | stopping the helper and joining audio threads after disconnect | nothing |
| `phone-watch`, `phone-start`, `phone-meta` | ADB discovery, stream setup and the current media session | `Phone` |
| `phone-music`, `phone-file` | MediaStore queries, ADB sync reads and embedded covers | `Phone` with the connection that requested the work |
| `phone-scrcpy`, `phone-pcm` | the helper connection and audio socket | audio to mpv through a pipe, levels to the waveform |
| `input` | crossterm's reader | keys, clicks, pastes, sizes |
| `scan` (`library.rs`) | the walk through the music folders; reads tags and covers on all processors. Changes to files come before it (`files.rs`) | `Filed`, `Scanned`, `CachedVerdicts` |
| `covers` (`gallery.rs`) | the covers on screen: decoding them and making them dots; half as many as there are processors | `Ready`, when more are; `Cover`, for a song the scan has not come to |
| `analysis` (`analysis.rs`) | a second, silent mpv core for one song | nothing; the drawing reads what has been heard so far |
| `notes` (`notes.rs`) | the same for the notes of the song that plays, and then of the next one | `Ready`, when all are found |
| `tuning` (`tuning.rs`) | the same for the song that plays and the next one, and then for those that may well be chosen, while songs are tuned | `Heard`, when a song has its recipe |
| `desktop` (`desktop.rs`) | the connection to the session's D-Bus; zbus answers calls on threads of its own | `Wish` |
| `settings`, `signals` | watching the settings file; SIGTERM, SIGINT, SIGHUP | `Settings`, `End` |

Workers report through one channel. The main loop draws, waits for a message or the next moment that changes the picture, applies everything that has arrived, and draws again. With nothing playing it sleeps.

## Codemap

- `command.rs`: every command, how it is typed and what the lists say about it. Keys are bound to the same words. `prompt.rs`: which of them go with what is typed behind the colon.
- `config.rs`: `default.toml` with the user's file merged over it, then checked. Themes are in `themes.toml`.
- `layout.rs`: views drawn as text, turned into rectangles. What is hidden gives its columns and rows to the rest. A row can be as high as the list in it needs, a column as wide as the title in it.
- `template.rs`: lines of text with `{fields}` and marks for bold, quiet and accent.
- `browser.rs` keeps the selected song, row and scroll position for each folder and playlist. The row distinguishes repeats in a playlist. While a saved playlist is loading, the folder on screen keeps its own position. `queue.rs` owns the playing order and the songs added by hand. `resume.rs` saves both. Playback time, the queue cursor and the selected lyric line belong to the matching queue snapshot.
- `library.rs`: songs, their sorting, the scan and its cache. `disk.rs`: who goes first on the disk with the music.
- `listening.rs` stores a local path once, in discovery order. Favorites and plays refer to it by index. The browser resolves those indices against the current folders. History keeps every play and Recently played takes only the newest one per path.
- `files.rs`: changing the tags of songs, and the trash. `tags.rs`: the tags of a file as the bytes they are, taken out and put back. `form.rs`: the names, dates and numbers of songs while they are edited, and what has to be written then. `typed.rs`: a line of text with a cursor in it.
- `art.rs`: which cover a song and its record have, and the copy of each cover on this machine. `cover.rs`: the colours in a cover, and the sleeve made from it in the size it is drawn in. `gallery.rs`: makes the sleeves in the background, the first on screen first, and keeps them while there is room.
- `dots.rs`: cells as dots, eight or two to each. It knows the character for every pattern of dots, and leaves each cell of a cover the two colours that come closest to it.
- `app.rs`: what each key, click and message does.
- `focus.rs` identifies the target inside the current pane. Key input, menus and help use the same bindings, with the target's overrides applied to the global keys. Directional moves follow the rectangles of visible panes. List navigation can also open a drawer. Cancelling search restores the original view and focus.
- `playlist.rs` maps each M3U entry to its source line. A new queue export claims a free filename and writes portable relative paths for songs inside the library folder (`file://` outside). Edits use the file worker, which checks the previous contents before replacing a playlist. Undo checks the edited contents before restoring the original bytes.
- `verify.rs` looks up album releases and matches tracks. The shell and the player use the same matcher and cache.
- `lyrics.rs` reads sidecars and embedded lyrics, then fetches missing lyrics. `ui/lyrics.rs` follows the playback clock unless the listener has selected a line.
- `phone/adb.rs` speaks to the local ADB server. `phone/live.rs` owns the temporary helper and the PCM stream. `phone/songs.rs` joins MediaStore columns by numeric ID. Remote paths travel only in sync requests. A phone song in the library has a URI scoped to the connection.
- `phone/copy.rs` holds the current and upcoming copies in unnamed files. `mpv/stream.rs` gives each decoder a reader with its own offset. A read ahead of the writer waits for data, cancellation or failure. Pulling the cable wakes blocked readers and leaves completed files readable.
- `edges.rs` checks local MP3s without gapless headers for padding at joins between numbered neighbours. `ui/tuning.rs` draws the current tone curve.
- `tuning/compare.rs` renders blind comparisons offline. It aligns the processed audio using the filter chain's delay and matches the loudness of the two excerpts before publishing the directory.
- `ui.rs`: the drawing of a whole screen and its colours. Every pane draws with `ui/canvas.rs`, which cuts, writes large, lays sleeves and notes what a click would mean. `ui/letters.rs` has the large letters, `ui/lines.rs` the lines between the panes. `ui/stage.rs` has the title and the wave, `ui/phone.rs` has the narrow-screen navigation and transport bars, `ui/about.rs` the facts of the song that plays, `ui/notes.rs` the notes that move past, `ui/index.rs` the places and records, `ui/records.rs` the records with their songs and what a search finds, `ui/next.rs` the queue, `ui/menu.rs` the menu, `ui/form.rs` the names that are edited, `ui/commands.rs` the commands while one is typed, `ui/table.rs` the columns of songs, `ui/help.rs` the page of keys.
- `mpv.rs`: the libmpv FFI. `engine.rs`: options and typed events over it.
- `desktop.rs`: MPRIS over D-Bus on Linux desktops, local socket control via `control.rs`, and Termux wake-locks on Android. The main loop hands it a copy of what plays when something in it is new; what others ask for comes back as a `Wish`.
- `control.rs`: local Unix-socket control server and `mutty --ctl` client sharing the `Wish` and `Facts` contract with MPRIS.
- `sync.rs`: optional per-device Syncthing-friendly state sync (`listening-<device>.json` and `tuning-<device>.bin`), keyed by relative paths under the configured music folders so different root paths share favorites, plays, and tuning recipes without merge conflicts.
- `analysis.rs`: how loud a song is, 30 times a second. `notes.rs`: which notes it is made of, found only while they show.
- `tuning.rs`: whether songs are tuned, the recipes found so far, and the filter as mpv takes it. `tuning/measure.rs`: what a song measures, its Stage 1 musical refinement and Stage 2 headphone calibration curves, and closed-loop equal-loudness levels. `tuning/headphones.rs`: built-in and AutoEq headphone profiles.
- `filter/`: a crate of its own. `chain.rs` is what happens to the samples, `lib.rs` makes a LADSPA filter of it. `build.rs` compiles it once more as a library, which the program carries inside and gives to mpv as a file in memory (on Linux) or a content-hashed cached `.so` (on Android). A live change publishes one complete recipe to the library. An mpv command carries its serial number so the filter can pick up the matching recipe at a buffer boundary. When mpv's ffmpeg lacks LADSPA, `tuning.rs` falls back to FFmpeg's built-in biquads.
- `term.rs`: terminal modes, the window background, Ctrl-Z, and giving the terminal back.
- `text.rs`: cleaning, measuring and cutting text; clock times.

## Invariants

- Duration, codec and playback events carry the mpv entry that produced them. An update from an earlier entry cannot change the position restored by Undo.
- Live phone audio replaces local playback only when mpv accepts the pipe. The local queue keeps its paused position. Live capture and the music index have separate stop flags. Only events carrying the active flag can update either one, even when the same serial reconnects.
- A local play enters history on the first running event for the opening entry. A resumed position continues the same play. Players lock a separate file and reread the listening state before replacing it, so a stale snapshot cannot overwrite another player's changes.
- The lyrics worker serializes cache updates across songs. Local files and cached lyrics are still available while LRCLIB requests are on hold.
- mpv's playlist holds the song that plays and the one after it. That is what makes the change between them gapless. Everything else about order belongs to `Queue`. Changes to what comes next go through `App::alter`, which first catches up with mpv, then tells it, and keeps a copy of the queue from before if something changed. Starting another song keeps such a copy with what it cut off.
- Added songs follow the song that plays without a gap in `Queue`, whatever else changes: every change takes them out, does its work and puts them back. Undo goes back to such a copy. Where the change had started a song, the one it cut off goes on, or the music stops if there was none. Otherwise the song that plays goes on, what has been heard since the change does not come again, and all else still does.
- `Playback::waits` is a song that is on without its file being open: one from the last time, or one that could not be heard because its disk or the audio output is away. It has a second to go on from and counts as paused, so ask `is_on` where a song is shown or sought, and `is_playing` where mpv has to have it.
- When songs fail one after the other until nothing is left, the queue goes back to the first of them. `App::away` holds the folders a scan could not read, so that this does not take a try for every song. The first one that plays again has them read anew.
- Only `files.rs` changes music files, on the `scan` thread and one after the other, so that no scan sees half of it. lofty only reads: it knows tags by their meaning and would lose what it does not know. `tags.rs` swaps single items and keeps every other byte, and it refuses a file that it cannot take apart completely. The writer checks the replacement tags and writes them alongside the original audio bytes to a neighbouring file. It checks for open writers once per batch and verifies each file before replacement. Making a `Change` returns the one that takes it back, which is kept with the queue from before it. An undo that fails twice is dropped, so that the changes before it can still be undone. Quitting waits for changes that have begun.
- mpv owns the clock. Between readings `Playback::position` counts on by itself and is set right once a second.
- Text from tags and file names goes through `text::clean` when it is read, so nothing in a title can reach the terminal as an order.
- The columns of a list depend on the room there is and never on what stands in them, so their edges keep still while one browses. Every text on screen belongs to such an edge.
- A record has one cover and one colour, whichever of its songs is asked for: those that most of its songs carry, and the first of them where none has more. The song that plays is shown with the cover it carries itself, which also colours the screen, and with that of its record where it has none.
- The disk with the music is taken to be slow, as one over a network is. The scan opens a file once, for its tags and its cover, and only when the file or the cover beside it has changed. A cover goes by a number made from its bytes (`Art`), is copied once to `covers/` in the cache folder, and its colour is kept with the song. So a screen is drawn in its colours without waiting for that disk, and a song's file is opened for its cover only where the copy is missing or the scan has not come to it.
- While the song that was chosen is opened and heard, the disk is left to it (`Disk::leave_to`): the scan and the threads that fetch covers wait before each read, and not only before each file, since on a busy disk the files under way take seconds. One of those threads never reads, so that painting goes on. After five seconds they go on in any case, and at the end of mutty at once.
- A first scan reads one song of each folder before all the others, so that every record soon has a name and a cover. What it has read is saved after two seconds and then again and again, so that leaving early costs little. When the disk fails, nothing is concluded from it: `art: None` stands for a cover that is not known, and such a song is read again the next time. A picture that is damaged counts as none. `SONG_VERSION` goes up when `Song` is kept in another form, and `CACHE_VERSION` when anything else about the cache of a folder changes. Copies that no song has had for thirty days are removed after a scan.
- Everything on screen is a character in a cell, covers and large letters too, so ratatui sends only the cells that changed and a screen that stands still sends nothing.
- A view with `lines` has a frame around each of its panes, and neighbours share the line between them. A view inside another uses the lines that are there. What a pane is called stands in the line above it.
- The sound that is heard is never touched unless songs are tuned, and then only by the filter in `filter/`. What mutty knows of the sound comes from other cores, which write samples into a pipe.
- mpv makes a new filter for every song and after every seek. What has to last from one song to the next, so that a join without a gap stays one, is in a static of the library, which is never unloaded. The recipe of the next song goes with its file. One found while a song plays is sent to the filter that runs, since a new filter would lose a tenth of a second. Songs and sent recipes are numbered: a filter made after a seek is given what the song began with, and by the numbers it knows that a later recipe holds. One that was paused may have missed what was sent, so it is sent again whenever sound starts to run.
- A tuned song is not quieter than the song is, but for what the limiter takes from its highest peaks, and has less bass only where the settings ask for it. But for that a recipe that asks for nothing passes the samples as they are: the bands of the strike are only listened to, since adding them up again would turn their phase and raise the peaks of a loud record by 3 dB.
- Recipes are found ahead. The song that plays and the next one come first and interrupt any other; the one under the cursor and a few of those to come follow while nothing else is to be heard.
- A recipe holds for a file of one size and for one taste. A song that cannot be heard is kept as such until its disk is back, or it would be tried without end. `VERSION` in `tuning.rs` goes up whenever songs would get other recipes.
- The scan stays on the disk of the folder it was given. It skips hidden folders and links. The cache holds whether a disk began at that folder: if so, and it is empty and on the disk of its parent now, the disk is away and its songs stay known. Any other empty folder has no songs.
- Settings are data and start no programs. A file with a mistake changes nothing, and the message names the setting or the line.
- `unsafe` is in `filter/src/lib.rs`, in `tuning.rs` for the shared library, in `mpv.rs`, in `mpv/stream.rs`, in `term.rs`, around the pipe in `analysis.rs`, and in `files.rs` for the clock.
- Reading a damaged file may panic inside a library. `term::contain` keeps that to the song or cover it concerns; any other panic ends the program.
- Whatever ends the program, `term::leave` runs once: on return, on a signal and in the panic hook, before the message is printed.
