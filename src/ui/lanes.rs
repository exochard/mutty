//! Every album as songs side by side on lanes of time, each with its outline.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Span;

use super::{Colors, blend, bold, list, marked, row, sound};
use crate::app::{App, Hit};
use crate::config::Field;
use crate::lanes::Lanes;
use crate::layout::Pane;
use crate::library::Song;
use crate::text::{clock, fit, width};

/// Rows of a lane: the names, and the outlines below them.
const HEIGHT: u16 = 3;
/// Free rows below a lane, so that a name belongs to the outline below it.
const GAP: u16 = 1;
/// Minutes between two marks of the scale.
const MARK: u16 = 5;

/// What stays between drawings.
#[derive(Default)]
pub struct Scroll {
    /// The first lane on screen.
    top: usize,
}

impl Scroll {
    /// Rows from the first lane shown to the end of another.
    fn rows(&self, lanes: &Lanes, last: usize) -> usize {
        let shown = lanes.0.get(self.top..=last).unwrap_or_default();
        let begins = shown.iter().skip(1).filter(|lane| lane.begins());
        (shown.len() * usize::from(HEIGHT + GAP) + begins.count()).saturating_sub(GAP.into())
    }

    /// Scroll as little as needed, with a lane in view on both sides of the
    /// cursor's.
    fn show(&mut self, lanes: &Lanes, here: usize, height: usize) {
        let last = lanes.0.len().saturating_sub(1);
        self.top = self.top.min(here.saturating_sub(1));
        // Far below there is no need to go lane by lane.
        let most = height / usize::from(HEIGHT + GAP) + 1;
        self.top = self.top.max(here.saturating_sub(most));
        while self.top < here && self.rows(lanes, (here + 1).min(last)) > height {
            self.top += 1;
        }
        // Nothing stays free below while there is more above.
        while self.top > 0 {
            self.top -= 1;
            if self.rows(lanes, last) > height {
                self.top += 1;
                break;
            }
        }
    }

    pub fn draw(&mut self, f: &mut Frame, app: &mut App, colors: &Colors, area: Rect) {
        let framed = list::framed(f, app, colors, Pane::Lanes, area);
        let Some((lanes, time)) = app.lanes() else { return };
        let mut rows = framed.rows;
        if framed.heading.y == rows.y {
            // The scale has no line of its own in this frame.
            rows = rows.intersection(Rect { y: rows.y + 1, ..rows });
        }
        if lanes.0.is_empty() {
            return list::empty(
                f,
                app,
                colors,
                Pane::Lanes,
                Rect { y: rows.y, ..time }.intersection(rows),
            );
        }
        scale(f, app, colors, framed.heading, time);

        let at = app.browser.song.at;
        self.show(&lanes, lanes.lane_of(at), rows.height.into());
        let names = Rect {
            width: time.x.saturating_sub(framed.inner().x + 2),
            ..framed.inner()
        };
        let tints = tints(colors);
        let mut hits = Vec::new();
        let mut y = rows.y;
        for (i, lane) in lanes.0.iter().enumerate().skip(self.top) {
            y += u16::from(i > self.top && lane.begins());
            // Names without their outlines would look like silence.
            if y >= rows.bottom() || (i > self.top && y + HEIGHT > rows.bottom()) {
                break;
            }
            let line = |area: Rect, down: u16| {
                Rect {
                    y: y + down,
                    height: 1,
                    ..area
                }
                .intersection(rows)
            };
            if lane.begins() || i == self.top {
                let songs: Vec<&Song> = lane
                    .album
                    .clone()
                    .filter_map(|i| Some(&**app.browser.song(i)?))
                    .collect();
                about(f, colors, &app.browser.words(), &songs, |down| line(names, down));
            }
            for block in &lane.blocks {
                let Some(song) = app.browser.song(block.song) else {
                    continue;
                };
                // The last cell keeps songs apart.
                let place = Rect {
                    x: time.x + block.from,
                    y,
                    width: block.width.saturating_sub(1),
                    height: HEIGHT,
                };
                let place = place.intersection(rows);
                hits.push((place, block.song));
                let tint = tints[app.browser.artist_of(block.song) % tints.len()];
                let here = block.song == at && app.focus == Pane::Lanes;
                draw_song(f, app, colors, (song, tint), here, place);
            }
            y += HEIGHT + GAP;
        }
        app.want_outlines(hits.iter().map(|(_, song)| *song));
        app.hits.extend(
            hits.into_iter()
                .map(|(place, song)| (place, Hit::Row(Pane::Lanes, song))),
        );
    }
}

/// Minutes above the lanes.
fn scale(f: &mut Frame, app: &App, colors: &Colors, heading: Rect, time: Rect) {
    let step = app.settings.pane(Pane::Lanes).minute.saturating_mul(MARK);
    for (i, x) in (time.x..time.right()).step_by(step.into()).enumerate() {
        let minutes = i * usize::from(MARK);
        let text = if i == 0 {
            "0 min".to_string()
        } else {
            minutes.to_string()
        };
        let place = Rect { x, ..row(heading, 0) };
        f.render_widget(Span::styled(text, colors.quiet), place.intersection(row(heading, 0)));
    }
}

/// An album in three lines.
fn about(f: &mut Frame, colors: &Colors, words: &[String], songs: &[&Song], line: impl Fn(u16) -> Rect) {
    let secs = songs.iter().map(|s| s.secs).sum();
    let year = list::album(Field::Year, songs);
    let texts = [
        (list::album(Field::Title, songs), bold(colors.heading)),
        (list::album(Field::Artist, songs), colors.text.into()),
        (format!("{year:4}   {}", clock(secs)), colors.quiet),
    ];
    for (down, (text, style)) in (0..).zip(texts) {
        let place = line(down);
        let text = fit(&text, place.width.into());
        f.render_widget(marked(colors, &text, if down < 2 { words } else { &[] }, style), place);
    }
}

/// Colours of the outlines, one artist after another. What plays has its own.
fn tints(colors: &Colors) -> [Color; 4] {
    let toward = |color: Color| blend(colors.line, color, 0.35);
    [
        blend(colors.line, colors.text, 0.2),
        toward(colors.heading),
        toward(colors.glow),
        blend(colors.cursor, colors.text, 0.2),
    ]
}

fn draw_song(f: &mut Frame, app: &App, colors: &Colors, (song, tint): (&Song, Color), here: bool, area: Rect) {
    if area.is_empty() {
        return;
    }
    let plays = app.queue.current().is_some_and(|c| c.path == song.path);
    let ground = match here {
        true => colors.cursor(),
        false => Style::new().bg(colors.band),
    };
    let style = match (plays, here) {
        (true, _) => bold(colors.accent),
        (_, true) => bold(colors.bright),
        _ => colors.text.into(),
    };
    let name = row(area, 0);
    f.buffer_mut().set_style(name, ground);
    // Longer than a whole lane, where the scale tells nothing about it.
    let minute = f64::from(app.settings.pane(Pane::Lanes).minute);
    let long = song.secs / 60.0 * minute > f64::from(area.width + 2);
    let length = if long { clock(song.secs) } else { String::new() };
    let [name, end] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(width(&length) as u16)]).areas(name);
    f.render_widget(Span::styled(length, colors.quiet), end);
    let text = fit(&song.title, name.width.into());
    f.render_widget(marked(colors, &text, &app.browser.words(), style), name);

    let outlines = app.outlines();
    let outline = outlines.as_ref().and_then(|state| state.of(song)).unwrap_or_default();
    let loudest = outline.iter().copied().max().unwrap_or(0).max(1);
    let head = match plays && app.playback.is_playing() {
        true => Some((sound::share(app) * f64::from(area.width)) as u16),
        false => None,
    };
    let symbols = &app.settings.symbols.bars;
    let body = Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    };
    for x in 0..area.width {
        let part = |x: u16| usize::from(x) * outline.len() / usize::from(area.width);
        let part = &outline[part(x)..part(x + 1).max(part(x) + 1).min(outline.len())];
        let mean = part.iter().map(|p| f32::from(*p)).sum::<f32>() / part.len().max(1) as f32;
        let height = sound::form(mean / f32::from(loudest)) * f32::from(HEIGHT - 1) * 8.0;
        let eighths = (height.round() as u16).max(1);
        let color = match head {
            Some(head) if x <= head => colors.accent,
            _ if here => blend(tint, colors.text, 0.5),
            _ => tint,
        };
        for up in 0..eighths.div_ceil(8) {
            let fill = usize::from((eighths - up * 8).min(8));
            let y = area.y + HEIGHT - 1 - up;
            if body.contains((area.x + x, y).into()) {
                f.buffer_mut()[(area.x + x, y)]
                    .set_char(symbols[fill - 1])
                    .set_style(color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_stays_in_view() {
        // A thousand albums of two lanes each: sixteen rows, and one more free.
        let lanes = Lanes::new((0..1000).map(|i| i * 2..i * 2 + 2), |_| 600.0, 60, 5);
        let mut scroll = Scroll::default();
        for here in [0, 1, 5, 1999, 1998, 700, 701, 0] {
            for height in [1, 3, 20, 50] {
                scroll.show(&lanes, here, height);
                assert!(scroll.top <= here, "{here} above {}", scroll.top);
                let fits = scroll.rows(&lanes, here) <= height;
                assert!(fits || scroll.top == here, "{here} below {height} rows");
            }
        }
        // The end stands at the bottom, with no free lanes below it.
        scroll.show(&lanes, 1999, 50);
        assert!(scroll.rows(&lanes, 1999) <= 50);
        scroll.top -= 1;
        assert!(scroll.rows(&lanes, 1999) > 50);
    }
}
