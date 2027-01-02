//! What plays: its name in large letters, and its line. The line is as high as
//! the song is loud, lit as far as it has come.

use std::ops::Range;
use std::time::Duration;

use ratatui::layout::{Margin, Rect};
use ratatui::style::Style;
use ratatui::text::Span;

use super::canvas::{Canvas, Cells, PAD};
use super::{blend, bold, letters};
use crate::analysis::MOMENTS;
use crate::app::{App, Hit};
use crate::config::PaneStyle;
use crate::dots;
use crate::layout::Pane;
use crate::queue::Repeat;
use crate::template::{Filled, Look, Slot};
use crate::text::{clock, fit, width};

/// Between looks at a song that is still being heard.
const GROWTH: Duration = Duration::from_millis(66);
/// The mark for now is drawn anew no more often than this.
const LEAST: f64 = 0.04;
/// Rows up to which a sleeve fills its place from line to line.
const SMALL: u16 = 7;

fn slot(app: &App, slot: Slot) -> String {
    if app.phone.is_live() {
        let track = &app.phone.track;
        let label = app.phone.state.as_ref().map(|s| s.label()).unwrap_or("Android phone");
        return match slot {
            Slot::Title => {
                if track.title.is_empty() {
                    label.to_string()
                } else {
                    track.title.clone()
                }
            }
            Slot::Artist => {
                if track.artist.is_empty() {
                    label.to_string()
                } else {
                    track.artist.clone()
                }
            }
            Slot::Album => track.album.clone(),
            Slot::Format => "LIVE 48 kHz".into(),
            Slot::State => {
                let mut states = Vec::new();
                if !track.playing && !track.title.is_empty() {
                    states.push("paused");
                }
                if app.muted {
                    states.push("muted");
                }
                states.push("live");
                states.join("  ")
            }
            Slot::Elapsed => {
                if track.position_secs > 0.0 {
                    clock(track.position_secs)
                } else {
                    String::new()
                }
            }
            Slot::Length => {
                if track.duration_secs > 0.0 {
                    clock(track.duration_secs)
                } else {
                    "live".into()
                }
            }
            Slot::Volume => format!("{:.0}%", app.volume),
            _ => String::new(),
        };
    }
    let song = app.subject();
    let p = &app.playback;
    match slot {
        Slot::Title => song.map(|s| s.title.clone()),
        Slot::Artist => song.map(|s| s.artist.clone()),
        Slot::Album => song.map(|s| s.album.clone()),
        Slot::Year => song.and_then(|s| s.year()).map(|y| y.to_string()),
        // As mpv decodes it, which a file's name does not always tell.
        Slot::Format if p.is_playing() && p.sample_rate > 0.0 => {
            let codec = p.codec.split('_').next().unwrap_or_default();
            // Written as it is everywhere else, where that is the same.
            let codec = match song {
                Some(song) if song.format.eq_ignore_ascii_case(codec) => song.format.clone(),
                _ => codec.to_uppercase(),
            };
            Some(format!("{codec} {} kHz", p.sample_rate / 1000.0))
        }
        Slot::Format => song.map(|s| s.format.clone()),
        Slot::State => {
            let tuning = &app.tuning;
            let states = [
                (p.is_on() && p.paused, "paused"),
                (app.muted, "muted"),
                (tuning.is_on && !tuning.is_raw, "tuned"),
                (tuning.is_on && tuning.is_raw, "raw"),
            ];
            let on: Vec<&str> = states.into_iter().filter(|(on, _)| *on).map(|(_, name)| name).collect();
            Some(on.join("  "))
        }
        // Before it plays there is no moment to tell.
        Slot::Elapsed => p.is_on().then(|| clock(p.position())),
        Slot::Length => song.map(|_| clock(app.length())),
        Slot::Left => song.map(|_| clock(app.length() - p.position())),
        Slot::Volume => Some(format!("{:.0}%", app.volume)),
        Slot::Shuffle => app.queue.shuffled.then(|| app.settings.symbols.shuffle.clone()),
        Slot::Favorite => song
            .filter(|s| app.browser.listening.favorite(&s.path))
            .map(|_| app.settings.symbols.favorite.clone()),
        Slot::Repeat => match app.queue.repeat {
            Repeat::Off => None,
            Repeat::All => Some(app.settings.symbols.repeat.clone()),
            Repeat::One => Some(app.settings.symbols.repeat_one.clone()),
        },
        Slot::Number => app.queue.at().map(|at| format!("{}/{}", at + 1, app.queue.len())),
    }
    .unwrap_or_default()
}

/// Lines of text, each as large as it is meant to be or as there are rows for.
pub fn title(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let mut y = area.y;
    let pad = if c.is_framed { PAD } else { 0 };
    let at = Cells::of(area).within(pad, pad);
    c.hit(Cells::of(area), area.y.into(), area.height, Hit::Title);
    for line in &style.text {
        let left = area.bottom() - y;
        if left == 0 {
            return;
        }
        let sizes = line.sizes.map(|size| size.min(left));
        let text = line.text.fill(|s| slot(app, s));
        words(c, app, at, y.into(), sizes, text);
        y += sizes[0].max(sizes[1]);
    }
}

/// How many cells the widest line of a title takes.
pub fn columns(app: &App, style: &PaneStyle) -> u16 {
    let lines = style.text.iter().map(|line| {
        let sizes = line.sizes;
        let (left, right) = line.text.fill(|s| slot(app, s));
        let long = |side: Filled, size| {
            let told = all(&side);
            let size = letters::largest(&told, size, u16::MAX, app.settings.pictures.cell());
            match aside(&told).filter(|_| size > 1) {
                Some((name, more)) => cells(name, size) + PAD + width(more) as u16,
                None => cells(&told, size),
            }
        };
        let (left, right) = (long(left, sizes[0]), long(right, sizes[1]));
        left.saturating_add(if right > 0 {
            right.saturating_add(gap(sizes[0]))
        } else {
            0
        })
    });
    lines.max().unwrap_or(0)
}

fn all(side: &Filled) -> String {
    side.iter().map(|(_, text)| text.as_str()).collect()
}

/// Cells between what stands at the left and at the right.
fn gap(size: u16) -> u16 {
    2 * size.min(4)
}

/// A large clock gives way before it forces the title into small type.
fn words(c: &mut Canvas, app: &App, at: Cells, y: i32, sizes: [u16; 2], (left, right): (Filled, Filled)) {
    let (told, ending) = (all(&left), all(&right));
    let mut of_right = c.size_of(&ending, sizes[1], at.width);
    if of_right > 1 && sizes[0] > 1 && !told.is_empty() {
        let free = at.width.saturating_sub(cells(&ending, of_right) + gap(sizes[0]));
        if c.size_of(&told, sizes[0], free) == 1 {
            of_right = 1;
        }
    }
    let taken = cells(&ending, of_right);
    let mut place = Cells {
        x: at.end().saturating_sub(taken).max(at.x),
        width: taken.min(at.width),
    };
    if of_right > 1 {
        // It ends with its last dot.
        place.x += letters::bearings(&ending, of_right)[1];
    }
    let gap = if taken > 0 { gap(sizes[0].min(of_right)) } else { 0 };
    let mut rest = at.within(0, taken.saturating_add(gap));
    let most = sizes[0].max(sizes[1]);
    let ground = y + i32::from(most - letters::below(most));
    let of_left = c.size_of(&told, sizes[0], rest.width);
    // The rest of a title goes on in plain letters before all of it is in them.
    if let ([(look, _)], Some((name, more))) = (&left[..], aside(&told))
        && of_left < sizes[0]
        && c.size_of(name, sizes[0], rest.width) == sizes[0]
    {
        let style = styled(c, app, *look);
        c.standing(rest, y + i32::from(most - sizes[0]), name, sizes[0], style);
        let rest = rest.within(cells(name, sizes[0]) + PAD, 0);
        c.text(rest, ground - 1, more, c.colors.text);
        return ending_at(c, app, place, ground, of_right, right);
    }
    // At ordinary text size the credit can use the space beneath the title.
    if let ([(look, _)], Some((name, more))) = (&left[..], aside(&told))
        && of_left == 1
        && sizes[0] >= 4
        && width(name) <= usize::from(rest.width)
    {
        c.text(rest, ground - 2, name, styled(c, app, *look));
        c.text(rest, ground - 1, more, c.colors.quiet);
        return ending_at(c, app, place, ground, of_right, right);
    }
    // One that is too long for its size gets two lines of half of that.
    let half = sizes[0] / 2;
    let halves = halves(&told, usize::from(rest.width / half.max(1)));
    if let ([(look, _)], Some(halves)) = (&left[..], halves)
        && of_left < sizes[0]
        && half > 1
        && halves.iter().all(|line| c.size_of(line, half, rest.width) == half)
    {
        let style = styled(c, app, *look);
        for (row, line) in halves.iter().enumerate() {
            let place = rest.flush(line, half);
            c.large(place, y + i32::from(half) * row as i32, line, half, style);
        }
    } else {
        rest = rest.flush(&told, of_left);
        for (look, text) in left {
            let style = styled(c, app, look);
            c.large(
                rest,
                ground - i32::from(of_left - letters::below(of_left)),
                &text,
                of_left,
                style,
            );
            rest = rest.within(cells(&text, of_left), 0);
        }
    }
    ending_at(c, app, place, ground, of_right, right);
}

/// What stands at the right, on the line where the letters end.
fn ending_at(c: &mut Canvas, app: &App, mut place: Cells, ground: i32, size: u16, right: Filled) {
    let y = ground - i32::from(size - letters::below(size));
    for (look, text) in right {
        let style = styled(c, app, look);
        c.large(place, y, &text, size, style);
        place = place.within(cells(&text, size), 0);
    }
}

/// The name in a title, and what follows it in brackets or behind a dash.
fn aside(title: &str) -> Option<(&str, &str)> {
    let from = [" (", " [", " / ", " - ", ": "]
        .iter()
        .filter_map(|mark| title.find(mark))
        .min()?;
    // A colon belongs to what is before it.
    let end = from + usize::from(title[from..].starts_with(':'));
    Some((&title[..end], title[end..].trim_start())).filter(|(name, _)| !name.is_empty())
}

/// The same for a line between panes, where there is one size.
fn spans(c: &Canvas, app: &App, side: Filled) -> Vec<Span<'static>> {
    let span = |(look, text)| Span::styled(text, styled(c, app, look));
    side.into_iter().map(span).collect()
}

/// A text on two lines of so many letters, when it needs both and more than one
/// word is there.
fn halves(text: &str, room: usize) -> Option<[String; 2]> {
    let (end, _) = text.char_indices().nth(room)?;
    // A space right behind the line is as good as one in it.
    let end = end + text[end..].chars().next().map_or(0, char::len_utf8);
    let cut = text[..end].rfind(' ').filter(|cut| *cut > 0)?;
    Some([text[..cut].to_string(), fit(text[cut..].trim_start(), room)])
}

/// How many cells a text takes in some size.
fn cells(text: &str, size: u16) -> u16 {
    (width(text) * usize::from(size)).min(u16::MAX.into()) as u16
}

fn styled(c: &Canvas, app: &App, look: Look) -> Style {
    let base = match look {
        Look { accent: true, .. } => c.colors.accent(c.colors.now).into(),
        Look { quiet: true, .. } => c.colors.quiet,
        // What waits stands back.
        Look { bold: true, .. } if app.playback.is_running() => c.colors.bright.into(),
        _ => c.colors.text.into(),
    };
    if look.bold { bold(base) } else { base }
}

/// Where the sleeve goes: as large as it can be without a stretch, in the middle.
/// Beside lines its edges are those of the text below.
pub fn cover(c: &Canvas, area: Rect) -> (Cells, i32, u16) {
    let room = match c.is_framed && area.height > SMALL {
        true => area.inner(Margin::new(PAD, 1)),
        false => area,
    };
    // Cells that are off by one from a square are still one.
    let rows = (1..=room.height)
        .rev()
        .find(|rows| c.sleeve_width(*rows) <= room.width + 1);
    let rows = rows.unwrap_or(room.height);
    let width = c.sleeve_width(rows).clamp(1, room.width.max(1));
    let x = room.x + (room.width.saturating_sub(width)) / 2;
    (Cells { x, width }, (room.y + (room.height - rows) / 2).into(), rows)
}

/// How loud the song is from start to end, a bar of dots for every cell. What
/// goes with it stands in the line above, or at both of its ends where there is
/// one row for all of it.
pub fn wave(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    if !app.phone.is_live() && app.subject().is_none() {
        return;
    }
    let mut place = area.inner(Margin::new(PAD, 0));
    let mut y = area.y;
    if app.focus == Pane::Wave && app.help.is_none() && !app.is_phone_view() && place.width > 18 {
        let name = super::called(c, app, Pane::Wave, "Player".into());
        let row = i32::from(area.y + area.height / 2);
        c.line(Cells { x: place.x, width: 8 }, row, name.into());
        place.x += 10;
        place.width -= 10;
    }
    if let Some(line) = style.text.first() {
        let (left, right) = line.text.fill(|s| slot(app, s));
        if !left.is_empty() || !right.is_empty() {
            if c.is_framed || area.height > 1 {
                let (left, right) = (spans(c, app, left), spans(c, app, right));
                y = c.heading(area, left, right).y.min(area.bottom() - 1);
            } else {
                let ends = [&left, &right].map(|side| side.iter().map(|(_, text)| width(text)).sum::<usize>() as u16);
                let ends = ends.map(|long| if long > 0 { (long + 2).min(place.width / 3) } else { 0 });
                words(c, app, Cells::of(place), y.into(), [1; 2], (left, right));
                place.x += ends[0];
                place.width -= ends[0] + ends[1];
            }
        }
    }
    (place.y, place.height) = (y, area.bottom() - y);
    if app.phone.is_live() {
        let levels = app.phone.waveform_levels(place.width.into());
        let color = c.colors.accent(c.colors.now);
        let high = u32::from(place.height) * c.dots[1];
        for (x, level) in (0..place.width).zip(levels) {
            let bar = bar(level, high);
            let tint = if level > 0.02 { color } else { c.colors.line };
            for y in 0..place.height {
                let is_on = |right: u32, down: u32| right == 0 && bar.contains(&(u32::from(y) * c.dots[1] + down));
                let on = dots::which(c.dots, is_on);
                let cell = c.f.buffer_mut().cell_mut((place.x + x, place.y + y));
                if let Some(cell) = cell.filter(|_| on != 0) {
                    cell.set_char(dots::character(on)).set_fg(tint);
                }
            }
        }
        return;
    }
    let length = Some(app.length()).filter(|length| *length > 0.0 && app.playback.is_on());
    let share = length.map(|length| (app.playback.position() / length).clamp(0.0, 1.0));
    let levels = match &app.analysis {
        Some(analysis) => levels(&analysis.powers(), app.length(), place.width.into()),
        None => levels(&[], app.length(), place.width.into()),
    };
    // Stopped or paused, all of it is unlit.
    let lit = match app.playback.is_running() {
        true => c.colors.accent(c.colors.now),
        false => blend(c.colors.line, c.colors.text, 0.35),
    };
    c.hit(Cells::of(place), place.y.into(), place.height, Hit::Timeline);
    let high = u32::from(place.height) * c.dots[1];
    let past = share.map(|share| (share * f64::from(place.width)) as u16);
    for (x, level) in (0..place.width).zip(levels) {
        let (bar, color) = match past {
            Some(past) if x == past => (bar(1.0, high), c.colors.bright),
            Some(past) if x < past => (bar(level, high), lit),
            _ => (bar(level, high), c.colors.line),
        };
        for y in 0..place.height {
            let is_on = |right: u32, down: u32| {
                let row = u32::from(y) * c.dots[1] + down;
                // A free dot keeps the bars apart.
                right == 0 && bar.contains(&row)
            };
            let on = dots::which(c.dots, is_on);
            let cell = c.f.buffer_mut().cell_mut((place.x + x, place.y + y));
            if let Some(cell) = cell.filter(|_| on != 0) {
                cell.set_char(dots::character(on)).set_fg(color);
            }
        }
    }
}

/// The dots of a bar from the top, as many above the middle as below it. Of four
/// or fewer there are too few for that, so there it stands on the ground.
fn bar(level: f32, high: u32) -> Range<u32> {
    let tall = |most: u32| 1 + (level * most.saturating_sub(1) as f32).round() as u32;
    match high {
        0..=4 => high - tall(high)..high,
        _ => {
            let half = tall(high / 2 - 1);
            high / 2 - half..high / 2 + half
        }
    }
}

/// How long the wave stays true by itself.
pub fn next_change(app: &App) -> Option<Duration> {
    if app.phone.is_live() {
        return Some(Duration::from_millis(50));
    }
    // The cells that were drawn, and no others: with a step of another length the
    // mark would move now too early and now too late.
    let drawn = app.hits.iter().find(|(_, hit)| matches!(hit, Hit::Timeline));
    let bars = drawn.map(|(area, _)| *area).or(app.placed.area(Pane::Wave))?.width;
    let growing = app.analysis.as_ref().is_some_and(|a| !a.is_done());
    let step = app.length() / f64::from(bars.max(1));
    let moving = (app.playback.is_running() && step > 0.0).then(|| {
        let left = step - app.playback.position() % step;
        Duration::from_secs_f64(left.max(LEAST))
    });
    growing.then_some(GROWTH).into_iter().chain(moving).min()
}

/// How loud each of so many parts of a song is, from 0 for its quietest to 1.
/// What has not been heard yet is as flat as silence.
fn levels(powers: &[f32], length: f64, count: usize) -> Vec<f32> {
    let mut levels = vec![0.0; count];
    if powers.is_empty() {
        return levels;
    }
    let all = ((length * MOMENTS as f64) as usize).max(powers.len()).max(1);
    let mean = |i: usize| {
        let from = i * all / count;
        let part = powers.get(from..((i + 1) * all / count).max(from + 1).min(powers.len()))?;
        // The last one heard can end just where another begins.
        let part = Some(part).filter(|part| !part.is_empty())?;
        Some((part.iter().sum::<f32>() / part.len() as f32).sqrt())
    };
    let heard: Vec<f32> = (0..count).map_while(mean).collect();
    let near = |i: usize| {
        let at = |i: usize| heard[i.min(heard.len() - 1)];
        at(i.saturating_sub(1)) * 0.2 + at(i) * 0.6 + at(i + 1) * 0.2
    };
    let smooth: Vec<f32> = (0..heard.len()).map(near).collect();
    let mut sorted = smooth.clone();
    sorted.sort_unstable_by(f32::total_cmp);
    let share = |share: f32| {
        sorted
            .get((sorted.len() as f32 * share) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    let (low, high) = (share(0.03), share(0.99));
    for (level, power) in levels.iter_mut().zip(smooth) {
        *level = ((power - low) / (high - low).max(1e-6)).clamp(0.0, 1.0).powf(1.3);
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_title_takes_two_lines() {
        let two = |text, room| halves(text, room).map(|lines| lines.join("|"));
        assert_eq!(
            two("Jack the Stripper / Fairies", 20).unwrap(),
            "Jack the Stripper /|Fairies"
        );
        // The first line may be full to its last letter.
        assert_eq!(two("Hand of Doom", 7).unwrap(), "Hand of|Doom");
        assert_eq!(two("Hand of Doom, live", 7).unwrap(), "Hand of|Doom,…");
        assert_eq!((two("Doom", 7), two("Doomsday", 7)), (None, None));
    }

    #[test]
    fn a_title_goes_on_behind_its_name() {
        assert_eq!(aside("Tom Sawyer (Live / 1980)"), Some(("Tom Sawyer", "(Live / 1980)")));
        assert_eq!(aside("War Pigs / Luke's Wall"), Some(("War Pigs", "/ Luke's Wall")));
        assert_eq!(aside("Special Herbs: Vol. 0"), Some(("Special Herbs:", "Vol. 0")));
        assert_eq!([aside("(Untitled)"), aside("Anti-Hero"), aside("")], [None; 3]);
    }

    #[test]
    fn a_bar_is_as_high_as_it_is_loud() {
        assert_eq!([0.0, 0.5, 1.0].map(|level| bar(level, 24)), [11..13, 6..18, 1..23]);
        // One row of dots, and one of blocks.
        assert_eq!([0.0, 0.5, 1.0].map(|level| bar(level, 4)), [3..4, 1..4, 0..4]);
        assert_eq!([0.0, 1.0].map(|level| bar(level, 2)), [1..2, 0..2]);
    }

    #[test]
    fn a_song_that_is_half_heard_is_flat_where_it_goes_on() {
        // It has been heard up to just where one of the parts begins.
        for heard in 1..=20usize {
            let powers: Vec<f32> = (0..heard).map(|i| (i % 3) as f32).collect();
            let levels = levels(&powers, 20.0 / MOMENTS as f64, 10);
            assert!(levels.iter().all(|level| (0.0..=1.0).contains(level)), "{levels:?}");
            assert!(
                levels[heard.div_ceil(2)..].iter().all(|level| *level == 0.0),
                "{levels:?}"
            );
        }
    }

    #[test]
    fn a_song_nobody_has_heard_is_flat() {
        assert_eq!(levels(&[], 60.0, 3), [0.0; 3]);
        assert!(levels(&[], 0.0, 0).is_empty());
    }
}
