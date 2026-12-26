//! The notes of the song as they come: a row of dots for each, as long as it is
//! held and as high as its pitch. They move to the left edge, where what sounds
//! is bright, and come out of the ground at the right.

use std::time::Duration;

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use super::blend;
use super::canvas::Canvas;
use crate::app::App;
use crate::config::PaneStyle;
use crate::dots;
use crate::notes::{Found, MOMENTS};

/// The share of the pane over which they come out of the ground.
const VEIL: f32 = 0.35;
/// From here on a note is loud enough to be twice as thick.
const LOUD: f32 = 0.62;

/// How long the notes stay true by themselves: until they move by a dot.
pub fn next_change(app: &App, style: &PaneStyle, across: u32) -> Option<Duration> {
    let is_moving = app.playback.is_running() && notes(app).is_some();
    is_moving.then(|| Duration::from_secs_f64(1.0 / pace(style, across)))
}

/// Dots a second.
fn pace(style: &PaneStyle, across: u32) -> f64 {
    f64::from(u32::from(style.speed) * across)
}

fn notes(app: &App) -> Option<&Found> {
    let song = app.queue.current().filter(|_| app.playback.is_playing())?;
    app.notes.iter().find(|notes| notes.file == song.path)?.found()
}

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let Some(found) = notes(app) else { return };
    let [across, down] = c.dots;
    let size = [u32::from(area.width) * across, u32::from(area.height) * down];
    let from = (app.playback.position() * pace(style, across)) as u64;
    let roll = roll(found, size, from, MOMENTS as f64 / pace(style, across));
    let dot = |x: u32, y: u32| roll[(y * size[0] + x) as usize];
    let ground = c.colors.ground();
    for place in area.positions() {
        let [left, top] = [u32::from(place.x - area.x) * across, u32::from(place.y - area.y) * down];
        let on = dots::which(c.dots, |x, y| dot(left + x, top + y) > 0.0);
        if on == 0 {
            continue;
        }
        let inside = (0..down).flat_map(|y| (0..across).map(move |x| (x, y)));
        let loud = inside.map(|(x, y)| dot(left + x, top + y)).fold(0.0, f32::max);
        let height = 1.0 - f32::from(place.y - area.y) / f32::from(area.height);
        let veil = (f32::from(area.right() - place.x) / (f32::from(area.width) * VEIL)).min(1.0);
        let share = veil * (0.45 + 0.55 * loud);
        let look: Style = match ground {
            _ if place.x == area.x => c.colors.bright.into(),
            Color::Rgb(..) => blend(ground, c.colors.pitch(height), share).into(),
            // No colour can come out of a ground that is the terminal's own.
            _ if share < 0.5 => Style::new().fg(c.colors.pitch(height)).add_modifier(Modifier::DIM),
            _ => c.colors.pitch(height).into(),
        };
        if let Some(cell) = c.f.buffer_mut().cell_mut(place) {
            cell.set_char(dots::character(on)).set_style(look);
        }
    }
}

/// How loud what sounds is, for every dot from left to right and top to bottom:
/// 0 where nothing does. It begins `from` dots into the song, with so many
/// moments to a dot.
fn roll(found: &Found, [wide, high]: [u32; 2], from: u64, moments: f64) -> Vec<f32> {
    let mut roll = vec![0.0f32; (wide * high) as usize];
    let (low, top) = found.reach;
    let row = |pitch: f32| {
        let place = 1.0 - (pitch - low) / (top - low).max(1.0);
        // What is out of reach sounds at its edge.
        (place.clamp(0.0, 1.0) * high.saturating_sub(1) as f32).round() as u32
    };
    let first = (from as f64 * moments) as usize;
    let last = ((from + u64::from(wide)) as f64 * moments) as usize;
    let begun = found.notes.partition_point(|note| note.start <= last);
    for note in found.notes[..begun].iter().filter(|note| note.end() > first) {
        let peak = note.loud.iter().copied().fold(0.0, f32::max);
        for x in 0..wide {
            let moment = ((from + u64::from(x)) as f64 * moments) as usize;
            let Some(at) = moment.checked_sub(note.start).filter(|at| *at < note.pitch.len()) else {
                continue;
            };
            let y = row(note.pitch[at]);
            for y in y..(y + 1 + u32::from(peak > LOUD && high > 16)).min(high) {
                let dot = &mut roll[(y * wide + x) as usize];
                *dot = dot.max(note.loud[at].max(0.05));
            }
        }
    }
    roll
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::Note;

    #[test]
    fn a_note_is_a_row_of_dots_at_its_height() {
        let note = |start: usize, long: usize, pitch: f32, loud: f32| Note {
            start,
            pitch: vec![pitch; long],
            loud: vec![loud; long],
        };
        let found = Found {
            notes: vec![note(0, 60, 100.0, 1.0), note(30, 60, 200.0, 0.4)],
            reach: (100.0, 200.0),
        };
        let shown = |from: u64| {
            let roll = roll(&found, [10, 5], from, 10.0);
            let rows = roll
                .chunks(10)
                .map(|row| row.iter().map(|dot| if *dot > 0.0 { '#' } else { '.' }).collect());
            rows.collect::<Vec<String>>().join("\n")
        };
        assert_eq!(shown(0), "...######.\n..........\n..........\n..........\n######....");
        // Three dots further on it has moved by as many.
        assert_eq!(shown(3), "######....\n..........\n..........\n..........\n###.......");
        assert_eq!(shown(90), [".........."; 5].join("\n"));
    }
}
