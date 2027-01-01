# mutty guide

[Keys](#keys) · [Music](#music) · [Android](#android-over-usb) · [Sound](#sound) · [Settings](#settings) · [Other terminals](#other-terminals)

## Keys

| Key | What it does |
| --- | --- |
| `Enter` | play the song, record or folder under the cursor |
| `Space`&nbsp;`n`&nbsp;`p` | pause, next, previous |
| `h`&nbsp;`l` or `←`&nbsp;`→` | seek 5 seconds, or 60 with `Shift` and an arrow |
| `j`&nbsp;`k` | move down or up within the focused pane |
| `Alt-h`&nbsp;`Alt-j`&nbsp;`Alt-k`&nbsp;`Alt-l` | move to the pane on the left, below, above or on the right; in a small window also to the list that is hidden |
| `Tab`&nbsp;`Shift-Tab` | cycle through the lists |
| `/` | search artists and songs as you type; `Enter` goes there, `Esc` goes back |
| `{`&nbsp;`}` | previous or next album |
| `(`&nbsp;`)` | previous or next artist |
| `Ctrl-Home`&nbsp;`Ctrl-End` | first or last row |
| `o` | go to the current song |
| `f` | give the current song the whole screen |
| `a`&nbsp;`A` | add to the queue, or play next |
| `x` | menu for the song, its record and its artist |
| `v`&nbsp;`V` | mark a song, or a whole record |
| `*`&nbsp;`F` | toggle a favorite, or open Favorites |
| `e` | edit tags |
| `D` | move the file to the trash |
| `u` | undo the last change to the queue or your files |
| `S` | switch sound tuning on or off |
| `c` | compare with the original at matched loudness |
| `s`&nbsp;`r` | shuffle, repeat |
| `P` | browse music on a connected Android phone |
| `b` | hide or show the left column |
| `N` | draw the musical notes as they sound |
| `L` | show or hide lyrics |
| `:` | find a command for this pane |
| `?` | see which keys work here |
| `q` | quit |

The mouse works too. Click to choose, double-click to play and right-click for the menu. Click the wave to seek, or the cover to give the song the whole screen.

### Commands

Press `:` and type a few letters. Commands for the highlighted pane come first, and descriptions are searched too, so `silence` finds `mute`. Choose with the arrows or `Ctrl-j` and `Ctrl-k`, then press `Enter`.

`:focus queue`, `:focus library` and `:focus playlists` jump to a list; `:focus` alone shows the rest. `:pane up`, `down`, `left` and `right` move by sight, in your own layouts too.

![With Next focused, the command list starts with actions for queued songs.](commands.webp)

## Music

```sh
mutty                 # this folder if it has songs, or ~/Music
mutty ~/Downloads/live
mutty song.flac other.mp3
mutty "Late Mix.m3u8"
```

mutty plays MP3, Opus, Vorbis, FLAC, AAC, WAV and a few more without gaps, using about 1% of one processor core. It reopens with your queue, the song paused at the same second. Set `resume = false` to start fresh.

[See the library in a wide terminal](library.webp). The wave under the title is the whole song. The segments above a track list are the record's songs, sized by length.

### Queue

Added songs play after the current one, in the order added, and stay queued when you start another record. They are marked `+1`, `+2`. In the queue, `J` and `K` move a row down or up, `A` puts it first and `d` removes it.

### Library

`*` gives a song, a record or your marked songs a heart and lists them under Favorites; press it again to take the heart back. `:favorites`, `:history`, `:recent` and `:added` are also listed under Places. History shows every play, Recent shows each song once, and Added is newest first. They remember local files while their folders are away. [See how the heart sits beside the play and queue indicators](favorites.webp).

### Playlists

Open an M3U or M3U8 file from the shell, pick it under Playlists, or type `:pl Late Mix`.

| Command or key | What it does |
| --- | --- |
| `:save Late Mix` | write the queue to `Playlists/Late Mix.m3u8` |
| `:append Late Mix` | add the selection to a playlist |
| `J` `K` | move a song down or up |
| `U` | remove that one entry |
| `:playlist-name Night Drive` | change the title, keeping the filename |
| `:trash-playlist` | move the playlist to the trash, after asking |

`:save` writes under the folder you opened, or your first configured music folder, and never overwrites a file. Missing files stay listed. Trashing a playlist leaves its songs on disk, and `u` undoes an edit.

### Lyrics

Press `L`. For `song.flac`, mutty looks for `song.lrc` beside it, then checks the song’s embedded lyrics. With no local file or cached result, it sends the title, artist, album and duration (when known) to LRCLIB. Lyrics are off by default, and `:lyrics reload` skips the cache.

mutty takes what LRCLIB sends only when the title and an artist are those of the song; otherwise it says that no lyrics were found. Case, accents, guests and words such as “Remastered 2011” or “Official Video” make no difference. Live, acoustic, remixed and edited versions need lyrics of their own, because their timing differs. A song without an artist is not looked up.

`j` and `k` pick a line, `Enter` jumps there and `Esc` follows playback again. If the lines come too late, `,` shows them a quarter second sooner; `.` shows them a quarter second later. mutty remembers this for each song, and `:lyrics reset` goes back to the original times. For music on a phone it lasts until you disconnect, reload the lyrics or quit. [See synced sample lyrics](lyrics.webp).

### Your files

`e` and `D` act on the song or record under the cursor, or on everything marked. `:rename artist` renames an artist across the open folder.

Tags can be written to Opus, Vorbis, FLAC and MP3. Only the fields you edit change. Covers, other tags, filenames and audio stay as they were, and the new file is read back before it replaces the old one. Trashed files go to your desktop's trash.

### Check a record

`:verify` compares the selected album's track lengths with published releases on Deezer, iTunes and MusicBrainz, sending album and artist names. `:verify all` checks the open collection, and `mutty --verify "Late Mix.m3u8"` works from the shell. It reports differences and changes nothing.

### Desktop

Media keys work, and MPRIS desktops show the song and its cover. In `playerctl` the player is `mutty`. Set `desktop = false` to switch this off.

## Android over USB

Install ADB, turn on USB debugging on the phone, connect a data cable and unlock the phone. Before opening mutty:

```sh
adb start-server
adb devices -l
```

Allow the computer when Android asks. If the list says `unauthorized`, check the prompt and list again. Carry on once the phone shows as `device`.

### Songs on the phone

Press `P` or type `:phone files` to list the music in shared storage; it also appears in All songs. If access fails, check the permission on the phone and press `P` again.

mutty copies a song to a temporary file as it plays and fetches the next one ahead. A finished copy keeps playing if you unplug. Seeking past the copied part waits for the transfer. Phone files are read-only and stay out of saved queues, playlists and history.

### Sound from an app

This also needs scrcpy. Start playback on the phone, then pick its model under Places or type `:phone`. `Space`, `n` and `p` now control the phone. `:phone stop` pauses it, and `Space` resumes your local song.

| `[phone]` setting | Effect |
| --- | --- |
| `audio_source = "output"` | default: sound goes to the desktop, phone speakers are silent (Android 11+) |
| `audio_source = "playback"` | the phone stays audible where the app allows it (Android 13+) |
| `scrcpy_server` | path to the server file, if not `/usr/share/scrcpy/scrcpy-server` |

Set `ANDROID_ADB_SERVER_PORT=0` to disable phone discovery.

## Sound

Press `S` to switch tuning on. mutty measures each song in the background and adjusts tonal balance, drum attack and stereo space. Quiet recordings get more volume boost than loud ones. Press `c` to hear the original at matched loudness.

While a song is tuned, the Tuning pane shows the change at every pitch.

`:blind` finds out what you prefer. It plays twelve seconds of eight of your songs, taken from the queue and the open list, each in two versions called A and B that are equally loud. `h` and `l` change between them at the same moment of the music. `Enter` picks the one you hear and `Space` says there is no difference. The 32 questions cover raw or tuned, less or more strength, bass and treble. The names appear at the end. mutty offers a change only where you picked the same side in all eight songs, because guessing alone would often give anything less. If you prefer the raw songs, your other settings stay as they are. Nothing changes until you press `Enter` there. `Esc` ends the test early with no change, and your volume keys keep working. Where mpv has no LADSPA, as in Termux, you compare what its equalizer plays.

mutty also puts a quiet room around a tuned song: soft reflections that reach each ear a little differently, so that on earphones the music sits outside your head. `:room 50` gives half of it, `:room 0` none and `:room 200` twice as much. In the settings file it is `room` under `[tuning]`. Where mpv has no LADSPA, as in Termux, there is no room.

`:strength 140`, `:bass 2` and `:treble -1` set the tone by hand. With resume enabled, each of these and `:room` holds in the library until you change that value in the settings file.

Under `[tuning]`, set `strength`, or `bass` and `treble` in decibels. For headphone correction, set `headphones` to `"cmf-buds-pro-2"` or to an AutoEq `ParametricEQ.txt` or `GraphicEQ.txt` file. Mutty applies up to 14 active parametric filters directly. For larger profiles it fits the combined response to 14 bands and keeps the preamp.

Use `:headphones cmf-buds-pro-2` to switch while listening or `:headphones off` to turn correction off. With resume enabled, mutty remembers your choice in the library until you change `headphones` in the settings file.

To test by ear, `mutty --compare 30..42 song.flac trial` writes the same twelve seconds twice, `A.wav` and `B.wav`, one of them tuned. Play them with tuning off, then open `key.txt`. See the [listening notes and measurements](listening.md).

### Where it comes from

The code is mutty's own. The ideas are other people's:

- Target balance: 12,345 popular recordings measured by Elowsson and Friberg, [Long-term Average Spectrum in Popular Music](https://www.diva-portal.org/smash/get/diva2:1108529/FULLTEXT02) (AES 142, 2017), after work by Pedro Pestana and others
- Loudness: ITU-R BS.1770
- Drum attack and sustain: the principle of SPL's Transient Designer
- Low-end crossfeed: Benjamin Bauer, Jan Meier and Boris Mikhaylov's [bs2b](https://bs2b.sourceforge.net/)
- Limiter and filters: [Geraint Luff](https://signalsmith-audio.co.uk/writing/2022/limiter/), Robert Bristow-Johnson's cookbook, Linkwitz-Riley crossovers
- Headphone profiles: [AutoEq](https://github.com/jaakkopasanen/AutoEq) (MIT, Jaakko Pasanen), with a Harman-tilted CMF by Nothing Buds Pro 2 profile from RTINGS' Brüel & Kjær 5128 measurement

## Settings

Settings live in `~/.config/mutty/config.toml` and apply when you save. If there is a mistake, mutty names it and keeps the old settings. `mutty --settings` prints every built-in setting with an explanation, ready to copy.

In a view's `draw`, each word is a part of the screen, and repeating a word makes it larger:

```toml
views = ["mine"]

[view.mine]
lines = true
rows = "6 11 1fr"
draw = """
cover title
cover wave
cover queue
"""
```

The built-in screens are drawn the same way. Each part has settings of its own, and keys can be bound everywhere or per pane:

```toml
[pane.title]
text = "4x ^{title}^"              # in the colour of the cover

[pane.records]
columns = "mark:5 title:1fr date:14 time:9"
sleeve = 12

[keys]
i = "toggle queue"

[keys.queue]
z = "move down"
d = ""                             # off in the queue only

[keys.lyrics]
z = "bottom"
```

Pane names are the destinations listed by `:focus`. Press `?` in a pane to check its keys.

`mutty --themes` lists the themes. The built-in look follows the cover; the others are fixed. Under `[colors]`, change one colour at a time, or set it to `"cover"`.

## Other terminals

In kitty each character of a cover holds eight pixels. Other terminals, and tmux, get two, with titles in ordinary text. If your terminal and font can draw the block octants of Unicode 16, set `pictures = "dots"` for sharp covers and large titles.

![The library with coarser covers, a wave of blocks and a plain title.](blocks.webp)

## Android in Termux

Install Rust, mpv and clang in Termux, run `termux-setup-storage` (with All files access so `.lrc`, `.m3u8` and cover sidecars stay readable), and build `mutty` on the phone:

```sh
pkg install rust mpv clang pkg-config
cargo build --locked --release
```

On Android `mutty` defaults to `~/storage/music`, probes `aaudio,opensles` for audio output, switches to the portrait `phone` and `song-phone` views below 76 columns, turns on `touch` mode (top `Places`/`Library`/`Next`/`Search` bar, bottom mini-player and transport bar, 1-tap play/open, direct 1:1 list scrolling, per-row `⋮` action sheets and full-screen Now Playing with lyrics and what the tuning does; `···` also starts the blind test), holds `termux-wake-lock` while playing, and listens for `mutty --ctl` commands (`status`, `toggle`, `next`, `previous`, `seek`, `volume`, `tune`).

Set `sync = "~/.local/state/mutty-sync"` on both desktop and phone and share that folder alongside your music folder (for example with Syncthing) to share playlists, favorites, history and tuning recipes. The music folders may have different paths. Each device writes files of its own and reads those of the others when mutty starts. Favorites and plays from before you switched this on are shared too, except plays that an older mutty recorded without a time. When Syncthing keeps a second version of a song or playlist as a `.sync-conflict-` copy, mutty leaves it out while the original is still there. The copy stays on disk.

Termux's stock `ffmpeg` omits LADSPA; `mutty` falls back to FFmpeg's built-in biquad equalizer when LADSPA is absent, or runs the full `mutty-filter` LADSPA chain when `libavfilter` is built with `--enable-ladspa`.
