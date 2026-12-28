//! The page of keys. While it is open it takes the place of a list, so the song
//! stays in view.

use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};

use super::canvas::{Canvas, Cells, PAD, below};
use super::{Colors, bold, stand_ins};
use crate::app::App;
use crate::command::{Command, Spec, ViewChoice};
use crate::text::{fit, width};

/// Width of one column of the page at the least and at the most, the cells
/// between two of them, and the most that keys take of one.
const NARROW: u16 = 40;
const WIDE: u16 = 60;
const BETWEEN: u16 = 4;
const KEYS: usize = 18;
const NAME: &str = "Keys";
/// Around the text.
const FREE: Margin = Margin::new(PAD, 1);

/// A heading and what is on the left and on the right below it.
type Group = (&'static str, Vec<(String, String)>);

pub struct Page {
    pub area: Rect,
    /// Where its text goes.
    body: Rect,
    columns: Vec<Vec<Line<'static>>>,
}

/// Over the whole window but its last line, for one without a list that has the
/// room. Tells which row of it comes first.
pub fn draw_over(c: &mut Canvas, app: &App, window: Rect) -> usize {
    let whole = Rect {
        height: window.height.saturating_sub(1),
        ..window
    };
    let mut page = Page::new(whole, whole.inner(FREE), groups(app), &c.colors);
    page.body.x = whole.x + whole.width.saturating_sub(page.body.width) / 2;
    page.body.y = whole.y + whole.height.saturating_sub(page.body.height) / 2;
    page.area = page.body.outer(FREE).intersection(whole);
    let top = app.help.unwrap_or(0).min(page.hidden());
    c.step_back(&app.placed, None, None);
    let title = match page.hidden() {
        0 => NAME.into(),
        hidden => format!(
            "{NAME}  ·  {}–{} / {}",
            top + 1,
            top + usize::from(page.body.height),
            hidden + usize::from(page.body.height)
        ),
    };
    c.open_box(page.area, &title);
    page.text(c, top);
    top
}

fn groups(app: &App) -> Vec<Group> {
    app.command_groups()
        .into_iter()
        .map(|(name, specs)| (name, keys(app, &specs)))
        .filter(|(_, rows)| !rows.is_empty())
        .collect()
}

impl Page {
    /// In place of what comes next, or else of the largest list in which all of
    /// it can be read.
    pub fn instead(app: &App, colors: &Colors) -> Option<Self> {
        let groups = groups(app);
        stand_ins(app).into_iter().find_map(|spot| {
            let free = if spot.is_framed { spot.area } else { below(spot.area, 2) };
            let page = Page::new(spot.area, free.inner(FREE), groups.clone(), colors);
            (page.hidden() == 0 && !page.is_cut()).then_some(page)
        })
    }

    /// As one of the panes.
    pub fn draw(self, c: &mut Canvas) {
        c.heading(self.area, vec![Span::styled(NAME, bold(c.colors.bright))], Vec::new());
        self.text(c, 0);
    }

    fn new(area: Rect, body: Rect, mut groups: Vec<Group>, colors: &Colors) -> Self {
        // Side by side when there is room, each group kept whole.
        let two = body.width >= NARROW * 2 + BETWEEN;
        let wide = if two { (body.width - BETWEEN) / 2 } else { body.width };
        let tall = |groups: &[Group]| groups.iter().map(|(_, entries)| entries.len() + 2).sum::<usize>();
        let half = tall(&groups) / 2;
        let split = (1..groups.len())
            .filter(|_| two)
            .min_by_key(|i| tall(&groups[..*i]).abs_diff(half));
        let second = groups.split_off(split.unwrap_or(groups.len()));
        let columns = [groups, second].into_iter().filter(|groups| !groups.is_empty());
        let columns: Vec<_> = columns.map(|g| lines(g, wide.min(WIDE).into(), colors)).collect();

        let used = columns.iter().map(|lines| widest(lines) + BETWEEN).sum::<u16>();
        let high = columns.iter().map(Vec::len).max().unwrap_or(0) as u16;
        let body = Rect {
            width: used.saturating_sub(BETWEEN).min(body.width),
            height: high.min(body.height),
            ..body
        };
        Page { area, body, columns }
    }

    /// Whether some words had too little room.
    fn is_cut(&self) -> bool {
        let mut spans = self.columns.iter().flatten().flatten();
        self.body.width < NARROW || spans.any(|span| span.content.ends_with('…'))
    }

    /// Lines that do not fit.
    fn hidden(&self) -> usize {
        let longest = self.columns.iter().map(Vec::len).max().unwrap_or(0);
        longest.saturating_sub(self.body.height.into())
    }

    fn text(self, c: &mut Canvas, top: usize) {
        let mut column = Cells::of(self.body);
        for lines in self.columns {
            let next = widest(&lines) + BETWEEN;
            let rows = i32::from(self.body.y)..self.body.bottom().into();
            for (y, line) in rows.zip(lines.into_iter().skip(top)) {
                // Only a heading has one span. Keep it with the first binding below it.
                if self.body.height > 1 && y + 1 == i32::from(self.body.bottom()) && line.spans.len() == 1 {
                    break;
                }
                c.line(column, y, line);
            }
            column = column.within(next, 0);
        }
    }
}

fn widest(lines: &[Line]) -> u16 {
    lines.iter().map(Line::width).max().unwrap_or(0) as u16
}

/// The groups of one column.
fn lines(groups: Vec<Group>, page: usize, colors: &Colors) -> Vec<Line<'static>> {
    let lefts = groups
        .iter()
        .flat_map(|(_, entries)| entries)
        .map(|(left, _)| width(left));
    let room = lefts.max().unwrap_or(0) + 3;
    let mut lines = Vec::new();
    for (name, entries) in groups {
        lines.push(Line::from(Span::styled(name, bold(colors.accent(colors.now)))));
        for (left, right) in entries {
            let blank = " ".repeat(room - width(&left));
            let right = fit(&right, page.saturating_sub(room));
            lines.push(Line::from_iter([
                Span::styled(left + &blank, colors.text),
                Span::styled(right, colors.quiet),
            ]));
        }
        lines.push(Line::default());
    }
    lines.pop();
    lines
}

/// The keys bound to some commands and what they do. Keys that do the same share
/// a line while it has room. Those that lead to no other tab are left out.
fn keys(app: &App, specs: &[&Spec]) -> Vec<(String, String)> {
    let tabs = app.settings.tabs.len();
    let leads_nowhere = |c: &Command| match c {
        Command::View(ViewChoice::Number(n)) => tabs == 1 || *n > tabs,
        Command::View(ViewChoice::Cycle(_)) => tabs == 1,
        _ => false,
    };
    let mut entries: Vec<(String, String)> = Vec::new();
    for spec in specs {
        for (key, command) in app.keys().bound(|c| (spec.is)(c) && !leads_nowhere(c)) {
            let words = app
                .context()
                .description(command)
                .map_or_else(|| command.words(), String::from);
            let shares = |(keys, w): &&mut (String, String)| *w == words && width(keys) + 2 + width(&key) <= KEYS;
            match entries.iter_mut().find(shares) {
                Some((keys, _)) => *keys += &format!("  {key}"),
                None => entries.push((key, words)),
            }
        }
    }
    entries
}
