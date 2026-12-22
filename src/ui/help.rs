//! The page of keys, and the commands that no key stands for. It lies over the
//! largest pane, so the song stays in view.

use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Clear;

use super::{Colors, bold, row};
use crate::app::App;
use crate::command::{COMMANDS, Command, Spec, ViewChoice, specs};
use crate::text::{width, wrap};

/// Width of one column of the page at the least and at the most, and the most
/// that keys take of a column.
const NARROW: u16 = 46;
const WIDE: u16 = 66;
const KEYS: usize = 18;

/// A heading and what is on the left and on the right below it.
type Group = (&'static str, Vec<(String, String)>);

pub struct Page {
    area: Rect,
    /// Cells from one column to the next.
    wide: u16,
    columns: [Vec<Line<'static>>; 2],
}

impl Page {
    /// Over the largest pane, or where that is too small over the whole window
    /// but its last line.
    pub fn new(app: &mut App, colors: &Colors, window: Rect) -> Self {
        let mut groups: Vec<Group> = COMMANDS.iter().map(|(name, specs)| (*name, keys(app, specs))).collect();
        groups.push(("Commands", typed(app)));
        let panes = app.placed.panes.iter().map(|(_, area)| *area);
        let largest = panes.max_by_key(|area| area.area());
        let whole = Rect {
            height: window.height.saturating_sub(1),
            ..window
        };
        let over = |area: Rect| Page::over(area, groups.clone(), colors);
        let reads_well = |page: &Page| page.is_whole() && page.wide >= NARROW;
        let page = largest.map(over).filter(reads_well).unwrap_or_else(|| over(whole));
        app.help_goes_on = !page.is_whole();
        app.help = app.help.map(|top| top.min(page.hidden()));
        page
    }

    fn over(area: Rect, mut groups: Vec<Group>, colors: &Colors) -> Self {
        // Side by side when there is room, each group kept whole.
        let room = body(area).width;
        let two = room >= NARROW * 2;
        let wide = if two { (room / 2).min(WIDE) } else { room };
        let tall = |groups: &[Group]| groups.iter().map(|(_, entries)| entries.len() + 2).sum::<usize>();
        let half = tall(&groups) / 2;
        let split = (0..groups.len()).find(|i| two && tall(&groups[..*i]) >= half);
        let second = groups.split_off(split.unwrap_or(groups.len()));
        Page {
            area,
            wide,
            columns: [groups, second].map(|groups| lines(groups, wide.into(), colors)),
        }
    }

    /// Lines that do not fit.
    fn hidden(&self) -> usize {
        let longest = self.columns.iter().map(Vec::len).max().unwrap_or(0);
        longest.saturating_sub(body(self.area).height.into())
    }

    fn is_whole(&self) -> bool {
        self.hidden() == 0
    }

    pub fn draw(self, f: &mut Frame, app: &mut App, colors: &Colors) {
        // Nothing below the page can be clicked.
        app.hits.retain(|(area, _)| !area.intersects(self.area));
        f.render_widget(Clear, self.area);
        f.buffer_mut()
            .set_style(self.area, Style::new().fg(colors.text).bg(colors.panel));
        let heading = row(self.area, 0);
        f.buffer_mut().set_style(heading, Style::new().bg(colors.band));
        f.render_widget(
            Span::styled("Keys", bold(colors.bright)),
            heading.inner(Margin::new(1, 0)),
        );
        let body = body(self.area);
        let top = app.help.unwrap_or(0);
        for (i, lines) in (0..).zip(self.columns) {
            let x = body.x + i * self.wide;
            let column = Rect {
                x,
                width: self.wide,
                ..body
            };
            for (y, line) in (0..body.height).zip(lines.into_iter().skip(top)) {
                f.render_widget(line, row(column.intersection(body), y));
            }
        }
    }
}

/// Below the heading and a free line, with as much free at the end.
fn body(page: Rect) -> Rect {
    let inner = page.inner(Margin::new(1, 1));
    Rect {
        y: inner.y + 1,
        ..inner
    }
    .intersection(inner)
}

/// The groups of one column. A list of words that is too long goes on below.
fn lines(groups: Vec<Group>, page: usize, colors: &Colors) -> Vec<Line<'static>> {
    let lefts = groups
        .iter()
        .flat_map(|(_, entries)| entries)
        .map(|(left, _)| width(left));
    let room = lefts.max().unwrap_or(0) + 3;
    let mut lines = Vec::new();
    for (name, entries) in groups {
        lines.push(Line::styled(name, bold(colors.heading)));
        for (mut left, right) in entries {
            for words in wrap(&right, "  ", page.saturating_sub(room + 2)) {
                let blank = " ".repeat(room - width(&left));
                let left = Span::styled(std::mem::take(&mut left) + &blank, colors.text);
                lines.push(Line::from_iter([left, Span::styled(words, colors.quiet)]));
            }
        }
        lines.push(Line::default());
    }
    lines.pop();
    lines
}

/// The keys bound to some commands and what they do. Keys that do the same share
/// a line while it has room. Those for tabs that do not exist are left out.
fn keys(app: &App, specs: &[Spec]) -> Vec<(String, String)> {
    let tabs = app.settings.tabs.len();
    let leads_nowhere = |c: &Command| matches!(c, Command::View(ViewChoice::Number(n)) if *n > tabs);
    let mut entries: Vec<(String, String)> = Vec::new();
    for spec in specs {
        for (key, command) in app.settings.keys.bound(|c| (spec.is)(c) && !leads_nowhere(c)) {
            let words = command.words();
            let shares = |(keys, w): &&mut (String, String)| *w == words && width(keys) + 2 + width(&key) <= KEYS;
            match entries.iter_mut().find(shares) {
                Some((keys, _)) => *keys += &format!("  {key}"),
                None => entries.push((key, words)),
            }
        }
    }
    entries
}

/// Commands with a word that no key stands for, and the words they take.
fn typed(app: &App) -> Vec<(String, String)> {
    let has_key = |line: String| {
        let command: Result<Command, _> = line.parse();
        command.is_ok_and(|wanted| !app.settings.keys.bound(|c| *c == wanted).is_empty())
    };
    let entry = |spec: &Spec| {
        let takes = app.takes(spec);
        let keyed = spec.lines(&takes).all(has_key);
        (!keyed).then(|| (format!(":{}", spec.name), takes.join("  ")))
    };
    specs().filter_map(entry).collect()
}
