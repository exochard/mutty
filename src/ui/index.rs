//! The places songs come from, and every record under whose it is, each with a
//! mark in its own colour.

use std::ops::Range;

use ratatui::layout::Rect;
use ratatui::text::Span;

use super::canvas::{Canvas, Cells, PAD};
use super::{bold, heading_name};
use crate::app::{App, Hit};
use crate::config::PaneStyle;
use crate::focus::{Focus, IndexRow};
use crate::layout::Pane;
use crate::text::width;

/// Cells before the mark of a record and before its name.
const MARK: u16 = PAD + 1;
const MARKED: u16 = MARK + 2;
/// Cells at the end for what is counted or playing.
const COUNT: u16 = 8;

enum Row {
    Owner(usize),
    Record(usize),
    Blank,
}

pub fn draw(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect, scroll: i32, free: bool) -> i32 {
    if app.settings.touch.is_on() {
        return draw_touch(c, app, style, area, scroll, free);
    }
    draw_desktop(c, app, style, area);
    0
}

enum TouchItem {
    Place(usize),
    Phone,
    Rule { title: String, count: String, active: bool },
    Blank,
    Owner(usize),
    Record(usize),
}

impl TouchItem {
    fn height(&self) -> i32 {
        match self {
            TouchItem::Place(_) | TouchItem::Phone | TouchItem::Record(_) => 2,
            TouchItem::Rule { .. } | TouchItem::Blank | TouchItem::Owner(_) => 1,
        }
    }
}

/// Unified scrollable Places / Playlists / Records list with spacious 2-row
/// touch targets so every section scrolls 1:1 under the thumb.
fn draw_touch(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect, scroll: i32, free: bool) -> i32 {
    let active = |which| app.context() == which && app.help.is_none();
    let focused = app.focus == Pane::Index;
    let open_place = app.browser.open_place();
    let places = app.browser.places();
    let split = places.partition_point(|row| !row.place.is_playlist());
    let (folders, playlists) = places.split_at(split);
    let records = app.browser.records();
    let found = app.browser.search.as_ref().and_then(|search| search.hit());
    let open_record = found.map_or(app.browser.open_record(), |song| app.browser.record_of(song));

    let heading_title = if app.is_phone_view() {
        Span::styled(style.places.clone(), bold(c.colors.text))
    } else {
        heading_name(c, active(Focus::Places) || active(Focus::Phone), style.places.clone())
    };
    let area = c.heading(area, vec![heading_title], Vec::new());
    c.clip = area;
    if area.is_empty() {
        return 0;
    }

    let mut items = Vec::new();
    for i in 0..folders.len() {
        items.push(TouchItem::Place(i));
    }
    if app.phone.state.is_some() {
        items.push(TouchItem::Phone);
    }
    if !playlists.is_empty() {
        let pl_count = match open_place.checked_sub(split) {
            Some(at) => format!("{} / {}", at + 1, playlists.len()),
            None => playlists.len().to_string(),
        };
        items.push(TouchItem::Rule {
            title: "Playlists".into(),
            count: pl_count,
            active: active(Focus::Playlists),
        });
        for i in 0..playlists.len() {
            items.push(TouchItem::Place(split + i));
        }
    }
    if !records.is_empty() {
        items.push(TouchItem::Rule {
            title: style.title.clone(),
            count: format!("{} / {}", open_record + 1, records.len()),
            active: active(Focus::Albums),
        });
        for (i, songs) in records.iter().enumerate() {
            if app.browser.starts_artist(songs.start) {
                if i > 0 {
                    items.push(TouchItem::Blank);
                }
                items.push(TouchItem::Owner(i));
            }
            items.push(TouchItem::Record(i));
        }
    }

    let mut tops = Vec::with_capacity(items.len() + 1);
    let mut y_acc = 0i32;
    let mut selected_y = 0i32;
    for item in &items {
        tops.push(y_acc);
        let is_selected = match item {
            TouchItem::Place(i) => app.index_row == IndexRow::Place && *i == open_place,
            TouchItem::Phone => app.index_row == IndexRow::Phone,
            TouchItem::Record(i) => app.index_row == IndexRow::Album && *i == open_record,
            _ => false,
        };
        if is_selected {
            selected_y = y_acc;
        }
        y_acc += item.height();
    }
    let total = y_acc;
    let room = i32::from(area.height);
    let max_top = (total - room).max(0);
    let top = if free {
        scroll.clamp(0, max_top)
    } else if selected_y < (room * 2) / 3 {
        0
    } else {
        (selected_y - room / 3).clamp(0, max_top)
    };

    let at = Cells::of(area);
    let (first, last) = (i32::from(area.y), i32::from(area.bottom()));
    for (item, item_top) in items.iter().zip(tops) {
        let y = first + item_top - top;
        let h = item.height();
        if y + h <= first {
            continue;
        }
        if y >= last {
            break;
        }
        match item {
            TouchItem::Place(i) => {
                if let Some(place) = places.get(*i) {
                    draw_place_row(c, app, at, y, 2, *i, place, open_place, focused, places.len() > 1);
                }
            }
            TouchItem::Phone => {
                if let Some(phone) = app.phone.state.as_ref() {
                    let live = app.phone.is_live();
                    let badge = if app.phone.connecting() {
                        "connecting…"
                    } else {
                        phone.badge(live)
                    };
                    let accent = c.colors.accent(c.colors.now);
                    let look = if live { bold(accent) } else { c.colors.text.into() };
                    let badge_style = if live { bold(accent) } else { c.colors.quiet };
                    let here = active(Focus::Phone);
                    let (look, badge_style) = if here {
                        (bold(c.colors.cursor()), c.colors.cursor())
                    } else {
                        (look, badge_style)
                    };
                    if here {
                        c.cursor(at, y, 1, at.x + PAD);
                    } else if live {
                        c.fill(at, y, 1, c.colors.resting());
                    }
                    let taken = width(badge) as u16 + PAD + 1;
                    c.text(at.within(PAD, taken), y, phone.label(), look);
                    c.at_right(at.within(0, PAD), y, badge, badge_style);
                    c.hit(at, y, 2, Hit::Phone);
                }
            }
            TouchItem::Rule { title, count, active } => {
                let title = heading_name(c, *active, title.clone());
                let count = vec![Span::styled(count.clone(), c.colors.quiet)];
                c.rule(area, y, vec![title], count);
            }
            TouchItem::Blank => {}
            TouchItem::Owner(i) => {
                if let Some(song) = app.browser.song(records[*i].start) {
                    c.text(at.within(PAD, PAD), y, &song.album_artist, bold(c.colors.bright));
                }
            }
            TouchItem::Record(i) => {
                record(c, app, *i, *i == open_record, at, y, 2);
            }
        }
    }
    top
}

fn draw_desktop(c: &mut Canvas, app: &App, style: &PaneStyle, area: Rect) {
    let active = |which| app.context() == which && app.help.is_none();
    let focused = app.focus == Pane::Index;
    let open_place = app.browser.open_place();
    let places = app.browser.places();
    let split = places.partition_point(|row| !row.place.is_playlist());
    let (folders, playlists) = places.split_at(split);
    let phone_rows = usize::from(app.phone.state.is_some() && (area.height > 1 || active(Focus::Phone)));
    let playlist_rows = usize::from(!playlists.is_empty()) * 3;
    let height = usize::from(area.height.saturating_sub(if c.is_framed { 0 } else { 2 }));
    // At the smallest sizes give the active section the whole drawer.
    let single = height < 5 + phone_rows + playlist_rows;
    let section = if focused { app.context() } else { Focus::Albums };
    let sources = !single || matches!(section, Focus::Places | Focus::Phone);
    let budget = if single {
        height.saturating_sub(phone_rows)
    } else {
        (height - phone_rows - playlist_rows - 3).min((height / 3).max(1))
    };
    let selected = match app.index_row {
        IndexRow::Phone => folders.len(),
        _ => open_place,
    };
    let start = selected
        .saturating_sub(budget / 2)
        .min(folders.len().saturating_sub(budget));
    let mut area = area;
    if sources {
        let title = heading_name(c, active(Focus::Places) || active(Focus::Phone), style.places.clone());
        let count = if folders.len() > budget && open_place < split {
            vec![Span::styled(format!("{} / {split}", open_place + 1), c.colors.quiet)]
        } else {
            Vec::new()
        };
        area = c.heading(area, vec![title], count);
    }
    let at = Cells::of(area);
    let mut y = i32::from(area.y);
    for (i, place) in folders
        .iter()
        .enumerate()
        .skip(start)
        .take(if sources { budget } else { 0 })
    {
        draw_place_row(c, app, at, y, 1, i, place, open_place, focused, places.len() > 1);
        y += 1;
    }

    if let Some(phone) = app.phone.state.as_ref().filter(|_| sources && phone_rows > 0) {
        let live = app.phone.is_live();
        let badge = if app.phone.connecting() {
            "connecting…"
        } else {
            phone.badge(live)
        };
        let accent = c.colors.accent(c.colors.now);
        let look = if live { bold(accent) } else { c.colors.text.into() };
        let badge_style = if live { bold(accent) } else { c.colors.quiet };
        let here = active(Focus::Phone);
        let (look, badge_style) = if here {
            (bold(c.colors.cursor()), c.colors.cursor())
        } else {
            (look, badge_style)
        };
        if here {
            c.cursor(at, y, 1, at.x + PAD);
        } else if live {
            c.fill(at, y, 1, c.colors.resting());
        }
        let taken = width(badge) as u16 + PAD + 1;
        c.text(at.within(PAD, taken), y, phone.label(), look);
        c.at_right(at.within(0, PAD), y, badge, badge_style);
        c.hit(at, y, 1, Hit::Phone);
        y += 1;
    }

    if single && sources {
        return;
    }
    if !playlists.is_empty() && (!single || section == Focus::Playlists) {
        let open_pl_idx = open_place.checked_sub(split);
        let pl_count = match open_pl_idx {
            Some(at) => format!("{} / {}", at + 1, playlists.len()),
            None => playlists.len().to_string(),
        };
        let pl_title = heading_name(c, active(Focus::Playlists), "Playlists".into());
        let count = vec![Span::styled(pl_count, c.colors.quiet)];
        if single {
            y = c.heading(area, vec![pl_title], count).y.into();
        } else {
            c.rule(area, y + 1, vec![pl_title], count);
            y += 2;
        }
        let avail = usize::try_from(i32::from(area.bottom()) - y).unwrap_or(0);
        let budget = if single {
            avail
        } else if open_pl_idx.is_some() {
            avail.saturating_sub(5).max(1)
        } else {
            (avail / 3).clamp(4, 8).min(avail.saturating_sub(3))
        };
        let center = open_pl_idx.unwrap_or(0);
        let start = center
            .saturating_sub(budget / 2)
            .min(playlists.len().saturating_sub(budget));
        for (i, place) in playlists.iter().enumerate().skip(start).take(budget) {
            draw_place_row(c, app, at, y, 1, split + i, place, open_place, focused, true);
            y += 1;
        }
        if single {
            return;
        }
    }

    let records = app.browser.records();
    // During a search the one that what is under the cursor belongs to.
    let found = app.browser.search.as_ref().and_then(|search| search.hit());
    let open = found.map_or(app.browser.open_record(), |song| app.browser.record_of(song));
    let count = match records.len() {
        0 => String::new(),
        all => format!("{} / {all}", open + 1),
    };
    let title = heading_name(c, active(Focus::Albums), style.title.clone());
    // A free row, or the last place would run into the line.
    let count = vec![Span::styled(count, c.colors.quiet)];
    if single {
        y = i32::from(c.heading(area, vec![title], count).y) - 1;
    } else {
        y += 1;
        c.rule(area, y, vec![title], count);
    }
    let height = usize::try_from(i32::from(area.bottom()) - y - 1).unwrap_or(0);
    let rows = rows(app);
    let shown = window(&rows, open, height);
    for row in &rows[shown] {
        y += 1;
        match row {
            Row::Blank => {}
            Row::Owner(i) => {
                if let Some(song) = app.browser.song(records[*i].start) {
                    c.text(at.within(PAD, PAD), y, &song.album_artist, bold(c.colors.bright));
                }
            }
            Row::Record(i) => {
                record(c, app, *i, *i == open, at, y, 1);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_place_row(
    c: &mut Canvas,
    app: &App,
    at: Cells,
    y: i32,
    hit_height: u16,
    i: usize,
    place: &crate::browser::PlaceRow,
    open_place: usize,
    focused: bool,
    is_many: bool,
) {
    let is_open = i == open_place;
    let is_here = focused && app.index_row == IndexRow::Place && is_open;
    let is_one_of_many = is_open && is_many;
    let look = match is_open {
        true if is_here => bold(c.colors.cursor()),
        true if is_one_of_many => bold(c.colors.bright),
        _ => c.colors.text.into(),
    };
    let count = if is_here { look } else { c.colors.quiet };
    match is_one_of_many {
        _ if is_here => c.cursor(at, y, 1, at.x + PAD),
        true => c.fill(at, y, 1, c.colors.resting()),
        false => {}
    }
    c.text(at.within(PAD, COUNT), y, &place.label, look);
    c.at_right(at.within(0, PAD), y, &place.songs.to_string(), count);
    c.hit(at, y, hit_height, Hit::Place(i));
}

fn record(c: &mut Canvas, app: &App, i: usize, is_open: bool, at: Cells, y: i32, hit_height: u16) {
    let Some(song) = app.browser.song(app.browser.records()[i].start) else {
        return;
    };
    let label = song.album_name();
    let focused = app.focus == Pane::Index && app.index_row == IndexRow::Album;
    let plays = app.queue.current().is_some_and(|now| now.shares_record(song));
    let accent = c.accent(song);
    let cursor = c.colors.cursor();
    let (mark, name) = match is_open {
        true if focused => (cursor, cursor),
        _ if plays => (accent.into(), accent.into()),
        true => (accent.into(), c.colors.bright.into()),
        false => (accent.into(), c.colors.text.into()),
    };
    match is_open {
        true if focused => c.cursor(at, y, 1, at.x + MARKED),
        true => c.fill(at, y, 1, c.colors.resting()),
        false => {}
    }
    let symbols = &app.settings.symbols;
    c.text(at.within(MARK, 0), y, &symbols.record.to_string(), mark);
    let name = if is_open || plays { bold(name) } else { name };
    // How many of its songs were added.
    let sign = match app.queue.added_on(&song.record()) {
        _ if plays => app.sign().to_string(),
        0 => String::new(),
        next => format!("{next} next"),
    };
    let taken = width(&sign) as u16 + 1;
    c.text(at.within(MARKED, taken + PAD), y, label, name);
    let look = match plays || is_open && focused {
        true => mark,
        false => bold(c.colors.bright),
    };
    c.at_right(at.within(0, PAD), y, &sign, look);
    c.hit(at, y, hit_height, Hit::Record(i));
}

/// Every record under its artist, with a free row before the next one.
fn rows(app: &App) -> Vec<Row> {
    let mut rows = Vec::new();
    for (i, songs) in app.browser.records().iter().enumerate() {
        if app.browser.starts_artist(songs.start) {
            rows.extend((i > 0).then_some(Row::Blank));
            rows.push(Row::Owner(i));
        }
        rows.push(Row::Record(i));
    }
    rows
}

/// The rows that show, with the open record in the middle where that is
/// possible. They begin with an artist, unless the open one has more records
/// than fit, and end with a record.
fn window(rows: &[Row], open: usize, height: usize) -> Range<usize> {
    let is_owner = |i: &usize| matches!(rows[*i], Row::Owner(_));
    let at = rows
        .iter()
        .position(|row| matches!(row, Row::Record(i) if *i == open))
        .unwrap_or(0);
    let middle = at.saturating_sub(height / 2).min(rows.len().saturating_sub(height));
    let top = (middle..at).find(is_owner).unwrap_or(middle);
    let mut end = (top + height).min(rows.len());
    while end > top && !matches!(rows[end - 1], Row::Record(_)) {
        end -= 1;
    }
    top..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_artist_keeps_its_records() {
        // Three artists with three records each.
        let rows: Vec<Row> = (0..9)
            .flat_map(|i| {
                (i % 3 == 0)
                    .then_some(Row::Owner(i))
                    .into_iter()
                    .chain([Row::Record(i)])
            })
            .collect();
        assert_eq!(window(&rows, 0, 20), 0..12);
        assert_eq!(window(&rows, 4, 6), 4..10);
        assert_eq!(window(&rows, 8, 6), 8..12);
        // One row more would be an artist without a record.
        assert_eq!(window(&rows, 0, 5), 0..4);
        assert_eq!(window(&rows, 5, 2), 6..8);
        assert!(window(&rows, 0, 0).is_empty());
        assert_eq!(window(&[], 0, 5), 0..0);
    }
}
