# mutty

mutty is a music player for the terminal. It lists your songs by artist and album, shows the cover, and draws the waveform of the song so you can click your way through it.

```sh
mutty                 # your Music folder, or this folder when it holds songs
mutty ~/Downloads/live
mutty song.flac other.mp3
```

It plays what mpv plays, without a gap between songs. Covers need a terminal that shows pictures, such as kitty, Ghostty, WezTerm or foot; others get a coarse version made of blocks. mutty is developed on Linux and tested in kitty.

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
| `1` `2` | library, playing |
| `?` | every key and command |

`:` takes the same commands by name, such as `:seek 1:30` or `:theme nord`. The mouse works too: click a row, the waveform or a tab.

## Make it yours

Settings live in `~/.config/mutty/config.toml`. `mutty --settings` prints the built-in ones with their explanations; copy the parts you want to change. The running player follows when you save. A mistake is named, and the old settings stay until it is fixed.

You draw the screens yourself. Each word is a pane, repeating a word makes it larger, and a `square` row is as tall as its picture is wide:

```toml
theme = "gruvbox"
frame = "rounded"
views = ["mine", "playing"]

[view.mine]
columns = "30% 1fr"
rows = "2 1fr square 1"
gap = 1
draw = """
tabs    title
artists songs
cover   songs
line    line
"""

[keys]
z = "seek -30"
```

By default the accent colour comes from the cover of the song. `mutty --themes` lists the palettes that ship with it, and `[colors]` changes single colours.

## Licence

MIT. See [LICENSE](LICENSE), [CONVENTIONS.md](CONVENTIONS.md) for contributing and [ARCHITECTURE.md](ARCHITECTURE.md) for how it works.
