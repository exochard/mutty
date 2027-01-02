//! Synced or plain lyrics for the playing song, hidden until asked for.

use std::time::Duration;

use ratatui::layout::Rect;
use ratatui::text::Span;

use super::canvas::{Canvas, Cells, PAD};
use super::{bold, called};
use crate::app::{App, Hit};
use crate::config::PaneStyle;
use crate::layout::Pane;
use crate::lyrics::{Lyrics, State};
use crate::text::{clock, width};

/// When the next line of the song that plays is due.
pub fn next_change(app: &App) -> Option<Duration> {
    app.placed.area(Pane::Lyrics)?;
    let song = app.queue.current().filter(|_| app.playback.is_running())?;
    let Some(State::Ready { data, .. }) = app.lyrics_for(song) else {
        return None;
    };
    let left = data.next_change(app.playback.position())?;
    Some(Duration::from_secs_f64(left.max(0.01)))
}

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let song = app.subject().filter(|_| !app.phone.is_live());
    let state = song.and_then(|s| app.lyrics_for(s));
    let badge = match state {
        // Where there are no lines, what stands in their place says why.
        Some(State::Ready { data, local, .. }) => match (data, local) {
            (Lyrics::Synced(_), true) => "local · synced",
            (Lyrics::Plain(_), true) => "local",
            (Lyrics::Synced(_) | Lyrics::Plain(_), false) => data.kind(),
            (Lyrics::Instrumental | Lyrics::NotFound, _) => "",
        },
        Some(State::Loading | State::Error(_)) | None => "",
    };
    let area = c.heading(
        area,
        vec![called(c, app, Pane::Lyrics, style.title.clone())],
        vec![Span::styled(badge, c.colors.quiet)],
    );
    // A free row above and below, where there is room.
    let pad = u16::from(area.height >= 7);
    let area = Rect {
        y: area.y + pad,
        height: area.height - 2 * pad,
        ..area
    };
    let at = Cells::of(area).within(PAD, PAD);
    let height = usize::from(area.height);
    if height == 0 || at.width == 0 {
        return;
    }
    let Some(song) = song else {
        let message = if app.phone.is_live() {
            "Lyrics follow local songs"
        } else {
            "No song playing"
        };
        c.text(at, i32::from(area.y), message, c.colors.quiet);
        return;
    };
    match state {
        None | Some(State::Loading) => {
            c.text(at, i32::from(area.y), "Fetching lyrics…", c.colors.quiet);
        }
        Some(State::Error(why)) => {
            c.text(
                at,
                i32::from(area.y),
                &format!("Lyrics unavailable: {why}"),
                c.colors.quiet,
            );
        }
        Some(State::Ready {
            data: Lyrics::Instrumental,
            ..
        }) => {
            c.text(
                at,
                i32::from(area.y),
                &app.settings.symbols.instrumental,
                c.colors.quiet,
            );
        }
        Some(State::Ready {
            data: Lyrics::NotFound, ..
        }) => {
            c.text(at, i32::from(area.y), "No lyrics found", c.colors.quiet);
        }
        Some(State::Ready {
            data: data @ Lyrics::Synced(lines),
            ..
        }) => {
            let pos = if app.plays(song) { app.playback.position() } else { 0.0 };
            let active = data.active(pos);
            let center = app.lyric_row.or(active).unwrap_or(0).min(lines.len().saturating_sub(1));
            let top = center
                .saturating_sub(height / 2)
                .min(lines.len().saturating_sub(height));
            let accent = c.accent(song);
            let stamp = lines.last().map_or(0, |l| width(&clock(l.at)) as u16);
            let timed = at.width >= stamp + 20;
            let text_area = if timed { at.within(stamp + 4, 0) } else { at };
            for (row, (idx, line)) in lines.iter().enumerate().skip(top).take(height).enumerate() {
                let y = i32::from(area.y) + row as i32;
                let selected = app.focus == Pane::Lyrics && idx == center;
                let style = match active {
                    _ if selected => {
                        c.cursor(at, y, 1, text_area.x);
                        bold(c.colors.cursor())
                    }
                    Some(now) if idx == now => bold(accent),
                    Some(now) if idx < now => c.colors.quiet,
                    _ => c.colors.text.into(),
                };
                if timed {
                    let now = active == Some(idx) && app.plays(song);
                    let ink = if selected || now { style } else { c.colors.quiet };
                    c.at_right(Cells { x: at.x, width: stamp }, y, &clock(line.at), ink);
                    if now {
                        c.text(at.within(stamp + 1, 0), y, app.sign(), ink);
                    }
                }
                let text = if line.text.is_empty() { "·" } else { line.text.as_str() };
                c.text(text_area, y, text, style);
                if app.plays(song) {
                    let ms = (line.at * 1000.0).round().clamp(0.0, u32::MAX as f64) as u32;
                    c.hit(at, y, 1, Hit::Lyric(ms));
                }
            }
        }
        Some(State::Ready {
            data: Lyrics::Plain(lines),
            ..
        }) => {
            let len = lines.len();
            let top = if let Some(selected) = app.lyric_row {
                selected.saturating_sub(height / 2).min(len.saturating_sub(height))
            } else if len <= height || !app.plays(song) {
                0
            } else {
                let share = (app.playback.position() / app.length().max(1.0)).clamp(0.0, 1.0);
                ((share * (len - height) as f64).round() as usize).min(len - height)
            };
            for (row, line) in lines.iter().skip(top).take(height).enumerate() {
                let y = i32::from(area.y) + row as i32;
                let style = if app.focus == Pane::Lyrics && app.lyric_row.unwrap_or(top) == top + row {
                    c.cursor(at, y, 1, at.x);
                    bold(c.colors.cursor())
                } else {
                    c.colors.text.into()
                };
                c.text(at, y, line, style);
            }
        }
    }
}
