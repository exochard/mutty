# mutty

mutty is a music player for the terminal. It has one screen in the colours of the song that plays: its cover, its title in large letters and the wave of the whole song. The next song brings its own. Below are your records, each with its sleeve and its songs. A line under each name shows every song as long as it is. Beside them stands what comes next, and an index of every artist and record. All of it is made of characters, the covers and the large letters too.

```sh
mutty                 # your Music folder, or this folder when it holds songs
mutty ~/Downloads/live
mutty song.flac other.mp3
```

It plays what mpv plays, without a gap between songs. mutty is developed on Linux for kitty, where covers have eight dots to a cell. In other terminals and in tmux they have two. `pictures = "dots"` turns the fine ones on wherever the terminal or its font has the block characters of Unicode 16.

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
| `f` | its own screen: the cover as large as it goes, the wave and what there is to tell of the file |
| `a` `A` | add to the queue, or play next |
| `x` | everything you can do with a song, its record and its artist, side by side |
| `v` `V` | mark a song, or a whole record |
| `u` | undo the last change, to the queue or to your files |
| `e` | give a song another title, artist, album, number, date or genre |
| `D` | put its file in the trash |
| `s` `r` | shuffle, repeat |
| `b` | put the index away, or back |
| `N` | the notes of the song as they come |
| `:` | every command, with what it does and its key |
| `?` | every key |

The list behind `:` gets shorter as you type. `Enter` runs the row under the cursor, the arrows move it, and words like `silence` find the command too. What takes a word waits for it: `:seek 1:30`, `:theme nord`. The same words are what you bind keys to.

Songs you add come right after the one that plays, before the rest of the list, and carry `+1`, `+2` in the queue and in their record. They stay when you start another record.

`e` and `D` are about whatever the cursor is on: a song, a whole record in the index, or all that you have marked. `:rename artist` gives an artist another name on all their records in the open place. mutty changes the tags inside Opus, Vorbis, FLAC and MP3 files; the names of the files stay. Only what you edit is written. Covers, other tags and the sound keep every byte they had, and the new file takes the place of the old one only after it has been read again. The trash is that of your desktop, on the disk that the song is on.

The mouse works too: a click chooses a song or a record, a double click plays it, the right button opens the menu, a click on the wave goes to that moment, and one on the cover opens the screen of the song.

Close mutty in the middle of a song, and the next time it opens with that song, paused at the same second, with the queue and the cursor where they were. `resume = false` in the settings starts it empty instead.

Media keys work, and the desktop's panel shows the song and its cover, on every desktop that knows MPRIS. `playerctl` reaches it as `mutty`. `desktop = false` switches that off.

## Make it yours

Settings live in `~/.config/mutty/config.toml`. `mutty --settings` prints the built-in ones with their explanations; copy the parts you want to change. The running player follows when you save. A mistake is named, and the old settings stay until it is fixed.

You draw the screens yourself. Each word is a pane or another view, and repeating a word makes it larger:

```toml
theme = "gruvbox"
views = ["mine"]

[view.mine]
lines = true
columns = "46 1fr"
rows = "9 1 5 1fr"
draw = """
cover title
cover title-by
cover wave
queue records
"""

[pane.title]
text = "8x *{title}* | 8x ~{elapsed}~"

[pane.records]
columns = "no:3 mark:3 title:2fr genre:14 date:11 time:9"
sleeve = 12

[keys]
i = "toggle queue"
```

A name with a dash is a form of a pane with settings of its own: `[pane.title-by]` has the line below the title. `toggle` works for every pane and view, and what is left takes over the room. It switches all forms of a name: `records` also switches `records-small`. A view can name another that takes over in a small window, as the built-in ones do twice. The view called `song` is the screen of the song that plays, and yours to draw like the others.

`mutty --themes` lists the palettes that ship with it, and `[colors]` changes single colours. Where a colour says `"cover"`, it comes from the cover of the song that plays. That is the built-in look; the other palettes keep to their own.

Dates are those of the release. Files saved from YouTube carry the day of the upload instead; mutty then takes the release from their notes, or shows none.

## Licence

MIT, see [LICENSE](LICENSE). The large letters come from Terminus Font by Dimitar Toshkov Zhekov and stay under the [SIL Open Font License](src/ui/letters.LICENSE).

[CONVENTIONS.md](CONVENTIONS.md) is for contributing, and [ARCHITECTURE.md](ARCHITECTURE.md) tells how it works.
