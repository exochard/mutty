//! Drawing. Each pane draws itself into the area the view gives it, and notes
//! what a click there would mean.

mod about;
mod blind;
mod canvas;
mod commands;
mod form;
mod help;
mod index;
mod letters;
mod lines;
mod lyrics;
mod menu;
mod next;
mod notes;
mod phone;
mod records;
mod stage;
mod table;
mod tuning;

use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Margin, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Clear;

use crate::app::{App, Hit, Typing};
use crate::config::{self, Paint};
use crate::cover::{Ink, Tint};
use crate::gallery::{Gallery, Want};
use crate::layout::{Pane, Spot};
use crate::library::Song;
use crate::queue::Queue;
use crate::term::Session;
use crate::text::{clock, fit, width};
use crate::typed::Typed;
use canvas::{Canvas, Cells};
use lines::Lines;

/// The theme with the colours of the record that plays worked out.
#[derive(Clone, Copy)]
struct Colors {
    text: Color,
    bright: Color,
    quiet: Style,
    line: Color,
    accent: Paint,
    cursor: Color,
    panel: Paint,
    frame: Option<Color>,
    error: Color,
    background: Paint,
    /// Of the record that plays.
    now: Tint,
}

impl Colors {
    fn of(app: &App, now: Tint) -> Self {
        let t = &app.settings.theme;
        let on_light = match t.background {
            Paint::Fixed(color) => is_light(color),
            Paint::Cover => false,
        };
        let ink = |paint: Paint, ink: Ink| match paint {
            Paint::Fixed(color) => color,
            Paint::Cover => now.ink(ink, on_light),
        };
        let text = ink(t.text, Ink::Text);
        Colors {
            text,
            bright: ink(t.bright, Ink::Bright),
            quiet: match t.quiet {
                Some(quiet) => Style::new().fg(ink(quiet, Ink::Quiet)),
                None => Style::new().fg(text).add_modifier(Modifier::DIM),
            },
            line: ink(t.line, Ink::Line),
            accent: t.accent,
            cursor: ink(t.cursor, Ink::Cursor),
            panel: t.panel,
            frame: t.frame.map(|frame| ink(frame, Ink::Frame)),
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

    /// Below everything.
    fn ground(&self) -> Color {
        match self.background {
            Paint::Fixed(color) => color,
            Paint::Cover => self.now.ground(),
        }
    }

    /// Below what lies over the rest.
    fn panel(&self) -> Color {
        match self.panel {
            Paint::Fixed(color) => color,
            Paint::Cover => blend(self.now.sheet(), self.now.raised(), 0.5),
        }
    }

    /// The lines between the panes.
    fn frame(&self) -> Color {
        self.frame.unwrap_or(match (self.ground(), self.text) {
            (ground @ Color::Rgb(..), text @ Color::Rgb(..)) => blend(ground, text, 0.24),
            // Nothing is known of the terminal's own.
            _ => self.line,
        })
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
            color if is_light(self.ground()) => Style::new().fg(self.ground()).bg(color),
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

/// What a list is called in the line above it, brightest where the cursor is. On
/// a phone, where fingers choose, no pane is lit.
fn called(c: &Canvas, app: &App, list: Pane, name: String) -> Span<'static> {
    heading_name(c, app.focus == list && app.help.is_none() && !app.is_phone_view(), name)
}

fn heading_name(c: &Canvas, active: bool, name: String) -> Span<'static> {
    if active && !name.is_empty() {
        Span::styled(format!(" {name} "), bold(c.colors.cursor()))
    } else {
        Span::styled(name, bold(c.colors.text))
    }
}

/// The lists that something else can take the place of, the best for it first:
/// what comes next, then the largest.
fn stand_ins(app: &App) -> Vec<&Spot> {
    let mut lists: Vec<&Spot> = app.placed.lists().collect();
    lists.sort_by_key(|spot| (spot.pane != Pane::Queue, Reverse(spot.area.area())));
    lists
}

/// Where the commands are listed: in a list with some room, and not in the one
/// that they are about while there is another.
fn stands_in(app: &App) -> Option<Rect> {
    let mut lists = stand_ins(app);
    lists.sort_by_key(|spot| spot.pane == app.focus);
    let has_room = |spot: &&Spot| spot.area.height >= 10 && spot.area.width >= 50;
    lists.into_iter().find(has_room).map(|spot| spot.area)
}

/// What is typed above the list that goes with it, with the cursor behind it.
/// Tells what is left of the area.
fn asked(c: &mut Canvas, area: Rect, sign: &'static str, typed: &Typed, count: String) -> Rect {
    let (shown, before) = typed.seen(room_to_type(area, &count));
    let list = looked_for(c, area, sign, shown, count);
    let after = area.x + canvas::PAD + 1 + before as u16;
    let y = if c.is_framed { area.y.saturating_sub(1) } else { area.y };
    c.f.set_cursor_position((after.min(area.right().saturating_sub(1)), y));
    list
}

/// The same once nothing is typed any more.
fn looked_for(c: &mut Canvas, area: Rect, sign: &'static str, text: &str, count: String) -> Rect {
    let shown = fit(text, room_to_type(area, &count));
    let words = vec![
        Span::styled(sign, c.colors.quiet),
        Span::styled(shown, bold(c.colors.bright)),
        // Free for the cursor.
        " ".into(),
    ];
    c.heading(area, words, vec![Span::styled(count, c.colors.quiet)])
}

/// Cells for what is typed beside the count.
fn room_to_type(area: Rect, count: &str) -> usize {
    usize::from(area.width).saturating_sub((width(count) + 8).max(18))
}

/// How many rows a list needs where it can have so many. Without lines around it
/// its heading takes some of them.
pub fn rows(app: &App, pane: Pane, name: &str, room: u16, is_framed: bool, is_phone: bool) -> u16 {
    match pane {
        Pane::Records => records::rows(app, app.settings.pane(name), room, is_phone),
        _ => match next::rows(&app.queue, app.settings.touch.is_on()) {
            0 => 0,
            rows => rows.saturating_add(if is_framed { 0 } else { 2 }),
        },
    }
}

/// How many columns the text of a title needs, with free ones beside lines.
pub fn columns(app: &App, name: &str, is_framed: bool) -> u16 {
    let free = if is_framed { 2 * canvas::PAD } else { 0 };
    stage::columns(app, app.settings.pane(name)).saturating_add(free)
}

/// What has been done with songs by hand: added to the queue, or marked.
struct Marks<'a> {
    queue: &'a Queue,
    marked: HashSet<&'a Path>,
    sign: &'a str,
}

impl<'a> Marks<'a> {
    fn of(app: &'a App) -> Self {
        Marks {
            queue: &app.queue,
            marked: app.marked.iter().map(|song| song.path.as_path()).collect(),
            sign: &app.settings.symbols.marked,
        }
    }

    fn is_added(&self, song: &Song) -> bool {
        self.queue.which_added(&song.path).is_some()
    }

    fn is_marked(&self, song: &Song) -> bool {
        self.marked.contains(song.path.as_path())
    }

    /// What stands beside the song.
    fn beside(&self, song: &Song) -> Option<String> {
        match self.is_marked(song) {
            true => Some(self.sign.to_string()),
            false => self.queue.which_added(&song.path).map(which_added),
        }
    }
}

/// Which of the added songs one is, in the three cells there are for it.
fn which_added(which: usize) -> String {
    if which < 100 { format!("+{which}") } else { "+".into() }
}

/// What stays between drawings.
pub struct Screen {
    gallery: Gallery,
    now: Tint,
    /// When the cursor will have rested long enough on a song to hear it out.
    rest: Option<Duration>,
}

impl Screen {
    pub fn new(gallery: Gallery) -> Self {
        Screen {
            gallery,
            now: Tint::LAMP,
            rest: None,
        }
    }

    /// How long the picture stays true by itself; `None` until told otherwise.
    pub fn next_change(&self, app: &App) -> Option<Duration> {
        let second = || Duration::from_secs_f64(1.0 - app.playback.position().fract() + 0.01);
        let notes = app.placed.spots.iter().find(|spot| spot.pane == Pane::Notes);
        let [across, _] = app.settings.pictures.cell();
        [
            app.playback.is_running().then(second),
            stage::next_change(app),
            lyrics::next_change(app),
            notes.and_then(|spot| notes::next_change(app, app.settings.pane(&spot.name), across)),
            self.rest,
            app.message_left(),
            app.blind
                .as_ref()
                .filter(|b| !b.is_over)
                .map(|_| Duration::from_millis(100)),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Below everything, as it was drawn last.
    pub fn ground(&self, app: &App) -> Color {
        Colors::of(app, self.now).ground()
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
        // Most cells are about twice as high as wide.
        app.cell = Session::cell().unwrap_or(Size::new(1, 2));
        app.screen = area;
        app.settle_song();
        app.placed = app.place(app.tab, &app.hidden, Some(app.focus));
        app.settle_focus();
        app.settle_menu();
        let waits = [app.tend_wave(), app.tend_disk(), app.tend_tuning()];
        self.rest = waits.into_iter().flatten().min();
        app.tend_notes();
        app.tend_lyrics();
        app.tend_edges();

        let subject = app.subject().cloned();
        let shown = subject.as_ref().and_then(|song| app.arts.shown(song));
        // The cover of its record is there first, but a file from elsewhere may
        // carry another.
        let own = |song: &Song| Want::new(song, app.arts.own(song), None);
        self.now = shown.map_or(self.now, |art| art.tint);
        let colors = Colors::of(app, self.now);
        let window = Style::new().fg(colors.text).bg(colors.ground());
        f.buffer_mut().set_style(area, window);

        let (mut hits, mut row) = (Vec::new(), None);
        // The colour of the window, also where no sleeve shows.
        let mut wants: Vec<Want> = subject.iter().map(|song| own(song)).collect();
        let (mut lines, mut headings, mut sleeves) = (Lines::new(area), Vec::new(), Vec::new());
        for frame in &app.placed.frames {
            lines.around(*frame);
        }
        let mut canvas = Canvas {
            f,
            gallery: &self.gallery,
            arts: &app.arts,
            dots: app.settings.pictures.cell(),
            shape: app.cell,
            wants: &mut wants,
            sleeves: &mut sleeves,
            hits: &mut hits,
            row: &mut row,
            lines: &mut lines,
            headings: &mut headings,
            is_framed: false,
            colors,
            clip: area,
        };
        let keys = app.help.and_then(|_| help::Page::instead(app, &colors));
        let commands = match &app.typing {
            Some((Typing::Command, text)) => stands_in(app).map(|area| (area, text.clone())),
            _ => None,
        };
        let instead = keys.as_ref().map(|page| page.area);
        let instead = instead.or(commands.as_ref().map(|(area, _)| *area));
        let mut keys = keys;
        if app.browser.is_empty()
            && app.queue.len() == 0
            && app.phone.state.is_none()
            && app.typing.is_none()
            && app.help.is_none()
            && app.form.is_none()
            && app.menu.is_none()
            && app.blind.is_none()
            && app
                .browser
                .places()
                .iter()
                .all(|row| row.songs == 0 && !row.place.is_playlist())
        {
            no_music(&mut canvas, app, area);
            app.row = None;
            app.hits.clear();
            return;
        }
        let search = app.browser.search.is_some();
        // How the cover of what plays is painted.
        let mut cut = None;
        for spot in &app.placed.spots.clone() {
            let style = app.settings.pane(&spot.name).clone();
            canvas.clip = spot.area;
            canvas.is_framed = spot.is_framed;
            if instead == Some(spot.area) {
                if let Some(page) = keys.take() {
                    page.draw(&mut canvas);
                } else if let Some((area, text)) = &commands {
                    commands::draw(&mut canvas, app, *area, text);
                }
                continue;
            }
            match spot.pane {
                Pane::Tabs => tabs(&mut canvas, app, spot.area),
                Pane::Nav => phone::nav(&mut canvas, app, spot.area),
                Pane::Controls => phone::controls(&mut canvas, app, spot.area),
                Pane::Line => line(&mut canvas, app, spot.area),
                Pane::Cover => {
                    if let Some(song) = &subject {
                        cut = canvas.own_cover(song, stage::cover(&canvas, spot.area));
                        canvas.hit(Cells::of(spot.area), spot.area.y.into(), spot.area.height, Hit::Cover);
                    }
                }
                Pane::Title => stage::title(&mut canvas, app, &style, spot.area),
                Pane::Notes => notes::draw(&mut canvas, app, &style, spot.area),
                Pane::Lyrics => lyrics::draw(&mut canvas, app, &style, spot.area),
                Pane::Wave => stage::wave(&mut canvas, app, &style, spot.area),
                Pane::About => about::draw(&mut canvas, app, &style, spot.area),
                Pane::Tuning => tuning::draw(&mut canvas, app, &style, spot.area),
                Pane::Index => {
                    let (scroll, free) = (app.index_scroll, app.index_free);
                    app.index_scroll = index::draw(&mut canvas, app, &style, spot.area, scroll, free);
                }
                Pane::Records if search => records::found(&mut canvas, app, &style, spot.area),
                Pane::Records => {
                    let mut page = app.browser.browsing.scroll;
                    page.draw(&mut canvas, app, &style, spot);
                    app.browser.browsing.scroll = page;
                }
                Pane::Queue => {
                    let (scroll, free) = (app.queue_scroll, app.queue_free);
                    app.queue_scroll = next::draw(&mut canvas, app, &style, spot.area, scroll, free);
                }
            }
        }
        canvas.clip = area;
        let focus = app
            .placed
            .area(app.focus)
            .filter(|_| app.placed.focusable().count() > 1 && !app.is_phone_view());
        canvas.frame(instead.or(focus));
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
        match instead {
            Some(page) => {
                let page = page.outer(Margin::new(1, 1));
                canvas.step_back(
                    &app.placed,
                    Some(page),
                    app.row.filter(|_| app.help.is_none()).map(|(row, _)| row),
                );
            }
            None if app.help.is_some() => app.help = Some(help::draw_over(&mut canvas, app, area)),
            None => {
                if let Some((Typing::Command, text)) = &app.typing
                    && let Some(place) = commands::overlay(app)
                {
                    commands::draw_over(&mut canvas, app, place, text);
                }
            }
        }
        menu::draw(&mut canvas, app, area);
        form::draw(&mut canvas, app, area);
        blind::draw(&mut canvas, app, area);
        // The next cover, before it is on.
        let next = app.queue.upcoming().and_then(|at| app.queue.song(at));
        wants.extend(next.map(|song| Want::new(song, app.arts.shown(song), cut)));
        wants.extend(next.map(|song| Want::new(song, app.arts.own(song), None)));
        // Most covers are known as soon as what was kept of the folders has been
        // read, and need not be looked for in the songs.
        if !app.browser.is_empty() || app.reading.is_empty() {
            self.gallery.want(wants);
        }
        app.hits = hits;
    }
}

/// Whether something is typed that belongs into the last line. A search has its
/// own above what it finds, as long as that shows.
fn is_typing_below(app: &App) -> bool {
    match app.typing {
        Some((Typing::Search, _)) => app.placed.area(Pane::Records).is_none(),
        Some((Typing::Command, _)) => stands_in(app).is_none() && commands::overlay(app).is_none(),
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

/// Facts that belong together in one text, without those that are not known.
fn joined(facts: &[&str]) -> String {
    let known: Vec<&str> = facts.iter().copied().filter(|fact| !fact.is_empty()).collect();
    known.join(" · ")
}

fn counted(count: usize, of: &str) -> String {
    format!("{count} {of}{}", if count == 1 { "" } else { "s" })
}

/// The last line: what is being typed, else news, else how far reading has come.
fn line(c: &mut Canvas, app: &App, area: Rect) {
    let (at, y) = (Cells::of(area), area.y.into());
    if let Some((kind, text)) = app.typing.as_ref().filter(|_| is_typing_below(app)) {
        return typing(c, *kind, text, area);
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
    if let Some(work) = &app.at_work {
        let told = format!("Writing {} of {}", work.done, counted(work.all, "file"));
        return c.text(at, y, &told, c.colors.quiet);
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

fn typing(c: &mut Canvas, kind: Typing, typed: &Typed, area: Rect) {
    let sign = match kind {
        Typing::Search => "/",
        Typing::Command => ":",
    };
    let (shown, before) = typed.seen(usize::from(area.width).saturating_sub(2));
    let x = (1 + before as u16).min(area.width.saturating_sub(1));
    let line = Line::from_iter([
        Span::styled(sign, c.colors.quiet),
        Span::styled(shown.to_string(), c.colors.bright),
    ]);
    c.line(Cells::of(area), area.y.into(), line);
    c.f.set_cursor_position((area.x + x, area.y));
}

/// What stands in place of the lists while there is no song at all.
fn no_music(c: &mut Canvas, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let folders: Vec<String> = app.browser.open_folders().map(config::short).collect();
    let settings = config::short(&config::path());
    let status = match (app.reading.is_empty(), folders.is_empty()) {
        (true, false) => format!("No songs in {}", folders.join(", ")),
        (true, true) => "No songs in the library".into(),
        (false, _) => format!("Reading {}", folders.join(", ")),
    };
    let width = width(&status).clamp(46, 80) as u16;
    let pad = (area.width.saturating_sub(width) / 2).max(2.min(area.width / 8));
    let at = Cells::of(area).within(pad, pad);
    let accent = c.colors.accent(c.colors.now);
    let logo = if area.height >= 14 {
        c.size_of("mutty", 4, at.width)
    } else {
        0
    };
    let top = i32::from(area.y + area.height.saturating_sub(logo + 9) / 2);
    if logo > 0 {
        c.standing(at, top, "mutty", logo, bold(accent));
    }
    let y = top + i32::from(logo) + i32::from(logo > 0);
    c.text(at, y, &status, bold(c.colors.bright));
    if app.reading.is_empty() {
        c.text(at, y + 2, "Open a folder", c.colors.quiet);
        c.text(at, y + 3, "mutty ~/Music", accent);
        c.text(at, y + 5, &settings, c.colors.quiet);
        c.text(at, y + 6, "folders = [\"~/Music\"]", accent);
    }
    if app.message.is_some() {
        let last = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        c.f.render_widget(Clear, last);
        line(c, app, last);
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
}
