//! Settings: the built-in `default.toml` with the user's file written over it.
//! Both are plain data and go through the same checks.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Constraint;
use ratatui::style::Color;
use serde::Deserialize;
use toml::{Table, Value};

use crate::blind::Ear;
use crate::command::Command;
use crate::dots::Way;
use crate::focus::Focus;
use crate::layout::{self, Drawing, Hidden, Pane, Views, form_of};
use crate::phone::AudioSource;
use crate::template::Template;
use crate::tuning::{Headphones, Taste};

pub const DEFAULT: &str = include_str!("default.toml");
const THEMES: &str = include_str!("themes.toml");

/// What can be told of a song.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Field {
    No,
    /// Whether it plays.
    Mark,
    Title,
    Artist,
    Album,
    Year,
    Date,
    Genre,
    Format,
    Kbps,
    Khz,
    Size,
    Time,
    File,
}

impl Field {
    /// Set to the right and never cut.
    pub fn is_number(self) -> bool {
        use Field::*;
        matches!(self, No | Year | Date | Kbps | Khz | Size | Time)
    }

    /// Above a column. A unit stands here once instead of on every row.
    pub fn heading(self) -> &'static str {
        match self {
            // What these say needs no name.
            Field::No | Field::Mark | Field::Title => "",
            Field::Artist => "artist",
            Field::Album => "album",
            Field::Year => "year",
            Field::Date => "date",
            Field::Genre => "genre",
            Field::Format => "format",
            Field::Kbps => "kbps",
            Field::Khz => "kHz",
            Field::Size => "MB",
            Field::Time => "length",
            Field::File => "file",
        }
    }
}

/// A colour that can come from the covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
    Fixed(Color),
    Cover,
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub text: Paint,
    /// Names and numbers that are read first.
    pub bright: Paint,
    /// Words that stand back. Without a colour they are the text, dimmed.
    pub quiet: Option<Paint>,
    /// The part of a song that is still to come.
    pub line: Paint,
    /// What plays, and each record in its own.
    pub accent: Paint,
    /// Below the row that the keys act on; the terminal's own colour stands for
    /// that row with text and ground changed over.
    pub cursor: Paint,
    /// Below what lies over the window for a while.
    pub panel: Paint,
    /// The lines between the panes. Without one they are a little lighter than
    /// what is around them.
    pub frame: Option<Paint>,
    pub error: Color,
    /// Below the whole window: one colour, or the shade of the song that plays.
    pub background: Paint,
}

pub type Columns = Vec<(Field, Constraint)>;

#[derive(Clone, Debug, Default)]
pub struct PaneStyle {
    pub title: String,
    /// The heading of the places above the records.
    pub places: String,
    pub text: Vec<TextLine>,
    pub columns: Columns,
    /// The columns for what a search finds.
    pub found: Columns,
    /// Rows of a sleeve.
    pub sleeve: u16,
    /// The same for a record whose songs fit beside it; 0 for no difference.
    pub sleeve_short: u16,
    /// Rows of the letters in the name of a record, at the most.
    pub name: u16,
    /// Cells that the notes move by in a second.
    pub speed: u16,
    /// What is told of the song that plays, line by line.
    pub facts: Vec<Field>,
}

/// A line of a text pane.
#[derive(Clone, Debug)]
pub struct TextLine {
    pub text: Template,
    /// Rows of the letters on each side of it, where the text fits.
    pub sizes: [u16; 2],
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Symbols {
    pub playing: String,
    pub paused: String,
    pub shuffle: String,
    pub repeat: String,
    pub repeat_one: String,
    /// Beside a song that is marked.
    pub marked: String,
    pub favorite: String,
    /// In place of the lyrics of a song without words.
    pub instrumental: String,
    /// Before the name of a record, in its colour.
    #[serde(deserialize_with = "letter")]
    pub record: char,
    /// What the line of a record is made of.
    #[serde(deserialize_with = "letter")]
    pub line: char,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ReplayGain {
    No,
    Track,
    Album,
}

impl ReplayGain {
    pub fn name(self) -> &'static str {
        match self {
            ReplayGain::No => "no",
            ReplayGain::Track => "track",
            ReplayGain::Album => "album",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audio {
    pub volume: f64,
    pub replaygain: ReplayGain,
    /// One of mpv's audio outputs; empty lets mpv choose.
    pub output: String,
}

/// mutty's own sound.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tune {
    pub on: bool,
    /// Percent of what a song needs.
    strength: f64,
    /// Decibels on top.
    bass: f64,
    treble: f64,
    /// Percent of the room around a song.
    room: f64,
    /// Built-in headphone name (e.g. `cmf-buds-pro-2`) or path to an AutoEq file.
    pub headphones: String,
    /// Percent of the headphone correction curve to apply, 0 to 100.
    headphones_strength: f64,
    #[serde(skip)]
    pub profile: Option<Arc<Headphones>>,
}

impl Tune {
    /// Active headphone profile name, when one is loaded.
    pub fn headphone_name(&self) -> Option<&str> {
        self.profile.as_ref()?;
        Path::new(self.headphones.trim())
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
    }

    /// Replace the active headphone calibration profile at runtime.
    pub fn set_headphones(&mut self, name: String, profile: Option<Arc<Headphones>>) {
        self.headphones = name;
        self.profile = profile;
    }

    /// Replace what was chosen by ear at runtime.
    pub fn set_ear(&mut self, ear: Ear) {
        self.strength = ear.strength * 100.0;
        self.bass = ear.bass;
        self.treble = ear.treble;
        self.room = ear.room * 100.0;
    }

    pub fn taste(&self) -> Taste {
        Taste {
            strength: self.strength / 100.0,
            bass: self.bass,
            treble: self.treble,
            room: self.room / 100.0,
            headphones: self.profile.clone(),
            headphones_strength: self.headphones_strength / 100.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PhoneFile {
    audio_source: String,
    scrcpy_server: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Touch {
    Auto,
    On,
    Off,
}

impl Touch {
    pub fn is_on(self) -> bool {
        match self {
            Touch::On => true,
            Touch::Off => false,
            Touch::Auto => cfg!(target_os = "android") || std::env::var_os("TERMUX_VERSION").is_some(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PhoneConfig {
    pub audio_source: AudioSource,
    pub scrcpy_server: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub folders: Vec<PathBuf>,
    pub mouse: bool,
    pub touch: Touch,
    pub sync: Option<PathBuf>,
    /// Go on with the queue of the last time.
    pub resume: bool,
    /// Listen to media keys and tell the desktop what plays.
    pub desktop: bool,
    pub pictures: Way,
    /// Tab order.
    pub tabs: Vec<String>,
    pub views: Views,
    /// Views and panes that are switched off at the start.
    pub hide: Hidden,
    pub theme: Theme,
    /// The theme named by the settings file, before `--theme` or `:theme`.
    pub theme_name: String,
    pub symbols: Symbols,
    pub audio: Audio,
    pub tuning: Tune,
    pub phone: PhoneConfig,
    keys: Keys,
    local_keys: HashMap<Focus, Keys>,
    /// By the name in the drawing: a pane, or one of its forms.
    panes: BTreeMap<String, PaneStyle>,
}

impl Settings {
    pub fn keys_for(&self, focus: Focus) -> &Keys {
        self.local_keys.get(&focus).unwrap_or(&self.keys)
    }

    pub fn pane(&self, name: &str) -> &PaneStyle {
        &self.panes[name]
    }
}

/// The settings as written, before names and sizes are checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    folders: Vec<String>,
    theme: String,
    mouse: bool,
    touch: Touch,
    sync: String,
    resume: bool,
    desktop: bool,
    views: Vec<String>,
    hide: Hidden,
    show: Hidden,
    pictures: Way,
    view: BTreeMap<String, Drawing>,
    pane: BTreeMap<String, Table>,
    colors: Table,
    symbols: Symbols,
    audio: Audio,
    tuning: Tune,
    phone: PhoneFile,
    keys: BTreeMap<String, Binding>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Binding {
    Command(String),
    Pane(BTreeMap<String, String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PaneFile {
    title: Option<String>,
    places: Option<String>,
    text: Option<OneOrMore>,
    columns: Option<String>,
    found: Option<String>,
    sleeve: Option<u16>,
    sleeve_short: Option<u16>,
    name: Option<u16>,
    speed: Option<u16>,
    facts: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMore {
    One(String),
    More(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Palette {
    text: String,
    bright: String,
    quiet: String,
    line: String,
    accent: String,
    cursor: String,
    panel: String,
    frame: Option<String>,
    error: String,
    background: String,
}

fn letter<'de, D: serde::Deserializer<'de>>(d: D) -> Result<char, D::Error> {
    let text = String::deserialize(d)?;
    let mut letters = text.chars();
    match (letters.next(), letters.next()) {
        (Some(letter), None) => Ok(letter),
        _ => Err(serde::de::Error::custom(format!("{text:?} is not one character"))),
    }
}

fn color(name: &str) -> Result<Color> {
    if let Some(hex) = name.strip_prefix('#') {
        let value = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6);
        return value
            .map(Color::from_u32)
            .with_context(|| format!("{name:?} is not a colour like #ff8800"));
    }
    Ok(match name {
        "terminal" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "white" => Color::Gray,
        "bright-black" => Color::DarkGray,
        "bright-red" => Color::LightRed,
        "bright-green" => Color::LightGreen,
        "bright-yellow" => Color::LightYellow,
        "bright-blue" => Color::LightBlue,
        "bright-magenta" => Color::LightMagenta,
        "bright-cyan" => Color::LightCyan,
        "bright-white" => Color::White,
        _ => bail!("{name:?} is not a colour"),
    })
}

fn palettes() -> Table {
    THEMES.parse().expect("the bundled themes are valid TOML")
}

pub fn theme_names() -> Vec<String> {
    palettes().into_iter().map(|(name, _)| name).collect()
}

/// A bundled palette with the user's own colours over it.
fn theme(name: &str, over: &Table) -> Result<Theme> {
    let Some(Value::Table(mut palette)) = palettes().remove(name) else {
        bail!("theme {name:?} does not exist; there are {}", theme_names().join(", "));
    };
    palette.extend(over.clone());
    let p: Palette = palette
        .try_into()
        .map_err(|e: toml::de::Error| anyhow!("colors: {}", e.message()))?;
    let color = |key: &str, name: &str| color(name).with_context(|| format!("colors.{key}"));
    let paint = |key: &str, name: &str| match name {
        "cover" => Ok(Paint::Cover),
        name => color(key, name).map(Paint::Fixed),
    };
    // The window beyond the cells can only be given a colour that is known.
    let background = paint("background", &p.background)?;
    ensure!(
        matches!(background, Paint::Cover | Paint::Fixed(Color::Rgb(..) | Color::Reset)),
        "colors.background: {:?} is not #rrggbb, \"cover\" or \"terminal\"",
        p.background
    );
    Ok(Theme {
        text: paint("text", &p.text)?,
        bright: paint("bright", &p.bright)?,
        quiet: match p.quiet.as_str() {
            "dim" => None,
            name => Some(paint("quiet", name)?),
        },
        line: paint("line", &p.line)?,
        accent: paint("accent", &p.accent)?,
        cursor: paint("cursor", &p.cursor)?,
        panel: paint("panel", &p.panel)?,
        frame: p.frame.as_deref().map(|name| paint("frame", name)).transpose()?,
        error: color("error", &p.error)?,
        background,
    })
}

fn field(name: &str) -> Result<Field> {
    Field::deserialize(Value::String(name.into())).map_err(|_| anyhow!("{name:?} is not a column"))
}

fn columns(text: &str) -> Result<Columns> {
    let column = |word: &str| {
        let (name, size) = word.split_once(':').unwrap_or((word, "1fr"));
        Ok((field(name)?, layout::parse_size(size)?))
    };
    text.split_whitespace().map(column).collect()
}

/// The rows that letters can have. Of three rows there are only digits.
const SIZES: [u16; 4] = [1, 3, 4, 8];

/// `4x {title}` is four times as large.
fn text_line(line: &str) -> Result<TextLine> {
    let sized = |side: &str| -> Option<(u16, String)> {
        let (size, text) = side.trim_start().split_once("x ")?;
        Some((size.parse().ok()?, text.to_string()))
    };
    let (left, right) = line.split_once('|').unwrap_or((line, ""));
    let (size, left) = sized(left).unwrap_or((1, left.to_string()));
    // Without a size of its own the right side goes with the left one.
    let (own, right) = sized(right).unwrap_or((size, right.to_string()));
    for size in [size, own] {
        ensure!(
            SIZES.contains(&size),
            "text can be 1x, 3x, 4x or 8x as large, not {size}x"
        );
    }
    Ok(TextLine {
        text: Template::parse(&format!("{left}|{right}"))?,
        sizes: [size, own],
    })
}

/// No window has more rows for a sleeve than this.
const TALLEST: u16 = 500;

/// The view that is only about the song that plays.
pub const SONG: &str = "song";

/// Panes that stay away until they are asked for.
const EXTRAS: [Pane; 2] = [Pane::Notes, Pane::Lyrics];

/// What can be set for a pane.
fn takes(pane: Pane) -> &'static [&'static str] {
    match pane {
        Pane::Title | Pane::Wave => &["text"],
        Pane::Notes => &["speed"],
        Pane::Lyrics | Pane::Tuning => &["title"],
        Pane::Index => &["title", "places"],
        Pane::Records => &["columns", "found", "sleeve", "sleeve_short", "name", "title"],
        // The queue had columns up to 0.1.3. A file that still has them goes on
        // working, and they do nothing.
        Pane::Queue => &["title", "columns"],
        Pane::About => &["title", "facts"],
        Pane::Tabs | Pane::Nav | Pane::Controls | Pane::Cover | Pane::Line => &[],
    }
}

fn pane_style(file: &PaneFile) -> Result<PaneStyle> {
    let lines = match &file.text {
        None => &[][..],
        Some(OneOrMore::One(line)) => std::slice::from_ref(line),
        Some(OneOrMore::More(lines)) => lines,
    };
    let name = file.name.unwrap_or(1);
    ensure!(name != 3 && SIZES.contains(&name), "name can be 1, 4 or 8, not {name}");
    Ok(PaneStyle {
        title: file.title.clone().unwrap_or_default(),
        places: file.places.clone().unwrap_or_default(),
        text: lines.iter().map(|l| text_line(l)).collect::<Result<_>>()?,
        columns: columns(file.columns.as_deref().unwrap_or_default())?,
        found: columns(file.found.as_deref().unwrap_or_default())?,
        sleeve: file.sleeve.unwrap_or(0).min(TALLEST),
        sleeve_short: file.sleeve_short.unwrap_or(0).min(TALLEST),
        name,
        speed: file.speed.unwrap_or(1).clamp(1, 100),
        facts: { file.facts.iter() }
            .flat_map(|facts| facts.split_whitespace())
            .map(field)
            .collect::<Result<_>>()?,
    })
}

/// Every pane, and every form of one with what it changes written over it.
fn pane_styles(tables: &BTreeMap<String, Table>) -> Result<BTreeMap<String, PaneStyle>> {
    let mut styles: BTreeMap<String, PaneStyle> = Pane::ALL
        .iter()
        .map(|pane| (pane.name().to_string(), PaneStyle::default()))
        .collect();
    for (name, own) in tables {
        let pane = Pane::named(name).or(form_of(name));
        let pane = pane.with_context(|| format!("pane.{name}: there is no such pane"))?;
        if let Some(key) = own.keys().find(|key| !takes(pane).contains(&key.as_str())) {
            let known = match takes(pane) {
                [] => "nothing to set".to_string(),
                known => known.join(", "),
            };
            bail!("pane.{name} has no {key:?}; it has {known}");
        }
        let mut table = match Pane::named(name) {
            Some(_) => Table::new(),
            None => tables.get(pane.name()).cloned().unwrap_or_default(),
        };
        table.extend(own.clone());
        let file: PaneFile = table
            .try_into()
            .map_err(|e: toml::de::Error| anyhow!("pane.{name}: {}", e.message()))?;
        let style = pane_style(&file).with_context(|| format!("pane.{name}"))?;
        let is_plain = style.text.len() <= 1 && style.text.iter().all(|line| line.sizes == [1, 1]);
        ensure!(
            pane != Pane::Wave || is_plain,
            "pane.{name}: the wave has one line, of plain letters"
        );
        styles.insert(name.clone(), style);
    }
    Ok(styles)
}

/// Which key runs which command.
#[derive(Clone, Debug, Default)]
pub struct Keys(HashMap<Key, Command>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key(KeyCode, KeyModifiers);

impl Key {
    fn parse(name: &str) -> Option<Self> {
        let mut held = KeyModifiers::NONE;
        let mut rest = name;
        loop {
            let (modifier, after) = if let Some(after) = rest.strip_prefix("ctrl-") {
                (KeyModifiers::CONTROL, after)
            } else if let Some(after) = rest.strip_prefix("alt-") {
                (KeyModifiers::ALT, after)
            } else if let Some(after) = rest.strip_prefix("shift-") {
                (KeyModifiers::SHIFT, after)
            } else {
                break;
            };
            held |= modifier;
            rest = after;
        }
        let mut letters = rest.chars();
        let code = match (letters.next()?, letters.next()) {
            (letter, None) => KeyCode::Char(letter),
            _ => match rest {
                "space" => KeyCode::Char(' '),
                "tab" => KeyCode::Tab,
                "enter" => KeyCode::Enter,
                "esc" => KeyCode::Esc,
                "backspace" => KeyCode::Backspace,
                "delete" => KeyCode::Delete,
                "insert" => KeyCode::Insert,
                "left" => KeyCode::Left,
                "right" => KeyCode::Right,
                "up" => KeyCode::Up,
                "down" => KeyCode::Down,
                "home" => KeyCode::Home,
                "end" => KeyCode::End,
                "pageup" => KeyCode::PageUp,
                "pagedown" => KeyCode::PageDown,
                _ => KeyCode::F(rest.strip_prefix('f')?.parse().ok()?),
            },
        };
        // Terminals send a shifted letter as its capital and shift-tab as a key
        // of its own; what shift makes of other characters is up to the keyboard.
        match code {
            KeyCode::Tab if held == KeyModifiers::SHIFT => Some(Key(KeyCode::BackTab, KeyModifiers::NONE)),
            KeyCode::Char(c) if held == KeyModifiers::SHIFT && c.is_lowercase() => {
                Some(Key(KeyCode::Char(c.to_uppercase().next()?), KeyModifiers::NONE))
            }
            KeyCode::Tab | KeyCode::Char(_) if held.contains(KeyModifiers::SHIFT) => None,
            _ => Some(Key(code, held)),
        }
    }
}

impl Keys {
    fn bind(&mut self, group: &str, name: &str, line: &str, is_drawn: impl Fn(&str) -> bool) -> Result<()> {
        let key = Key::parse(name).with_context(|| format!("{group}: {name:?} is not a key"))?;
        if line.trim().is_empty() {
            self.0.remove(&key);
        } else {
            let command = line.parse().map_err(|e| anyhow!("{group}.{name}: {e}"))?;
            if let Command::Toggle(view) = &command {
                ensure!(is_drawn(view), "{group}.{name}: {view:?} is neither a pane nor a view");
            }
            self.0.insert(key, command);
        }
        Ok(())
    }

    fn check(&self, group: &str) -> Result<()> {
        ensure!(
            self.0.values().any(|c| *c == Command::Quit),
            "{group}: no key is left for quit"
        );
        Ok(())
    }

    pub fn command(&self, key: KeyEvent) -> Option<&Command> {
        // A shifted letter already arrives as the capital, and backtab as itself.
        let shift = match key.code {
            KeyCode::Char(_) | KeyCode::BackTab => KeyModifiers::NONE,
            _ => key.modifiers & KeyModifiers::SHIFT,
        };
        let held = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT) | shift;
        self.0.get(&Key(key.code, held))
    }

    /// The keys for commands of a kind, the shortest first.
    pub fn bound(&self, wanted: impl Fn(&Command) -> bool) -> Vec<(String, &Command)> {
        let bound = self.0.iter().filter(|(_, command)| wanted(command));
        let mut keys: Vec<(String, &Command)> = bound.map(|(key, command)| (key.to_string(), command)).collect();
        // Arrows and signs say more than letters, so they come first.
        let lettered = |key: &str| key.starts_with(char::is_alphanumeric);
        keys.sort_by_key(|(key, _)| (key.chars().count(), lettered(key), key.clone()));
        keys
    }
}

impl std::fmt::Display for Key {
    /// As the hints and the help show it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (modifier, name) in [
            (KeyModifiers::CONTROL, "ctrl-"),
            (KeyModifiers::ALT, "alt-"),
            (KeyModifiers::SHIFT, "shift-"),
        ] {
            if self.1.contains(modifier) {
                f.write_str(name)?;
            }
        }
        match self.0 {
            KeyCode::Char(' ') => f.write_str("space"),
            KeyCode::Char(c) => write!(f, "{c}"),
            KeyCode::F(n) => write!(f, "f{n}"),
            KeyCode::Left => f.write_str("←"),
            KeyCode::Right => f.write_str("→"),
            KeyCode::Up => f.write_str("↑"),
            KeyCode::Down => f.write_str("↓"),
            KeyCode::BackTab => f.write_str("shift-tab"),
            other => f.write_str(&format!("{other:?}").to_lowercase()),
        }
    }
}

fn read(origin: &str, text: &str) -> Result<Table> {
    text.parse().map_err(|e: toml::de::Error| {
        let line = e
            .span()
            .map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
        match line {
            Some(line) => anyhow!("{origin} line {line}: {}", e.message()),
            None => anyhow!("{origin}: {}", e.message()),
        }
    })
}

/// toml says what is wrong and then where; people look for the where first.
fn setting_first(error: &str) -> String {
    match error.trim().rsplit_once("\nin `") {
        Some((what, setting)) => format!("{}: {what}", setting.trim_end_matches('`')),
        None => error.trim().to_string(),
    }
}

/// Tables merge entry by entry, except views: half a drawing means nothing.
fn merge(base: &mut Table, over: Table) {
    for (name, value) in over {
        match (base.get_mut(&name), value) {
            (Some(Value::Table(views)), Value::Table(over)) if name == "view" => views.extend(over),
            (Some(Value::Table(base)), Value::Table(over)) => merge(base, over),
            (_, value) => {
                base.insert(name, value);
            }
        }
    }
}

/// Built-in settings with `text` over them. `theme_name` wins over both.
fn parse(origin: &str, text: &str, theme_name: Option<&str>) -> Result<Settings> {
    // A wrong name here is not the file's mistake.
    theme_name.map(|name| theme(name, &Table::new())).transpose()?;
    let mut merged = read("default.toml", DEFAULT)?;
    let panes = |settings: &Table| -> BTreeSet<String> {
        let panes = settings.get("pane").and_then(Value::as_table);
        panes.into_iter().flat_map(Table::keys).cloned().collect()
    };
    let built_in = panes(&merged);
    let own = read(origin, text)?;
    let own_forms: Vec<String> = panes(&own).difference(&built_in).cloned().collect();
    merge(&mut merged, own);
    let file: File = merged
        .try_into()
        .map_err(|e: toml::de::Error| anyhow!("{origin}: {}", setting_first(&e.to_string())))?;
    let settings = check(file, theme_name).map_err(|e| anyhow!("{origin}: {e:#}"))?;
    let parts = settings.views.parts();
    let is_lost = |name: &&String| Pane::named(name).is_none() && !parts.contains(name.as_str());
    match own_forms.iter().find(is_lost) {
        Some(name) => bail!("{origin}: pane.{name} is not part of any view"),
        None => Ok(settings),
    }
}

fn check(file: File, theme_name: Option<&str>) -> Result<Settings> {
    let panes = pane_styles(&file.pane)?;
    let forms: BTreeSet<String> = file.pane.keys().cloned().collect();
    let views = Views::parse(&file.view, &forms)?;
    ensure!(!file.views.is_empty(), "views lists no view");
    for name in &file.views {
        ensure!(views.contains(name), "views lists {name:?}, which is not drawn");
    }
    ensure!(
        views.contains(SONG),
        "there is no view {SONG:?} for the song that plays"
    );
    let parts = views.parts();
    if let Some(name) = file.hide.iter().find(|name| !parts.contains(name.as_str())) {
        bail!("hide lists {name:?}, which is not part of any view");
    }
    if let Some(name) = file
        .show
        .iter()
        .find(|name| !EXTRAS.iter().any(|pane| pane.name() == **name))
    {
        bail!(
            "show lists {name:?}, which is no extra; there is {}",
            EXTRAS.map(Pane::name).join(", ")
        );
    }
    let extras = EXTRAS.iter().map(|pane| pane.name().to_string());
    let hidden = file.hide.into_iter().chain(extras);
    let hide = hidden.filter(|name| !file.show.contains(name)).collect();
    let is_drawn = |name: &str| views.contains(name) || parts.contains(name) || Pane::named(name).is_some();
    let mut keys = Keys::default();
    for (name, binding) in &file.keys {
        if let Binding::Command(line) = binding {
            keys.bind("keys", name, line, is_drawn)?;
        }
    }
    keys.check("keys")?;
    let mut local_keys = HashMap::new();
    for (name, binding) in &file.keys {
        if let Binding::Pane(overrides) = binding {
            let group = format!("keys.{name}");
            let focus = Focus::named(name).with_context(|| format!("{group}: no such pane"))?;
            let mut local = keys.clone();
            for (key, line) in overrides {
                local.bind(&group, key, line, is_drawn)?;
            }
            local.check(&group)?;
            ensure!(local_keys.insert(focus, local).is_none(), "{group}: duplicate pane");
        }
    }
    ensure!(
        (0.0..=100.0).contains(&file.audio.volume),
        "audio.volume goes from 0 to 100"
    );
    for (name, share) in [("strength", file.tuning.strength), ("room", file.tuning.room)] {
        ensure!((0.0..=200.0).contains(&share), "tuning.{name} goes from 0 to 200");
    }
    ensure!(
        (0.0..=100.0).contains(&file.tuning.headphones_strength),
        "tuning.headphones_strength goes from 0 to 100"
    );
    for (name, level) in [("bass", file.tuning.bass), ("treble", file.tuning.treble)] {
        ensure!((-9.0..=9.0).contains(&level), "tuning.{name} goes from -9 to 9");
    }
    let mut tuning = file.tuning;
    if !tuning.headphones.trim().is_empty() {
        tuning.profile = Some(Arc::new(Headphones::load(&tuning.headphones)?));
    }
    let folders = if file.folders.is_empty() {
        vec![music_folder()]
    } else {
        ensure!(!file.folders.iter().any(String::is_empty), "folders: a name is empty");
        file.folders.iter().map(|f| folder(f)).collect()
    };
    let phone = PhoneConfig {
        audio_source: AudioSource::parse(&file.phone.audio_source)?,
        scrcpy_server: folder(&file.phone.scrcpy_server),
    };
    let sync = (!file.sync.trim().is_empty()).then(|| folder(file.sync.trim()));
    Ok(Settings {
        folders,
        mouse: file.mouse,
        touch: file.touch,
        sync,
        resume: file.resume,
        desktop: file.desktop,
        pictures: file.pictures,
        tabs: file.views,
        hide,
        views,
        theme: theme(theme_name.unwrap_or(&file.theme), &file.colors)?,
        theme_name: file.theme,
        symbols: file.symbols,
        audio: file.audio,
        tuning,
        phone,
        keys,
        local_keys,
        panes,
    })
}

/// Where settings come from.
pub struct Source {
    /// The user's file. While there is none, the built-in settings hold.
    pub path: PathBuf,
    /// A theme chosen for this run, which wins over the one in the file.
    pub theme: Option<String>,
}

impl Source {
    pub fn load(&self) -> Result<Settings> {
        self.load_with(self.theme.as_deref())
    }

    pub fn load_with(&self, theme: Option<&str>) -> Result<Settings> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => bail!("{}: {e}", self.path.display()),
        };
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        parse(&name, &text, theme)
    }
}

/// A folder as people write it, from the home folder on unless it says
/// otherwise. Links are followed, so that one folder has one name.
fn folder(path: &str) -> PathBuf {
    let below = if path == "~" { "" } else { path.trim_start_matches("~/") };
    let full = std::env::home_dir().unwrap_or_default().join(below);
    full.canonicalize().unwrap_or(full)
}

/// A path as people write it, with `~` for the home folder.
pub fn short(path: &Path) -> String {
    match std::env::home_dir().and_then(|home| Some(path.strip_prefix(home).ok()?.to_path_buf())) {
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// An XDG base directory, or its place under the home folder.
pub fn base_dir(variable: &str, fallback: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(fallback))
}

pub fn path() -> PathBuf {
    base_dir("XDG_CONFIG_HOME", ".config").join("mutty/config.toml")
}

/// The desktop's own idea of the Music folder, else ~/storage/music on Android
/// or ~/Music.
fn music_folder() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        let termux = folder("storage/music");
        if termux.is_dir() {
            return termux;
        }
    }
    let dirs =
        std::fs::read_to_string(base_dir("XDG_CONFIG_HOME", ".config").join("user-dirs.dirs")).unwrap_or_default();
    let named = dirs.lines().find_map(|l| l.trim().strip_prefix("XDG_MUSIC_DIR="));
    match named.map(|value| value.trim_matches('"').replace("$HOME", "~")) {
        // Desktops point an unset folder at the home folder itself.
        Some(path) if !matches!(path.as_str(), "" | "~" | "~/") => folder(&path),
        _ => folder("Music"),
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::{Rect, Size};

    use super::*;
    use crate::layout::Room;

    fn error(text: &str) -> String {
        parse("config.toml", text, None).unwrap_err().to_string()
    }

    #[test]
    fn extras_stay_away_until_they_are_asked_for() {
        let hidden = |text: &str| Vec::from_iter(parse("config.toml", text, None).unwrap().hide);
        assert_eq!(hidden(""), ["lyrics", "notes"]);
        assert_eq!(hidden("hide = [\"index\"]"), ["index", "lyrics", "notes"]);
        assert_eq!(
            hidden("hide = [\"index\", \"notes\"]\nshow = [\"notes\", \"lyrics\"]"),
            ["index"]
        );
    }

    #[test]
    fn the_built_in_settings_pass_their_own_checks() {
        let s = parse("config.toml", "", None).unwrap();
        assert_eq!(s.tabs, ["player"]);
        assert_eq!(s.theme.accent, Paint::Cover);
        for name in theme_names() {
            parse("config.toml", "", Some(&name)).unwrap();
        }
    }

    #[test]
    fn a_small_file_changes_only_what_it_names() {
        let s = parse(
            "config.toml",
            "theme = \"nord\"\nviews = [\"mine\"]\n[view.mine]\ndraw = \"queue\"\n[colors]\naccent = \"#ff8800\"\n\
             [keys]\nx = \"seek 50%\"\nj = \"\"\n[pane.records]\nsleeve = 5",
            None,
        )
        .unwrap();
        assert_eq!(s.theme.accent, Paint::Fixed(Color::from_u32(0xff8800)));
        let sleeve = |pane| s.pane(pane).sleeve;
        assert_eq!((sleeve("records"), sleeve("records-small")), (5, 9));
        // A form keeps what it does not change.
        assert_eq!(s.pane("records-small").columns, s.pane("records").columns);
        assert!(s.pane("records").columns.len() > 3);
        let press = |c| {
            s.keys
                .command(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
                .cloned()
        };
        assert_eq!(press('x'), "seek 50%".parse().ok());
        assert_eq!(press('j'), None);
        assert_eq!(press('k'), "up".parse().ok());
    }

    #[test]
    fn mistakes_say_where_they_are() {
        assert!(error("theme = \"nord\"\nmouse = = true").starts_with("config.toml line 2"));
        assert!(error("theme = \"pink\"").starts_with("config.toml: theme \"pink\" does not exist; there are"));
        let asked = parse("config.toml", "", Some("pink")).unwrap_err().to_string();
        assert!(asked.starts_with("theme \"pink\" does not exist"));
        assert!(error("[keys]\nx = \"dance\"").contains("keys.x: dance: no such command"));
        assert!(error("[keys]\nhyper-x = \"pause\"").contains("\"hyper-x\" is not a key"));
        assert!(error("[keys]\nq = \"\"\nctrl-c = \"\"").contains("no key is left for quit"));
        assert!(error("[colors]\naccent = \"#12\"").contains("colors.accent: \"#12\" is not a colour"));
        assert!(error("[keys]\n\"shift-1\" = \"pause\"").contains("\"shift-1\" is not a key"));
        assert!(error("[symbols]\nline = \"12\"").contains("is not one character"));
        assert!(parse("test", "[pane.queue]\ncolumns = \"title:3fr artist:2fr\"", None).is_ok());
        assert!(error("[pane.records]\ncolumns = \"mood:3\"").contains("pane.records: \"mood\" is not a column"));
        assert!(error("[pane.records]\ncolour = 1").contains("pane.records has no \"colour\"; it has columns, found"));
        assert!(
            error("[pane.index]\ncolumns = \"no\"").contains("pane.index has no \"columns\"; it has title, places")
        );
        assert!(error("[pane.recrods]\nname = 2").contains("pane.recrods: there is no such pane"));
        assert!(error("[pane.records-smal]\nname = 4").contains("pane.records-smal is not part of any view"));
        assert!(error("[pane.title]\ntext = \"5x {title}\"").contains("pane.title: text can be 1x, 3x, 4x or 8x"));
        assert!(error("[pane.wave]\ntext = \"4x {state}\"").contains("pane.wave: the wave has one line"));
        assert!(error("[pane.records]\nname = 3").contains("pane.records: name can be 1, 4 or 8, not 3"));
        assert!(error("[colors]\nbackground = \"blue\"").contains("colors.background: \"blue\" is not #rrggbb"));
        assert!(error("[pane.title]\ntext = \"{mood}\"").contains("{mood}"));
        assert!(error("hide = [\"indxe\"]").contains("hide lists \"indxe\""));
        assert!(
            error("show = [\"index\"]").contains("show lists \"index\", which is no extra; there is notes, lyrics")
        );
        assert!(error("[keys]\nz = \"toggle indxe\"").contains("keys.z: \"indxe\" is neither"));
        parse("config.toml", "[keys]\nz = \"toggle records-small\"", None).unwrap();
        assert!(error("colour = 1").contains("colour"));
    }

    #[test]
    fn pane_key_errors_identify_the_binding() {
        assert!(error("[keys.quee]\nz = \"play\"").contains("keys.quee"));
        assert!(error("[keys.lyrics]\nz = \"dance\"").contains("keys.lyrics.z"));
        assert!(error("[keys.queue]\nz = \"toggle indxe\"").contains("keys.queue.z"));
        assert!(error("[keys.queue]\nq = \"\"\nctrl-c = \"\"").contains("no key is left for quit"));
    }

    #[test]
    fn shifted_keys_match_however_the_terminal_reports_them() {
        let s = parse("config.toml", "[keys]\nshift-x = \"mute\"", None).unwrap();
        let typed = |code| s.keys.command(KeyEvent::new(code, KeyModifiers::SHIFT)).cloned();
        assert_eq!(typed(KeyCode::Char('X')), Some(Command::Mute));
        assert_eq!(typed(KeyCode::BackTab), "list previous".parse().ok());
        for held in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
            assert_eq!(
                s.keys.command(KeyEvent::new(KeyCode::Char('G'), held)),
                Some(&Command::Bottom)
            );
        }
        let left = |held| s.keys.command(KeyEvent::new(KeyCode::Left, held)).cloned();
        assert_eq!(left(KeyModifiers::SHIFT), "seek -60".parse().ok());
        assert_eq!(left(KeyModifiers::NONE), "seek -5".parse().ok());
    }

    #[test]
    fn a_line_of_text_has_its_size_in_front() {
        let sizes = |line| text_line(line).unwrap().sizes;
        assert_eq!(
            ["8x {title}", "{title}", "max {volume}", ""].map(sizes),
            [[8, 8], [1, 1], [1, 1], [1, 1]]
        );
        assert_eq!(
            ["8x {title} | 1x {state}", "{title} | 4x {state}"].map(sizes),
            [[8, 1], [1, 4]]
        );
    }

    #[test]
    fn the_tall_song_view_has_room_for_its_title_and_clock() {
        let s = parse("default", "", None).unwrap();
        for (width, height) in [(150, 64), (162, 66), (183, 90)] {
            let room = Room {
                area: Rect::new(0, 0, width, height),
                cell: Size::new(10, 22),
                hidden: &s.hide,
                cursor: Some(Pane::About),
                is_framed: false,
                rows: &|_, _, _, _| 0,
                columns: &|_, _| 0,
            };
            let placed = s.views.place(SONG, &room);
            for name in ["title", "title-moment"] {
                let spot = placed.spots.iter().find(|s| s.name == name).unwrap();
                assert_eq!(spot.area.height, 4, "{width}x{height} {name}");
            }
        }
    }

    #[test]
    fn switching_a_part_off_costs_the_others_nothing() {
        let s = parse("default", "", None).unwrap();
        let sizes = [
            (361, 90),
            (183, 90),
            (162, 66),
            (140, 57),
            (140, 56),
            (128, 42),
            (80, 24),
        ];
        for ((width, height), view) in sizes.into_iter().flat_map(|size| [(size, "player"), (size, SONG)]) {
            for part in s.views.parts() {
                let place = |hidden: Hidden| {
                    let room = Room {
                        area: Rect::new(0, 0, width, height),
                        cell: Size::new(7, 15),
                        hidden: &hidden,
                        cursor: Some(Pane::Records),
                        is_framed: false,
                        rows: &|_, _, view, _| 12.min(view),
                        columns: &|_, _| 60,
                    };
                    s.views.place(view, &room)
                };
                let (before, after) = (place(Hidden::new()), place(Hidden::from([part.to_string()])));
                let told = format!("{view} {width}x{height} without {part}");
                for spot in &after.spots {
                    let was = before.spots.iter().find(|was| was.name == spot.name);
                    let was = was.map(|was| was.area).unwrap_or_default();
                    assert!(
                        spot.area.width >= was.width && spot.area.height >= was.height,
                        "{told}: {:?} was {was}, is {}",
                        spot.pane,
                        spot.area
                    );
                }
                let gone = before.spots.iter().filter(|spot| after.area(spot.pane).is_none());
                let gone: Vec<Pane> = gone.map(|spot| spot.pane).collect();
                let own = before
                    .spots
                    .iter()
                    .map(|spot| spot.pane)
                    .filter(|pane| Pane::named(part) == Some(*pane));
                assert!(
                    Pane::named(part).is_none() || gone == own.collect::<Vec<_>>(),
                    "{told}: {gone:?}"
                );
            }
        }
    }
}
