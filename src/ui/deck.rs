//! The song that plays: its name, the time as large digits, and the line from
//! the place it comes from to where it is heard.

use std::num::NonZeroU16;

use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::{Colors, bold, row, slot, sound, styled, two_sided};
use crate::app::{App, Hit};
use crate::layout::Pane;
use crate::template::Slot;
use crate::text::{clock as time, fit, width};

/// Lines of text, a large one over two rows when all of them fit that way.
pub fn title(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
    let lines = &app.settings.pane(Pane::Title).text;
    let large = lines.iter().filter(|l| l.large).count();
    let large = app.display.large_text && lines.len() + large <= area.height.into();
    let mut y = 0;
    for line in lines {
        let (left, right) = line.text.fill(|s| slot(app, s));
        let place = row(area, y);
        y += 1;
        if !line.large {
            two_sided(f, styled(colors, left), styled(colors, right), place);
            continue;
        }
        let text: String = left.into_iter().map(|(_, text)| text).collect();
        if large && !place.is_empty() {
            twice_as_large(f, &text, bold(colors.bright), Rect { height: 2, ..place });
            y += 1;
        } else {
            f.render_widget(Line::styled(fit(&text, place.width.into()), bold(colors.bright)), place);
        }
    }
}

/// kitty's text sizing protocol: one order writes the whole line, blanks
/// included, so nothing of a longer line before it is left.
fn twice_as_large(f: &mut Frame, text: &str, style: Style, area: Rect) {
    let room = area.width / 2;
    let text = fit(text, room.into());
    let blank = " ".repeat(usize::from(room).saturating_sub(width(&text)));
    let Some(wide) = NonZeroU16::new(room * 2) else { return };
    let covered = Rect {
        width: wide.get(),
        ..area
    }
    .intersection(f.area());
    // The order covers these cells, so they must not be written themselves.
    for place in covered.positions() {
        f.buffer_mut()[place].set_diff_option(CellDiffOption::Skip);
    }
    f.buffer_mut()[area.as_position()]
        .set_symbol(&format!("\x1b]66;s=2;{text}{blank}\x1b\\"))
        .set_style(style)
        .set_diff_option(CellDiffOption::ForcedWidth(wide));
}

/// Three by five dots each, a row of dots in three bits.
const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7],
    [6, 2, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 1, 1, 1],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
];
const COLON: [u8; 5] = [0, 1, 0, 1, 0];

/// How far the song is, against the right edge, and what else there is to say
/// about it on the line below.
pub fn clock(f: &mut Frame, app: &App, colors: &Colors, area: Rect) {
    if app.subject().is_none() {
        return;
    }
    let now = time(app.playback.position());
    let style = match app.playback.is_playing() && !app.playback.paused {
        true => Style::from(colors.text),
        false => colors.quiet,
    };
    let letters: Vec<([u8; 5], u16)> = now
        .chars()
        .map(|c| c.to_digit(10).map_or((COLON, 1), |d| (DIGITS[d as usize], 3)))
        .collect();
    let long = |dot: u16| letters.iter().map(|(_, dots)| dots * dot + 1).sum::<u16>() - 1;
    let Some(dot) = [2, 1]
        .into_iter()
        .find(|dot| long(*dot) <= area.width && area.height >= 5)
    else {
        let state = Span::styled(format!("{}   ", slot(app, Slot::State)), colors.quiet);
        let of = Span::styled(format!(" / {}", time(app.length())), colors.quiet);
        let mut line = Line::from_iter([Span::styled(now, bold(style)), of]);
        if line.width() > area.width.into() {
            line.spans.pop();
        } else if line.width() + state.width() <= area.width.into() {
            line.spans.insert(0, state);
        }
        return f.render_widget(line.right_aligned(), row(area, 0));
    };
    if let Some(line) = app.settings.pane(Pane::Clock).text.first() {
        let below = Rect {
            x: area.right() - long(dot),
            width: long(dot),
            ..row(area, 5)
        };
        let (left, right) = line.text.fill(|s| slot(app, s));
        two_sided(f, styled(colors, left), styled(colors, right), below.intersection(area));
    }
    let mut x = area.right() - long(dot);
    for (rows, dots) in letters {
        for (y, bits) in (area.y..).zip(rows) {
            for i in (0..dots).filter(|i| bits >> (dots - 1 - i) & 1 == 1) {
                for x in x + i * dot..x + (i + 1) * dot {
                    let digits = app.settings.symbols.digits;
                    f.buffer_mut()[(x, y)].set_char(digits).set_style(style);
                }
            }
        }
        x += dots * dot + 1;
    }
}

/// From the place that holds the song into the wave, and from there to both
/// meters, lit while it plays.
pub fn wire(f: &mut Frame, app: &App, colors: &Colors) {
    let area = |wanted: Pane| app.placed.panes.iter().find(|(pane, _)| *pane == wanted);
    let Some((_, wave)) = area(Pane::Wave).filter(|_| app.settings.pane(Pane::Wave).wire) else {
        return;
    };
    let (time, line) = (sound::timeline(app, *wave), sound::middle(*wave));
    let color = match app.playback.is_playing() && !app.playback.paused {
        true => colors.accent,
        false => colors.line,
    };
    let [lies, stands, top_left, top_right, bottom_left, bottom_right, parts] = app.settings.symbols.lines;
    let mut put = |x: u16, y: u16, symbol: char| {
        f.buffer_mut()[(x, y)].set_char(symbol).set_style(color);
    };

    let output = area(Pane::Output).map(|(_, area)| *area);
    let is_next = |to: &Rect| to.x == wave.right() && to.height >= 3 && to.width > 1 && sound::middle(*to) == line;
    if let Some(to) = output.filter(is_next) {
        (time.right()..to.x).for_each(|x| put(x, line, lies));
        put(to.x, line, parts);
        for (y, corner) in [(line - 1, top_left), (line + 1, bottom_left)] {
            put(to.x, y, corner);
            put(to.x + 1, y, lies);
        }
    }

    let place = match app.subject() {
        Some(song) => app.browser.place_of(song),
        None => Some(app.browser.place.at),
    };
    let place = place.map(|at| Hit::Row(Pane::Places, at));
    let Some((from, _)) = app.hits.iter().find(|(_, hit)| Some(*hit) == place) else {
        return;
    };
    if wave.x < from.right() + 2 || time.x == wave.x {
        return;
    }
    // Across from the place, along beside the wave, and into it.
    let (start, turn) = (from.y, wave.x - 1);
    let along = Rect::new(turn, start.min(line), 1, start.abs_diff(line) + 1);
    let across = Rect::new(from.right(), start, turn - from.right(), 1);
    let crosses = |(_, r): &(Pane, Rect)| r.intersects(along) || r.intersects(across);
    if app.placed.panes.iter().any(crosses) {
        return;
    }
    (across.left()..across.right()).for_each(|x| put(x, start, lies));
    for y in along.top()..along.bottom() {
        let symbol = match y {
            _ if start == line => lies,
            y if y == start && start < line => top_right,
            y if y == start => bottom_right,
            y if y == line && start < line => bottom_left,
            y if y == line => top_left,
            _ => stands,
        };
        put(turn, y, symbol);
    }
    (wave.x..time.x).for_each(|x| put(x, line, lies));
}
