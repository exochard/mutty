//! The page of keys, and the commands that no key stands for. It lies over the
//! largest pane and is no larger than it has to be, so the song stays in view.

use ratatui::layout::{Margin, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::canvas::{Canvas, Cells};
use super::{Colors, bold};
use crate::app::App;
use crate::command::{COMMANDS, Command, Spec, ViewChoice, specs};
use crate::text::{width, wrap};

/// Width of one column of the page at the least and at the most, the cells
/// between two of them, and the most that keys take of one.
const NARROW: u16 = 40;
const WIDE: u16 = 60;
const BETWEEN: u16 = 6;
const KEYS: usize = 18;
/// Around the text where there is room, and where there is little.
const ROOMY: Margin = Margin::new(4, 2);
const TIGHT: Margin = Margin::new(2, 1);

/// A heading and what is on the left and on the right below it.
type Group = (&'static str, Vec<(String, String)>);

struct Page {
    area: Rect,
    /// Where its text goes.
    body: Rect,
    columns: Vec<Vec<Line<'static>>>,
}

/// Over the largest pane, or where that is too small over the whole window but
/// its last line.
pub fn draw(c: &mut Canvas, app: &mut App, window: Rect) {
    let mut groups: Vec<Group> = COMMANDS.iter().map(|(name, specs)| (*name, keys(app, specs))).collect();
    groups.push(("Commands", typed(app)));
    let largest = app.placed.0.iter().map(|spot| spot.area).max_by_key(|area| area.area());
    let whole = Rect {
        height: window.height.saturating_sub(1),
        ..window
    };
    let page = largest.and_then(|area| {
        let pages = [ROOMY, TIGHT].map(|margin| Page::over(area, margin, groups.clone(), &c.colors));
        pages
            .into_iter()
            .find(|page| page.hidden() == 0 && page.body.width >= NARROW)
    });
    let page = page.unwrap_or_else(|| Page::over(whole, TIGHT, groups, &c.colors));
    let top = app.help.unwrap_or(0).min(page.hidden());
    app.help = Some(top);
    c.step_back(app.placed.lists().map(|spot| spot.area), None);
    page.draw(c, top);
}

impl Page {
    fn over(area: Rect, margin: Margin, mut groups: Vec<Group>, colors: &Colors) -> Self {
        let body = area.inner(margin);
        // Side by side when there is room, each group kept whole.
        let two = body.width >= NARROW * 2 + BETWEEN;
        let wide = if two { (body.width - BETWEEN) / 2 } else { body.width };
        let tall = |groups: &[Group]| groups.iter().map(|(_, entries)| entries.len() + 2).sum::<usize>();
        let half = tall(&groups) / 2;
        let split = (0..groups.len()).find(|i| two && tall(&groups[..*i]) >= half);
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
        Page {
            area: body.outer(margin).intersection(area),
            body,
            columns,
        }
    }

    /// Lines that do not fit.
    fn hidden(&self) -> usize {
        let longest = self.columns.iter().map(Vec::len).max().unwrap_or(0);
        longest.saturating_sub(self.body.height.into())
    }

    fn draw(self, c: &mut Canvas, top: usize) {
        c.clear(self.area, Style::new().fg(c.colors.text).bg(c.colors.panel));
        let mut column = Cells::of(self.body);
        for lines in self.columns {
            let next = widest(&lines) + BETWEEN;
            let rows = i32::from(self.body.y)..self.body.bottom().into();
            for (y, line) in rows.zip(lines.into_iter().skip(top)) {
                c.line(column, y, line);
            }
            column = column.within(next, 0);
        }
    }
}

fn widest(lines: &[Line]) -> u16 {
    lines.iter().map(Line::width).max().unwrap_or(0) as u16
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
        lines.push(Line::from(Span::styled(name, bold(colors.bright))));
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
/// a line while it has room. Those that lead to no other tab are left out.
fn keys(app: &App, specs: &[Spec]) -> Vec<(String, String)> {
    let tabs = app.settings.tabs.len();
    let leads_nowhere = |c: &Command| match c {
        Command::View(ViewChoice::Number(n)) => tabs == 1 || *n > tabs,
        Command::View(ViewChoice::Cycle(_)) => tabs == 1,
        _ => false,
    };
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
        let is_needed = !spec.lines(&takes).all(has_key) && (spec.name != "view" || app.settings.tabs.len() > 1);
        is_needed.then(|| (format!(":{}", spec.name), takes.join("  ")))
    };
    specs().filter_map(entry).collect()
}
