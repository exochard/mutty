# mutty

mutty plays local music and songs from a wired Android phone in a Linux terminal. Play a different record and the whole screen takes its colours from the new cover. Even the artwork and large titles are drawn with characters.

![Focus moves from Library to Records and Playlists. Playing Walk in the forest turns the screen blue. Synced sample lyrics follow the song as two tracks trade places in Next.](docs/mutty.webp)

Follow the highlighted heading. Hold `Alt` and press `h`, `j`, `k` or `l` to move left, down, up or right. In the layout above, `Alt+j` takes you from Library to Lyrics, then to Next. Use plain `j` and `k` to move within a pane. Places, Playlists and Records share the left pane.

The wave under the title shows the whole song. Each segment above the track list stands for one song on the record. Longer songs get more space. [See the library in a wide terminal](docs/library.webp).

Press `f` to give the current song the whole screen.

![The Ceremony by Komiku with a Van Gogh cover beside the song details, sample lyrics and queue. The wave runs across the bottom.](docs/song.webp)

## Install

You need Rust 1.90 or later and libmpv (mpv 0.35 or later). On Arch, libmpv is in the `mpv` package; on Debian it is `libmpv-dev`.

```sh
git clone https://github.com/exochard/mutty
cd mutty
make install          # to ~/.local/bin
mutty --check
```

`--check` tests your terminal, libmpv and your settings without playing anything. The pictures here are from kitty. [In other terminals](#other-terminals) covers are coarser and titles are ordinary text.

## Use

```sh
mutty                 # this folder if it has songs, or ~/Music
mutty ~/Downloads/live
mutty song.flac other.mp3
mutty "Late Mix.m3u8"
```

It plays MP3, Opus, Vorbis, FLAC, AAC, WAV and a few more, without a gap between songs, and uses about 1% of one processor core while playing.

| Key | What it does |
| --- | --- |
| `Enter` | play the song, record or folder under the cursor |
| `Space`&nbsp;`n`&nbsp;`p` | pause, next, previous |
| `←`&nbsp;`→` | seek 5 seconds, or 60 with `Shift` |
| `j`&nbsp;`k` | move down or up within the focused pane |
| `h`&nbsp;`l` | move to a neighbouring list |
| `Alt-h`&nbsp;`Alt-j`&nbsp;`Alt-k`&nbsp;`Alt-l` | move to the pane on the left, below, above or on the right |
| `Tab`&nbsp;`Shift-Tab` | cycle through the lists in either direction |
| `/` | search as you type. `Enter` goes to the song and `Esc` takes you back to the pane you came from |
| `{`&nbsp;`}` | jump to the previous or next album |
| `(`&nbsp;`)` | jump to the previous or next artist |
| `Ctrl-Home`&nbsp;`Ctrl-End` | first or last row, including in search results |
| `*`&nbsp;`F` | toggle a favorite, or open Favorites |
| `P` | browse music stored on a connected Android phone |
| `o` | go to the current song |
| `f` | give the current song the whole screen |
| `a`&nbsp;`A` | add to the queue, or play next |
| `x` | a menu for the song, its record and its artist |
| `v`&nbsp;`V` | mark a song, or a whole record |
| `u` | undo the last change, to the queue or to your files |
| `e` | edit the tags |
| `D` | move the file to the trash |
| `S` | tune the sound, or leave it as it is |
| `c` | compare: the song raw, equally loud |
| `s`&nbsp;`r` | shuffle, repeat |
| `b` | hide or show the column on the left |
| `N` | draw the musical notes as they sound |
| `L` | show or hide lyrics |
| `:` | find a command for this pane |
| `?` | see which keys work here |
| `q` | quit |

`x` opens the menu, here in a smaller window:

![The menu, in three columns: what can be done with the song, with its record and with its artist](docs/menu.webp)

Press `:` to see actions for the highlighted pane first. Type a few letters to narrow the list, use the arrows or `Ctrl-j` and `Ctrl-k` to choose a row, then press Enter. You can search the descriptions too. Typing `silence` finds `mute`.

Use `:focus queue` to jump to Next or `:focus library` to return to the songs. Try `:focus playlists` to open the first playlist from the library. Type `:focus` to see the other destinations. To move by sight, use `:pane up`, `:pane down`, `:pane left` or `:pane right`. The Alt shortcuts follow the same directions, even in a layout you draw yourself.

![With Next focused, the command list starts with actions to play, move, remove or save queued songs](docs/commands.webp)

**The queue.** Songs you add play after the current one, in the order you added them and before the rest of the list. They are marked `+1`, `+2`, and stay queued when you start another record. In the queue, `J` and `K` move a row down and up, `A` puts it first and `d` removes it. To change tags or trash a file, choose the song in the library.

**Your library.** Press `*` on a song, a record or a group of marked songs. Open `F` or `:favorites` to find them again. If you play the same song twice, `:history` shows both plays and `:recent` shows the song once. Pausing and resuming keep the same play. `:added` lists songs by when mutty first found them, newest first. Songs found together sort by path. These lists also appear under Places. They remember local files while their folders are away.

**Playlists.** Open an M3U or M3U8 file from the shell, choose it under Playlists, or type `:pl Late Mix`. To make a new playlist, use `:save Late Mix`. It writes the whole queue, including repeats, to `Playlists/Late Mix.m3u8` under the folder you opened or the first configured music folder. It refuses to overwrite an existing file.

Use `:append Late Mix` to add the selection to an existing playlist. In the open playlist, `J` and `K` move a song down and up. `U` removes just that entry, even when the song appears twice. Missing files stay in the playlist. `:playlist-name Night Drive` changes the title and keeps the filename. `:trash-playlist` asks before moving the playlist file to the trash. The songs stay on disk. Press `u` to undo an edit.

**Lyrics.** Press `L` or type `:focus lyrics`. For `song.flac`, mutty looks for `song.lrc` beside it. With no local lyrics or cached result, it sends the title, artist and available album and duration to LRCLIB. Lyrics are off by default. `:lyrics reload` skips the cache.

In [this example with a sample LRC file](docs/lyrics.webp), the play marker follows the song while the highlighted row shows where Enter will jump. Use `j` and `k` to pick a line. Press `Esc` to follow playback again.

**Check a record.** In the library, `:verify` compares the selected album's track lengths with published releases. `:verify all` checks the open collection. From the shell, try `mutty --verify "Late Mix.m3u8"`. Lookups use album and artist names on Deezer, iTunes and MusicBrainz. Differences are for you to review. The check leaves the files alone.

## Android over USB

Install ADB on the computer and turn on USB debugging on the phone. Connect a data cable, unlock the phone and run these commands before opening mutty.

```sh
adb start-server
adb devices -l
```

Allow the computer when Android asks. If the list says `unauthorized`, check the prompt and run `adb devices -l` again. Once the phone shows up as `device`, choose what to play.

**Songs stored on the phone.** Press `P` or type `:phone files`. Android lists music in shared storage. These tracks also appear in All songs. If access fails, check the permission on the phone and press `P` again.

Press Enter to play. mutty copies the song into a temporary file as it plays and fetches the next song ahead of time. A finished copy keeps playing if you unplug the phone. Seeking beyond the part already copied waits for the transfer. Phone files are read-only and stay out of saved queues, playlists and listening history.

**Sound from an app.** For live audio, install scrcpy as well. If its server file lives outside `/usr/share/scrcpy/scrcpy-server`, set `scrcpy_server` in `[phone]` to the file that came with your installed version. Start playback on the phone, then choose its model under Places and press Enter, or type `:phone`.

The default `audio_source = "output"` sends audio to the desktop and silences the phone speakers on Android 11 or later. On Android 13 or later, use `"playback"` to keep the phone audible too, where the app allows it.

While live, Space, `n` and `p` control the phone. `:phone stop` pauses it and leaves your local song ready to resume with Space. Set `ANDROID_ADB_SERVER_PORT=0` to disable discovery.

## Files and playback

**Your files.** `e` and `D` act on the song or record under the cursor, or on everything you have marked. `:rename artist` renames an artist on all their records in the open folder. mutty writes the tags of Opus, Vorbis, FLAC and MP3 files and leaves the file names alone. Only the fields you edit change; covers, other tags and the sound stay byte for byte. It reads the new file back before it replaces the old one. `D` moves files to your desktop's trash, and `u` brings them back.

**The sound.** Press `S` to switch tuning on. mutty measures each song in the background and adjusts its tonal balance, the attack of drum hits and the space between the channels. Quiet recordings get a larger volume boost than loud ones. Press `c` to hear the original at matched loudness.

Under `[tuning]`, change `strength` or adjust `bass` and `treble` in decibels. Headphone correction comes after the song adjustments. Set `headphones` to `"cmf-buds-pro-2"` or the path to an AutoEq `ParametricEQ.txt` or `GraphicEQ.txt` file.

**Compare by ear.** `mutty --compare 30..42 song.flac trial` writes two copies of the same twelve seconds at matched loudness to a new folder. One has your tuning. Play `A.wav` and `B.wav` with tuning off, then open `key.txt` to see which was which. See the [listening notes and measurements](docs/listening.md).

**The mouse.** Click to choose, double-click to play, right-click for the menu. Click the wave to seek, or the cover to give the song the whole screen.

**Where you left off.** mutty reopens with your queue and the song paused at the same second. Each folder and playlist remembers the row you selected and how far you scrolled. The queue keeps its own cursor. If you picked a lyric line, you can return to it too. Set `resume = false` to start fresh.

**The desktop.** Media keys work, and desktops that support MPRIS show the song and its cover in their panel. In `playerctl` it is called `mutty`. `desktop = false` switches that off.

## Settings

Settings live in `~/.config/mutty/config.toml`. Save the file and the running player changes with it. If there is a mistake in it, mutty names the mistake and keeps the old settings until you fix it.

You can draw your own screens. Each word in `draw` stands for a part of the screen, and repeating a word makes that part larger:

![An editor beside the player: each time the settings are saved, the title, the wave and the queue join the cover on the screen](docs/draw.webp)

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

Every part has settings of its own. Bind a command in `[keys]` to use it across panes, or add a table for one of the destinations listed by `:focus`.

```toml
[pane.title]
text = "4x ^{title}^"              # in the colour of the cover

[pane.records]
columns = "mark:3 title:1fr date:14 time:9"
sleeve = 12

[keys]
i = "toggle queue"

[keys.queue]
z = "move down"
d = ""

[keys.lyrics]
z = "bottom"
```

Here `z` moves the selected song down in the queue. In Lyrics it jumps to the last line. The empty string switches off `d` in the queue alone. Save the file and press `?` in either pane to see the new bindings.

`mutty --settings` prints the built-in settings with an explanation of each, to copy from. The built-in screens, the ones for small windows included, are drawn the same way, so you can change them too.

`mutty --themes` lists the themes. The built-in look follows the cover; the others have fixed colours. Under `[colors]` you can change one colour at a time; set it to `"cover"` and it follows the cover.

## Other terminals

In kitty each character of a cover holds eight pixels. Other terminals, and tmux, get two, with titles in ordinary text:

![The same library with coarser covers, a wave of blocks and a plain title](docs/blocks.webp)

If your terminal or its font can draw the block octants of Unicode 16, set `pictures = "dots"` for the sharp covers and the large titles.

## Contributing

Read [CONVENTIONS.md](CONVENTIONS.md) first. [ARCHITECTURE.md](ARCHITECTURE.md) explains how mutty works.

## Where the sound comes from

The code of the tuning is mutty's own. The ideas in it are other people's:

- The balance that songs are brought towards is that of 12,345 popular recordings, measured by Anders Elowsson and Anders Friberg in [Long-term Average Spectrum in Popular Music and its Relation to the Level of the Percussion](https://www.diva-portal.org/smash/get/diva2:1108529/FULLTEXT02) (AES 142, 2017), after work by Pedro Pestana and others.
- Loudness follows ITU-R BS.1770, the standard of broadcasting and streaming.
- Lifting a hit and breathing its sustain by fast and slow envelopes follows the principle of the Transient Designer by SPL.
- Letting the low end cross from ear to ear with a head-shadow delay goes back to Benjamin Bauer, Jan Meier, and [bs2b](https://bs2b.sourceforge.net/) by Boris Mikhaylov.
- The limiter follows [Geraint Luff's design](https://signalsmith-audio.co.uk/writing/2022/limiter/), the filters Robert Bristow-Johnson's cookbook, and the crossovers Siegfried Linkwitz and Russ Riley.
- Headphone correction supports [AutoEq](https://github.com/jaakkopasanen/AutoEq) (MIT, Jaakko Pasanen) profiles and files, including a Harman-tilted profile derived from the RTINGS Brüel & Kjær 5128 measurement for CMF by Nothing Buds Pro 2.

## Licence

MIT, see [LICENSE](LICENSE). The large letters come from Terminus Font by Dimitar Toshkov Zhekov and are under the [SIL Open Font License](src/ui/letters.LICENSE).

The records in the pictures are by Komiku, Monplaisir and [Loyalty Freak Music](https://loyaltyfreakmusic.com) (three names of one musician), and the [Open Goldberg Variations](https://opengoldbergvariations.org), played by Kimiko Ishizaka. All of them are free for any use under CC0. Several of the covers are prints by Hokusai and paintings by Van Gogh.
