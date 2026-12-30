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
    if blind.is_over {
        let (width, height) = ((WIDE + 2 + 2 * PAD).min(window.width), 17.min(window.height));
        c.step_back(&app.placed, None, None);
        let area = Rect {
            x: window.x + (window.width - width) / 2,
            y: window.y + (window.height - height) / 2,
            width,
            height,
        };
        let area = c.open_box(area, "Blind test");
        c.clip = area;
        return result(c, blind, Cells::of(area).within(PAD, PAD), i32::from(area.y) + 1);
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
    question(c, app, blind, all.within(beside, 0), (y, high));
}

fn question(c: &mut Canvas, app: &App, blind: &Blind, text: Cells, (y, high): (i32, u16)) {
    let (asked, all) = blind.count();
    let Some((song, side)) = blind.song().zip(blind.side()) else {
        c.text(text, y, "Listening to your songs…", c.colors.quiet);
        ends(c, &HEAR[2..], text, y + i32::from(high) - 1);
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
    bottom = ends(c, &HEAR, text, bottom) - 2;
    let line = Stretch {
        secs: 1.0,
        color: c.colors.line,
        lit: Some((blind.progress(), c.colors.accent(c.colors.now))),
    };
    c.stretches(text, bottom, app.settings.symbols.line, &[line]);
    let top = by + 2;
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

fn result(c: &mut Canvas, blind: &Blind, text: Cells, y: i32) {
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
    let label = 10.min(text.width / 4);
    let column = (text.width - label) / 3;
    for (finding, y) in findings.iter().zip(by + 2..) {
        c.text(text, y, finding.question.label(), c.colors.quiet);
        let [less, more] = &finding.versions;
        for (at, name) in [less.as_str(), more, "same"].into_iter().enumerate() {
            let place = Cells {
                x: text.x + label + column * at as u16,
                width: column - 1,
            };
            let look = match finding.steady == Some(at) {
                true => bold(c.colors.accent(c.colors.now)),
                false => c.colors.text.into(),
            };
            c.text(place, y, name, look);
            c.text(place.within(8, 0), y, &finding.picks[at].to_string(), look);
        }
    }
    ends(c, if steady.is_empty() { &NOTHING } else { &DONE }, text, by + 8);
}

/// What can be done, side by side with the keys for it, or one below the other
/// where they do not fit. The last row, and tells the first.
fn ends(c: &mut Canvas, all: &[End], text: Cells, last: i32) -> i32 {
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
