//! Touch navigation and transport bars for narrow phone screens.

use ratatui::layout::Rect;
use ratatui::style::Style;

use super::bold;
use super::canvas::{Canvas, Cells};
use crate::app::{App, Hit, PhoneControl, PhoneNav, PhonePage};
use crate::layout::Pane;
use crate::text::{fit, width};

struct Button<'a> {
    label: &'a str,
    style: Style,
    fill: Option<Style>,
    hit: Hit,
}

/// Top navigation bar: switches between Places, Library, Next and Search on the
/// main screen, or Back, Lyrics, Compare/Tune and Next on the song screen.
pub fn nav(c: &mut Canvas, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let cursor = c.colors.cursor();
    let accent = c.colors.accent(c.colors.now);
    let buttons = if app.song.is_some() {
        let lyrics_on = !app.hidden.contains(Pane::Lyrics.name());
        let (tune_label, tune_on, tune_hit) = if app.tuning.is_on {
            ("Compare", app.tuning.is_raw, PhoneNav::Compare)
        } else {
            ("Tune", false, PhoneNav::Compare)
        };
        vec![
            Button {
                label: "‹ Back",
                style: bold(c.colors.text),
                fill: None,
                hit: Hit::Nav(PhoneNav::Back),
            },
            Button {
                label: "Lyrics",
                style: if lyrics_on { bold(cursor) } else { c.colors.text.into() },
                fill: lyrics_on.then_some(cursor),
                hit: Hit::Nav(PhoneNav::Lyrics),
            },
            Button {
                label: tune_label,
                style: if tune_on {
                    bold(cursor)
                } else if app.tuning.is_on {
                    bold(accent)
                } else {
                    c.colors.quiet
                },
                fill: tune_on.then_some(cursor),
                hit: Hit::Nav(tune_hit),
            },
            Button {
                label: "Next",
                style: c.colors.text.into(),
                fill: None,
                hit: Hit::Nav(PhoneNav::Queue),
            },
        ]
    } else {
        let searching = app.browser.search.is_some();
        let active = app.phone_page;
        let tab = |page: PhonePage, label: &'static str, nav: PhoneNav| {
            let on = !searching && active == page;
            Button {
                label,
                style: if on { bold(cursor) } else { c.colors.text.into() },
                fill: on.then_some(cursor),
                hit: Hit::Nav(nav),
            }
        };
        vec![
            tab(PhonePage::Places, "Places", PhoneNav::Places),
            tab(PhonePage::Library, "Library", PhoneNav::Library),
            tab(PhonePage::Queue, "Next", PhoneNav::Queue),
            Button {
                label: if searching { "✕ Search" } else { "Search" },
                style: if searching { bold(cursor) } else { c.colors.text.into() },
                fill: searching.then_some(cursor),
                hit: Hit::Nav(PhoneNav::Search),
            },
        ]
    };
    bar(c, area, &buttons);
}

/// Bottom thumb-zone transport bar: previous, play/pause, next, tuning,
/// favorite and menu.
pub fn controls(c: &mut Canvas, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let accent = c.colors.accent(c.colors.now);
    let playing = app.playback.is_running();
    let play_label = if playing { "⏸" } else { "▶" };
    let play_style = if playing { bold(accent) } else { bold(c.colors.bright) };
    let (tune_label, tune_style) = match (app.tuning.is_on, app.tuning.is_raw) {
        (true, true) => ("raw", bold(c.colors.bright)),
        (true, false) => ("S", bold(accent)),
        (false, _) => ("S", c.colors.quiet),
    };
    let is_fav = app
        .subject()
        .filter(|_| !app.phone.is_live())
        .is_some_and(|song| app.browser.listening.favorite(&song.path));
    let fav_label = app.settings.symbols.favorite.as_str();
    let fav_style = if is_fav { bold(accent) } else { c.colors.quiet };
    let buttons = [
        Button {
            label: "‹‹",
            style: c.colors.text.into(),
            fill: None,
            hit: Hit::Control(PhoneControl::Previous),
        },
        Button {
            label: play_label,
            style: play_style,
            fill: None,
            hit: Hit::Control(PhoneControl::PlayPause),
        },
        Button {
            label: "››",
            style: c.colors.text.into(),
            fill: None,
            hit: Hit::Control(PhoneControl::Next),
        },
        Button {
            label: tune_label,
            style: tune_style,
            fill: None,
            hit: Hit::Control(PhoneControl::Tune),
        },
        Button {
            label: fav_label,
            style: fav_style,
            fill: None,
            hit: Hit::Control(PhoneControl::Favorite),
        },
        Button {
            label: "···",
            style: c.colors.text.into(),
            fill: None,
            hit: Hit::Control(PhoneControl::Menu),
        },
    ];
    bar(c, area, &buttons);
}

/// Draw evenly split touch buttons across `area`, joined with vertical frame
/// dividers and full-height hit boxes.
fn bar(c: &mut Canvas, area: Rect, buttons: &[Button<'_>]) {
    let count = buttons.len() as u16;
    if count == 0 || area.width < count || area.height == 0 {
        return;
    }
    let dividers = count.saturating_sub(1);
    let usable = area.width.saturating_sub(dividers);
    let base = usable / count;
    let extra = usable % count;
    let text_y = i32::from(area.y + area.height / 2);
    let mut x = area.x;
    for (i, button) in buttons.iter().enumerate() {
        let w = base + u16::from((i as u16) < extra);
        let cell = Cells { x, width: w };
        if let Some(fill) = button.fill {
            c.fill(cell, area.y.into(), area.height, fill);
        }
        let shown = fit(button.label, usize::from(w));
        let pad = w.saturating_sub(width(&shown) as u16) / 2;
        c.text(cell.within(pad, 0), text_y, &shown, button.style);
        c.hit(cell, area.y.into(), area.height, button.hit);
        x += w;
        if i + 1 < buttons.len() && x < area.right() {
            c.lines.down(area, x, c.is_framed);
            x += 1;
        }
    }
}
