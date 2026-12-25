//! Drawing. Each pane draws itself into the area the view gives it, and notes
//! what a click there would mean.

mod canvas;
mod help;
mod index;
mod menu;
mod next;
mod notes;
mod records;
mod stage;
mod table;

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use image::RgbaImage;
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Clear;

use crate::app::{App, Hit, Typing};
use crate::config::{self, Paint};
use crate::cover::{Corner, Scene, Tint};
use crate::gallery::{Cut, Gallery, Want};
use crate::layout::Pane;
use crate::library::Song;
use crate::pictures::{Layer, Part, Pictures};
use crate::term::Session;
use crate::text::{clock, width};
use canvas::{Canvas, Cells};

/// The theme with the colours of the record that plays worked out.
#[derive(Clone, Copy)]
struct Colors {
    text: Color,
    bright: Color,
    quiet: Style,
    line: Color,
    accent: Paint,
    cursor: Color,
    panel: Color,
    error: Color,
    background: Paint,
    /// Of the record that plays.
    now: Tint,
}

impl Colors {
    fn of(app: &App, now: Tint) -> Self {
        let t = &app.settings.theme;
        Colors {
            text: t.text,
            bright: t.bright,
            quiet: Style::new().fg(t.text).patch(t.quiet),
            line: t.line,
            accent: t.accent,
            cursor: t.cursor,
            panel: t.panel,
            error: t.error,
            background: t.background,
            now,
        }
    }

    /// What stands for a record: its name, its mark and its line.
    fn accent(&self, record: Tint) -> Color {
        match self.accent {
            Paint::Fixed(color) => color,
            Paint::Cover => record.accent(is_light(self.ground())),
        }
    }

    /// For a note between the lowest, 0, and the highest, 1, of the song.
    fn pitch(&self, place: f32) -> Color {
        let tint = match self.accent {
            Paint::Fixed(color) => Tint::like(color),
            Paint::Cover => self.now,
        };
        tint.pitch(place, is_light(self.ground()))
    }

    /// Around what plays, for colours that lean on it.
    fn ground(&self) -> Color {
        match self.background {
            Paint::Fixed(color) => color,
            Paint::Cover => self.now.ground(),
        }
    }

    /// Around something that lies over the rest.
    fn night(&self) -> Color {
        match self.background {
            Paint::Fixed(color) => color,
            Paint::Cover => Color::Rgb(1, 1, 1),
        }
    }

    /// Below the record that is open.
    fn sheet(&self) -> Color {
        match self.background {
            Paint::Fixed(color) => blend(color, self.text, 0.05),
            Paint::Cover => self.now.sheet(),
        }
    }

    /// Below the row that a list without the cursor stays on.
    fn resting(&self) -> Style {
        let raised = match self.background {
            Paint::Fixed(color) => blend(color, self.text, 0.08),
            Paint::Cover => self.now.raised(),
        };
        Style::new().bg(blend(raised, self.text, 0.08))
    }

    /// The row the keys act on. Without a colour to paint with, the terminal's
    /// own two change places.
    fn cursor(&self) -> Style {
        match self.cursor {
            color if is_light(color) => Style::new().fg(Color::Black).bg(color),
            Color::Reset => Style::new().add_modifier(Modifier::REVERSED),
            _ => Style::new().fg(self.bright).bg(self.cursor),
        }
    }
}

/// Whether dark letters are the ones to read on it.
fn is_light(color: Color) -> bool {
    match color {
        Color::Rgb(r, g, b) => u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b) > 1280,
        _ => false,
    }
}

/// A colour between two, 0 to 1 from the first to the second. The terminal's own
/// colours are not known, so there it is the nearer one.
pub fn blend(from: Color, to: Color, place: f32) -> Color {
    match (from, to) {
        (Color::Rgb(r, g, b), Color::Rgb(r2, g2, b2)) => {
            let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * place).round() as u8;
            Color::Rgb(mix(r, r2), mix(g, g2), mix(b, b2))
        }
        _ if place < 0.5 => from,
        _ => to,
    }
}

fn bold(style: impl Into<Style>) -> Style {
    style.into().add_modifier(Modifier::BOLD)
}

/// How many rows a list needs where it can have so many.
pub fn rows(app: &App, pane: Pane, name: &str, room: u16) -> u16 {
    match pane {
        Pane::Records => records::rows(app, app.settings.pane(name), room),
        _ => next::rows(&app.queue),
    }
}

/// How many columns the text of a title needs.
pub fn columns(app: &App, name: &str) -> u16 {
    stage::columns(app, app.settings.pane(name))
}

/// What has been done with songs by hand: added to the queue, or marked.
struct Notes<'a> {
    /// Which of the added songs it is, counted from 1.
    added: HashMap<&'a Path, usize>,
    marked: HashSet<&'a Path>,
    sign: &'a str,
}

impl<'a> Notes<'a> {
    fn of(app: &'a App) -> Self {
        let paths = app.queue.added().map(|song| song.path.as_path());
        Notes {
            // One that was added twice goes by the first time.
            added: paths.zip(1..).collect::<Vec<_>>().into_iter().rev().collect(),
            marked: app.marked.iter().map(|song| song.path.as_path()).collect(),
            sign: &app.settings.symbols.marked,
        }
    }

    fn is_added(&self, song: &Song) -> bool {
        self.added.contains_key(song.path.as_path())
    }

    fn is_marked(&self, song: &Song) -> bool {
        self.marked.contains(song.path.as_path())
    }

    /// What stands beside the song.
    fn beside(&self, song: &Song) -> Option<String> {
        match self.is_marked(song) {
            true => Some(self.sign.to_string()),
            false => self.added.get(song.path.as_path()).map(|which| which_added(*which)),
        }
    }
}

/// Which of the added songs one is, in the three cells there are for it.
fn which_added(which: usize) -> String {
    if which < 100 { format!("+{which}") } else { "+".into() }
}

/// What stays between drawings.
pub struct Screen {
    pictures: Pictures,
    gallery: Gallery,
    wave: stage::Wave,
    roll: notes::Roll,
    records: records::Page,
    /// The scene that shows, which stays until the next one has been made.
    scene: Option<(Scene, Arc<RgbaImage>)>,
    now: Tint,
    area: Rect,
    /// When the cursor will have rested long enough on a song to hear it out.
    rest: Option<Duration>,
}

impl Screen {
    pub fn new(pictures: Pictures, gallery: Gallery) -> Self {
        Screen {
            pictures,
            gallery,
            wave: stage::Wave::default(),
            roll: notes::Roll::default(),
            records: records::Page::default(),
            scene: None,
            now: Tint::LAMP,
            area: Rect::ZERO,
            rest: None,
        }
    }

    /// How long the picture stays true by itself; `None` until told otherwise.
    pub fn next_change(&self, app: &App) -> Option<Duration> {
        let second = || Duration::from_secs_f64(1.0 - app.playback.position().fract() + 0.01);
        [
            app.playback.is_running().then(second),
            self.wave.next_change(app),
            self.roll.next_change(app),
            self.rest,
            self.pictures.next_change(),
            app.message_left(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Bring the pictures to where the last drawing wants them, or tell why that
    /// cannot be.
    pub fn hang(&mut self, out: &mut impl io::Write) -> io::Result<Option<String>> {
        self.pictures.hang(out)
    }

    /// The terminal has dropped its pictures.
    pub fn forget(&mut self) {
        self.pictures.forget();
    }

    /// Read every cover again.
    pub fn read_covers(&mut self) {
        self.gallery.forget();
    }

    pub fn draw(&mut self, f: &mut Frame, app: &mut App) {
        // Between readings the clock is ours; once a second it is set right.
        if app.playback.is_running() && app.position_age().is_some_and(|age| age.as_secs() >= 1) {
            app.read_position();
        }
        let area = f.area();
        if std::mem::replace(&mut self.area, area) != area {
            // A window that changes its size is cleared, pictures and all.
            self.pictures.forget();
        }
        self.pictures.set_way(app.settings.pictures);
        if let Some(cell) = Session::cell() {
            self.pictures.measure(cell);
        }
        app.cell = self.pictures.cell();
        app.has_pictures = self.pictures.are_placed();
        app.screen = area;
        app.placed = app.place(app.tab, &app.hidden, Some(app.focus));
        app.settle_focus();
        self.rest = app.tend_wave();
        app.tend_notes();
        self.roll.rest();

        let subject = app.subject().cloned();
        let mut wants = Vec::new();
        if let Some(song) = &subject {
            self.now = self.gallery.tint(&song.record()).unwrap_or(self.now);
        }
        let colors = Colors::of(app, self.now);
        // Pictures only show below cells without a ground of their own.
        let ground = match colors.background {
            Paint::Fixed(color) if !self.pictures.are_placed() => color,
            _ => Color::Reset,
        };
        f.buffer_mut().set_style(area, Style::new().fg(colors.text).bg(ground));
        if let Some(song) = &subject {
            let scene = self.scene(app, area);
            let record = song.record();
            let made = self.gallery.picture(&record, &Cut::Scene(scene));
            wants.push(Want {
                record,
                song: song.path.clone(),
                cut: Some(Cut::Scene(scene)),
            });
            if let Some(made) = made {
                self.scene = Some((scene, made));
            }
            if let Some((_, picture)) = self.scene.as_ref().filter(|(shown, _)| *shown == scene) {
                let whole = Part {
                    width: scene.width,
                    height: scene.height,
                    ..Part::default()
                };
                self.pictures.lay(f.buffer_mut(), picture, (0, 0), whole, Layer::Ground);
            }
        }

        let (mut hits, mut row) = (Vec::new(), None);
        let mut canvas = Canvas {
            f,
            pictures: &mut self.pictures,
            gallery: &self.gallery,
            wants: &mut wants,
            hits: &mut hits,
            row: &mut row,
            colors,
            large_text: app.large_text,
            clip: area,
        };
        // Without any song there is one thing to say, and nothing to list.
        let nothing = app.browser.is_empty() && app.queue.len() == 0 && app.reading.is_empty();
        let search = app.browser.search.is_some();
        for spot in &app.placed.0.clone() {
            let style = app.settings.pane(&spot.name).clone();
            canvas.clip = spot.area;
            match spot.pane {
                Pane::Tabs => tabs(&mut canvas, app, spot.area),
                Pane::Line => line(&mut canvas, app, spot.area),
                Pane::Records if nothing => no_music(&mut canvas, app, spot.area),
                Pane::Cover => {}
                _ if nothing => {}
                Pane::Title => stage::title(&mut canvas, app, &style, spot.area),
                Pane::Notes => {
                    let scene = self.scene.as_ref().map(|(_, picture)| picture);
                    self.roll.draw(&mut canvas, app, &style, spot.area, scene);
                }
                Pane::Wave => self.wave.draw(&mut canvas, app, &style, spot.area),
                Pane::Index => index::draw(&mut canvas, app, &style, spot.area),
                Pane::Records if search => records::found(&mut canvas, app, &style, spot.area),
                Pane::Records => self.records.draw(&mut canvas, app, &style, spot),
                Pane::Queue => next::draw(&mut canvas, app, &style, spot.area),
            }
        }
        canvas.clip = area;
        // Typing must show even in a view that leaves no room for it.
        let has_line = app.placed.area(Pane::Line).is_some();
        if !has_line && area.height > 0 && (is_typing_below(app) || app.message.is_some() || !app.marked.is_empty()) {
            let last = Rect {
                y: area.bottom() - 1,
                height: 1,
                ..area
            };
            canvas.f.render_widget(Clear, last);
            line(&mut canvas, app, last);
        }
        app.row = canvas.row.take();
        if app.help.is_some() {
            help::draw(&mut canvas, app, area);
        }
        menu::draw(&mut canvas, app, area);
        // Where the next record will be, before it plays.
        let next = app.queue.upcoming().and_then(|at| app.queue.song(at));
        if let (Some(song), Some(scene)) = (next, subject.map(|_| self.scene(app, area))) {
            wants.push(Want {
                record: song.record(),
                song: song.path.clone(),
                cut: Some(Cut::Scene(scene)),
            });
        }
        // Songs of one record can carry different covers. Which of them is the
        // first is not known before the songs are.
        if !app.browser.is_empty() || app.reading.is_empty() {
            for want in &mut wants {
                if let Some(first) = app.browser.first_song(&want.record) {
                    want.song = first.to_path_buf();
                }
            }
            self.gallery.want(wants);
        }
        app.hits = hits;
    }

    /// The window with the sleeve where the view has a place for it.
    fn scene(&self, app: &App, window: Rect) -> Scene {
        let cell = self.pictures.cell();
        let [wide, high] = [cell.width, cell.height].map(u32::from);
        let corner = |area: Rect| Corner {
            x: u32::from(area.x) * wide,
            y: u32::from(area.y) * high,
            side: u32::from(area.width) * wide,
            height: u32::from(area.height) * high,
        };
        Scene {
            width: u32::from(window.width) * wide,
            height: u32::from(window.height) * high,
            shaded: app.settings.theme.background == Paint::Cover,
            sleeve: app.placed.area(Pane::Cover).map(corner),
            grain: self.pictures.are_placed(),
        }
    }
}

/// Whether something is typed that belongs into the last line. A search has its
/// own above what it finds, as long as that shows.
fn is_typing_below(app: &App) -> bool {
    match app.typing {
        Some((Typing::Search, _)) => app.placed.area(Pane::Records).is_none(),
        Some((Typing::Command, _)) => true,
        None => false,
    }
}

fn tabs(c: &mut Canvas, app: &App, area: Rect) {
    let mut at = Cells::of(area);
    for (i, name) in app.settings.tabs.iter().enumerate() {
        let style = if i == app.tab {
            bold(c.colors.bright)
        } else {
            c.colors.quiet
        };
        let mut letters = name.chars();
        let first = letters.next().map(|c| c.to_uppercase().chain(letters).collect());
        let label = format!("{} {}", i + 1, first.unwrap_or_else(String::new));
        let wide = width(&label) as u16;
        let place = Cells {
            width: wide.min(at.width),
            ..at
        };
        c.text(place, area.y.into(), &label, style);
        c.hit(place, area.y.into(), 1, Hit::Tab(i));
        at = at.within(wide + 3, 0);
    }
}

fn counted(count: usize, of: &str) -> String {
    format!("{count} {of}{}", if count == 1 { "" } else { "s" })
}

/// The last line: what is being typed, else news, else how far reading has come.
fn line(c: &mut Canvas, app: &App, area: Rect) {
    let (at, y) = (Cells::of(area), area.y.into());
    if let Some((kind, text)) = app.typing.as_ref().filter(|_| is_typing_below(app)) {
        return typing(c, app, *kind, text, area);
    }
    if let Some(message) = &app.message {
        let color = if message.is_error {
            c.colors.error
        } else {
            c.colors.bright
        };
        return c.text(at, y, &message.text, color);
    }
    if !app.marked.is_empty() {
        let long = app.marked.iter().map(|song| song.secs).sum();
        c.text(
            at,
            y,
            &format!("{} marked  {}", counted(app.marked.len(), "song"), clock(long)),
            c.colors.bright,
        );
        return;
    }
    let (read, all) = app.reading.values().fold((0, 0), |sum, (r, a)| (sum.0 + r, sum.1 + a));
    if !app.reading.is_empty() && read > 0 {
        c.text(
            at,
            y,
            &format!("Reading {read} of {}", counted(all, "song")),
            c.colors.quiet,
        );
    } else if !app.reading.is_empty() && all == 0 {
        // Without a new file there is nothing to wait for.
        c.text(at, y, "Reading", c.colors.quiet);
    }
}

/// The end of a text that is typed, which is where the typing happens.
fn typed(text: &str, room: usize) -> &str {
    let mut shown = text;
    while width(shown) > room {
        shown = shown.split_at(shown.chars().next().map_or(0, char::len_utf8)).1;
    }
    shown
}

fn typing(c: &mut Canvas, app: &App, kind: Typing, text: &str, area: Rect) {
    let (sign, rest) = match kind {
        Typing::Search => ("/", None),
        Typing::Command => (":", app.completion(text)),
    };
    let rest = rest.map(|line| line[text.trim_start().len()..].to_string());
    let shown = typed(text, usize::from(area.width).saturating_sub(2));
    let x = (1 + width(shown) as u16).min(area.width.saturating_sub(1));
    let line = Line::from_iter([
        Span::styled(sign, c.colors.quiet),
        Span::styled(shown.to_string(), c.colors.bright),
        Span::styled(rest.unwrap_or_default(), c.colors.quiet),
    ]);
    c.line(Cells::of(area), area.y.into(), line);
    c.f.set_cursor_position((area.x + x, area.y));
}

/// What stands in place of the lists while there is no song at all.
fn no_music(c: &mut Canvas, app: &App, area: Rect) {
    let area = area.inner(Margin::new(1.min(area.width / 4), 1.min(area.height / 8)));
    let folders: Vec<String> = app.browser.open_folders().map(config::short).collect();
    let settings = config::short(&config::path());
    let lines = [
        (format!("No songs in {}", folders.join(", ")), bold(c.colors.text)),
        (String::new(), Style::new()),
        (format!("Name your music folder in {settings}:"), c.colors.quiet),
        ("folders = [\"~/Songs\"]".to_string(), c.colors.text.into()),
        (String::new(), Style::new()),
        ("Or open one from the shell:".to_string(), c.colors.quiet),
        ("mutty FOLDER".to_string(), c.colors.text.into()),
    ];
    for (y, (text, style)) in (i32::from(area.y)..).zip(lines) {
        c.text(Cells::of(area), y, &text, style);
    }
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

    #[test]
    fn a_long_text_shows_where_it_is_typed() {
        assert_eq!(
            (typed("abcdef", 3), typed("ab", 3), typed("デス", 3)),
            ("def", "ab", "ス")
        );
    }
}
