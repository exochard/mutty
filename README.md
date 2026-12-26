# mutty

mutty is a music player for the Linux terminal. The whole screen takes its colours from the cover of the current song: play another record, and the background, lines, text and wave change with it. Even the covers and the large titles are drawn with characters.

![mutty in a terminal: a library of records, then four of them played in turn, each giving the whole screen its colour](docs/mutty.webp)

Records are listed on the left, with the songs of the one you choose beside them. The broken line above the songs has a piece for each, longer for a longer song. The wave under the title is drawn from the sound of the whole song.

Press `f` to give the current song the whole screen:

![One song on the whole screen: a painting by Van Gogh as its cover, the title, details of the file, the songs that come next and the wave across the full width](docs/song.webp)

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
```

It plays MP3, Opus, Vorbis, FLAC, AAC, WAV and a few more, without a gap between songs, and uses about 1% of one processor core while playing.

| Key | What it does |
| --- | --- |
| `Enter` | play the song, record or folder under the cursor |
| `Space`&nbsp;`n`&nbsp;`p` | pause, next, previous |
| `←`&nbsp;`→` | seek 5 seconds, or 60 with `Shift` |
| `j`&nbsp;`k`&nbsp;`h`&nbsp;`l` | move up and down, and from list to list |
| `/` | search as you type; `Enter` goes to the song |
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
| `:` | every command |
| `?` | every key |
| `q` | quit |

`x` opens the menu, here in a smaller window:

![The menu, in three columns: what can be done with the song, with its record and with its artist](docs/menu.webp)

`:` lists the commands and narrows the list as you type. Other words for a command work too: `silence` finds `mute`. Some commands take a value, as in `:seek 1:30` or `:theme nord`. You can bind any of them to a key.

![The commands that begin with "re", each with what it does, and its key where it has one](docs/commands.webp)

**The queue.** Songs you add play after the current one, in the order you added them and before the rest of the list; `A` puts one first. They are marked `+1`, `+2`, and stay queued when you start another record.

**Your files.** `e` and `D` act on the song or record under the cursor, or on everything you have marked. `:rename artist` renames an artist on all their records in the open folder. mutty writes the tags of Opus, Vorbis, FLAC and MP3 files and leaves the file names alone. Only the fields you edit change; covers, other tags and the sound stay byte for byte. It reads the new file back before it replaces the old one. `D` moves files to your desktop's trash, and `u` brings them back.

**The sound.** mutty leaves it alone until you press `S`. Then it hears each song once in the background, compares it with what recordings usually measure, and gives back what the song is short of: bass or treble, the edge of the drums, quiet detail, width. Every song comes out about as loud as the others. `c` switches to the song as it is, at the same loudness, so your ears can judge. It cannot bring back what MP3 or Opus left out, and plays surround sound in stereo. `[tuning]` in the settings has its strength and a bass and treble of your own.

**The mouse.** Click to choose, double-click to play, right-click for the menu. Click the wave to seek, or the cover to give the song the whole screen.

**Where you left off.** mutty opens as you closed it: the same song, paused at the same second, with your queue and cursor in place. `resume = false` starts it empty.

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

Every part has settings of its own, and `[keys]` binds commands:

```toml
[pane.title]
text = "4x ^{title}^"              # in the colour of the cover

[pane.records]
columns = "mark:3 title:1fr date:14 time:9"
sleeve = 12

[keys]
i = "toggle queue"
```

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
- Lifting a hit by the difference of a fast and a slow envelope is the principle of the Transient Designer by SPL.
- The overtones of the bass come from research on virtual bass by [Adam Hill and Malcolm Hawksford](https://adamjhill.com/AJHILL/wp-content/uploads/2017/05/Hill-Hawksford-CEEC-2010.pdf) and [Eloi Moliner and others](https://dafx2020.mdw.ac.at/proceedings/papers/DAFx2020_paper_40.pdf).
- Letting the low end cross from ear to ear goes back to Benjamin Bauer, and to [bs2b](https://bs2b.sourceforge.net/) by Boris Mikhaylov.
- The limiter follows [Geraint Luff's design](https://signalsmith-audio.co.uk/writing/2022/limiter/), the filters Robert Bristow-Johnson's cookbook, and the crossovers Siegfried Linkwitz and Russ Riley.

## Licence

MIT, see [LICENSE](LICENSE). The large letters come from Terminus Font by Dimitar Toshkov Zhekov and are under the [SIL Open Font License](src/ui/letters.LICENSE).

The records in the pictures are by Komiku, Monplaisir and [Loyalty Freak Music](https://loyaltyfreakmusic.com) (three names of one musician), and the [Open Goldberg Variations](https://opengoldbergvariations.org), played by Kimiko Ishizaka. All of them are free for any use under CC0. Several of the covers are prints by Hokusai and paintings by Van Gogh.
