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
    To(Side),
    Cycle(Step),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewChoice {
    Named(String),
    /// Counted from 1, in tab order.
    Number(usize),
    Cycle(Step),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Move the cursor by rows; negative is up.
    Rows(i32),
    Pages(i32),
    Top,
    Bottom,
    Pane(PaneMove),
    View(ViewChoice),
    Play,
    Add,
    AddNext,
    Remove,
    Clear,
    /// Carry the queued song under the cursor along by rows.
    Move(i32),
    Locate,
    Pause,
    Skip(Step),
    Seek(Seek),
    Volume(Volume),
    Mute,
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
        match self {
            Command::Play => "play what the cursor is on".into(),
            Command::Pause => "pause, or go on".into(),
            Command::Skip(Step::Next) => "next song".into(),
            Command::Skip(Step::Previous) => "back to the start, or the song before".into(),
            Command::Seek(Seek::By(secs)) => format!("back or forward {}", far(*secs)),
            Command::Seek(Seek::To(0.0)) => "start of the song".into(),
            Command::Seek(Seek::To(secs)) => format!("go to {}", clock(*secs)),
            Command::Seek(Seek::Share(share)) => format!("go to {:.0}%", share * 100.0),
            Command::Volume(Volume::By(_)) => "louder or softer".into(),
            Command::Volume(Volume::To(level)) => format!("volume {level:.0}%"),
            Command::Mute => "sound off or on".into(),
            Command::Shuffle => "shuffle what is to come".into(),
            Command::Repeat => "repeat all, one or nothing".into(),
            Command::Add => "add to the end of the queue".into(),
            Command::AddNext => "add right after this song".into(),
            Command::Remove => "remove from the queue".into(),
            Command::Move(_) => "move the song in the queue".into(),
            Command::Clear => "empty the queue".into(),
            Command::Search => "search titles, artists and albums".into(),
            Command::Locate => "go to the song that plays".into(),
            Command::Rescan => "read the music folders again".into(),
            Command::Rows(_) => "up or down".into(),
            Command::Pages(_) => "half a page".into(),
            Command::Top | Command::Bottom => "first or last".into(),
            Command::Pane(_) => "to another list".into(),
            Command::View(ViewChoice::Cycle(_)) => "previous or next tab".into(),
            Command::View(_) => "open a tab".into(),
            Command::Theme(name) => format!("theme {name}"),
            Command::Prompt => "type a command".into(),
            Command::Help => "this page".into(),
            Command::Back => "close, or end the search".into(),
            Command::Suspend => "to the shell; fg returns".into(),
            Command::Quit => "quit".into(),
        }
    }
}

/// A command as it is typed.
pub struct Spec {
    pub name: &'static str,
    /// Words that can follow the name.
    pub takes: &'static [&'static str],
    pub is: Test,
}

/// Whether a command is of some kind.
pub type Test = fn(&Command) -> bool;

const fn spec(name: &'static str, takes: &'static [&'static str], is: Test) -> Spec {
    Spec { name, takes, is }
}

const SIDES: &[&str] = &["up", "down"];
const PANES: &[&str] = &["left", "right", "up", "down", "next", "previous"];

/// Every command, grouped and ordered as the page of keys shows them.
pub const COMMANDS: &[(&str, &[Spec])] = &[
    (
        "Playing",
        &[
            spec("play", &[], |c| matches!(c, Command::Play)),
            spec("pause", &[], |c| matches!(c, Command::Pause)),
            spec("next", &[], |c| matches!(c, Command::Skip(Step::Next))),
            spec("previous", &[], |c| matches!(c, Command::Skip(Step::Previous))),
            spec("seek", &["+5", "-5", "1:30", "50%"], |c| matches!(c, Command::Seek(_))),
            spec("volume", &["+5", "-5", "60"], |c| matches!(c, Command::Volume(_))),
            spec("mute", &[], |c| matches!(c, Command::Mute)),
            spec("shuffle", &[], |c| matches!(c, Command::Shuffle)),
            spec("repeat", &[], |c| matches!(c, Command::Repeat)),
        ],
    ),
    (
        "Queue",
        &[
            spec("add", &[], |c| matches!(c, Command::Add)),
            spec("add next", &[], |c| matches!(c, Command::AddNext)),
            spec("remove", &[], |c| matches!(c, Command::Remove)),
            spec("move", SIDES, |c| matches!(c, Command::Move(_))),
            spec("clear", &[], |c| matches!(c, Command::Clear)),
        ],
    ),
    (
        "Finding",
        &[
            spec("search", &[], |c| matches!(c, Command::Search)),
            spec("locate", &[], |c| matches!(c, Command::Locate)),
            spec("rescan", &[], |c| matches!(c, Command::Rescan)),
        ],
    ),
    (
        "Moving",
        &[
            spec("up", &[], |c| matches!(c, Command::Rows(-1))),
            spec("down", &[], |c| matches!(c, Command::Rows(1))),
            spec("page", SIDES, |c| matches!(c, Command::Pages(_))),
            spec("top", &[], |c| matches!(c, Command::Top)),
            spec("bottom", &[], |c| matches!(c, Command::Bottom)),
            spec("pane", PANES, |c| matches!(c, Command::Pane(_))),
            spec("view", &["next", "previous"], |c| matches!(c, Command::View(_))),
        ],
    ),
    (
        "mutty",
        &[
            spec("theme", &["terminal"], |c| matches!(c, Command::Theme(_))),
            spec("command", &[], |c| matches!(c, Command::Prompt)),
            spec("help", &[], |c| matches!(c, Command::Help)),
            spec("back", &[], |c| matches!(c, Command::Back)),
            spec("suspend", &[], |c| matches!(c, Command::Suspend)),
            spec("quit", &[], |c| matches!(c, Command::Quit)),
        ],
    ),
];

pub fn specs() -> impl Iterator<Item = &'static Spec> {
    COMMANDS.iter().flat_map(|(_, specs)| *specs)
}

impl Spec {
    /// The command with each word it takes, as it would be typed.
    pub fn lines<'a>(&'a self, takes: &'a [impl AsRef<str>]) -> impl Iterator<Item = String> + 'a {
        let bare = takes.is_empty().then(|| self.name.to_string());
        bare.into_iter()
            .chain(takes.iter().map(|t| format!("{} {}", self.name, t.as_ref())))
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
    match side(word)? {
        Side::Up => Some(-1),
        Side::Down => Some(1),
        Side::Left | Side::Right => None,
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

fn volume(word: &str) -> Option<Volume> {
    let (change, level) = signed(word.strip_suffix('%').unwrap_or(word))?;
    Some(if change { Volume::By(level) } else { Volume::To(level) })
}

impl FromStr for Command {
    type Err = String;

    fn from_str(line: &str) -> Result<Self, String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let parsed = match words[..] {
            ["play"] => Some(Command::Play),
            ["pause"] => Some(Command::Pause),
            ["next"] => Some(Command::Skip(Step::Next)),
            ["previous"] => Some(Command::Skip(Step::Previous)),
            ["seek", to] => seek(to).map(Command::Seek),
            ["volume", to] => volume(to).map(Command::Volume),
            ["mute"] => Some(Command::Mute),
            ["shuffle"] => Some(Command::Shuffle),
            ["repeat"] => Some(Command::Repeat),
            ["add"] => Some(Command::Add),
            ["add", "next"] => Some(Command::AddNext),
            ["remove"] => Some(Command::Remove),
            ["clear"] => Some(Command::Clear),
            ["move", to] => up_or_down(to).map(Command::Move),
            ["search"] => Some(Command::Search),
            ["locate"] => Some(Command::Locate),
            ["up"] => Some(Command::Rows(-1)),
            ["down"] => Some(Command::Rows(1)),
            ["page", to] => up_or_down(to).map(Command::Pages),
            ["top"] => Some(Command::Top),
            ["bottom"] => Some(Command::Bottom),
            ["pane", to] => step(to)
                .map(PaneMove::Cycle)
                .or(side(to).map(PaneMove::To))
                .map(Command::Pane),
            ["view", to] => Some(Command::View(match (step(to), to.parse()) {
                (Some(step), _) => ViewChoice::Cycle(step),
                (None, Ok(number)) => ViewChoice::Number(number),
                (None, Err(_)) => ViewChoice::Named(to.to_string()),
            })),
            ["theme", name] => Some(Command::Theme(name.to_string())),
            ["rescan"] => Some(Command::Rescan),
            ["command"] => Some(Command::Prompt),
            ["help"] => Some(Command::Help),
            ["back"] => Some(Command::Back),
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
        assert_eq!("seek fast".parse::<Command>(), Err("seek fast: try seek +5".into()));
        assert_eq!("dance".parse::<Command>(), Err("dance: no such command".into()));
        assert_eq!("seek 120%".parse::<Command>(), Err("seek 120%: try seek +5".into()));
    }
}
