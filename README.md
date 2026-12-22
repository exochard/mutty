# mutty

mutty is a music player for the terminal. It lists your songs with what their files say about them, and draws the sound itself: the wave of the whole song, how loud it is right now, a picture of its notes from bass to treble, and every album as songs side by side, as wide as they are long. Click anywhere on the wave to go there.

```sh
mutty                 # your Music folder, or this folder when it holds songs
mutty ~/Downloads/live
mutty song.flac other.mp3
```

It plays what mpv plays, without a gap between songs. The title is written in twice the size where the terminal can do that, as kitty can. mutty is developed on Linux and tested in kitty.

## Install

You need Rust 1.90 or later and libmpv from mpv 0.35 or later. On Arch, libmpv is in the `mpv` package; on Debian it is `libmpv-dev`.

```sh
make install          # to ~/.local/bin
mutty --check
```

`--check` tests your terminal, libmpv and your settings without playing anything.

## Keys

| Key | |
| --- | --- |
| `Enter` | play what the cursor is on: a song, an album, an artist |
| `Space` `n` `p` | pause, next, previous |
| `←` `→` | seek 5 seconds, or 60 with `Shift` |
| `j` `k` `h` `l` | move in a list and between lists |
| `/` | search as you type |
| `a` `A` | add to the queue, or right after this song |
| `s` `r` | shuffle, repeat |
| `1` `2` `3` | the library, the notes of the song with the queue, the listed albums on lanes of time |
| `b` | put the sidebar away, or back |
| `?` | every key and command |

`:` takes the same commands by name, such as `:seek 1:30` or `:theme nord`. The mouse works too: click a row, the waveform or a tab.

## Make it yours

Settings live in `~/.config/mutty/config.toml`. `mutty --settings` prints the built-in ones with their explanations; copy the parts you want to change. The running player follows when you save. A mistake is named, and the old settings stay until it is fixed.

You draw the screens yourself. Each word is a pane or another view, and repeating a word makes it larger:

```toml
theme = "gruvbox"
views = ["mine", "notes"]

[view.mine]
columns = "40 1fr"
rows = "18 1fr 1"
gap = 2
gap_rows = 1
draw = """
queue deck
cover songs
line  line
"""

[pane.songs]
columns = "no:3 title:2fr artist:1fr genre:12 date:11 time:7"

[keys]
i = "toggle queue"
```

`toggle` works for every pane and view, and what is left takes over the room. A name stands for all forms of a view: `sidebar` also switches `sidebar-top`. `mutty --themes` lists the palettes that ship with it, and `[colors]` changes single colours. With `theme = "cover"` the accent comes from the cover of the song.

Dates are those of the release. Files saved from YouTube carry the day of the upload instead; mutty then takes the release from their notes, or shows none.

The built-in views leave the cover out; put `cover` in one of yours to see it. It shows in terminals with pictures, such as kitty, Ghostty, WezTerm or foot. Others get a coarse version made of blocks.

## Licence

MIT. See [LICENSE](LICENSE), [CONVENTIONS.md](CONVENTIONS.md) for contributing and [ARCHITECTURE.md](ARCHITECTURE.md) for how it works.
