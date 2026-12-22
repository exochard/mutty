//! Settings: the built-in `default.toml` with the user's file written over it.
//! Both are plain data and go through the same checks.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Constraint;
use ratatui::style::{Color, Modifier, Style};
use serde::Deserialize;
use toml::{Table, Value};

use crate::command::Command;
use crate::layout::{self, Drawing, Hidden, Pane, Views};
use crate::template::Template;

pub const DEFAULT: &str = include_str!("default.toml");
const THEMES: &str = include_str!("themes.toml");

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Frame {
    /// A ground of its own under a coloured heading.
    Panel,
    None,
    Rule,
    Line,
    Rounded,
    Heavy,
    Double,
}

/// What can be told of a song.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Field {
    No,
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
            Field::No => "",
            Field::Title => "Title",
            Field::Artist => "Artist",
            Field::Album => "Album",
            Field::Year => "Year",
            Field::Date => "Date",
            Field::Genre => "Genre",
            Field::Format => "Format",
            Field::Kbps => "kbps",
            Field::Khz => "kHz",
            Field::Size => "MB",
            Field::Time => "Length",
            Field::File => "File",
        }
    }
}

/// The colour of things that stand out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accent {
    Fixed(Color),
    /// Taken from the cover of the song that plays.
    Cover,
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub text: Color,
    /// Names and numbers that are read first.
    pub bright: Color,
    /// Words that stand back: a colour, or the text colour dimmed.
    pub quiet: Style,
    /// Lines, and the part of a song that is still to come.
    pub line: Color,
    /// What plays.
    pub accent: Accent,
    /// The far ends of the wave, and the loud half of a meter.
    pub glow: Accent,
    /// Albums among their songs.
    pub heading: Color,
    /// Below the row that the keys act on; the terminal's own colour stands for
    /// that row with text and ground changed over.
    pub cursor: Color,
    pub panel: Color,
    /// Below a heading, and below the row a waiting list is on.
    pub band: Color,
    pub error: Color,
    pub background: Color,
}

#[derive(Clone, Debug, Default)]
pub struct PaneStyle {
    pub title: String,
    pub frame: Option<Frame>,
    pub columns: Vec<(Field, Constraint)>,
    /// Whether songs stand under a line for their album.
    pub albums: bool,
    pub text: Vec<TextLine>,
    pub facts: Vec<Field>,
    pub bars: Bars,
    /// Cells of plain line before and after the wave.
    pub lead: u16,
    /// Cells for the names of albums beside their lanes.
    pub side: u16,
    /// Cells for a minute on a lane.
    pub minute: u16,
    /// Whether a line joins the wave to the place its song is from.
    pub wire: bool,
}

/// A line of a text pane.
#[derive(Clone, Debug)]
pub struct TextLine {
    pub text: Template,
    /// Twice as large, where the terminal can.
    pub large: bool,
}

/// How wide the bars of a picture are, and the space between them.
#[derive(Clone, Copy, Debug)]
pub struct Bars {
    pub bar: u16,
    pub gap: u16,
}

impl Default for Bars {
    fn default() -> Self {
        Bars { bar: 1, gap: 0 }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Symbols {
    pub playing: String,
    pub paused: String,
    /// From lowest to full.
    #[serde(deserialize_with = "letters::<_, 8>")]
    pub bars: [char; 8],
    pub shuffle: String,
    pub repeat: String,
    pub repeat_one: String,
    /// What the large digits are made of.
    #[serde(deserialize_with = "letter")]
    pub digits: char,
    /// Lies, stands, then the corners: top left, top right, bottom left, bottom
    /// right. The last one parts the line in two.
    #[serde(deserialize_with = "letters::<_, 7>")]
    pub lines: [char; 7],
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

#[derive(Clone, Debug)]
pub struct Settings {
    pub folders: Vec<PathBuf>,
    pub mouse: bool,
    pub frame: Frame,
    /// Tab order.
    pub tabs: Vec<String>,
    pub views: Views,
    /// Views and panes that are switched off at the start.
    pub hide: Hidden,
    pub theme: Theme,
    pub symbols: Symbols,
    pub audio: Audio,
    pub keys: Keys,
    panes: BTreeMap<Pane, PaneStyle>,
}

impl Settings {
    pub fn pane(&self, pane: Pane) -> &PaneStyle {
        static PLAIN: PaneStyle = PaneStyle {
            title: String::new(),
            frame: None,
            columns: Vec::new(),
            albums: false,
            text: Vec::new(),
            facts: Vec::new(),
            bars: Bars { bar: 1, gap: 0 },
            lead: 0,
            side: 0,
            minute: 1,
            wire: false,
        };
        self.panes.get(&pane).unwrap_or(&PLAIN)
    }
}

/// The settings as written, before names and sizes are checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    folders: Vec<String>,
    theme: String,
    mouse: bool,
    views: Vec<String>,
    hide: Hidden,
    frame: Frame,
    view: BTreeMap<String, Drawing>,
    pane: BTreeMap<Pane, PaneFile>,
    colors: Table,
    symbols: Symbols,
    audio: Audio,
    keys: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PaneFile {
    title: Option<String>,
    frame: Option<Frame>,
    columns: Option<String>,
    albums: Option<bool>,
    text: Option<OneOrMore>,
    facts: Option<String>,
    bar: Option<u16>,
    gap: Option<u16>,
    lead: Option<u16>,
    side: Option<u16>,
    minute: Option<u16>,
    wire: Option<bool>,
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
    glow: String,
    heading: String,
    cursor: String,
    panel: String,
    band: String,
    error: String,
    background: String,
}

fn letters<'de, D: serde::Deserializer<'de>, const N: usize>(d: D) -> Result<[char; N], D::Error> {
    let text = String::deserialize(d)?;
    let letters: Vec<char> = text.chars().collect();
    letters
        .try_into()
        .map_err(|_| serde::de::Error::custom(format!("{text:?} needs {N} characters")))
}

fn letter<'de, D: serde::Deserializer<'de>>(d: D) -> Result<char, D::Error> {
    letters::<D, 1>(d).map(|[letter]| letter)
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
    let accent = |key: &str, name: &str| match name {
        "cover" => Ok(Accent::Cover),
        name => color(key, name).map(Accent::Fixed),
    };
    let text = color("text", &p.text)?;
    Ok(Theme {
        text,
        bright: color("bright", &p.bright)?,
        quiet: match p.quiet.as_str() {
            "dim" => Style::new().fg(text).add_modifier(Modifier::DIM),
            name => Style::new().fg(color("quiet", name)?),
        },
        line: color("line", &p.line)?,
        accent: accent("accent", &p.accent)?,
        glow: accent("glow", &p.glow)?,
        heading: color("heading", &p.heading)?,
        cursor: color("cursor", &p.cursor)?,
        panel: color("panel", &p.panel)?,
        band: color("band", &p.band)?,
        error: color("error", &p.error)?,
        background: color("background", &p.background)?,
    })
}

fn field(name: &str) -> Result<Field> {
    Field::deserialize(Value::String(name.into())).map_err(|_| anyhow!("{name:?} is not a column"))
}

fn columns(text: &str) -> Result<Vec<(Field, Constraint)>> {
    let column = |word: &str| {
        let (name, size) = word.split_once(':').unwrap_or((word, "1fr"));
        Ok((field(name)?, layout::parse_size(size)?))
    };
    text.split_whitespace().map(column).collect()
}

fn text_line(line: &str) -> Result<TextLine> {
    let large = line.strip_prefix("# ");
    let is_plain = |line: &str| !line.contains(['|', '*', '~', '^']);
    ensure!(
        large.is_none_or(is_plain),
        "text: a large line has one side and one look"
    );
    Ok(TextLine {
        text: Template::parse(large.unwrap_or(line))?,
        large: large.is_some(),
    })
}

fn pane_style(file: &PaneFile) -> Result<PaneStyle> {
    let lines = match &file.text {
        None => &[][..],
        Some(OneOrMore::One(line)) => std::slice::from_ref(line),
        Some(OneOrMore::More(lines)) => lines,
    };
    Ok(PaneStyle {
        title: file.title.clone().unwrap_or_default(),
        frame: file.frame,
        columns: columns(file.columns.as_deref().unwrap_or_default())?,
        albums: file.albums.unwrap_or(false),
        text: lines.iter().map(|l| text_line(l)).collect::<Result<_>>()?,
        facts: (file.facts.as_deref().unwrap_or_default().split_whitespace())
            .map(field)
            .collect::<Result<_>>()?,
        bars: Bars {
            bar: file.bar.unwrap_or(1).max(1),
            gap: file.gap.unwrap_or(0),
        },
        lead: file.lead.unwrap_or(0),
        side: file.side.unwrap_or(0),
        minute: file.minute.unwrap_or(1).max(1),
        wire: file.wire.unwrap_or(false),
    })
}

/// Which key runs which command.
#[derive(Clone, Debug)]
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
    fn parse(bindings: &BTreeMap<String, String>) -> Result<Self> {
        let mut keys = HashMap::new();
        for (name, line) in bindings.iter().filter(|(_, line)| !line.trim().is_empty()) {
            let key = Key::parse(name).with_context(|| format!("keys: {name:?} is not a key"))?;
            let command = line.parse().map_err(|e| anyhow!("keys.{name}: {e}"))?;
            keys.insert(key, command);
        }
        ensure!(
            keys.values().any(|c| *c == Command::Quit),
            "keys: no key is left for quit"
        );
        Ok(Keys(keys))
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
    merge(&mut merged, read(origin, text)?);
    let file: File = merged
        .try_into()
        .map_err(|e: toml::de::Error| anyhow!("{origin}: {}", setting_first(&e.to_string())))?;
    check(file, theme_name).map_err(|e| anyhow!("{origin}: {e:#}"))
}

fn check(file: File, theme_name: Option<&str>) -> Result<Settings> {
    let views = Views::parse(&file.view)?;
    ensure!(!file.views.is_empty(), "views lists no view");
    for name in &file.views {
        ensure!(views.contains(name), "views lists {name:?}, which is not drawn");
    }
    let parts = views.parts();
    if let Some(name) = file.hide.iter().find(|name| !parts.contains(name.as_str())) {
        bail!("hide lists {name:?}, which is not part of any view");
    }
    let is_drawn = |name: &str| views.contains(name) || Pane::named(name).is_some();
    let keys = Keys::parse(&file.keys)?;
    for (key, command) in &keys.0 {
        if let Command::Toggle(name) = command {
            ensure!(is_drawn(name), "keys.{key}: {name:?} is neither a pane nor a view");
        }
    }
    let mut panes = BTreeMap::new();
    for (pane, style) in &file.pane {
        panes.insert(
            *pane,
            pane_style(style).with_context(|| format!("{pane:?}").to_lowercase())?,
        );
    }
    ensure!(
        (0.0..=100.0).contains(&file.audio.volume),
        "audio.volume goes from 0 to 100"
    );
    let folders = if file.folders.is_empty() {
        vec![music_folder()]
    } else {
        ensure!(!file.folders.iter().any(String::is_empty), "folders: a name is empty");
        file.folders.iter().map(|f| folder(f)).collect()
    };
    Ok(Settings {
        folders,
        mouse: file.mouse,
        frame: file.frame,
        tabs: file.views,
        hide: file.hide,
        views,
        theme: theme(theme_name.unwrap_or(&file.theme), &file.colors)?,
        symbols: file.symbols,
        audio: file.audio,
        keys,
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
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => bail!("{}: {e}", self.path.display()),
        };
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        parse(&name, &text, self.theme.as_deref())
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

/// The desktop's own idea of the Music folder, else ~/Music.
fn music_folder() -> PathBuf {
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

    fn error(text: &str) -> String {
        parse("config.toml", text, None).unwrap_err().to_string()
    }

    #[test]
    fn the_built_in_settings_pass_their_own_checks() {
        let s = parse("config.toml", "", None).unwrap();
        assert_eq!(s.tabs, ["library", "notes", "lanes"]);
        assert_eq!(s.theme.accent, Accent::Fixed(Color::from_u32(0xdda15e)));
        for name in theme_names() {
            parse("config.toml", "", Some(&name)).unwrap();
        }
    }

    #[test]
    fn a_small_file_changes_only_what_it_names() {
        let s = parse(
            "config.toml",
            "theme = \"nord\"\nviews = [\"mine\"]\n[view.mine]\ndraw = \"queue\"\n[colors]\naccent = \"#ff8800\"\n\
             [keys]\nx = \"seek 50%\"\nj = \"\"\n[pane.songs]\ntitle = \"Tracks\"",
            None,
        )
        .unwrap();
        assert_eq!(s.theme.accent, Accent::Fixed(Color::from_u32(0xff8800)));
        assert_eq!(s.pane(Pane::Songs).title, "Tracks");
        assert_eq!(s.pane(Pane::Songs).columns.len(), 9);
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
        assert!(error("[symbols]\nbars = \"12\"").contains("needs 8 characters"));
        assert!(error("[pane.songs]\ncolumns = \"mood:3\"").contains("\"mood\" is not a column"));
        assert!(error("[pane.title]\ntext = \"{mood}\"").contains("{mood}"));
        assert!(error("[pane.info]\nfacts = \"mood\"").contains("\"mood\" is not a column"));
        assert!(error("hide = [\"sidebra\"]").contains("hide lists \"sidebra\""));
        assert!(error("[keys]\nz = \"toggle sidebra\"").contains("keys.z: \"sidebra\" is neither"));
        assert!(error("colour = 1").contains("colour"));
    }

    #[test]
    fn shifted_keys_match_however_the_terminal_reports_them() {
        let s = parse("config.toml", "[keys]\nshift-x = \"mute\"", None).unwrap();
        let typed = |code| s.keys.command(KeyEvent::new(code, KeyModifiers::SHIFT)).cloned();
        assert_eq!(typed(KeyCode::Char('X')), Some(Command::Mute));
        assert_eq!(typed(KeyCode::BackTab), "pane previous".parse().ok());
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
    fn switching_a_part_off_costs_the_others_nothing() {
        let s = parse("default", "", None).unwrap();
        for (width, height) in [(359, 89), (181, 89), (140, 50), (100, 32), (80, 24)] {
            let screen = Rect::new(0, 0, width, height);
            for (tab, part) in s
                .tabs
                .iter()
                .flat_map(|tab| s.views.parts().into_iter().map(move |p| (tab, p)))
            {
                let place = |hidden| s.views.place(tab, screen, Size::new(7, 15), &hidden).panes;
                let (before, after) = (place(Hidden::new()), place(Hidden::from([part.to_string()])));
                let told = format!("{tab} at {width}x{height} without {part}");
                for (pane, now) in &after {
                    let was = before.iter().find(|(p, _)| p == pane).map_or(Rect::ZERO, |(_, r)| *r);
                    // Where columns are shared, what goes may take its own along.
                    let own = before.iter().find(|(p, _)| Pane::named(part) == Some(*p));
                    let own = own.map_or(Size::ZERO, |(_, r)| r.as_size());
                    assert!(
                        now.width + own.width >= was.width && now.height + own.height >= was.height,
                        "{told}: {pane:?} was {was}, is {now}"
                    );
                }
                let gone = |pane: &&(Pane, Rect)| !after.iter().any(|(p, _)| *p == pane.0);
                let gone: Vec<Pane> = before.iter().filter(gone).map(|(pane, _)| *pane).collect();
                let own = before.iter().map(|(p, _)| *p).filter(|p| Pane::named(part) == Some(*p));
                assert!(
                    Pane::named(part).is_none() || gone == own.collect::<Vec<_>>(),
                    "{told}: {gone:?}"
                );
            }
        }
    }
}
