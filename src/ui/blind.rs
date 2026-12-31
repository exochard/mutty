//! The blind test. A and B, of which one sounds, have the window to themselves:
//! whatever else is shown says something of the tuning. At the end comes what was
//! picked.

use ratatui::layout::Rect;
use ratatui::style::Style;

use super::canvas::{Canvas, Cells, PAD, Stretch};
use super::{bold, letters};
use crate::app::{App, BlindPart, Hit};
use crate::blind::Blind;
use crate::text::width;

/// Cells of the questions at the least, and rows with a sleeve beside them, which
/// grows with the window. Where that has too little room there is no sleeve.
const WIDE: u16 = 62;
const HIGH: std::ops::RangeInclusive<u16> = 24..=34;
const LOW: u16 = 23;
/// Rows of what was picked, with the box around it.
const RESULT: u16 = 17;
const GAP: u16 = 5;
/// Rows of the letters in the title, and of A and B.
const TITLE: u16 = 4;
const LETTER: u16 = 8;
/// The least cells between two things that can be done.
const APART: u16 = 3;

type End = (&'static str, &'static str, BlindPart);
const HEAR: [End; 3] = [
    ("This one", "enter", BlindPart::Pick),
    ("No difference", "space", BlindPart::Neither),
    ("End", "esc", BlindPart::End),
];
const DONE: [End; 2] = [
    ("Use it", "enter", BlindPart::Pick),
    ("Leave it", "esc", BlindPart::End),
];
const NOTHING: [End; 1] = [("Close", "esc", BlindPart::End)];

pub fn draw(c: &mut Canvas, app: &App, window: Rect) {
    let Some(blind) = &app.blind else { return };
    // Nothing behind it can be clicked.
    c.hits.clear();
    c.clip = window;
    // Rows more that an answer has where fingers give it, unless they would go
    // over what is above.
    let more = match app.settings.touch.is_on() && window.height >= RESULT + 2 {
        true => 2,
        false => 0,
    };
    if blind.is_over {
        let (width, height) = (
            (WIDE + 2 + 2 * PAD).min(window.width),
            (RESULT + more).min(window.height),
        );
        c.step_back(&app.placed, None, None);
        let area = Rect {
            x: window.x + (window.width - width) / 2,
            y: window.y + (window.height - height) / 2,
            width,
            height,
        };
        let area = c.open_box(area, "Blind test");
        c.clip = area;
        return result(c, blind, more, Cells::of(area).within(PAD, PAD), i32::from(area.y) + 1);
    }
    let area = c.open_box(window, "Blind test");
    let ground = Style::new().bg(c.colors.ground());
    c.f.buffer_mut().set_style(window, ground);
    let room = Cells::of(area).within(PAD, PAD);
    // The questions are as wide as the sleeve.
    let wide = |rows: u16| c.sleeve_width(rows).max(WIDE);
    let fits = |rows: &u16| rows + 2 <= area.height && c.sleeve_width(*rows) + GAP + wide(*rows) <= room.width;
    let sleeve = HIGH.rev().find(fits);
    let beside = sleeve.map_or(0, |rows| c.sleeve_width(rows) + GAP);
    // What a low window has no room for is the space between.
    let high = sleeve.unwrap_or(LOW.min(area.height));
    let all = (beside + sleeve.map_or(WIDE, wide)).min(room.width);
    let all = Cells {
        x: room.x + (room.width - all) / 2,
        width: all,
    };
    let y = i32::from(area.y + (area.height - high) / 2);
    if let Some((rows, song)) = sleeve.zip(blind.song()) {
        c.sleeve(song, all.x, y, rows, false);
    }
    question(c, app, (blind, more), all.within(beside, 0), (y, high));
}

fn question(c: &mut Canvas, app: &App, (blind, more): (&Blind, u16), text: Cells, (y, high): (i32, u16)) {
    let (asked, all) = blind.count();
    let Some((song, side)) = blind.song().zip(blind.side()) else {
        c.text(text, y, "Listening to your songs…", c.colors.quiet);
        ends(c, more, &HEAR[2..], text, y + i32::from(high) - 1);
        return;
    };
    c.standing(text, y, &song.title, TITLE, bold(c.colors.bright));
    let by = y + i32::from(TITLE);
    let count = format!("{asked} of {all}");
    c.text(
        text.within(0, width(&count) as u16 + 2),
        by,
        &song.artist,
        c.colors.quiet,
    );
    c.at_right(text, by, &count, c.colors.quiet);
    // From below: what can be done, a free row, the line, a free row.
    let mut bottom = y + i32::from(high) - 1;
    bottom = ends(c, more, &HEAR, text, bottom) - 2;
    let line = Stretch {
        secs: 1.0,
        color: c.colors.line,
        lit: Some((blind.progress(), c.colors.accent(c.colors.now))),
    };
    // A low window has no free rows around A and B, and a lower one no line.
    // Which of them sounds has to show before one is picked.
    let top = if by + 2 < bottom { by + 2 } else { by + 1 };
    if bottom > by + 1 {
        c.stretches(text, bottom, app.settings.symbols.line, &[line]);
    }
    // The answers begin two rows below the line.
    if top > bottom + 1 {
        return;
    }
    let rows = (bottom - 1 - top).max(1) as u16;
    let field = text.width.saturating_sub(2) / 2;
    for (at, letter) in ["A", "B"].into_iter().enumerate() {
        let x = if at == 0 { text.x } else { text.end() - field };
        let place = Cells { x, width: field };
        let is_heard = at == side;
        let look = if is_heard { c.colors.cursor() } else { c.colors.quiet };
        c.fill(
            place,
            top,
            rows,
            if is_heard {
                look
            } else {
                Style::new().bg(c.colors.sheet())
            },
        );
        let size = c.size_of(letter, LETTER.min(rows), field);
        let inner = place.within(field.saturating_sub(size) / 2, 0);
        // Capitals leave the rows below their line free.
        let tall = size - letters::below(size);
        c.large(
            inner,
            top + i32::from(rows.saturating_sub(tall) / 2),
            letter,
            size,
            look,
        );
        c.hit(place, top, rows, Hit::Blind(BlindPart::Side(at)));
    }
}

fn result(c: &mut Canvas, blind: &Blind, more: u16, text: Cells, y: i32) {
    let findings = blind.findings();
    let steady: Vec<String> = findings
        .iter()
        .filter_map(|finding| {
            let version = &finding.versions[finding.steady?];
            Some(match finding.question {
                crate::blind::Question::Tuned => version.clone(),
                question => format!("{} {version}", question.label()),
            })
        })
        .collect();
    let told = match steady.is_empty() {
        true => "Nothing changes".to_string(),
        false => {
            let told = steady.join(", ");
            let first = told.chars().next().map(|first| first.to_uppercase().to_string());
            first.unwrap_or_default() + &told[1..]
        }
    };
    c.standing(text, y, &told, TITLE, bold(c.colors.bright));
    let (answered, (_, all)) = (blind.answered(), blind.count());
    let by = y + i32::from(TITLE);
    c.text(text, by, &format!("{answered} of {all} answered"), c.colors.quiet);
    // In a low window the way out stays, and the last of the picks do not show.
    let all: &[End] = if steady.is_empty() { &NOTHING } else { &DONE };
    let last = (by + 8 + i32::from(more)).min(i32::from(c.clip.bottom()) - 1);
    let first = ends(c, more, all, text, last);
    // Room for the longest label and the space after it.
    let label = (text.width / 4).clamp(9, 10);
    let column = text.width.saturating_sub(label) / 3;
    // The widest name of each version, and with it a space, the picks and a space.
    let widest = |at: usize| findings.iter().map(|finding| width(&finding.versions[at]) as u16).max();
    let mut names = [widest(0).unwrap_or(0), widest(1).unwrap_or(0), width("same") as u16];
    let most = names.into_iter().max().unwrap_or(0);
    let mut columns = [column; 3];
    let mut shown = 3;
    if most + 3 <= column {
        names = [most; 3];
    } else {
        // Each as wide as it has to be, and without the last where that is too much.
        columns = names.map(|name| name + 3);
        if label + columns.iter().sum::<u16>() - 1 > text.width {
            shown = 2;
        }
    }
    for (finding, y) in findings.iter().zip(by + 2..first) {
        c.text(text, y, finding.question.label(), c.colors.quiet);
        let [less, more] = &finding.versions;
        let mut x = label;
        for (at, name) in [less.as_str(), more, "same"].into_iter().enumerate().take(shown) {
            let place = text.within(x, 0);
            x += columns[at];
            let look = match finding.steady == Some(at) {
                true => bold(c.colors.accent(c.colors.now)),
                false => c.colors.text.into(),
            };
            c.text(place, y, name, look);
            c.text(place.within(names[at] + 1, 0), y, &finding.picks[at].to_string(), look);
        }
    }
}

/// What can be done, side by side with the keys for it, or one below the other
/// where they do not fit. With `more` rows they are buttons for fingers. Ends with
/// a row, and tells the first.
fn ends(c: &mut Canvas, more: u16, all: &[End], text: Cells, last: i32) -> i32 {
    let mut left = all.len() as u16;
    let names = all.iter().map(|end| width(end.0) as u16).sum::<u16>();
    if more > 0 && names + left - 1 <= text.width {
        let first = last - i32::from(more);
        // Each has its name, and as much of what is over as the others.
        let mut over = text.width - (names + left - 1);
        let mut x = text.x;
        for (label, _, part) in all {
            let share = over / left;
            (over, left) = (over - share, left - 1);
            let place = Cells {
                x,
                width: width(label) as u16 + share,
            };
            x += place.width + 1;
            let look = c.colors.resting().fg(c.colors.text);
            c.fill(place, first, more + 1, look);
            let free = place.width.saturating_sub(width(label) as u16) / 2;
            c.text(place.within(free, 0), first + i32::from(more / 2), label, look);
            c.hit(place, first, more + 1, Hit::Blind(*part));
        }
        return first;
    }
    let wide = |(label, key, _): &End| (width(label) + 1 + width(key)) as u16;
    let across = all.iter().map(|end| wide(end) + APART).sum::<u16>() - APART;
    let is_row = across <= text.width;
    let first = if is_row { last } else { last + 1 - all.len() as i32 };
    let (mut at, mut y) = (text, first);
    for end in all {
        let (label, key, part) = end;
        let place = Cells {
            width: wide(end).min(at.width),
            ..at
        };
        c.text(place, y, label, c.colors.text);
        c.text(place.within(width(label) as u16 + 1, 0), y, key, c.colors.quiet);
        c.hit(place, y, 1, Hit::Blind(*part));
        match is_row {
            true => at = at.within(place.width + APART, 0),
            false => y += 1,
        }
    }
    first
}
