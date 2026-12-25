# mutty

mutty is a music player for the terminal. It has one screen in the colours of the record that plays: its sleeve, its title in large letters and the wave of the whole song. Below are your records, each with its sleeve and its songs. A line under each name shows every song as long as it is. Beside them stands what comes next, and an index of every artist and record.

```sh
mutty                 # your Music folder, or this folder when it holds songs
mutty ~/Downloads/live
mutty song.flac other.mp3
```

It plays what mpv plays, without a gap between songs. mutty is developed on Linux for kitty, which can lay pictures under the text and write large letters. In other terminals, in tmux and over SSH covers are painted with coloured cells.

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
| `Enter` | play from here: a song, a record, a place |
| `Space` `n` `p` | pause, next, previous |
| `←` `→` | seek 5 seconds, or 60 with `Shift` |
| `j` `k` `h` `l` | move in a list, and between index, records and queue |
| `/` | search as you type; `Enter` goes to the song |
| `o` | back to the song that plays |
| `a` `A` | add to the queue, or play next |
| `x` | everything you can do with a song, its record and its artist |
| `v` `V` | mark a song, or a whole record |
| `u` | undo the last change to the queue |
| `s` `r` | shuffle, repeat |
| `b` | put the index away, or back |
| `N` | the notes of the song as they come, in terminals with pictures |
| `?` | every key and command |

`:` takes the same commands by name, such as `:seek 1:30` or `:theme nord`. Songs you add come right after the one that plays, before the rest of the list, and carry `+1`, `+2` in the queue and in their record. They stay when you start another record.

The mouse works too: a click chooses a song or a record, a double click plays it, the right button opens the menu, and a click on the wave goes to that moment.

Close mutty in the middle of a song, and the next time it opens with that song, paused at the same second, with the queue and the cursor where they were. `resume = false` in the settings starts it empty instead.

Media keys work, and the desktop's panel shows the song and its cover, on every desktop that knows MPRIS. `playerctl` reaches it as `mutty`. `desktop = false` switches that off.

## Make it yours

Settings live in `~/.config/mutty/config.toml`. `mutty --settings` prints the built-in ones with their explanations; copy the parts you want to change. The running player follows when you save. A mistake is named, and the old settings stay until it is fixed.

You draw the screens yourself. Each word is a pane or another view, and repeating a word makes it larger:

```toml
theme = "gruvbox"
views = ["mine"]

[view.mine]
columns = "2 40 3 1fr 2"
rows = "1 7 6 5 1 1fr 1"
draw = """
. .     . .        .
. cover . title    .
. cover . title-by .
. cover . wave     .
. .     . .        .
. queue . records  .
. line  line line  .
"""

[pane.records]
columns = "no:3 title:2fr genre:12 date:11 time:7"
sleeve = 12

[keys]
i = "toggle queue"
```

A name with a dash is a form of a pane with settings of its own: `[pane.title-by]` has the lines below the title. `toggle` works for every pane and view, and what is left takes over the room. It switches all forms of a name: `records` also switches `records-small`. A view can name another that takes over in a small window, as the built-in one does twice.

`mutty --themes` lists the palettes that ship with it, and `[colors]` changes single colours. Where a colour says `"cover"`, it comes from the covers. That is the built-in look; the other palettes keep to their own.

Dates are those of the release. Files saved from YouTube carry the day of the upload instead; mutty then takes the release from their notes, or shows none.

## Licence

MIT. See [LICENSE](LICENSE), [CONVENTIONS.md](CONVENTIONS.md) for contributing and [ARCHITECTURE.md](ARCHITECTURE.md) for how it works.
