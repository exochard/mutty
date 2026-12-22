//! The page of keys, and the commands that no key stands for.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::{Colors, bold, line, row};
use crate::app::App;
use crate::command::{COMMANDS, Command, Spec, ViewChoice, specs};
use crate::text::width;

/// Width of one column of the page, and the most that keys take of it.
const PAGE: u16 = 84;
const KEYS: usize = 18;

/// A heading and what is on the left and on the right below it.
type Group = (&'static str, Vec<(String, String)>);

pub fn draw(f: &mut Frame, app: &mut App, colors: &Colors, area: Rect) {
    let mut groups: Vec<Group> = COMMANDS.iter().map(|(name, specs)| (*name, keys(app, specs))).collect();
    groups.push(("Commands", typed(app)));

    // Side by side when there is room, each group kept whole.
    let two = area.width >= PAGE * 2;
    let page = if two { PAGE } else { area.width };
    let tall = |groups: &[Group]| groups.iter().map(|(_, entries)| entries.len() + 2).sum::<usize>();
    let half = tall(&groups) / 2;
    let split = (0..groups.len()).find(|i| two && tall(&groups[..*i]) >= half);
    let second = groups.split_off(split.unwrap_or(groups.len()));
    let columns = [groups, second].map(|groups| lines(groups, page.into(), colors));

    let height = area.height.saturating_sub(2);
    let body = Rect { height, ..area };
    let longest = columns.iter().map(Vec::len).max().unwrap_or(0);
    let top = app.help.unwrap_or(0).min(longest.saturating_sub(height.into()));
    app.help = Some(top);
    for (i, lines) in (0..).zip(columns) {
        let x = body.x + i * page;
        let column = Rect { x, width: page, ..body }.intersection(body);
        for (y, line) in (0..height).zip(lines.into_iter().skip(top)) {
            f.render_widget(line, row(column, y));
        }
    }
    if app.message.is_some() {
        line(f, app, colors, row(area, area.height.saturating_sub(1)));
    } else if let Some((key, _)) = app.settings.keys.bound(|c| *c == Command::Back).into_iter().next() {
        let close = [Span::styled(key, colors.text), Span::styled(" close", colors.quiet)];
        f.render_widget(Line::from_iter(close), row(area, area.height.saturating_sub(1)));
    }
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
        lines.push(Line::styled(name, bold(colors.text)));
        for (mut left, right) in entries {
            for words in wrapped(&right, page.saturating_sub(room + 2)) {
                let blank = " ".repeat(room - width(&left));
                let left = Span::styled(std::mem::take(&mut left) + &blank, colors.text);
                lines.push(Line::from_iter([left, Span::styled(words, colors.quiet)]));
            }
        }
        lines.push(Line::default());
    }
    lines
}

/// Words that stand two blanks apart, on as many lines as they need.
fn wrapped(words: &str, room: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in words.split("  ") {
        match lines.last_mut() {
            Some(line) if width(line) + 2 + width(word) <= room => *line += &format!("  {word}"),
            _ => lines.push(word.to_string()),
        }
    }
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
