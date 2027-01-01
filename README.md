<h1 align="center">mutty</h1>

<p align="center">A music player for the Linux terminal that takes its colours from the cover of the current song.</p>

<p align="center"><a href="#install">Install</a> · <a href="#keys">Keys</a> · <a href="docs/guide.md">Guide</a></p>

![The screen changes colour with each record, while synced sample lyrics follow the song.](docs/mutty.webp)

- Covers, large titles and waveforms, all drawn with characters
- Local files, playlists, favorites, history and synced lyrics
- An Android phone over USB: play its songs, or hear its apps on your desktop
- Optional sound tuning, with a key to compare against the original
- Your own screens, keys and colours, reloaded as you save

## Install

You need Rust 1.90 or later and libmpv (mpv 0.35 or later). The package is `mpv` on Arch, `libmpv-dev` on Debian and Ubuntu, and `mpv-devel` on Fedora and openSUSE. Debian 12 and Ubuntu 24.04 are new enough; Ubuntu 22.04 is not.

```sh
git clone https://github.com/exochard/mutty
cd mutty
make install      # to ~/.local/bin
mutty --check     # tests your terminal, libmpv and settings
```

Then run `mutty`, or give it a folder, songs or an M3U playlist.

## Keys

| Key | What it does |
| --- | --- |
| `Enter` | play |
| `Space` `n` `p` | pause, next, previous |
| `j` `k` | down, up |
| `h` `l` | back and forward in the song, like `←` `→` |
| `Alt` with `h` `j` `k` `l` | go to another pane |
| `/` | search |
| `a` `A` | add to the queue, play next |
| `f` | give the song the whole screen |
| `S` `c` | tune the sound, compare |
| `:` | find a command |
| `?` | every key that works here |
| `q` | quit |

## Screens

Press `f` for the song alone.

![A large cover beside the song details, sample lyrics and queue, with the wave across the bottom.](docs/song.webp)

Press `x` for a menu about the song, its record and its artist.

![The menu, with actions for the song, the record and the artist in three columns.](docs/menu.webp)

Lay out a screen of your own in [the settings file](docs/guide.md#settings).

![An editor beside the player: each save adds a part to the screen.](docs/draw.webp)

The pictures are from kitty. [Other terminals](docs/guide.md#other-terminals) show coarser covers and plain titles.

## Contributing

Read [CONVENTIONS.md](CONVENTIONS.md) first. [ARCHITECTURE.md](ARCHITECTURE.md) maps the code.

## Licence

[MIT](LICENSE). The large letters come from Terminus Font by Dimitar Toshkov Zhekov, under the [SIL Open Font License](src/ui/letters.LICENSE).

The records pictured are CC0, by Komiku, Monplaisir, [Loyalty Freak Music](https://loyaltyfreakmusic.com) and the [Open Goldberg Variations](https://opengoldbergvariations.org) played by Kimiko Ishizaka.
