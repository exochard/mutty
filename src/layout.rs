//! Screens drawn as text: each word is a cell, a name repeated over
//! neighbouring cells is one area, and a view may stand inside another.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use ratatui::layout::{Constraint, Layout, Margin, Rect, Size};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Tabs,
    Nav,
    Controls,
    Title,
    Notes,
    Lyrics,
    Wave,
    Cover,
    About,
    Tuning,
    Index,
    Records,
    Queue,
    Line,
}

impl Pane {
    pub const ALL: [Pane; 14] = [
        Pane::Tabs,
        Pane::Nav,
        Pane::Controls,
        Pane::Title,
        Pane::Notes,
        Pane::Lyrics,
        Pane::Wave,
        Pane::Cover,
        Pane::About,
        Pane::Tuning,
        Pane::Index,
        Pane::Records,
        Pane::Queue,
        Pane::Line,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Pane::Tabs => "tabs",
            Pane::Nav => "nav",
            Pane::Controls => "controls",
            Pane::Title => "title",
            Pane::Notes => "notes",
            Pane::Lyrics => "lyrics",
            Pane::Wave => "wave",
            Pane::Cover => "cover",
            Pane::About => "about",
            Pane::Tuning => "tuning",
            Pane::Index => "index",
            Pane::Records => "records",
            Pane::Queue => "queue",
            Pane::Line => "line",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Pane::ALL.into_iter().find(|pane| pane.name() == name)
    }

    /// Whether the cursor can enter the pane: a list, or the song that plays.
    pub fn is_list(self) -> bool {
        matches!(self, Pane::About | Pane::Index | Pane::Records | Pane::Queue)
    }
}

/// The pane that a name with a form stands for: `records-small` is the records.
pub fn form_of(name: &str) -> Option<Pane> {
    Pane::named(name.split_once('-')?.0)
}

/// A view as it is written in the settings.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drawing {
    draw: String,
    rows: Option<String>,
    columns: Option<String>,
    /// Empty cells between columns, and empty lines between rows.
    #[serde(default)]
    gap: u16,
    #[serde(default)]
    gap_rows: u16,
    /// Lines around everything that is drawn, instead of the gaps.
    #[serde(default)]
    lines: bool,
    /// Lists that are only there while the cursor is in them.
    #[serde(default)]
    drawers: String,
    /// The view to use instead when there is less room than `small_under`.
    small: Option<String>,
    small_under: Option<String>,
}

/// Cells an area covers, as half-open ranges.
#[derive(Clone, Debug)]
struct Area {
    name: String,
    /// What the name means; `None` for a view.
    pane: Option<Pane>,
    columns: (usize, usize),
    rows: (usize, usize),
}

/// How wide a column or how tall a row is.
#[derive(Clone, Copy, Debug)]
enum Extent {
    Of(Constraint),
    /// A row as tall as what is drawn there is wide, up to half of the view.
    Square,
    /// As much as what is drawn there has something to show for.
    Fit,
}

impl Extent {
    /// Takes what room is left, rather than a number of cells.
    fn is_flexible(&self) -> bool {
        matches!(self, Extent::Of(size) if !matches!(size, Constraint::Length(_)))
    }
}

#[derive(Clone, Debug)]
struct Grid {
    columns: Vec<Extent>,
    rows: Vec<Extent>,
    gap: u16,
    gap_rows: u16,
    has_lines: bool,
    drawers: Vec<Pane>,
    areas: Vec<Area>,
    small: Option<((u16, u16), String)>,
}

/// Names of the views and panes that are switched off, each together with its
/// other forms: `records` stands for `records-small` too.
pub type Hidden = BTreeSet<String>;

/// Whether a view is another form of the one with this name.
pub fn is_form(view: &str, of: &str) -> bool {
    view.strip_prefix(of).is_some_and(|rest| rest.starts_with('-'))
}

/// The room a view is given, and what decides how it is shared.
pub struct Room<'a> {
    pub area: Rect,
    /// Width and height of a cell, for what has to come out square.
    pub cell: Size,
    pub hidden: &'a Hidden,
    /// The drawer that is open; `None` opens all of them.
    pub cursor: Option<Pane>,
    /// There are lines around it already.
    pub is_framed: bool,
    /// How many rows a list needs, by its name in the drawing, where it can have
    /// so many, and whether there are lines around it for its heading.
    pub rows: &'a dyn Fn(Pane, &str, u16, bool) -> u16,
    /// How many columns the text of a title needs, by its name in the drawing, and
    /// whether there are lines around it.
    pub columns: &'a dyn Fn(&str, bool) -> u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    pub pane: Pane,
    /// As it is drawn, which can be another form of the pane.
    pub name: String,
    pub area: Rect,
    /// It has just the rows it needs.
    pub fits: bool,
    /// There are lines around it.
    pub is_framed: bool,
}

impl Spot {
    /// Its area together with the lines around it.
    pub fn with_lines(&self) -> Rect {
        match self.is_framed {
            true => self.area.outer(Margin::new(1, 1)),
            false => self.area,
        }
    }
}

/// Where everything on a screen goes, left to right and top to bottom.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    pub spots: Vec<Spot>,
    /// What has lines around it.
    pub frames: Vec<Rect>,
}

impl Placed {
    pub fn area(&self, pane: Pane) -> Option<Rect> {
        Some(self.spots.iter().find(|spot| spot.pane == pane)?.area)
    }

    pub fn lists(&self) -> impl Iterator<Item = &Spot> {
        self.spots.iter().filter(|spot| spot.pane.is_list())
    }

    /// Keep the browsing order first, then the controls above the lists.
    pub fn focusable(&self) -> impl Iterator<Item = &Spot> {
        self.lists().chain(
            self.spots
                .iter()
                .filter(|spot| matches!(spot.pane, Pane::Lyrics | Pane::Wave | Pane::Tuning)),
        )
    }
}

/// All views of the settings, checked against each other.
#[derive(Clone, Debug, Default)]
pub struct Views(BTreeMap<String, Grid>);

/// `12`, `30%` or `2fr`.
pub fn parse_size(word: &str) -> Result<Constraint> {
    let number = |text: &str| {
        text.parse::<u16>()
            .with_context(|| format!("{word:?} is not a size like 12, 30% or 1fr"))
    };
    Ok(if let Some(share) = word.strip_suffix("fr") {
        Constraint::Fill(number(share)?)
    } else if let Some(percent) = word.strip_suffix('%') {
        Constraint::Percentage(number(percent)?)
    } else {
        Constraint::Length(number(word)?)
    })
}

fn parse_height(word: &str) -> Result<Extent> {
    match word {
        "square" => Ok(Extent::Square),
        word => parse_width(word),
    }
}

fn parse_width(word: &str) -> Result<Extent> {
    match word {
        "fit" => Ok(Extent::Fit),
        size => parse_size(size).map(Extent::Of),
    }
}

/// As many sizes as were drawn; without a list everything shares evenly.
fn sizes<T>(text: Option<&str>, parse: fn(&str) -> Result<T>, count: usize, what: &str) -> Result<Vec<T>> {
    let Some(text) = text else {
        return (0..count).map(|_| parse("1fr")).collect();
    };
    let sizes = text.split_whitespace().map(parse).collect::<Result<Vec<_>>>()?;
    ensure!(
        sizes.len() == count,
        "{what} lists {} sizes for {count} {what} drawn",
        sizes.len()
    );
    Ok(sizes)
}

/// `100x36`: columns, then rows.
fn room(text: &str) -> Result<(u16, u16)> {
    let pair = text
        .split_once('x')
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
    pair.with_context(|| format!("{text:?} is not a size like 100x36"))
}

impl Grid {
    /// `known` tells the other views, and `forms` the panes with a form.
    fn parse(drawing: &Drawing, known: impl Fn(&str) -> bool, forms: &BTreeSet<String>) -> Result<Self> {
        let cells: Vec<Vec<&str>> = drawing
            .draw
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>())
            .filter(|r| !r.is_empty())
            .collect();
        let width = cells.first().context("nothing is drawn")?.len();
        ensure!(
            cells.iter().all(|r| r.len() == width),
            "every line of the drawing needs the same number of words"
        );

        let mut spans: BTreeMap<&str, Area> = BTreeMap::new();
        for (y, row) in cells.iter().enumerate() {
            for (x, &name) in row.iter().enumerate().filter(|(_, n)| **n != ".") {
                // A tab may share a pane's name; inside a drawing the pane is meant.
                let pane = Pane::named(name).or_else(|| form_of(name).filter(|_| forms.contains(name)));
                ensure!(pane.is_some() || known(name), "{name:?} is neither a pane nor a view");
                let area = spans.entry(name).or_insert(Area {
                    name: name.to_string(),
                    pane,
                    columns: (x, x + 1),
                    rows: (y, y + 1),
                });
                area.columns = (area.columns.0.min(x), area.columns.1.max(x + 1));
                area.rows = (area.rows.0.min(y), area.rows.1.max(y + 1));
            }
        }
        for (name, a) in &spans {
            let whole = cells[a.rows.0..a.rows.1]
                .iter()
                .all(|r| r[a.columns.0..a.columns.1].iter().all(|n| n == name));
            ensure!(whole, "the cells of {name:?} do not form a rectangle");
        }
        let small = match (&drawing.small, &drawing.small_under) {
            (Some(name), Some(under)) => {
                ensure!(known(name), "small names {name:?}, which is not a view");
                Some((room(under)?, name.clone()))
            }
            (None, None) => None,
            _ => bail!("small and small_under belong together"),
        };
        let rows = sizes(drawing.rows.as_deref(), parse_height, cells.len(), "rows")?;
        for (y, height) in rows.iter().enumerate() {
            let mut alone = spans.values().filter(|a| a.rows == (y, y + 1));
            match height {
                Extent::Of(_) => {}
                Extent::Square => ensure!(
                    alone.next().is_some(),
                    "a square row needs something drawn in that row alone"
                ),
                Extent::Fit => ensure!(
                    alone.any(|a| matches!(a.pane, Some(Pane::Queue | Pane::Records))),
                    "a row can only fit the queue or the records, drawn in that row alone"
                ),
            }
        }
        let columns = sizes(drawing.columns.as_deref(), parse_width, width, "columns")?;
        for (x, _) in columns.iter().enumerate().filter(|(_, c)| matches!(c, Extent::Fit)) {
            let mut alone = spans.values().filter(|a| a.columns == (x, x + 1));
            ensure!(
                alone.any(|a| a.pane == Some(Pane::Title)),
                "a column can only fit a title, drawn in that column alone"
            );
        }
        let drawer = |name: &str| {
            let pane = Pane::named(name).filter(|pane| pane.is_list());
            pane.with_context(|| format!("drawers lists {name:?}, which is not a list"))
        };
        Ok(Grid {
            columns,
            rows,
            // A line takes the place of a gap.
            gap: if drawing.lines { 1 } else { drawing.gap },
            gap_rows: if drawing.lines { 1 } else { drawing.gap_rows },
            has_lines: drawing.lines,
            drawers: drawing.drawers.split_whitespace().map(drawer).collect::<Result<_>>()?,
            areas: spans.into_values().collect(),
            small,
        })
    }

    fn inner(&self) -> impl Iterator<Item = &str> {
        let nested = self.areas.iter().filter(|a| a.pane.is_none());
        let nested = nested.map(|a| a.name.as_str());
        nested.chain(self.small.iter().map(|(_, name)| name.as_str()))
    }
}

impl Views {
    pub fn parse(drawings: &BTreeMap<String, Drawing>, forms: &BTreeSet<String>) -> Result<Self> {
        let mut views = BTreeMap::new();
        for (name, drawing) in drawings {
            let grid = Grid::parse(drawing, |n| drawings.contains_key(n), forms);
            let grid = grid.with_context(|| format!("view.{name}"))?;
            views.insert(name.clone(), grid);
        }
        let views = Views(views);
        for name in views.0.keys() {
            views.check_ends(name, &mut Vec::new())?;
        }
        Ok(views)
    }

    /// A view that contained itself would never finish drawing.
    fn check_ends<'a>(&'a self, name: &'a str, path: &mut Vec<&'a str>) -> Result<()> {
        ensure!(!path.contains(&name), "view.{name} contains itself");
        path.push(name);
        for inner in self.0[name].inner() {
            self.check_ends(inner, path)?;
        }
        path.pop();
        Ok(())
    }

    pub fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// The name of every pane and view that is drawn inside another.
    pub fn parts(&self) -> BTreeSet<&str> {
        let areas = self.0.values().flat_map(|grid| &grid.areas);
        areas.map(|a| a.name.as_str()).collect()
    }

    /// Where everything of a view goes, but for what is hidden.
    pub fn place(&self, name: &str, room: &Room) -> Placed {
        let mut hidden = room.hidden.clone();
        loop {
            let (mut out, mut empty) = (Placed::default(), Vec::new());
            let room = Room {
                hidden: &hidden,
                ..*room
            };
            self.place_into(name, &room, &mut out, &mut empty);
            // A view with nothing left in it goes too, which moves the others.
            if empty.iter().all(|view| *view == name) {
                out.spots.sort_by_key(|spot| (spot.area.y, spot.area.x));
                return out;
            }
            hidden.extend(empty);
        }
    }

    fn place_into(&self, name: &str, room: &Room, out: &mut Placed, empty: &mut Vec<String>) {
        let Room { area, cell, hidden, .. } = *room;
        let Some(grid) = self.0.get(name) else { return };
        if let Some(((width, height), small)) = &grid.small
            && (area.width < *width || area.height < *height)
        {
            // Empty by either name, it is the one that is drawn that goes.
            let before = empty.len();
            self.place_into(small, room, out, empty);
            for view in empty[before..].iter_mut().filter(|view| *view == small) {
                *view = name.to_string();
            }
            return;
        }
        let (gone, shown): (Vec<&Area>, Vec<&Area>) = grid.areas.iter().partition(|a| {
            let is_shut = |pane: Pane| grid.drawers.contains(&pane) && room.cursor.is_some_and(|open| open != pane);
            let is_hidden = hidden.contains(&a.name) || hidden.iter().any(|name| is_form(&a.name, name));
            // Where rows fit what is in them, a queue without a song has none.
            let is_empty = |pane: Pane| {
                let fits = grid.rows.iter().any(|row| matches!(row, Extent::Fit));
                pane == Pane::Queue && fits && (room.rows)(pane, &a.name, area.height, grid.has_lines) == 0
            };
            is_hidden || a.pane.is_some_and(|pane| is_shut(pane) || is_empty(pane))
        });
        if shown.is_empty() {
            return empty.push(name.to_string());
        }
        // Its own lines are those that are there already.
        let area = match grid.has_lines && !room.is_framed {
            true => area.inner(Margin::new(1, 1)),
            false => area,
        };
        let spans = |areas: &[&Area], of: fn(&Area) -> (usize, usize)| areas.iter().map(|a| of(a)).collect::<Vec<_>>();
        let gives: Vec<bool> = grid.columns.iter().map(Extent::is_flexible).collect();
        let columns = open(&gives, &spans(&gone, |a| a.columns), &spans(&shown, |a| a.columns));
        // Without a queue the records take all that is left.
        let has_queue = shown.iter().any(|a| a.pane == Some(Pane::Queue));
        let gives = |row: &Extent| row.is_flexible() || !has_queue && matches!(row, Extent::Fit);
        let gives: Vec<bool> = grid.rows.iter().map(gives).collect();
        let rows = open(&gives, &spans(&gone, |a| a.rows), &spans(&shown, |a| a.rows));

        let fixed = columns.iter().map(|x| match grid.columns[*x] {
            Extent::Of(Constraint::Length(cells)) => cells,
            _ => 0,
        });
        let gaps = grid.gap.saturating_mul(columns.len().saturating_sub(1) as u16);
        let own_width = area.width.saturating_sub(fixed.fold(gaps, u16::saturating_add));
        // What fits a title leaves the columns with a size of their own alone, and
        // takes the room that nothing else does.
        let is_full = columns.iter().any(|x| grid.columns[*x].is_flexible());
        let widths = columns.iter().map(|x| match grid.columns[*x] {
            Extent::Of(size) => size,
            _ if !is_full => Constraint::Fill(1),
            _ => {
                let alone = shown.iter().filter(|a| a.columns == (*x, x + 1));
                let titles = alone.filter(|a| a.pane == Some(Pane::Title));
                let needs = titles
                    .map(|a| (room.columns)(&a.name, grid.has_lines))
                    .max()
                    .unwrap_or(0);
                Constraint::Length(needs.min(own_width))
            }
        });
        let across = Layout::horizontal(widths).spacing(grid.gap).split(area);
        let across = |a: &Area| {
            let (first, last) = ends(a.columns, &columns, &across)?;
            Some((first.x, last.right().saturating_sub(first.x)))
        };
        let fixed = rows.iter().map(|y| match grid.rows[*y] {
            Extent::Of(Constraint::Length(rows)) => rows,
            _ => 0,
        });
        let spaces = grid.gap_rows.saturating_mul(rows.len().saturating_sub(1) as u16);
        let left = area.height.saturating_sub(fixed.fold(spaces, u16::saturating_add));
        let height = |y: &usize| match grid.rows[*y] {
            Extent::Of(size) => size,
            Extent::Square => {
                let alone = shown.iter().filter(|a| a.rows == (*y, y + 1));
                let wide = u32::from(alone.filter_map(|a| across(a)).map(|(_, w)| w).max().unwrap_or(0));
                let tall = (wide * u32::from(cell.width)).div_ceil(u32::from(cell.height.max(1)));
                Constraint::Length((tall as u16).min(area.height / 2))
            }
            Extent::Fit => {
                let queue = shown.iter().find(|a| a.pane == Some(Pane::Queue));
                let queue = queue.map_or(0, |a| {
                    (room.rows)(Pane::Queue, &a.name, left / 2, grid.has_lines).min(left / 2)
                });
                let other_fill = shown.iter().any(|a| {
                    a.pane != Some(Pane::Queue)
                        && a.pane != Some(Pane::Records)
                        && a.rows.0 > *y
                        && matches!(grid.rows[a.rows.0], Extent::Of(Constraint::Fill(_)))
                });
                let reserved = if other_fill { queue.max(left / 3) } else { queue };
                let needs = |a: &&Area| match a.pane? {
                    // Nobody else wants what the records would leave.
                    Pane::Records if reserved == 0 => Some(left),
                    Pane::Records => {
                        Some((room.rows)(Pane::Records, &a.name, left - reserved, grid.has_lines).min(left - reserved))
                    }
                    _ => Some(queue),
                };
                let alone = shown.iter().filter(|a| a.rows == (*y, y + 1));
                Constraint::Length(alone.filter_map(needs).max().unwrap_or(0))
            }
        };
        let down = Layout::vertical(rows.iter().map(height))
            .spacing(grid.gap_rows)
            .split(area);
        for a in &shown {
            let (Some((x, width)), Some((top, bottom))) = (across(a), ends(a.rows, &rows, &down)) else {
                continue;
            };
            let rect = Rect {
                x,
                y: top.y,
                width,
                height: bottom.bottom().saturating_sub(top.y),
            };
            if grid.has_lines && !rect.is_empty() {
                out.frames.push(rect);
            }
            match a.pane {
                _ if rect.is_empty() => {}
                Some(pane) => out.spots.push(Spot {
                    pane,
                    name: a.name.clone(),
                    area: rect,
                    fits: a.rows.1 == a.rows.0 + 1 && matches!(grid.rows[a.rows.0], Extent::Fit),
                    is_framed: grid.has_lines,
                }),
                None => {
                    let inner = Room {
                        area: rect,
                        is_framed: grid.has_lines,
                        ..*room
                    };
                    self.place_into(&a.name, &inner, out, empty);
                }
            }
        }
    }
}

/// The columns or rows that stay once some areas are gone. Each goes with what
/// was in it, unless something else stands there and nowhere else. `gives` tells
/// which of them take what room is left.
fn open(gives: &[bool], gone: &[(usize, usize)], shown: &[(usize, usize)]) -> Vec<usize> {
    let within = |i: usize| move |span: &(usize, usize)| (span.0..span.1).contains(&i);
    let is_held = |i: usize| shown.contains(&(i, i + 1));
    // Beside something else that stays, the free ones between them stay too.
    let takes = |span: &&(usize, usize)| !(span.0..span.1).any(is_held);
    let mut open: Vec<bool> = (0..gives.len())
        .map(|i| !gone.iter().filter(takes).any(within(i)))
        .collect();
    // What is shown needs a place, and something has to take the room.
    for (from, to) in shown {
        if !open[*from..*to].contains(&true) {
            open[(*from..*to).find(|i| gives[*i]).unwrap_or(*from)] = true;
        }
    }
    if !(0..gives.len()).any(|i| open[i] && gives[i])
        && let Some(i) = (0..gives.len()).find(|i| gives[*i] && shown.iter().any(within(*i)))
    {
        open[i] = true;
    }
    (0..gives.len()).filter(|i| open[*i]).collect()
}

/// The first and the last of the open tracks that an area covers.
fn ends(span: (usize, usize), open: &[usize], places: &[Rect]) -> Option<(Rect, Rect)> {
    let from = open.partition_point(|i| *i < span.0);
    let to = open.partition_point(|i| *i < span.1);
    let own = places.get(from..to)?;
    Some((*own.first()?, *own.last()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn views(text: &str) -> Result<Views> {
        Views::parse(
            &toml::from_str(text)?,
            &BTreeSet::from(["records-small", "title-small"].map(String::from)),
        )
    }

    fn error(text: &str) -> String {
        format!("{:#}", views(text).unwrap_err())
    }

    /// Panes and areas of the view `main`, in cells twice as high as wide.
    fn place(views: &Views, (width, height): (u16, u16), hidden: &[&str], cursor: Pane) -> Vec<(Pane, Rect)> {
        let room = Room {
            area: Rect::new(0, 0, width, height),
            cell: Size::new(1, 2),
            hidden: &hidden.iter().map(|n| n.to_string()).collect(),
            cursor: Some(cursor),
            is_framed: false,
            rows: &|_, _, room, _| 6.min(room),
            columns: &|name, _| name.len() as u16,
        };
        let placed = views.place("main", &room);
        placed.spots.into_iter().map(|spot| (spot.pane, spot.area)).collect()
    }

    #[test]
    fn a_drawing_becomes_areas() {
        let v = views(
            r#"
            [main]
            rows = "1fr 3"
            columns = "10 1fr"
            draw = """
            index records-small
            cover stage
            """
            [stage]
            draw = """
            title
            line
            wave
            """
            "#,
        )
        .unwrap();
        let placed = place(&v, (50, 20), &[], Pane::Records);
        assert_eq!(placed[0], (Pane::Index, Rect::new(0, 0, 10, 17)));
        assert_eq!(placed[1], (Pane::Records, Rect::new(10, 0, 40, 17)));
        assert_eq!(placed[2], (Pane::Cover, Rect::new(0, 17, 10, 3)));
        assert_eq!(placed[4], (Pane::Line, Rect::new(10, 18, 40, 1)));
        // A form goes by the name of its pane.
        assert_eq!(place(&v, (50, 20), &["records"], Pane::Records).len(), 5);
    }

    #[test]
    fn views_with_lines_share_them() {
        let v = views(
            r#"
            [main]
            lines = true
            columns = "10 1fr"
            draw = "index right"
            [right]
            lines = true
            rows = "3 1fr"
            draw = """
            title
            plain
            """
            [plain]
            draw = """
            records
            line
            """
            "#,
        )
        .unwrap();
        let room = Room {
            area: Rect::new(0, 0, 40, 20),
            cell: Size::new(1, 2),
            hidden: &Hidden::new(),
            cursor: None,
            is_framed: false,
            rows: &|_, _, room, _| room,
            columns: &|_, _| 0,
        };
        let placed = v.place("main", &room);
        // The view within has no second line around it.
        let areas: Vec<_> = placed.spots.iter().map(|s| (s.pane, s.area, s.is_framed)).collect();
        assert_eq!(areas[0], (Pane::Index, Rect::new(1, 1, 10, 18), true));
        assert_eq!(areas[1], (Pane::Title, Rect::new(12, 1, 27, 3), true));
        // What a view without lines holds has none, but the view itself has.
        assert_eq!(areas[2], (Pane::Records, Rect::new(12, 5, 27, 7), false));
        let frames = [(1, 1, 10, 18), (12, 1, 27, 18), (12, 1, 27, 3), (12, 5, 27, 14)];
        for (x, y, width, height) in frames {
            assert!(
                placed.frames.contains(&Rect::new(x, y, width, height)),
                "{:?}",
                placed.frames
            );
        }
    }

    #[test]
    fn a_square_row_follows_the_width() {
        let v = views(
            "[main]\ncolumns = \"20 1fr\"\nrows = \"1fr square\"\ndraw = \"\"\"\nindex records\ncover records\"\"\"",
        )
        .unwrap();
        let cover = |rows| place(&v, (50, rows), &[], Pane::Records)[2];
        assert_eq!(cover(40), (Pane::Cover, Rect::new(0, 30, 20, 10)));
        // The lists keep at least half.
        assert_eq!(cover(12), (Pane::Cover, Rect::new(0, 6, 20, 6)));
        let error = error("[a]\nrows = \"1 square\"\ndraw = \"\"\"\nrecords\nrecords\"\"\"");
        assert!(error.contains("a square row needs something"), "{error}");
    }

    #[test]
    fn the_queue_takes_the_rows_it_needs() {
        let v = views("[main]\nrows = \"1fr fit\"\ndraw = \"\"\"\nrecords\nqueue\"\"\"").unwrap();
        let queue = |rows| place(&v, (50, rows), &[], Pane::Records)[1].1;
        assert_eq!((queue(20), queue(8)), (Rect::new(0, 14, 50, 6), Rect::new(0, 4, 50, 4)));
        // Rows of a set height come first.
        let v = views("[main]\nrows = \"1fr 3 fit\"\ndraw = \"\"\"\nrecords\n.\nqueue\"\"\"").unwrap();
        assert_eq!(place(&v, (50, 11), &[], Pane::Records)[1].1, Rect::new(0, 7, 50, 4));
        // The records leave it what it needs, as long as it is there.
        let v = views("[main]\nrows = \"fit 1fr\"\ndraw = \"\"\"\nrecords\nqueue\"\"\"").unwrap();
        for (hidden, needs, rows) in [(&[][..], 6, 10), (&["queue"], 6, 20), (&[], 0, 20)] {
            let room = Room {
                area: Rect::new(0, 0, 80, 20),
                cell: Size::new(1, 2),
                hidden: &hidden.iter().map(|name| name.to_string()).collect(),
                cursor: None,
                is_framed: false,
                rows: &|pane, _, _, _| if pane == Pane::Queue { needs } else { 10 },
                columns: &|_, _| 0,
            };
            assert_eq!(v.place("main", &room).area(Pane::Records).unwrap().height, rows);
        }
        // Without a song in it there is no line around nothing.
        let v = views("[main]\nlines = true\nrows = \"fit 1fr\"\ndraw = \"\"\"\nrecords\nqueue\"\"\"").unwrap();
        let room = Room {
            area: Rect::new(0, 0, 80, 20),
            cell: Size::new(1, 2),
            hidden: &Hidden::new(),
            cursor: None,
            is_framed: false,
            rows: &|_, _, _, _| 0,
            columns: &|_, _| 0,
        };
        assert_eq!(v.place("main", &room).frames, [Rect::new(1, 1, 78, 18)]);
        // Nor beside a list that is as high as both.
        let v = views(
            "[main]\nlines = true\ncolumns = \"20 1fr\"\nrows = \"fit 1fr\"\ndraw = \"\"\"\nindex records\nindex queue\"\"\"",
        );
        let areas = v.unwrap().place("main", &room).frames;
        assert_eq!(areas, [Rect::new(1, 1, 20, 18), Rect::new(22, 1, 57, 18)]);
        let error = error("[a]\nrows = \"1fr fit\"\ndraw = \"\"\"\nqueue\nindex\"\"\"");
        assert!(error.contains("a row can only fit the queue or the records"), "{error}");
    }

    #[test]
    fn a_column_is_as_wide_as_the_title_in_it() {
        let v = views("[main]\ncolumns = \"fit 3 1fr\"\ndraw = \"title-small . notes\"").unwrap();
        let notes = |width, hidden: &[&str]| place(&v, (width, 5), hidden, Pane::Records);
        assert_eq!(
            notes(50, &[]),
            [
                (Pane::Title, Rect::new(0, 0, 11, 5)),
                (Pane::Notes, Rect::new(14, 0, 36, 5))
            ]
        );
        // The words come first.
        assert_eq!(notes(11, &[]), notes(11, &["notes"]));
        // Up to what has a size of its own, and without the notes they reach it.
        let v = views("[main]\ncolumns = \"fit 1fr 6\"\ndraw = \"title-small notes title\"").unwrap();
        let title = |width, hidden: &[&str]| place(&v, (width, 5), hidden, Pane::Records)[0].1.width;
        assert_eq!([title(50, &[]), title(12, &[]), title(50, &["notes"])], [11, 6, 44]);
        let error = error("[a]\ncolumns = \"fit 1fr\"\ndraw = \"index title\"");
        assert!(error.contains("a column can only fit a title"), "{error}");
    }

    #[test]
    fn a_drawer_opens_for_the_cursor() {
        let v = views("[main]\ncolumns = \"10 1fr\"\ndrawers = \"index\"\ndraw = \"index records\"").unwrap();
        let records = Rect::new(0, 0, 50, 20);
        assert_eq!(place(&v, (50, 20), &[], Pane::Records), [(Pane::Records, records)]);
        assert_eq!(
            place(&v, (50, 20), &[], Pane::Index)[1],
            (Pane::Records, Rect::new(10, 0, 40, 20))
        );
        let error = error("[a]\ndraw = \"cover\"\ndrawers = \"cover\"");
        assert!(error.contains("which is not a list"), "{error}");
    }

    #[test]
    fn what_is_hidden_leaves_its_room_to_the_rest() {
        let v = views(
            r#"
            [main]
            columns = "10 1fr"
            rows = "5 1fr 1"
            gap = 2
            gap_rows = 1
            draw = """
            side title
            side records
            line line
            """
            [side]
            rows = "1fr 1fr"
            draw = """
            index
            queue
            """
            "#,
        )
        .unwrap();
        let place = |names: &[&str]| place(&v, (50, 20), names, Pane::Records);
        let records = |names: &[&str]| place(names).into_iter().find(|(p, _)| *p == Pane::Records).unwrap().1;
        assert_eq!(records(&[]), Rect::new(12, 6, 38, 12));
        assert_eq!(records(&["side"]), Rect::new(0, 6, 50, 12));
        // A view without anything in it goes too.
        assert_eq!(records(&["index", "queue"]), Rect::new(0, 6, 50, 12));
        assert_eq!(records(&["title"]), Rect::new(12, 0, 38, 18));
        assert_eq!(place(&["index"])[0], (Pane::Queue, Rect::new(0, 0, 10, 18)));
        assert!(place(&["side", "title", "records", "line"]).is_empty());
    }

    #[test]
    fn mistakes_are_named() {
        assert!(error("[a]\ndraw = \"queue qeueu\"").contains("\"qeueu\" is neither a pane nor a view"));
        assert!(error("[a]\ndraw = \"records-samll\"").contains("\"records-samll\" is neither"));
        assert!(error("[a]\ndraw = \"\"\"\nindex queue\nqueue index\"\"\"").contains("do not form a rectangle"));
        assert!(error("[a]\nrows = \"1 1\"\ndraw = \"queue\"").contains("rows lists 2 sizes for 1 rows drawn"));
        assert!(error("[a]\ndraw = \"b\"\n[b]\ndraw = \"a\"").contains("contains itself"));
        assert!(error("[a]\ndraw = \"queue\"\nsmall = \"a\"\nsmall_under = \"9x9\"").contains("contains itself"));
    }

    #[test]
    fn no_terminal_is_too_small() {
        let v = views(
            "[main]\nrows = \"1 9 1fr fit\"\ngap = 3\ndraw = \"\"\"\ntabs tabs\ncover title\nindex records\nqueue queue\"\"\"",
        )
        .unwrap();
        for (w, h) in [(0, 0), (1, 1), (3, 2), (200, 1)] {
            let area = Rect::new(0, 0, w, h);
            let placed = place(&v, (w, h), &[], Pane::Records);
            assert!(placed.iter().all(|(_, r)| area.intersection(*r) == *r), "{w}x{h}");
        }
    }
}
