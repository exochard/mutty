//! Screens drawn as text: each word is a cell, a name repeated over
//! neighbouring cells is one area, and a view may stand inside another.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use ratatui::layout::{Constraint, Layout, Rect, Size};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pane {
    Tabs,
    Places,
    Artists,
    Albums,
    Songs,
    Queue,
    Cover,
    Title,
    Spectrum,
    Wave,
    Progress,
    Line,
}

impl Pane {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "tabs" => Pane::Tabs,
            "places" => Pane::Places,
            "artists" => Pane::Artists,
            "albums" => Pane::Albums,
            "songs" => Pane::Songs,
            "queue" => Pane::Queue,
            "cover" => Pane::Cover,
            "title" => Pane::Title,
            "spectrum" => Pane::Spectrum,
            "wave" => Pane::Wave,
            "progress" => Pane::Progress,
            "line" => Pane::Line,
            _ => return None,
        })
    }

    /// Whether the pane is a list the cursor can enter.
    pub fn is_list(self) -> bool {
        matches!(
            self,
            Pane::Places | Pane::Artists | Pane::Albums | Pane::Songs | Pane::Queue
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
    #[serde(default)]
    gap: u16,
    /// The view to use instead when there is less room than `small_under`.
    small: Option<String>,
    small_under: Option<String>,
}

#[derive(Clone, Debug)]
enum Content {
    Pane(Pane),
    View(String),
}

/// Cells an area covers, as half-open ranges.
#[derive(Clone, Debug)]
struct Area {
    content: Content,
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
    areas: Vec<Area>,
    small: Option<((u16, u16), String)>,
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
                let content = match Pane::from_name(name) {
                    Some(pane) => Content::Pane(pane),
                    None if known(name) => Content::View(name.to_string()),
                    None => bail!("{name:?} is neither a pane nor a view"),
                };
                let area = spans.entry(name).or_insert(Area {
                    content,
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
            areas: spans.into_values().collect(),
            small,
        })
    }

    fn inner(&self) -> impl Iterator<Item = &str> {
        let nested = self.areas.iter().filter_map(|a| match &a.content {
            Content::View(name) => Some(name.as_str()),
            Content::Pane(_) => None,
        });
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

    /// Where each pane of a view goes, left to right and top to bottom. `cell` is
    /// the width and height of a cell, for what has to come out square.
    pub fn place(&self, name: &str, area: Rect, cell: Size) -> Vec<(Pane, Rect)> {
        let mut out = Vec::new();
        self.place_into(name, area, cell, &mut out);
        out.sort_by_key(|(_, r)| (r.y, r.x));
        out
    }

    fn place_into(&self, name: &str, area: Rect, cell: Size, out: &mut Vec<(Pane, Rect)>) {
        let Some(grid) = self.0.get(name) else { return };
        if let Some(((width, height), small)) = &grid.small
            && (area.width < *width || area.height < *height)
        {
            return self.place_into(small, area, cell, out);
        }
        let columns = Layout::horizontal(&grid.columns).spacing(grid.gap).split(area);
        let across = |a: &Area| {
            let (left, right) = (columns[a.columns.0], columns[a.columns.1 - 1]);
            (left.x, right.right().saturating_sub(left.x))
        };
        let height = |(y, height): (usize, &Height)| match height {
            Height::Of(size) => *size,
            Height::Square => {
                let alone = grid.areas.iter().filter(|a| a.rows == (y, y + 1));
                let wide = u32::from(alone.map(|a| across(a).1).max().unwrap_or(0));
                let tall = (wide * u32::from(cell.width)).div_ceil(u32::from(cell.height.max(1)));
                Constraint::Length((tall as u16).min(area.height / 2))
            }
        };
        let rows = Layout::vertical(grid.rows.iter().enumerate().map(height)).split(area);
        for a in &grid.areas {
            let (x, width) = across(a);
            let (top, bottom) = (rows[a.rows.0], rows[a.rows.1 - 1]);
            let rect = Rect {
                x,
                y: top.y,
                width,
                height: bottom.bottom().saturating_sub(top.y),
            };
            match &a.content {
                _ if rect.is_empty() => {}
                Content::Pane(pane) => out.push((*pane, rect)),
                Content::View(inner) => self.place_into(inner, rect, cell, out),
            }
        }
    }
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
            draw = """
            title
            progress
            wave
            """
            "#,
        )
        .unwrap();
        let placed = v.place("main", Rect::new(0, 0, 50, 20), Size::new(1, 2));
        assert_eq!(placed[0], (Pane::Artists, Rect::new(0, 0, 10, 17)));
        assert_eq!(placed[1], (Pane::Songs, Rect::new(10, 0, 40, 17)));
        assert_eq!(placed[2], (Pane::Cover, Rect::new(0, 17, 10, 3)));
        assert_eq!(placed[4], (Pane::Progress, Rect::new(10, 18, 40, 1)));
    }

    #[test]
    fn a_square_row_follows_the_width() {
        let v =
            views("[a]\ncolumns = \"20 1fr\"\nrows = \"1fr square\"\ndraw = \"\"\"\nartists songs\ncover songs\"\"\"")
                .unwrap();
        let cover = |rows| v.place("a", Rect::new(0, 0, 50, rows), Size::new(1, 2))[2];
        assert_eq!(cover(40), (Pane::Cover, Rect::new(0, 30, 20, 10)));
        // The lists keep at least half.
        assert_eq!(cover(12), (Pane::Cover, Rect::new(0, 6, 20, 6)));
        let error = error("[a]\nrows = \"1 square\"\ndraw = \"\"\"\nsongs\nsongs\"\"\"");
        assert!(error.contains("a square row needs something"), "{error}");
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
                v.place("a", area, Size::new(1, 2))
                    .iter()
                    .all(|(_, r)| area.intersection(*r) == *r),
                "{w}x{h}"
            );
        }
    }
}
