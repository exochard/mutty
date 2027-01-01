//! What mutty can be told to do. Keys and the `:` line share these words, so a
//! key can be bound to anything that can be typed.

use std::str::FromStr;

use crate::text::{clock, parse_clock};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seek {
    By(f64),
    To(f64),
    /// 0 to 1 of the song.
    Share(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Volume {
    By(f64),
    To(f64),
}

/// What of the tuning can be set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Knob {
    Strength,
    Bass,
    Treble,
    Room,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneMove {
    /// Follow the lists, including drawers and lists stacked vertically.
    To(Side),
    /// Move only across a shared direction in the visible layout.
    Across(Side),
    Cycle(Step),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewChoice {
    Named(String),
    /// Counted from 1, in tab order.
    Number(usize),
    Cycle(Step),
}

/// Which songs a command is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Those that are marked, else what the cursor is on.
    Chosen,
    /// The whole record of the song under the cursor.
    Album,
    /// Every song of whose record that is.
    Artist,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Move the cursor by rows; negative is up.
    Rows(i32),
    Pages(i32),
    Album(Step),
    Artist(Step),
    Top,
    Bottom,
    Pane(PaneMove),
    GoTo(crate::focus::Focus),
    View(ViewChoice),
    /// Switch a view or pane on the screen off or on.
    Toggle(String),
    /// Toggle opt-in lyrics (`false`) or force a fresh fetch (`true`).
    Lyrics(bool),
    /// Show the lines so many milliseconds later, or sooner when negative.
    /// `None` takes them back to their own times.
    ShiftLyrics(Option<i32>),
    Play(Scope),
    Add(Scope),
    AddNext(Scope),
    Remove,
    Clear,
    /// Carry the queued song under the cursor along by rows.
    Move(i32),
    Mark(Scope),
    Show(Scope),
    Menu,
    Undo,
    /// Type what the songs are called anew.
    Rename(Scope),
    /// Ask whether to put their files in the trash.
    Trash(Scope),
    /// Check songs against official release track lengths (`true` = all albums).
    Verify(bool),
    Locate,
    /// Open the screen of the song that plays, or close it.
    Song,
    Pause,
    Skip(Step),
    Seek(Seek),
    Volume(Volume),
    Mute,
    Tune,
    Compare,
    Headphones(String),
    /// Percent for the strength, decibels for the others.
    Turn(Knob, f64),
    /// Find out by ear, blind, which tuning sounds better.
    Blind,
    Playlist(String),
    Append(String),
    Unlist,
    PlaylistName(String),
    TrashPlaylist,
    Favorite,
    Collection(crate::listening::Collection),
    Save(String),
    /// Start/toggle wired Android live audio (`false`) or stop it (`true`).
    Phone(bool),
    PhoneFiles,
    Shuffle,
    Repeat,
    Search,
    Prompt,
    Help,
    Back,
    Theme(String),
    Rescan,
    Suspend,
    Quit,
}

impl Command {
    /// What it does, for the page of keys. Commands that only differ in their
    /// direction say the same, so their keys share a line.
    pub fn words(&self) -> String {
        let far = |secs: f64| match secs.abs() {
            s if s >= 60.0 && s % 60.0 == 0.0 => format!("{} min", s / 60.0),
            s => format!("{s} s"),
        };
        let of = |what: &str, scope: &Scope| match scope {
            Scope::Chosen => what.to_string(),
            Scope::Album => format!("{what}: album"),
            Scope::Artist => format!("{what}: artist"),
        };
        match self {
            Command::Play(scope) => of("play", scope),
            Command::Pause => "pause, resume".into(),
            Command::Skip(Step::Next) => "next song".into(),
            Command::Skip(Step::Previous) => "restart, previous song".into(),
            Command::Seek(Seek::By(secs)) => format!("back, forward {}", far(*secs)),
            Command::Seek(Seek::To(0.0)) => "restart".into(),
            Command::Seek(Seek::To(secs)) => format!("go to {}", clock(*secs)),
            Command::Seek(Seek::Share(share)) => format!("go to {:.0}%", share * 100.0),
            Command::Volume(Volume::By(_)) => "volume".into(),
            Command::Volume(Volume::To(level)) => format!("volume {level:.0}%"),
            Command::Mute => "mute".into(),
            Command::Tune => "tune the sound".into(),
            Command::Compare => "compare: raw, tuned".into(),
            Command::Headphones(name) => format!("headphones {name}"),
            Command::Turn(Knob::Strength, to) => format!("tuning strength {to:.0}%"),
            Command::Turn(Knob::Bass, to) => format!("bass {to:+} dB"),
            Command::Turn(Knob::Treble, to) => format!("treble {to:+} dB"),
            Command::Turn(Knob::Room, to) => format!("room {to:.0}%"),
            Command::Blind => "blind test".into(),
            Command::Playlist(name) => format!("playlist {name}"),
            Command::Append(name) => format!("add to playlist {name}"),
            Command::Unlist => "remove from playlist".into(),
            Command::PlaylistName(name) => format!("name playlist {name}"),
            Command::TrashPlaylist => "trash playlist".into(),
            Command::Favorite => "toggle favorite".into(),
            Command::Collection(kind) => kind.label().into(),
            Command::Save(name) => format!("save queue as {name}"),
            Command::Phone(false) => "phone live audio".into(),
            Command::Phone(true) => "stop phone audio".into(),
            Command::PhoneFiles => "browse phone music".into(),
            Command::Shuffle => "shuffle".into(),
            Command::Repeat => "repeat all, one, off".into(),
            Command::Add(scope) => of("add to queue", scope),
            Command::AddNext(scope) => of("play next", scope),
            Command::Remove => "remove".into(),
            Command::Move(_) => "move".into(),
            Command::Clear => "clear".into(),
            Command::Mark(scope) => of("mark", scope),
            Command::Show(scope) => of("show", scope),
            Command::Menu => "menu".into(),
            Command::Undo => "undo".into(),
            Command::Rename(scope) => of("rename", scope),
            Command::Trash(scope) => of("to the trash", scope),
            Command::Verify(false) => "verify album".into(),
            Command::Verify(true) => "verify all albums".into(),
            Command::Search => "search".into(),
            Command::Locate => "playing song".into(),
            Command::Song => "song screen".into(),
            Command::Rescan => "rescan folders".into(),
            Command::Rows(_) => "up, down".into(),
            Command::Album(_) => "previous, next album".into(),
            Command::Artist(_) => "previous, next artist".into(),
            Command::Pages(_) => "half a page".into(),
            Command::Top | Command::Bottom => "first, last".into(),
            Command::Pane(PaneMove::Across(side)) => format!(
                "pane {}",
                match side {
                    Side::Left => "left",
                    Side::Right => "right",
                    Side::Up => "above",
                    Side::Down => "below",
                }
            ),
            Command::Pane(_) => "other list".into(),
            Command::GoTo(to) => format!("go to {}", to.label()),
            Command::View(ViewChoice::Cycle(_)) => "previous, next tab".into(),
            Command::View(_) => "tab".into(),
            Command::Toggle(name) => name.clone(),
            Command::Lyrics(false) => "lyrics".into(),
            Command::Lyrics(true) => "reload lyrics".into(),
            Command::ShiftLyrics(Some(_)) => "lyrics sooner, later".into(),
            Command::ShiftLyrics(None) => "lyrics at their own times".into(),
            Command::Theme(name) => format!("theme {name}"),
            Command::Prompt => "commands".into(),
            Command::Help => "keys".into(),
            Command::Back => "close".into(),
            Command::Suspend => "to the shell".into(),
            Command::Quit => "quit".into(),
        }
    }
}

/// A command as it is typed.
pub struct Spec {
    pub name: &'static str,
    /// Words that can follow the name.
    pub takes: &'static [&'static str],
    /// What it does, with {} for the word that follows.
    pub told: &'static str,
    pub is: Test,
}

/// Whether a command is of some kind.
pub type Test = fn(&Command) -> bool;

const fn spec(name: &'static str, takes: &'static [&'static str], told: &'static str, is: Test) -> Spec {
    Spec { name, takes, told, is }
}

const ALIKE: &[&str] = &["album", "artist"];
const SIDES: &[&str] = &["up", "down"];
const AROUND: &[&str] = &["left", "right", "up", "down"];
const STEPS: &[&str] = &["next", "previous"];

/// Every command, grouped and ordered as the lists of them show it.
pub const COMMANDS: &[(&str, &[Spec])] = &[
    (
        "Playing",
        &[
            spec("play", &[], "play what the cursor is on", |c| {
                matches!(c, Command::Play(Scope::Chosen))
            }),
            spec("play", ALIKE, "play everything of its {}", |c| {
                matches!(c, Command::Play(Scope::Album | Scope::Artist))
            }),
            spec("pause", &[], "pause, or go on", |c| matches!(c, Command::Pause)),
            spec("song", &[], "a screen for the song that plays", |c| {
                matches!(c, Command::Song)
            }),
            spec("lyrics", &[], "synced lyrics, on or off", |c| {
                matches!(c, Command::Lyrics(false))
            }),
            spec("lyrics", &["reload"], "fetch lyrics again, skipping cache", |c| {
                matches!(c, Command::Lyrics(true))
            }),
            spec("lyrics", &["sooner", "later"], "lines a quarter second {}", |c| {
                matches!(c, Command::ShiftLyrics(Some(_)))
            }),
            spec("lyrics", &["reset"], "lines at their own times again", |c| {
                matches!(c, Command::ShiftLyrics(None))
            }),
            spec("phone", &[], "wired Android live audio, on or off", |c| {
                matches!(c, Command::Phone(false))
            }),
            spec("phone", &["stop"], "stop wired phone live audio", |c| {
                matches!(c, Command::Phone(true))
            }),
            spec("phone", &["files"], "browse music on the phone", |c| {
                matches!(c, Command::PhoneFiles)
            }),
            spec("next", &[], "the next song", |c| matches!(c, Command::Skip(Step::Next))),
            spec("previous", &[], "start the song again, then the one before", |c| {
                matches!(c, Command::Skip(Step::Previous))
            }),
            spec(
                "seek",
                &["1:30", "50%", "+5", "-5"],
                "go to a moment, or by seconds",
                |c| matches!(c, Command::Seek(_)),
            ),
            spec("volume", &["60", "+5", "-5"], "how loud, of 100", |c| {
                matches!(c, Command::Volume(_))
            }),
            spec("mute", &[], "silence, or sound again", |c| matches!(c, Command::Mute)),
            spec("tune", &[], "mutty's own sound, on or off", |c| {
                matches!(c, Command::Tune)
            }),
            spec("compare", &[], "the song raw or tuned, equally loud", |c| {
                matches!(c, Command::Compare)
            }),
            spec("headphones", &["cmf-buds-pro-2", "off"], "headphone profile: {}", |c| {
                matches!(c, Command::Headphones(_))
            }),
            spec("blind", &[], "find your tuning by ear", |c| matches!(c, Command::Blind)),
            spec("strength", &["100"], "how much songs are tuned, up to 200", |c| {
                matches!(c, Command::Turn(Knob::Strength, _))
            }),
            spec("bass", &["0"], "decibels of bass on top, -9 to 9", |c| {
                matches!(c, Command::Turn(Knob::Bass, _))
            }),
            spec("treble", &["0"], "decibels of treble on top, -9 to 9", |c| {
                matches!(c, Command::Turn(Knob::Treble, _))
            }),
            spec("room", &["100"], "how much room is around the song, up to 200", |c| {
                matches!(c, Command::Turn(Knob::Room, _))
            }),
            spec("shuffle", &[], "in any order, or as they stand", |c| {
                matches!(c, Command::Shuffle)
            }),
            spec("repeat", &[], "all songs, this one, or none", |c| {
                matches!(c, Command::Repeat)
            }),
        ],
    ),
    (
        "Queue",
        &[
            spec("add", &[], "play it after the songs you added", |c| {
                matches!(c, Command::Add(Scope::Chosen))
            }),
            spec("add next", &[], "play it right after this song", |c| {
                matches!(c, Command::AddNext(Scope::Chosen))
            }),
            spec("add", ALIKE, "add everything of its {}", |c| {
                matches!(c, Command::Add(Scope::Album | Scope::Artist))
            }),
            spec("add next", ALIKE, "everything of its {} after this song", |c| {
                matches!(c, Command::AddNext(Scope::Album | Scope::Artist))
            }),
            spec("mark", &[], "choose several, for the next command", |c| {
                matches!(c, Command::Mark(Scope::Chosen))
            }),
            spec("mark", ALIKE, "mark everything of its {}", |c| {
                matches!(c, Command::Mark(Scope::Album | Scope::Artist))
            }),
            spec("remove", &[], "take it out of the queue", |c| {
                matches!(c, Command::Remove)
            }),
            spec("move", SIDES, "{} in the queue", |c| matches!(c, Command::Move(_))),
            spec("clear", &[], "empty what comes next", |c| matches!(c, Command::Clear)),
            spec("save", &["name"], "save the queue as a new playlist", |c| {
                matches!(c, Command::Save(_))
            }),
            spec("undo", &[], "take back the last change", |c| matches!(c, Command::Undo)),
        ],
    ),
    (
        "Finding",
        &[
            spec("search", &[], "find artists, and songs by any word", |c| {
                matches!(c, Command::Search)
            }),
            spec("favorite", &[], "add to favorites or remove", |c| {
                matches!(c, Command::Favorite)
            }),
            spec("favorites", &[], "favorite songs", |c| {
                matches!(c, Command::Collection(crate::listening::Collection::Favorites))
            }),
            spec("recent", &[], "recently played songs", |c| {
                matches!(c, Command::Collection(crate::listening::Collection::Recent))
            }),
            spec("added", &[], "recently added songs", |c| {
                matches!(c, Command::Collection(crate::listening::Collection::Added))
            }),
            spec("history", &[], "playback history with repeats", |c| {
                matches!(c, Command::Collection(crate::listening::Collection::History))
            }),
            spec("show playing", &[], "go to the song that plays", |c| {
                matches!(c, Command::Locate)
            }),
            spec("show", ALIKE, "go to its {}", |c| matches!(c, Command::Show(_))),
            spec("playlist", &["name"], "open playlist {}", |c| {
                matches!(c, Command::Playlist(_))
            }),
            spec("append", &["name"], "add selection to playlist {}", |c| {
                matches!(c, Command::Append(_))
            }),
            spec("unlist", &[], "remove this playlist entry", |c| {
                matches!(c, Command::Unlist)
            }),
            spec("playlist-name", &["name"], "rename the open playlist", |c| {
                matches!(c, Command::PlaylistName(_))
            }),
            spec("trash-playlist", &[], "move the playlist file to the trash", |c| {
                matches!(c, Command::TrashPlaylist)
            }),
            spec("rescan", &[], "read the music folders again", |c| {
                matches!(c, Command::Rescan)
            }),
        ],
    ),
    (
        "Moving",
        &[
            spec("up", &[], "a row up", |c| matches!(c, Command::Rows(-1))),
            spec("down", &[], "a row down", |c| matches!(c, Command::Rows(1))),
            spec("page", SIDES, "half a page {}", |c| matches!(c, Command::Pages(_))),
            spec("album", STEPS, "jump to the {} album", |c| {
                matches!(c, Command::Album(_))
            }),
            spec("artist", STEPS, "jump to the {} artist", |c| {
                matches!(c, Command::Artist(_))
            }),
            spec("top", &[], "the first row", |c| matches!(c, Command::Top)),
            spec("bottom", &[], "the last row", |c| matches!(c, Command::Bottom)),
            spec("focus", &["library"], "go to {}", |c| matches!(c, Command::GoTo(_))),
            spec("pane", AROUND, "move focus {}", |c| {
                matches!(c, Command::Pane(PaneMove::Across(_)))
            }),
            spec("list", AROUND, "go {} to another pane", |c| {
                matches!(c, Command::Pane(PaneMove::To(_)))
            }),
            spec("list", STEPS, "go to the {} list", |c| {
                matches!(c, Command::Pane(PaneMove::Cycle(_)))
            }),
            spec("view", STEPS, "the screen {}", |c| matches!(c, Command::View(_))),
        ],
    ),
    (
        "Files",
        &[
            spec("rename", &[], "edit its title, artist, album, number, date", |c| {
                matches!(c, Command::Rename(Scope::Chosen))
            }),
            spec("rename", ALIKE, "edit its {} in all its songs", |c| {
                matches!(c, Command::Rename(Scope::Album | Scope::Artist))
            }),
            spec("trash", &[], "put its file in the trash; undo brings it back", |c| {
                matches!(c, Command::Trash(Scope::Chosen))
            }),
            spec("trash", ALIKE, "put every file of its {} in the trash", |c| {
                matches!(c, Command::Trash(Scope::Album | Scope::Artist))
            }),
            spec("verify", &[], "check this album against official tracks", |c| {
                matches!(c, Command::Verify(false))
            }),
            spec(
                "verify",
                &["all"],
                "check every album here against official tracks",
                |c| matches!(c, Command::Verify(true)),
            ),
        ],
    ),
    (
        "mutty",
        &[
            spec("menu", &[], "all that can be done with it", |c| {
                matches!(c, Command::Menu)
            }),
            spec("commands", &[], "this list", |c| matches!(c, Command::Prompt)),
            spec("keys", &[], "every key", |c| matches!(c, Command::Help)),
            spec("toggle", &["index"], "show or hide the {}", |c| {
                matches!(c, Command::Toggle(_))
            }),
            spec("theme", &["cover"], "colours: {}", |c| matches!(c, Command::Theme(_))),
            spec("close", &[], "close it, or let go of what is marked", |c| {
                matches!(c, Command::Back)
            }),
            spec("suspend", &[], "back to the shell until fg", |c| {
                matches!(c, Command::Suspend)
            }),
            spec("quit", &[], "stop and leave", |c| matches!(c, Command::Quit)),
        ],
    ),
];

pub fn specs() -> impl Iterator<Item = &'static Spec> {
    COMMANDS.iter().flat_map(|(_, specs)| *specs)
}

impl Spec {
    pub fn example(&self) -> Option<Command> {
        self.lines(self.takes).next()?.parse().ok()
    }

    /// It takes any number or free-form value, and the words listed are examples.
    pub fn takes_any(&self) -> bool {
        matches!(
            self.name,
            "seek" | "volume" | "headphones" | "strength" | "bass" | "treble" | "room" | "save" | "playlist-name"
        )
    }

    /// The command with each word it takes, as it would be typed.
    pub fn lines<'a>(&'a self, takes: &'a [impl AsRef<str>]) -> impl Iterator<Item = String> + 'a {
        let bare = takes.is_empty().then(|| self.name.to_string());
        bare.into_iter()
            .chain(takes.iter().map(|t| format!("{} {}", self.name, t.as_ref())))
    }
}

fn scope(words: &[&str]) -> Option<Scope> {
    match words {
        [] => Some(Scope::Chosen),
        ["album"] => Some(Scope::Album),
        ["artist"] => Some(Scope::Artist),
        _ => None,
    }
}

fn step(word: &str) -> Option<Step> {
    match word {
        "next" => Some(Step::Next),
        "previous" => Some(Step::Previous),
        _ => None,
    }
}

fn side(word: &str) -> Option<Side> {
    match word {
        "left" => Some(Side::Left),
        "right" => Some(Side::Right),
        "up" => Some(Side::Up),
        "down" => Some(Side::Down),
        _ => None,
    }
}

fn up_or_down(word: &str) -> Option<i32> {
    match word {
        "up" => Some(-1),
        "down" => Some(1),
        _ => None,
    }
}

/// A signed number is a change, a bare one a target.
fn signed(word: &str) -> Option<(bool, f64)> {
    let change = word.starts_with(['+', '-']);
    let sign = if word.starts_with('-') { -1.0 } else { 1.0 };
    let secs = parse_clock(word.trim_start_matches(['+', '-']))?;
    Some((change, sign * secs))
}

fn seek(word: &str) -> Option<Seek> {
    if let Some(share) = word.strip_suffix('%') {
        let share: f64 = share.parse().ok().filter(|p| (0.0..=100.0).contains(p))?;
        return Some(Seek::Share(share / 100.0));
    }
    let (change, secs) = signed(word)?;
    Some(if change { Seek::By(secs) } else { Seek::To(secs) })
}

/// A sign belongs to the number here: -2 is two decibels less than the song has.
fn turn(knob: Knob, word: &str) -> Option<Command> {
    let to: f64 = word.trim_end_matches('%').parse().ok()?;
    let reach = match knob {
        Knob::Strength | Knob::Room => 0.0..=200.0,
        Knob::Bass | Knob::Treble => -9.0..=9.0,
    };
    reach.contains(&to).then_some(Command::Turn(knob, to))
}

fn volume(word: &str) -> Option<Volume> {
    let (change, level) = signed(word.strip_suffix('%').unwrap_or(word))?;
    Some(if change { Volume::By(level) } else { Volume::To(level) })
}

impl FromStr for Command {
    type Err = String;

    fn from_str(line: &str) -> Result<Self, String> {
        use crate::listening::Collection;
        let words: Vec<&str> = line.split_whitespace().collect();
        let parsed = match words[..] {
            ["play", ref of @ ..] => scope(of).map(Command::Play),
            ["focus", name] => crate::focus::Focus::named(name).map(Command::GoTo),
            ["pause"] => Some(Command::Pause),
            ["next"] => Some(Command::Skip(Step::Next)),
            ["previous"] => Some(Command::Skip(Step::Previous)),
            ["seek", to] => seek(to).map(Command::Seek),
            ["volume" | "vol", to] => volume(to).map(Command::Volume),
            ["mute"] => Some(Command::Mute),
            ["tune" | "eq"] => Some(Command::Tune),
            ["compare" | "ab"] => Some(Command::Compare),
            ["headphones" | "hp", ref rest @ ..] if !rest.is_empty() => Some(Command::Headphones(rest.join(" "))),
            ["blind"] => Some(Command::Blind),
            ["strength", to] => turn(Knob::Strength, to),
            ["bass", to] => turn(Knob::Bass, to),
            ["treble", to] => turn(Knob::Treble, to),
            ["room", to] => turn(Knob::Room, to),
            ["playlist" | "pl", ref rest @ ..] if !rest.is_empty() => Some(Command::Playlist(rest.join(" "))),
            ["append", ref rest @ ..] => Some(Command::Append(rest.join(" "))),
            ["unlist"] => Some(Command::Unlist),
            ["playlist-name", ref rest @ ..] => Some(Command::PlaylistName(rest.join(" "))),
            ["trash-playlist"] => Some(Command::TrashPlaylist),
            ["save", ref rest @ ..] if !rest.is_empty() => Some(Command::Save(rest.join(" "))),
            ["phone"] => Some(Command::Phone(false)),
            ["phone", "stop"] => Some(Command::Phone(true)),
            ["phone", "files"] => Some(Command::PhoneFiles),
            ["shuffle"] => Some(Command::Shuffle),
            ["repeat"] => Some(Command::Repeat),
            ["add", "next", ref of @ ..] => scope(of).map(Command::AddNext),
            ["add", ref of @ ..] => scope(of).map(Command::Add),
            ["mark", ref of @ ..] => scope(of).map(Command::Mark),
            ["show", "playing"] => Some(Command::Locate),
            ["show", of] => scope(&[of]).map(Command::Show),
            ["menu"] => Some(Command::Menu),
            ["undo"] => Some(Command::Undo),
            ["remove"] => Some(Command::Remove),
            ["rename", ref of @ ..] => scope(of).map(Command::Rename),
            ["trash", ref of @ ..] => scope(of).map(Command::Trash),
            ["verify" | "ver"] => Some(Command::Verify(false)),
            ["verify" | "ver", "all"] => Some(Command::Verify(true)),
            ["clear"] => Some(Command::Clear),
            ["move", to] => up_or_down(to).map(Command::Move),
            ["search"] => Some(Command::Search),
            ["favorite"] => Some(Command::Favorite),
            ["favorites"] => Some(Command::Collection(Collection::Favorites)),
            ["recent"] => Some(Command::Collection(Collection::Recent)),
            ["added"] => Some(Command::Collection(Collection::Added)),
            ["history"] => Some(Command::Collection(Collection::History)),
            ["song"] => Some(Command::Song),
            ["up"] => Some(Command::Rows(-1)),
            ["down"] => Some(Command::Rows(1)),
            ["page", to] => up_or_down(to).map(Command::Pages),
            ["album", to] => step(to).map(Command::Album),
            ["artist", to] => step(to).map(Command::Artist),
            ["top"] => Some(Command::Top),
            ["bottom"] => Some(Command::Bottom),
            ["pane", to] => side(to).map(|side| Command::Pane(PaneMove::Across(side))),
            ["list", to] => step(to)
                .map(PaneMove::Cycle)
                .or(side(to).map(PaneMove::To))
                .map(Command::Pane),
            ["view", to] => Some(Command::View(match (step(to), to.parse()) {
                (Some(step), _) => ViewChoice::Cycle(step),
                (None, Ok(number)) => ViewChoice::Number(number),
                (None, Err(_)) => ViewChoice::Named(to.to_string()),
            })),
            ["toggle", name] => Some(Command::Toggle(name.to_string())),
            ["lyrics" | "lyric" | "ly"] => Some(Command::Lyrics(false)),
            ["lyrics" | "lyric" | "ly", "reload"] => Some(Command::Lyrics(true)),
            ["lyrics" | "lyric" | "ly", "sooner"] => Some(Command::ShiftLyrics(Some(-250))),
            ["lyrics" | "lyric" | "ly", "later"] => Some(Command::ShiftLyrics(Some(250))),
            ["lyrics" | "lyric" | "ly", "reset"] => Some(Command::ShiftLyrics(None)),
            ["theme", name] => Some(Command::Theme(name.to_string())),
            ["rescan"] => Some(Command::Rescan),
            ["commands"] => Some(Command::Prompt),
            ["keys"] => Some(Command::Help),
            ["close"] => Some(Command::Back),
            ["suspend"] => Some(Command::Suspend),
            ["quit" | "q"] => Some(Command::Quit),
            _ => None,
        };
        parsed.ok_or_else(|| {
            let first = words.first().copied().unwrap_or_default();
            match specs().find(|s| s.name.split(' ').next() == Some(first)) {
                Some(known) => format!("{line}: try {}", known.lines(known.takes).next().unwrap_or_default()),
                None => format!("{line}: no such command"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_has_a_valid_example_for_pane_help() {
        for spec in specs() {
            let example = spec.example().unwrap_or_else(|| panic!("no example for {}", spec.name));
            assert!((spec.is)(&example), "{example:?} is outside {}", spec.name);
        }
        for target in crate::focus::Focus::ALL {
            let line = format!("focus {}", target.label().to_lowercase());
            assert_eq!(line.parse(), Ok(Command::GoTo(target)));
        }
    }

    #[test]
    fn every_listed_command_can_be_typed_and_is_listed_once() {
        for line in specs().flat_map(|s| s.lines(s.takes)) {
            let command: Command = line.parse().unwrap();
            assert_eq!(specs().filter(|s| (s.is)(&command)).count(), 1, "{line}");
        }
    }

    #[test]
    fn signs_tell_a_change_from_a_target() {
        for (line, want) in [
            ("seek -5", Command::Seek(Seek::By(-5.0))),
            ("seek +1:30", Command::Seek(Seek::By(90.0))),
            ("seek 1:30", Command::Seek(Seek::To(90.0))),
            ("seek 50%", Command::Seek(Seek::Share(0.5))),
            ("volume 60", Command::Volume(Volume::To(60.0))),
            ("volume -5", Command::Volume(Volume::By(-5.0))),
        ] {
            assert_eq!(line.parse(), Ok(want), "{line}");
        }
    }

    #[test]
    fn a_wrong_command_says_what_would_work() {
        assert_eq!("seek fast".parse::<Command>(), Err("seek fast: try seek 1:30".into()));
        assert_eq!("dance".parse::<Command>(), Err("dance: no such command".into()));
        assert_eq!("seek 120%".parse::<Command>(), Err("seek 120%: try seek 1:30".into()));
    }

    #[test]
    fn aliases_and_multi_word_commands_parse() {
        assert_eq!("vol +5".parse(), Ok(Command::Volume(Volume::By(5.0))));
        assert_eq!("eq".parse(), Ok(Command::Tune));
        assert_eq!("ab".parse(), Ok(Command::Compare));
        assert_eq!("ver all".parse(), Ok(Command::Verify(true)));
        assert_eq!("ly reload".parse(), Ok(Command::Lyrics(true)));
        assert_eq!(
            "pl 90'S UNDERGROUND HIP-HOP".parse(),
            Ok(Command::Playlist("90'S UNDERGROUND HIP-HOP".into()))
        );
        assert_eq!("hp off".parse(), Ok(Command::Headphones("off".into())));
        assert_eq!("bass -2".parse(), Ok(Command::Turn(Knob::Bass, -2.0)));
        assert_eq!("room 60".parse(), Ok(Command::Turn(Knob::Room, 60.0)));
        assert!("room 201".parse::<Command>().is_err());
        assert_eq!("strength 140%".parse(), Ok(Command::Turn(Knob::Strength, 140.0)));
        assert!("treble nan".parse::<Command>().is_err() && "bass 10".parse::<Command>().is_err());
    }
}
