//! Screens drawn as text: each word is a cell, a name repeated over
//! neighbouring cells is one area, and a view may stand inside another.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use ratatui::layout::{Constraint, Layout, Rect, Size};
use serde::Deserialize;
use serde::de::IntoDeserializer;
use serde::de::value::{Error as NoSuchPane, StrDeserializer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pane {
    Tabs,
    Places,
    Artists,
    Albums,
    Songs,
    Lanes,
    Queue,
    Info,
    Title,
    Clock,
    Wave,
    Output,
    Notes,
    Spectrum,
    Cover,
    Line,
}

impl Pane {
    pub fn named(name: &str) -> Option<Self> {
        let name: StrDeserializer<NoSuchPane> = name.into_deserializer();
        Pane::deserialize(name).ok()
    }

    /// Whether the pane is a list the cursor can enter.
    pub fn is_list(self) -> bool {
        matches!(
            self,
            Pane::Places | Pane::Artists | Pane::Albums | Pane::Songs | Pane::Lanes | Pane::Queue
        )
    }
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
    /// One coloured ground below everything in the view.
    #[serde(default)]
    panel: bool,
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

#[derive(Clone, Copy, Debug)]
enum Height {
    Of(Constraint),
    /// As tall as what is drawn there is wide, up to half of the view.
    Square,
}

#[derive(Clone, Debug)]
struct Grid {
    columns: Vec<Constraint>,
    rows: Vec<Height>,
    gap: u16,
    gap_rows: u16,
    panel: bool,
    areas: Vec<Area>,
    small: Option<((u16, u16), String)>,
}

/// Names of the views and panes that are switched off, each together with its
/// other forms: `sidebar` stands for `sidebar-lists` too.
pub type Hidden = BTreeSet<String>;

/// Whether a view is another form of the one with this name.
pub fn is_form(view: &str, of: &str) -> bool {
    view.strip_prefix(of).is_some_and(|rest| rest.starts_with('-'))
}

/// Where everything on a screen goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    /// Left to right and top to bottom.
    pub panes: Vec<(Pane, Rect)>,
    /// Views with a ground of their own, the outer before the inner.
    pub panels: Vec<Rect>,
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

fn parse_height(word: &str) -> Result<Height> {
    match word {
        "square" => Ok(Height::Square),
        size => parse_size(size).map(Height::Of),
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
    fn parse(drawing: &Drawing, known: impl Fn(&str) -> bool) -> Result<Self> {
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
                let pane = Pane::named(name);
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
        for (y, _) in rows.iter().enumerate().filter(|(_, h)| matches!(h, Height::Square)) {
            let alone = spans.values().any(|a| a.rows == (y, y + 1));
            ensure!(alone, "a square row needs something drawn in that row alone");
        }
        Ok(Grid {
            columns: sizes(drawing.columns.as_deref(), parse_size, width, "columns")?,
            rows,
            gap: drawing.gap,
            gap_rows: drawing.gap_rows,
            panel: drawing.panel,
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
    pub fn parse(drawings: &BTreeMap<String, Drawing>) -> Result<Self> {
        let mut views = BTreeMap::new();
        for (name, drawing) in drawings {
            let grid = Grid::parse(drawing, |n| drawings.contains_key(n)).with_context(|| format!("view.{name}"))?;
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

    /// Where everything of a view goes, but for what is hidden. `cell` is the
    /// width and height of a cell, for what has to come out square.
    pub fn place(&self, name: &str, area: Rect, cell: Size, hidden: &Hidden) -> Placed {
        let mut hidden = hidden.clone();
        loop {
            let (mut out, mut empty) = (Placed::default(), Vec::new());
            self.place_into(name, area, cell, &hidden, &mut out, &mut empty);
            // A view with nothing left in it goes too, which moves the others.
            if empty.iter().all(|view| *view == name) {
                out.panes.sort_by_key(|(_, r)| (r.y, r.x));
                return out;
            }
            hidden.extend(empty);
        }
    }

    fn place_into(
        &self,
        name: &str,
        area: Rect,
        cell: Size,
        hidden: &Hidden,
        out: &mut Placed,
        empty: &mut Vec<String>,
    ) {
        let Some(grid) = self.0.get(name) else { return };
        if let Some(((width, height), small)) = &grid.small
            && (area.width < *width || area.height < *height)
        {
            // Empty by either name, it is the one that is drawn that goes.
            let before = empty.len();
            self.place_into(small, area, cell, hidden, out, empty);
            for view in empty[before..].iter_mut().filter(|view| *view == small) {
                *view = name.to_string();
            }
            return;
        }
        let (gone, shown): (Vec<&Area>, Vec<&Area>) = grid
            .areas
            .iter()
            .partition(|a| hidden.contains(&a.name) || hidden.iter().any(|name| is_form(&a.name, name)));
        if shown.is_empty() {
            return empty.push(name.to_string());
        }
        if grid.panel {
            out.panels.push(area);
        }
        let spans = |areas: &[&Area], of: fn(&Area) -> (usize, usize)| areas.iter().map(|a| of(a)).collect::<Vec<_>>();
        let gives: Vec<bool> = grid.columns.iter().map(is_flexible).collect();
        let columns = open(&gives, &spans(&gone, |a| a.columns), &spans(&shown, |a| a.columns));
        let gives = grid.rows.iter().map(|height| match height {
            Height::Of(size) => is_flexible(size),
            Height::Square => false,
        });
        let gives: Vec<bool> = gives.collect();
        let rows = open(&gives, &spans(&gone, |a| a.rows), &spans(&shown, |a| a.rows));

        let widths = columns.iter().map(|i| grid.columns[*i]);
        let across = Layout::horizontal(widths).spacing(grid.gap).split(area);
        let across = |a: &Area| {
            let (first, last) = ends(a.columns, &columns, &across)?;
            Some((first.x, last.right().saturating_sub(first.x)))
        };
        let height = |y: &usize| match grid.rows[*y] {
            Height::Of(size) => size,
            Height::Square => {
                let alone = shown.iter().filter(|a| a.rows == (*y, y + 1));
                let wide = u32::from(alone.filter_map(|a| across(a)).map(|(_, w)| w).max().unwrap_or(0));
                let tall = (wide * u32::from(cell.width)).div_ceil(u32::from(cell.height.max(1)));
                Constraint::Length((tall as u16).min(area.height / 2))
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
            match a.pane {
                _ if rect.is_empty() => {}
                Some(pane) => out.panes.push((pane, rect)),
                None => self.place_into(&a.name, rect, cell, hidden, out, empty),
            }
        }
    }
}

/// Takes what room is left, rather than a number of cells.
fn is_flexible(size: &Constraint) -> bool {
    !matches!(size, Constraint::Length(_))
}

/// The columns or rows that stay once some areas are gone. Each goes with what
/// was in it, unless something else stands there and nowhere else. `gives` tells
/// which of them take what room is left.
fn open(gives: &[bool], gone: &[(usize, usize)], shown: &[(usize, usize)]) -> Vec<usize> {
    let within = |i: usize| move |span: &(usize, usize)| (span.0..span.1).contains(&i);
    let mut open: Vec<bool> = (0..gives.len())
        .map(|i| !gone.iter().any(within(i)) || shown.contains(&(i, i + 1)))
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
        Views::parse(&toml::from_str(text)?)
    }

    fn error(text: &str) -> String {
        format!("{:#}", views(text).unwrap_err())
    }

    #[test]
    fn a_drawing_becomes_areas() {
        let v = views(
            r#"
            [main]
            rows = "1fr 3"
            columns = "10 1fr"
            draw = """
            artists songs
            cover   deck
            """
            [deck]
            panel = true
            draw = """
            title
            clock
            wave
            """
            "#,
        )
        .unwrap();
        let Placed { panes: placed, panels } =
            v.place("main", Rect::new(0, 0, 50, 20), Size::new(1, 2), &Hidden::new());
        assert_eq!(panels, [Rect::new(10, 17, 40, 3)]);
        assert_eq!(placed[0], (Pane::Artists, Rect::new(0, 0, 10, 17)));
        assert_eq!(placed[1], (Pane::Songs, Rect::new(10, 0, 40, 17)));
        assert_eq!(placed[2], (Pane::Cover, Rect::new(0, 17, 10, 3)));
        assert_eq!(placed[4], (Pane::Clock, Rect::new(10, 18, 40, 1)));
    }

    #[test]
    fn a_square_row_follows_the_width() {
        let v =
            views("[a]\ncolumns = \"20 1fr\"\nrows = \"1fr square\"\ndraw = \"\"\"\nartists songs\ncover songs\"\"\"")
                .unwrap();
        let cover = |rows| {
            v.place("a", Rect::new(0, 0, 50, rows), Size::new(1, 2), &Hidden::new())
                .panes[2]
        };
        assert_eq!(cover(40), (Pane::Cover, Rect::new(0, 30, 20, 10)));
        // The lists keep at least half.
        assert_eq!(cover(12), (Pane::Cover, Rect::new(0, 6, 20, 6)));
        let error = error("[a]\nrows = \"1 square\"\ndraw = \"\"\"\nsongs\nsongs\"\"\"");
        assert!(error.contains("a square row needs something"), "{error}");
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
            side songs
            line line
            """
            [side]
            rows = "1fr 1fr"
            draw = """
            places
            artists
            """
            "#,
        )
        .unwrap();
        let place = |names: &[&str]| {
            let hidden = names.iter().map(|n| n.to_string()).collect();
            v.place("main", Rect::new(0, 0, 50, 20), Size::new(1, 2), &hidden).panes
        };
        let songs = |names: &[&str]| place(names).into_iter().find(|(p, _)| *p == Pane::Songs).unwrap().1;
        assert_eq!(songs(&[]), Rect::new(12, 6, 38, 12));
        assert_eq!(songs(&["side"]), Rect::new(0, 6, 50, 12));
        // A view without anything in it goes too.
        assert_eq!(songs(&["places", "artists"]), Rect::new(0, 6, 50, 12));
        assert_eq!(songs(&["title"]), Rect::new(12, 0, 38, 18));
        assert_eq!(place(&["places"])[0], (Pane::Artists, Rect::new(0, 0, 10, 18)));
        assert!(place(&["side", "title", "songs", "line"]).is_empty());
    }

    #[test]
    fn mistakes_are_named() {
        assert!(error("[a]\ndraw = \"songs sogns\"").contains("\"sogns\" is neither a pane nor a view"));
        assert!(error("[a]\ndraw = \"\"\"\nsongs queue\nqueue songs\"\"\"").contains("do not form a rectangle"));
        assert!(error("[a]\nrows = \"1 1\"\ndraw = \"songs\"").contains("rows lists 2 sizes for 1 rows drawn"));
        assert!(error("[a]\ndraw = \"b\"\n[b]\ndraw = \"a\"").contains("contains itself"));
        assert!(error("[a]\ndraw = \"songs\"\nsmall = \"a\"\nsmall_under = \"9x9\"").contains("contains itself"));
    }

    #[test]
    fn no_terminal_is_too_small() {
        let v = views("[a]\nrows = \"1 9 1fr\"\ngap = 3\ndraw = \"\"\"\ntabs tabs\ncover title\nsongs queue\"\"\"")
            .unwrap();
        for (w, h) in [(0, 0), (1, 1), (3, 2), (200, 1)] {
            let area = Rect::new(0, 0, w, h);
            assert!(
                v.place("a", area, Size::new(1, 2), &Hidden::new())
                    .panes
                    .iter()
                    .all(|(_, r)| area.intersection(*r) == *r),
                "{w}x{h}"
            );
        }
    }
}
