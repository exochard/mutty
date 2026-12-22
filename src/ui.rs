//! Drawing. Each pane draws itself into the area the view gives it, and notes
//! what a click there would mean.

mod help;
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
use crate::command::{Command, PaneMove, Seek, Side, Step, Test};
use crate::config::Accent;
use crate::layout::Pane;
use crate::library::Song;
use crate::queue::Repeat;
use crate::template::{Filled, Look, Slot};
use crate::text::{clock, fit, width};

/// The theme with the accent worked out.
#[derive(Clone, Copy)]
struct Colors {
    text: Style,
    quiet: Style,
    line: Style,
    accent: Style,
    /// The row under the cursor of the list in use, and of one that waits.
    cursor: Style,
    chosen: Style,
    error: Style,
    background: Color,
}

impl Colors {
    fn of(app: &App) -> Self {
        let t = &app.settings.theme;
        let on_light = matches!(t.background, Color::Rgb(r, g, b) if u32::from(r) + u32::from(g) + u32::from(b) > 384);
        let accent = match (t.accent, app.tint) {
            (Accent::Fixed(color), _) => color,
            (Accent::Cover, Some(tint)) => tint.color(on_light),
            (Accent::Cover, None) => t.text,
        };
        let text = Style::new().fg(t.text);
        Colors {
            text,
            quiet: t.quiet,
            line: Style::new().fg(t.line),
            accent: Style::new().fg(accent),
            // Without a colour to paint with, the terminal's own two change places.
            cursor: match accent {
                Color::Reset => Style::new().add_modifier(Modifier::REVERSED),
                accent => Style::new().fg(t.ink).bg(accent),
            },
            chosen: text.bg(t.line),
            error: Style::new().fg(t.error),
            background: t.background,
        }
    }
}

fn bold(style: Style) -> Style {
    style.add_modifier(Modifier::BOLD)
}

fn row(area: Rect, y: u16) -> Rect {
    let y = area.y.saturating_add(y);
    Rect { y, height: 1, ..area }.intersection(area)
}

/// What stays between drawings.
#[derive(Default)]
pub struct Screen {
    spectrum: sound::Spectrum,
}

impl Screen {
    /// How long the picture stays true by itself; `None` until told otherwise.
    pub fn next_change(&self, app: &App) -> Option<Duration> {
        let running = app.playback.is_running();
        let second = running.then(|| Duration::from_secs_f64(1.0 - app.playback.position().fract() + 0.01));
        [self.spectrum.next_change(running), second, app.message_left()]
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
        app.panes = app.settings.views.place(&app.settings.tabs[app.tab], area, app.cell);
        app.hits.clear();
        app.settle_focus();
        // The accent can come from a cover that this view does not show.
        let cover_area = app
            .panes
            .iter()
            .find(|(p, _)| *p == Pane::Cover)
            .map(|(_, r)| r.as_size());
        if cover_area.is_some() || app.settings.theme.accent == Accent::Cover {
            app.want_cover(cover_area.unwrap_or(Size::ZERO));
        }

        let colors = Colors::of(app);
        f.buffer_mut().set_style(area, colors.text.bg(colors.background));
        self.spectrum.shows = false;
        if app.help.is_some() {
            return help::draw(f, app, &colors, area);
        }
        // Without any song there is one thing to say, and nothing to list.
        let nothing = app.browser.is_empty() && app.queue.len() == 0 && app.reading.is_empty();
        let mut spare = Rect::ZERO;
        for (pane, area) in app.panes.clone() {
            match pane {
                Pane::Tabs => tabs(f, app, &colors, area),
                Pane::Line => line(f, app, &colors, area),
                _ if nothing => spare = if spare.is_empty() { area } else { spare.union(area) },
                Pane::Places | Pane::Artists | Pane::Albums | Pane::Songs | Pane::Queue => {
                    list::draw(f, app, &colors, pane, area);
                }
                Pane::Cover => cover(f, app, &colors, area),
                Pane::Title => title(f, app, &colors, area),
                Pane::Spectrum => self.spectrum.draw(f, app, &colors, area),
                Pane::Wave => sound::wave(f, app, &colors, area),
                Pane::Progress => sound::progress(f, app, &colors, area),
            }
        }
        if nothing {
            list::nothing(f, app, &colors, spare);
        }
        // Typing must show even in a view that leaves no room for it.
        let has_line = app.panes.iter().any(|(p, _)| *p == Pane::Line);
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
        let style = if i == app.tab { bold(colors.text) } else { colors.quiet };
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
    // Without a new file there is nothing to wait for.
    let (read, all) = app.reading.values().fold((0, 0), |sum, (r, a)| (sum.0 + r, sum.1 + a));
    let reading = match read {
        _ if app.reading.is_empty() => None,
        0 if all > 0 => None,
        0 => Some("Reading".to_string()),
        read => Some(format!("Reading {read} of {}", songs(all))),
    };
    if let Some(text) = reading {
        f.render_widget(Line::styled(text, colors.quiet).right_aligned(), row(area, 0));
    }
}

fn songs(count: usize) -> String {
    if count == 1 {
        "1 song".into()
    } else {
        format!("{count} songs")
    }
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
    let (wide, tall) = (u32::from(app.cell.width.max(1)), u32::from(app.cell.height.max(1)));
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
    let Some(song) = app.queue.current() else {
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
        Slot::Format if p.is_playing() && p.sample_rate > 0.0 => {
            let codec = p.codec.split('_').next().unwrap_or_default().to_uppercase();
            format!("{codec} {} kHz", p.sample_rate / 1000.0)
        }
        Slot::Format => String::new(),
        Slot::State => {
            let states = [(p.paused, "paused"), (app.muted, "muted")];
            let on: Vec<&str> = states.into_iter().filter(|(on, _)| *on).map(|(_, name)| name).collect();
            on.join("  ")
        }
        Slot::Elapsed => clock(p.position()),
        Slot::Length => clock(p.length),
        Slot::Left => clock(p.length - p.position()),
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
    song.year.map(|y| y.to_string()).unwrap_or_default()
}

fn styled(colors: &Colors, text: Filled) -> Line<'static> {
    let style = |look: Look| {
        let base = match look {
            Look { accent: true, .. } => colors.accent,
            Look { quiet: true, .. } => colors.quiet,
            _ => colors.text,
        };
        if look.bold { bold(base) } else { base }
    };
    text.into_iter()
        .map(|(look, text)| Span::styled(text, style(look)))
        .collect()
}

fn title(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
    for (y, template) in (0..area.height).zip(&app.settings.pane(Pane::Title).text) {
        let (left, right) = template.fill(|s| slot(app, s));
        two_sided(f, styled(colors, left), styled(colors, right), row(area, y));
    }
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

/// The last line: what is being typed, else news, else what the search found,
/// else the keys to know.
fn line(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
    let area = row(area, 0);
    if let Some((kind, text)) = &app.typing {
        return typing(f, app, colors, *kind, text, area);
    }
    if let Some(message) = &app.message {
        let style = if message.is_error { colors.error } else { colors.text };
        return f.render_widget(Line::styled(fit(&message.text, area.width.into()), style), area);
    }
    let mut spans = Vec::new();
    let search = app.browser.search();
    if !search.is_empty() {
        spans.push(Span::styled("/", colors.accent));
        spans.push(Span::styled(format!("{search}   "), colors.text));
    }
    for (commands, label) in hints(app) {
        let key = |wanted: &Test| {
            let mut bound = app.settings.keys.bound(wanted).into_iter();
            Some(bound.next()?.0)
        };
        let keys: Vec<String> = commands.iter().filter_map(key).collect();
        let keys = keys.join(" ");
        let used: usize = spans.iter().map(Span::width).sum();
        if keys.is_empty() || used + width(&keys) + 1 + width(label) > area.width.into() {
            continue;
        }
        spans.push(Span::styled(keys, colors.text));
        spans.push(Span::styled(format!(" {label}   "), colors.quiet));
    }
    f.render_widget(Line::from(spans), area);
}

fn typing(f: &mut Frame, app: &App, colors: &Colors, kind: Typing, text: &str, area: Rect) {
    let (sign, rest) = match kind {
        Typing::Search => ("/", String::new()),
        Typing::Command => {
            let line = app.completion(text);
            (
                ":",
                line.map(|l| l[text.trim_start().len()..].to_string())
                    .unwrap_or_default(),
            )
        }
    };
    // A long line shows its end, where the typing happens.
    let room = usize::from(area.width).saturating_sub(2);
    let mut shown = text;
    while width(shown) > room {
        shown = shown.split_at(shown.chars().next().map_or(0, char::len_utf8)).1;
    }
    let x = (1 + width(shown) as u16).min(area.width.saturating_sub(1));
    let spans = [
        Span::styled(sign, colors.accent),
        Span::styled(shown.to_string(), colors.text),
        Span::styled(rest, colors.quiet),
    ];
    f.render_widget(Line::from_iter(spans), area);
    f.set_cursor_position((area.x + x, area.y));
}

/// Commands that share one word on the last line, each with its first key.
type Hint = (&'static [Test], &'static str);

const PLAY: Hint = (&[|c| matches!(c, Command::Play)], "play");
const PAUSE: Hint = (&[|c| matches!(c, Command::Pause)], "pause");
const SEEK: Hint = (
    &[
        |c| matches!(c, Command::Seek(Seek::By(secs)) if *secs < 0.0),
        |c| matches!(c, Command::Seek(Seek::By(secs)) if *secs > 0.0),
    ],
    "seek",
);
const ADD: Hint = (&[|c| matches!(c, Command::Add)], "add");
const REMOVE: Hint = (&[|c| matches!(c, Command::Remove)], "remove");
const MOVE: Hint = (
    &[|c| matches!(c, Command::Move(1..)), |c| matches!(c, Command::Move(..0))],
    "move",
);
const LISTS: Hint = (
    &[
        |c| matches!(c, Command::Pane(PaneMove::To(Side::Left))),
        |c| matches!(c, Command::Pane(PaneMove::To(Side::Right))),
    ],
    "lists",
);
const SEARCH: Hint = (&[|c| matches!(c, Command::Search)], "search");
const NEXT: Hint = (&[|c| matches!(c, Command::Skip(Step::Next))], "next");
const CLEAR: Hint = (&[|c| matches!(c, Command::Back)], "clear");
const KEYS: Hint = (&[|c| matches!(c, Command::Help)], "keys");
const QUIT: Hint = (&[|c| matches!(c, Command::Quit)], "quit");

fn hints(app: &App) -> &'static [Hint] {
    let nothing = app.browser.song_rows() == 0 && app.queue.len() == 0;
    match app.focus {
        _ if !app.browser.search().is_empty() => &[CLEAR, PLAY, ADD, KEYS, QUIT],
        _ if nothing => &[KEYS, QUIT],
        _ if !app.panes.iter().any(|(p, _)| p.is_list()) => &[PAUSE, SEEK, NEXT, KEYS, QUIT],
        Pane::Queue => &[PLAY, PAUSE, SEEK, REMOVE, MOVE, KEYS, QUIT],
        _ if !app.playback.is_playing() => &[PLAY, ADD, SEARCH, LISTS, KEYS, QUIT],
        _ => &[PLAY, PAUSE, SEEK, ADD, SEARCH, LISTS, KEYS, QUIT],
    }
}
