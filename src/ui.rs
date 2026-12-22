//! Drawing. Each pane draws itself into the area the view gives it, and notes
//! what a click there would mean.

mod deck;
mod help;
mod lanes;
mod list;
mod sound;

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Margin, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear};
use ratatui_image::Image;

use crate::app::{App, Hit, Typing};
use crate::command::{Command, PaneMove, Side, Test};
use crate::config::Accent;
use crate::layout::Pane;
use crate::library::Song;
use crate::queue::Repeat;
use crate::template::{Filled, Look, Slot};
use crate::text::{clock, fit, found, rough, width};

/// The theme with the colours of the cover worked out.
#[derive(Clone, Copy)]
struct Colors {
    text: Color,
    bright: Color,
    quiet: Style,
    line: Color,
    accent: Color,
    glow: Color,
    heading: Color,
    cursor: Color,
    panel: Color,
    band: Color,
    error: Color,
    background: Color,
}

impl Colors {
    fn of(app: &App) -> Self {
        let t = &app.settings.theme;
        let on_light = matches!(t.background, Color::Rgb(r, g, b) if u32::from(r) + u32::from(g) + u32::from(b) > 384);
        let accent = |accent: Accent| match (accent, app.tint) {
            (Accent::Fixed(color), _) => color,
            (Accent::Cover, Some(tint)) => tint.color(on_light),
            (Accent::Cover, None) => t.text,
        };
        Colors {
            text: t.text,
            bright: t.bright,
            quiet: t.quiet,
            line: t.line,
            accent: accent(t.accent),
            glow: accent(t.glow),
            heading: t.heading,
            cursor: t.cursor,
            panel: t.panel,
            band: t.band,
            error: t.error,
            background: t.background,
        }
    }

    /// The row the keys act on. Without a colour to paint with, the terminal's
    /// own two change places.
    fn cursor(&self) -> Style {
        match self.cursor {
            Color::Reset => Style::new().add_modifier(Modifier::REVERSED),
            color => Style::new().bg(color),
        }
    }

    /// The row that a list the cursor is not in stays on.
    fn waiting(&self) -> Style {
        match self.band {
            Color::Reset => Style::new().fg(self.accent),
            color => Style::new().bg(color),
        }
    }
}

/// A colour between two, 0 to 1 from the first to the second. The terminal's own
/// colours are not known, so there it is the nearer one.
fn blend(from: Color, to: Color, place: f32) -> Color {
    match (from, to) {
        (Color::Rgb(r, g, b), Color::Rgb(r2, g2, b2)) => {
            let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * place).round() as u8;
            Color::Rgb(mix(r, r2), mix(g, g2), mix(b, b2))
        }
        _ if place < 0.5 => from,
        _ => to,
    }
}

/// Text with what a search finds of it picked out.
fn marked<'a>(colors: &Colors, text: &'a str, words: &[String], style: Style) -> Line<'a> {
    let letters = found(text, words).into_iter();
    let hit_style = style.fg(colors.bright).add_modifier(Modifier::UNDERLINED);
    let span = |(letter, hit)| Span::styled(letter, if hit { hit_style } else { style });
    letters.map(span).collect()
}

fn bold(style: impl Into<Style>) -> Style {
    style.into().add_modifier(Modifier::BOLD)
}

/// Against the right edge. Styled as words: the style of a line would also change
/// what stands before it.
fn at_right(f: &mut Frame, text: impl Into<Span<'static>>, area: Rect) {
    f.render_widget(Line::from(text.into()).right_aligned(), area);
}

fn row(area: Rect, y: u16) -> Rect {
    let y = area.y.saturating_add(y);
    Rect { y, height: 1, ..area }.intersection(area)
}

/// What stays between drawings.
#[derive(Default)]
pub struct Screen {
    meters: sound::Falling,
    spectrum: sound::Falling,
    notes: sound::Notes,
    lanes: lanes::Scroll,
    /// When the cursor will have rested long enough on a song to draw its wave.
    rest: Option<Duration>,
}

impl Screen {
    /// How long the picture stays true by itself; `None` until told otherwise.
    pub fn next_change(&self, app: &App) -> Option<Duration> {
        let running = app.playback.is_running();
        let second = running.then(|| Duration::from_secs_f64(1.0 - app.playback.position().fract() + 0.01));
        // A wave that is still being measured grows.
        let measuring = app.analysis.as_ref().is_some_and(|a| !a.is_done());
        [
            self.meters.next_change(running),
            self.spectrum.next_change(running),
            self.notes.now.next_change(running),
            second,
            measuring.then_some(sound::GROWTH),
            self.rest,
            app.message_left(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn draw(&mut self, f: &mut Frame, app: &mut App) {
        // Between readings the clock is ours; once a second it is set right.
        if app.playback.is_running() && app.position_age().is_some_and(|age| age.as_secs() >= 1) {
            app.read_position();
        }
        let area = f.area();
        app.screen = area;
        app.placed = app.place(app.tab, &app.hidden);
        app.hits.clear();
        app.settle_focus();
        self.rest = app.tend_wave();
        // The accent can come from a cover that this view does not show.
        let cover_area = (app.placed.panes.iter())
            .find(|(p, _)| *p == Pane::Cover)
            .map(|(_, r)| r.as_size());
        let theme = &app.settings.theme;
        if cover_area.is_some() || [theme.accent, theme.glow].contains(&Accent::Cover) {
            app.want_cover(cover_area.unwrap_or(Size::ZERO));
        }

        let colors = Colors::of(app);
        f.buffer_mut()
            .set_style(area, Style::new().fg(colors.text).bg(colors.background));
        for moving in [&mut self.meters, &mut self.spectrum, &mut self.notes.now] {
            moving.shows = false;
        }
        // Without any song there is one thing to say, and nothing to list.
        let nothing = app.browser.is_empty() && app.queue.len() == 0 && app.reading.is_empty();
        for panel in app.placed.panels.iter().filter(|_| !nothing) {
            f.buffer_mut().set_style(*panel, Style::new().bg(colors.panel));
        }
        let help = app.help.is_some().then(|| help::Page::new(app, &colors, area));
        let mut spare = Rect::ZERO;
        for (pane, area) in app.placed.panes.clone() {
            match pane {
                Pane::Tabs => tabs(f, app, &colors, area),
                Pane::Line => line(f, app, &colors, area),
                _ if nothing => spare = if spare.is_empty() { area } else { spare.union(area) },
                Pane::Places | Pane::Artists | Pane::Albums | Pane::Songs | Pane::Queue => {
                    list::draw(f, app, &colors, pane, area);
                }
                Pane::Lanes => self.lanes.draw(f, app, &colors, area),
                Pane::Info => list::info(f, app, &colors, area),
                Pane::Title => deck::title(f, app, &colors, area),
                Pane::Clock => deck::clock(f, app, &colors, area),
                Pane::Wave => sound::wave(f, app, &colors, area),
                Pane::Output => sound::output(f, app, &mut self.meters, &colors, area),
                Pane::Notes => self.notes.draw(f, app, &colors, area),
                Pane::Spectrum => sound::spectrum(f, app, &mut self.spectrum, &colors, area),
                Pane::Cover => cover(f, app, &colors, area),
            }
        }
        if nothing {
            list::nothing(f, app, &colors, spare);
        } else {
            deck::wire(f, app, &colors);
        }
        if let Some(page) = help {
            page.draw(f, app, &colors);
        }
        // Typing must show even in a view that leaves no room for it.
        let has_line = app.placed.panes.iter().any(|(p, _)| *p == Pane::Line);
        if !has_line && (app.typing.is_some() || app.message.is_some()) && area.height > 0 {
            let last = row(area, area.height - 1);
            f.render_widget(Clear, last);
            line(f, app, &colors, last);
        }
    }
}

fn tabs(f: &mut Frame, app: &mut App, colors: &Colors, area: Rect) {
    let mut x = area.x;
    for (i, name) in app.settings.tabs.iter().enumerate() {
        let style = if i == app.tab {
            bold(colors.bright)
        } else {
            colors.quiet
        };
        let mut letters = name.chars();
        let name: String = letters
            .next()
            .map(|c| c.to_uppercase().chain(letters).collect())
            .unwrap_or_default();
        let label = Line::styled(format!("{} {name}", i + 1), style);
        let place = Rect {
            x,
            width: label.width() as u16,
            ..row(area, 0)
        }
        .intersection(area);
        x = x.saturating_add(label.width() as u16 + 3);
        app.hits.push((place, Hit::Tab(i)));
        f.render_widget(label, place);
    }
}

fn songs(count: usize) -> String {
    counted(count, "song")
}

fn counted(count: usize, of: &str) -> String {
    format!("{count} {of}{}", if count == 1 { "" } else { "s" })
}

fn cover(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
    let middle = |size: Size| {
        let place = Rect {
            x: area.x + area.width.saturating_sub(size.width) / 2,
            y: area.y + area.height.saturating_sub(size.height) / 2,
            width: size.width,
            height: size.height,
        };
        place.intersection(area)
    };
    if let Some(picture) = &app.cover {
        return f.render_widget(Image::new(picture), middle(picture.size()));
    }
    let Some(song) = app.subject().filter(|_| app.coverless) else {
        return;
    };
    // A plain sleeve: as large as a square cover, with what would be on it.
    let (wide, tall) = (
        u32::from(app.display.cell.width.max(1)),
        u32::from(app.display.cell.height.max(1)),
    );
    let width = area.width.min((u32::from(area.height) * tall).div_ceil(wide) as u16);
    let height = area.height.min((u32::from(width) * wide).div_ceil(tall) as u16);
    let sleeve = middle(Size::new(width, height));
    f.render_widget(Block::bordered().border_style(colors.line), sleeve);
    let inside = sleeve.inner(Margin::new(2, 1));
    let room = usize::from(inside.width);
    let album = Line::styled(fit(&song.album, room), bold(colors.text));
    f.render_widget(album, row(inside, 0));
    let artist = Line::styled(fit(&song.album_artist, room), colors.quiet);
    f.render_widget(artist, row(inside, 1));
}

fn slot(app: &App, slot: Slot) -> String {
    let Some(song) = app.subject() else {
        return if slot == Slot::Volume {
            format!("{:.0}%", app.volume)
        } else {
            String::new()
        };
    };
    let p = &app.playback;
    match slot {
        Slot::Title => song.title.clone(),
        Slot::Artist => song.artist.clone(),
        Slot::Album => song.album.clone(),
        Slot::Year => year(song),
        // As mpv decodes it, which a file's name does not always tell.
        Slot::Format if p.is_playing() && p.sample_rate > 0.0 => {
            let codec = p.codec.split('_').next().unwrap_or_default().to_uppercase();
            format!("{codec} {} kHz", p.sample_rate / 1000.0)
        }
        Slot::Format => song.format.clone(),
        Slot::State => {
            let playing = p.is_playing();
            let states = [
                (!playing, "stopped"),
                (playing && p.paused, "paused"),
                (app.muted, "muted"),
            ];
            let on: Vec<&str> = states.into_iter().filter(|(on, _)| *on).map(|(_, name)| name).collect();
            on.join("  ")
        }
        Slot::Elapsed => clock(p.position()),
        Slot::Length => clock(app.length()),
        Slot::Left => clock(app.length() - p.position()),
        Slot::Volume => format!("{:.0}%", app.volume),
        Slot::Shuffle if app.queue.shuffled => app.settings.symbols.shuffle.clone(),
        Slot::Shuffle => String::new(),
        Slot::Repeat => match app.queue.repeat {
            Repeat::Off => String::new(),
            Repeat::All => app.settings.symbols.repeat.clone(),
            Repeat::One => app.settings.symbols.repeat_one.clone(),
        },
        Slot::Number => app
            .queue
            .at()
            .map(|at| format!("{}/{}", at + 1, app.queue.len()))
            .unwrap_or_default(),
    }
}

fn year(song: &Song) -> String {
    song.year().map(|y| y.to_string()).unwrap_or_default()
}

fn styled(colors: &Colors, text: Filled) -> Line<'static> {
    let style = |look: Look| {
        let base = match look {
            Look { accent: true, .. } => colors.accent.into(),
            Look { quiet: true, .. } => colors.quiet,
            Look { bold: true, .. } => colors.bright.into(),
            _ => colors.text.into(),
        };
        if look.bold { bold(base) } else { base }
    };
    text.into_iter()
        .map(|(look, text)| Span::styled(text, style(look)))
        .collect()
}

/// The left side gives way when both do not fit.
fn two_sided(f: &mut Frame, left: Line, right: Line, area: Rect) {
    let taken = (right.width() as u16).min(area.width);
    let gap = if taken > 0 { 2 } else { 0 };
    let width = area.width.saturating_sub(taken + gap);
    f.render_widget(left, Rect { width, ..area });
    let x = area.right() - taken;
    f.render_widget(
        right,
        Rect {
            x,
            width: taken,
            ..area
        },
    );
}

/// The last line: what is being typed, else news, else what is listed and the
/// keys to know.
fn line(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
    let area = row(area, 0);
    if let Some((kind, text)) = &app.typing {
        return typing(f, app, colors, *kind, text, area);
    }
    if let Some(message) = &app.message {
        let color = if message.is_error { colors.error } else { colors.text };
        return f.render_widget(Line::styled(fit(&message.text, area.width.into()), color), area);
    }
    let (left, mut right) = (listed(app, colors), Vec::new());
    // The last hints matter most, so the first give way.
    let mut room = usize::from(area.width).saturating_sub(left.width());
    for (commands, label) in hints(app).iter().rev() {
        let key = |wanted: &Test| Some(app.settings.keys.bound(wanted).into_iter().next()?.0);
        let keys: Vec<String> = commands.iter().filter_map(key).collect();
        let keys = keys.join(" ");
        let used = width(&keys) + 1 + width(label) + 3;
        if keys.is_empty() {
            continue;
        }
        if used > room {
            break;
        }
        room -= used;
        right.insert(0, Span::styled(format!(" {label}"), colors.quiet));
        right.insert(0, Span::styled(format!("   {keys}"), colors.text));
    }
    f.render_widget(left, area);
    f.render_widget(Line::from(right).right_aligned(), area);
}

fn matches(app: &App) -> String {
    format!("{} of {}", app.browser.song_rows(), songs(app.browser.songs_here()))
}

/// What the lists hold: how far reading has come, what was found, or all of it.
fn listed(app: &App, colors: &Colors) -> Line<'static> {
    let (read, all) = app.reading.values().fold((0, 0), |sum, (r, a)| (sum.0 + r, sum.1 + a));
    let quiet = |text: String| Line::styled(text, colors.quiet);
    let search = app.browser.search();
    if !search.is_empty() {
        return Line::from_iter([
            Span::styled("/", colors.accent),
            Span::styled(format!("{search}   "), colors.text),
            Span::styled(matches(app), colors.quiet),
        ]);
    }
    if !app.reading.is_empty() && read > 0 {
        return quiet(format!("Reading {read} of {}", songs(all)));
    }
    // Without a new file there is nothing to wait for.
    if !app.reading.is_empty() && all == 0 {
        return quiet("Reading".to_string());
    }
    if app.browser.song_rows() == 0 {
        return Line::default();
    }
    quiet(format!(
        "{}   {}   {}",
        songs(app.browser.song_rows()),
        counted(app.browser.song_albums().count(), "album"),
        rough(app.browser.songs().map(|s| s.secs).sum()),
    ))
}

fn typing(f: &mut Frame, app: &App, colors: &Colors, kind: Typing, text: &str, area: Rect) {
    let (sign, rest, found) = match kind {
        Typing::Search if text.is_empty() => ("/", String::new(), String::new()),
        Typing::Search => ("/", String::new(), matches(app)),
        Typing::Command => {
            let line = app.completion(text);
            let rest = line.map(|l| l[text.trim_start().len()..].to_string());
            (":", rest.unwrap_or_default(), String::new())
        }
    };
    // A long line shows its end, where the typing happens.
    let room = usize::from(area.width).saturating_sub(2);
    let mut shown = text;
    while width(shown) > room {
        shown = shown.split_at(shown.chars().next().map_or(0, char::len_utf8)).1;
    }
    let x = (1 + width(shown) as u16).min(area.width.saturating_sub(1));
    let line = Line::from_iter([
        Span::styled(sign, colors.accent),
        Span::styled(shown.to_string(), colors.text),
        Span::styled(rest, colors.quiet),
    ]);
    let mut right = vec![Span::styled(found, colors.quiet)];
    let keys: &[_] = match kind {
        Typing::Search => &[("enter", "keep"), ("esc", "clear")],
        Typing::Command => &[("tab", "complete"), ("enter", "run"), ("esc", "cancel")],
    };
    for (key, does) in keys {
        right.push(Span::styled(format!("   {key}"), colors.text));
        right.push(Span::styled(format!(" {does}"), colors.quiet));
    }
    while Line::from(right.clone()).width() + line.width() + 2 > area.width.into() && right.pop().is_some() {}
    f.render_widget(Line::from(right).right_aligned(), area);
    f.render_widget(line, area);
    f.set_cursor_position((area.x + x, area.y));
}

/// Commands that share one word on the last line, each with its first key.
type Hint = (&'static [Test], &'static str);

const PLAY: Hint = (&[|c| matches!(c, Command::Play)], "play");
const PAUSE: Hint = (&[|c| matches!(c, Command::Pause)], "pause");
const GO_ON: Hint = (PAUSE.0, "play");
const ADD: Hint = (&[|c| matches!(c, Command::Add)], "add");
const REMOVE: Hint = (&[|c| matches!(c, Command::Remove)], "remove");
const MOVE: Hint = (
    &[|c| matches!(c, Command::Move(1..)), |c| matches!(c, Command::Move(..0))],
    "move",
);
const SIDEBAR: Hint = (
    &[|c| matches!(c, Command::Toggle(name) if name == "sidebar")],
    "sidebar",
);
const SEARCH: Hint = (&[|c| matches!(c, Command::Search)], "search");
const CLEAR: Hint = (&[|c| matches!(c, Command::Back)], "clear");
const MORE: Hint = (
    &[|c| matches!(c, Command::Rows(1..)), |c| matches!(c, Command::Rows(..0))],
    "more",
);
const LISTS: Hint = (
    &[
        |c| matches!(c, Command::Pane(PaneMove::To(Side::Left))),
        |c| matches!(c, Command::Pane(PaneMove::To(Side::Right))),
    ],
    "lists",
);
const CLOSE: Hint = (CLEAR.0, "close");
const KEYS: Hint = (&[|c| matches!(c, Command::Help)], "keys");
const QUIT: Hint = (&[|c| matches!(c, Command::Quit)], "quit");

fn hints(app: &App) -> Vec<Hint> {
    if app.help.is_some() {
        return if app.help_goes_on {
            vec![MORE, CLOSE]
        } else {
            vec![CLOSE]
        };
    }
    if app.browser.is_empty() && app.queue.len() == 0 {
        return vec![KEYS, QUIT];
    }
    if !app.browser.search().is_empty() {
        return vec![PLAY, ADD, CLEAR, KEYS];
    }
    if app.browser.song_rows() == 0 && app.queue.len() == 0 {
        return vec![LISTS, KEYS, QUIT];
    }
    let mut hints = match app.playback.is_playing() {
        true if app.playback.paused => vec![GO_ON],
        true => vec![PAUSE],
        false => vec![PLAY],
    };
    match app.focus {
        Pane::Queue => hints.extend([REMOVE, MOVE]),
        _ => hints.push(ADD),
    }
    if app.toggled("sidebar").is_some() {
        hints.push(SIDEBAR);
    }
    hints.extend([SEARCH, KEYS]);
    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_blend_where_they_are_known() {
        let (black, warm) = (Color::Rgb(0, 0, 0), Color::Rgb(200, 100, 50));
        assert_eq!(blend(black, warm, 0.5), Color::Rgb(100, 50, 25));
        assert_eq!(blend(black, Color::Blue, 0.4), black);
        assert_eq!(blend(Color::Reset, warm, 0.6), warm);
    }
}
