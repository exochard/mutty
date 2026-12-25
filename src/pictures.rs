//! Pictures under the text. kitty's graphics protocol lays them there, each
//! sent once and then only placed. Where there is no such protocol, or the
//! terminal is on another machine, cells are painted instead: two pixels each.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size};
use ratatui::style::Color;
use serde::Deserialize;

/// Below this kitty draws a picture under cells that have a ground of their own.
const UNDER_GROUNDS: i32 = -1_073_741_824;
/// A cell that is painted has one pixel above another.
const PAINTED: Size = Size { width: 1, height: 2 };
/// A terminal that has not read a picture by then never will.
const READ_WITHIN: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Way {
    /// By what the terminal says it can do.
    Auto,
    Kitty,
    Blocks,
}

/// What lies over what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Ground,
    Sleeve,
    Line,
    /// Where a line that moves fades out.
    Veil,
    Mark,
    Shade,
}

/// Which part of a picture shows, in pixels, and how many of them it is moved to
/// the right and down from the corner of its first cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Part {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub right: u16,
    pub down: u16,
}

impl Part {
    /// The cells that some of it lies in, from the first one on.
    fn covers(&self, (x, y): (u16, u16), cell: Size) -> Rect {
        let cells = |pixels: u32, moved: u16, of: u16| (pixels + u32::from(moved)).div_ceil(of.max(1).into()) as u16;
        Rect {
            x,
            y,
            width: cells(self.width, self.right, cell.width),
            height: cells(self.height, self.down, cell.height),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    x: u16,
    y: u16,
    part: Part,
    layer: Layer,
}

/// A picture the terminal has. It is dropped there once it is dropped here.
struct Sent {
    image: Weak<RgbaImage>,
    id: u32,
}

pub struct Pictures {
    can_place: bool,
    way: Way,
    /// What was wrong with the last one, and none has been placed since.
    has_failed: bool,
    /// Pixels of a cell as the terminal has them.
    cell: Size,
    /// The same as the window's size has it, which is not quite as exact.
    measured: Option<Size>,
    sent: Vec<Sent>,
    last_id: u32,
    wanted: Vec<(Arc<RgbaImage>, Place)>,
    /// What lies where, by the number of the picture and how many times it had
    /// been placed before.
    placed: HashMap<(u32, u32), Place>,
    /// Those the terminal has yet to read, and since when.
    files: Vec<(PathBuf, Instant)>,
    is_lost: bool,
    /// Half black, as large as the largest sleeve it had to cover.
    shade: Option<Arc<RgbaImage>>,
    /// Where sleeves were painted with cells.
    painted: Vec<Rect>,
}

impl Pictures {
    /// `can_place` when the terminal speaks kitty's protocol.
    pub fn new(can_place: bool, cell: Size) -> Self {
        Pictures {
            // The files that pictures travel in are only there on this machine,
            // and tmux keeps the text for itself.
            can_place: can_place && ["SSH_CONNECTION", "TMUX"].iter().all(|v| std::env::var_os(v).is_none()),
            way: Way::Auto,
            has_failed: false,
            cell,
            measured: None,
            sent: Vec::new(),
            last_id: 0,
            wanted: Vec::new(),
            placed: HashMap::new(),
            files: Vec::new(),
            is_lost: false,
            shade: None,
            painted: Vec::new(),
        }
    }

    pub fn set_way(&mut self, way: Way) {
        if std::mem::replace(&mut self.way, way) != way {
            self.has_failed = false;
        }
    }

    /// Letters that change their size take the pictures along.
    pub fn measure(&mut self, cell: Size) {
        if self.measured.replace(cell).is_some_and(|before| before != cell) {
            self.cell = cell;
        }
    }

    pub fn are_placed(&self) -> bool {
        !self.has_failed
            && match self.way {
                Way::Auto => self.can_place,
                Way::Kitty => true,
                Way::Blocks => false,
            }
    }

    /// How long until a picture should have been read.
    pub fn next_change(&self) -> Option<Duration> {
        let (_, since) = self.files.first()?;
        Some(READ_WITHIN.saturating_sub(since.elapsed()))
    }

    /// Width and height of a cell in the pixels of a picture.
    pub fn cell(&self) -> Size {
        if self.are_placed() { self.cell } else { PAINTED }
    }

    /// Lay a picture under a text that is still to be written.
    pub fn lay(&mut self, buffer: &mut Buffer, image: &Arc<RgbaImage>, at: (u16, u16), part: Part, layer: Layer) {
        let part = Part {
            width: part.width.min(image.width().saturating_sub(part.x)),
            height: part.height.min(image.height().saturating_sub(part.y)),
            ..part
        };
        let covered = part.covers(at, self.cell()).intersection(buffer.area);
        if part.width == 0 || part.height == 0 || covered.is_empty() {
            return;
        }
        if !self.are_placed() {
            if layer == Layer::Sleeve {
                self.painted.push(covered);
            }
            return paint(buffer, image, covered, part);
        }
        // It only shows below cells without a ground.
        for place in covered.positions() {
            buffer[place].set_bg(Color::Reset);
        }
        let place = Place {
            x: at.0,
            y: at.1,
            part,
            layer,
        };
        self.wanted.push((image.clone(), place));
    }

    /// Let the sleeves step back behind something that lies over the rest.
    pub fn dim_sleeves(&mut self, buffer: &mut Buffer) {
        let half = |color| super::ui::blend(color, Color::Rgb(0, 0, 0), 0.5);
        for place in self.painted.iter().flat_map(|area| area.positions()) {
            let cell = &mut buffer[place];
            (cell.fg, cell.bg) = (half(cell.fg), half(cell.bg));
        }
        let is_sleeve = |(_, place): &&(_, Place)| place.layer == Layer::Sleeve;
        let sleeves: Vec<Place> = self.wanted.iter().filter(is_sleeve).map(|(_, place)| *place).collect();
        let sides = sleeves.iter().map(|place| place.part.width.max(place.part.height));
        let Some(side) = sides.max() else { return };
        let shade = match self.shade.take() {
            Some(shade) if shade.width() >= side => shade,
            _ => Arc::new(RgbaImage::from_pixel(side, side, Rgba([0, 0, 0, 128]))),
        };
        self.wanted.extend(sleeves.into_iter().map(|place| {
            let part = Part {
                x: 0,
                y: 0,
                ..place.part
            };
            let layer = Layer::Shade;
            (shade.clone(), Place { part, layer, ..place })
        }));
        self.shade = Some(shade);
    }

    /// Take away what would show through cells without a ground.
    pub fn uncover(&mut self, area: Rect) {
        let cell = self.cell;
        self.wanted
            .retain(|(_, place)| !place.part.covers((place.x, place.y), cell).intersects(area));
    }

    /// Bring the terminal from what the last drawing had to what this one wants.
    /// If it cannot have a picture, all are painted from the next drawing on, and
    /// this is why.
    pub fn hang(&mut self, out: &mut impl Write) -> io::Result<Option<String>> {
        self.painted.clear();
        self.files.retain(|(file, _)| file.exists());
        if self.next_change().is_some_and(|left| left.is_zero()) {
            return self.give_up(out, "the terminal does not read pictures");
        }
        let mut orders = Vec::new();
        if std::mem::take(&mut self.is_lost) && !self.sent.is_empty() {
            orders.extend(b"\x1b_Ga=d,d=A,q=2\x1b\\");
            self.sent.clear();
            self.placed.clear();
        }
        let mut placed = HashMap::new();
        for (image, place) in std::mem::take(&mut self.wanted) {
            let known = self.sent.iter().find(|sent| sent.image.as_ptr() == Arc::as_ptr(&image));
            let id = match known {
                Some(sent) => sent.id,
                None => match self.send(&mut orders, &image) {
                    Ok(id) => id,
                    Err(why) => return self.give_up(out, &why.to_string()),
                },
            };
            let turn = (1..).find(|turn| !placed.contains_key(&(id, *turn))).unwrap_or(1);
            if self.placed.get(&(id, turn)) != Some(&place) {
                order(&mut orders, id, turn, &place)?;
            }
            placed.insert((id, turn), place);
        }
        for (id, turn) in self.placed.keys().filter(|key| !placed.contains_key(key)) {
            write!(orders, "\x1b_Ga=d,d=i,i={id},p={turn},q=2\x1b\\")?;
        }
        self.placed = placed;
        self.sent.retain(|sent| {
            let is_kept = sent.image.strong_count() > 0;
            if !is_kept {
                let _ = write!(orders, "\x1b_Ga=d,d=I,i={},q=2\x1b\\", sent.id);
            }
            is_kept
        });
        if orders.is_empty() {
            return Ok(None);
        }
        // Placing a picture moves the cursor.
        out.write_all(b"\x1b7")?;
        out.write_all(&orders)?;
        out.write_all(b"\x1b8")?;
        out.flush()?;
        Ok(None)
    }

    fn give_up(&mut self, out: &mut impl Write, why: &str) -> io::Result<Option<String>> {
        self.has_failed = true;
        self.wanted.clear();
        self.sent.clear();
        self.placed.clear();
        self.remove_files();
        out.write_all(b"\x1b_Ga=d,d=A,q=2\x1b\\")?;
        out.flush()?;
        Ok(Some(format!("Covers are painted with cells: {why}")))
    }

    /// Those that a terminal never read.
    fn remove_files(&mut self) {
        for (file, _) in self.files.drain(..) {
            let _ = std::fs::remove_file(file);
        }
    }

    /// The terminal has dropped its pictures, or is about to: start over.
    pub fn forget(&mut self) {
        self.is_lost = true;
    }

    /// Hand a picture over in a file, which the terminal deletes.
    fn send(&mut self, orders: &mut Vec<u8>, image: &Arc<RgbaImage>) -> io::Result<u32> {
        let memory = PathBuf::from("/dev/shm");
        let folder = if memory.is_dir() { memory } else { std::env::temp_dir() };
        let mut options = std::fs::OpenOptions::new();
        std::os::unix::fs::OpenOptionsExt::mode(options.write(true).create_new(true), 0o600);
        let (id, path, mut file) = loop {
            self.last_id += 1;
            let id = self.last_id;
            // kitty asks for these words in the name of a file that it may delete.
            let path = folder.join(format!("tty-graphics-protocol-mutty-{}-{id}", std::process::id()));
            match options.open(&path) {
                // Left there by a program that had our number before.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                file => break (id, path, file?),
            }
        };
        self.files.push((path.clone(), Instant::now()));
        file.write_all(image.as_raw())?;
        write!(
            orders,
            "\x1b_Ga=t,t=t,f=32,i={id},s={},v={},q=2;{}\x1b\\",
            image.width(),
            image.height(),
            base64(path.as_os_str().as_encoded_bytes())
        )?;
        self.sent.push(Sent {
            image: Arc::downgrade(image),
            id,
        });
        Ok(id)
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.remove_files();
    }
}

fn order(out: &mut Vec<u8>, id: u32, turn: u32, place: &Place) -> io::Result<()> {
    let Part {
        x,
        y,
        width,
        height,
        right,
        down,
    } = place.part;
    let depth = UNDER_GROUNDS - 9 + place.layer as i32;
    write!(
        out,
        "\x1b[{};{}H\x1b_Ga=p,i={id},p={turn},x={x},y={y},w={width},h={height},X={right},Y={down},z={depth},C=1,q=2\x1b\\",
        place.y + 1,
        place.x + 1
    )
}

fn paint(buffer: &mut Buffer, image: &RgbaImage, covered: Rect, part: Part) {
    for place in covered.positions() {
        let x = u32::from(place.x - covered.x) + part.x;
        let y = i64::from(place.y - covered.y) * 2 + i64::from(part.y) - i64::from(part.down);
        if x >= part.x + part.width {
            continue;
        }
        let cell = &mut buffer[place];
        let below = cell.bg;
        let pixel = |y: i64| {
            let shown = i64::from(part.y)..i64::from(part.y + part.height);
            let pixel = shown
                .contains(&y)
                .then(|| image.get_pixel_checked(x, y as u32))
                .flatten();
            over(pixel.map_or([0; 4], |p| p.0), below)
        };
        let (top, bottom) = (pixel(y), pixel(y + 1));
        if top == bottom {
            cell.set_char(' ').set_bg(top);
        } else {
            cell.set_char('▀').set_fg(top).set_bg(bottom);
        }
    }
}

/// A pixel over a ground. Where that is not known, whichever is the more.
fn over([r, g, b, a]: [u8; 4], ground: Color) -> Color {
    let pixel = Color::Rgb(r, g, b);
    match ground {
        _ if a == u8::MAX => pixel,
        Color::Rgb(..) => super::ui::blend(ground, pixel, f32::from(a) / 255.0),
        _ if a > 127 => pixel,
        _ => ground,
    }
}

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for three in bytes.chunks(3) {
        let all = (0..3).fold(0u32, |all, i| all << 8 | u32::from(three.get(i).copied().unwrap_or(0)));
        for i in 0..4 {
            let letter = LETTERS[(all >> (18 - 6 * i) & 63) as usize];
            out.push(if i > three.len() { '=' } else { letter.into() });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pictures(way: Way) -> (Pictures, Buffer) {
        let mut pictures = Pictures::new(true, Size::new(10, 20));
        pictures.set_way(way);
        (pictures, Buffer::empty(Rect::new(0, 0, 8, 4)))
    }

    fn whole(image: &RgbaImage) -> Part {
        Part {
            width: image.width(),
            height: image.height(),
            ..Part::default()
        }
    }

    fn hung(pictures: &mut Pictures) -> String {
        let mut out = Vec::new();
        pictures.hang(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_picture_is_sent_once_placed_where_it_moves_and_dropped() {
        let (mut p, mut buffer) = pictures(Way::Kitty);
        let image = Arc::new(RgbaImage::new(20, 20));
        let part = whole(&image);
        p.lay(&mut buffer, &image, (1, 1), part, Layer::Sleeve);
        let first = hung(&mut p);
        // Other tests may have taken the first numbers.
        let id = p.last_id;
        let place = format!("\x1b[2;2H\x1b_Ga=p,i={id},p=1");
        assert!(first.contains("a=t,t=t") && first.contains(&place), "{first:?}");
        p.lay(&mut buffer, &image, (1, 1), part, Layer::Sleeve);
        assert_eq!(hung(&mut p), "");
        // The same one twice, and one of them somewhere else.
        p.lay(&mut buffer, &image, (3, 1), part, Layer::Sleeve);
        p.lay(&mut buffer, &image, (1, 1), part, Layer::Sleeve);
        let moved = hung(&mut p);
        assert!(
            !moved.contains("a=t") && moved.contains("p=1,") && moved.contains("p=2,"),
            "{moved:?}"
        );
        assert!(hung(&mut p).contains(&format!("a=d,d=i,i={id},p=2")));
        drop(image);
        assert!(hung(&mut p).contains(&format!("a=d,d=I,i={id}")));
        let files: Vec<PathBuf> = p.files.iter().map(|(file, _)| file.clone()).collect();
        assert!(!files.is_empty() && files.iter().all(|f| f.exists()));
        drop(p);
        assert!(!files.iter().any(|f| f.exists()));
    }

    #[test]
    fn a_terminal_that_lost_its_pictures_gets_them_again() {
        let (mut p, mut buffer) = pictures(Way::Kitty);
        let image = Arc::new(RgbaImage::new(20, 20));
        for (lost, is_sent) in [(false, true), (true, true), (false, false)] {
            if lost {
                p.forget();
            }
            p.lay(&mut buffer, &image, (1, 1), whole(&image), Layer::Sleeve);
            let orders = hung(&mut p);
            assert_eq!(orders.contains("a=d,d=A"), lost, "{orders:?}");
            assert_eq!(orders.contains("a=t"), is_sent, "{orders:?}");
        }
    }

    #[test]
    fn pictures_nobody_reads_are_painted() {
        let (mut p, mut buffer) = pictures(Way::Kitty);
        let image = Arc::new(RgbaImage::new(20, 20));
        p.lay(&mut buffer, &image, (1, 1), whole(&image), Layer::Sleeve);
        hung(&mut p);
        let (file, since) = p.files[0].clone();
        assert!(file.exists() && p.next_change().is_some());
        p.files[0].1 = since.checked_sub(READ_WITHIN).unwrap();
        let why = p.hang(&mut Vec::new()).unwrap();
        assert!(why.is_some_and(|why| why.contains("does not read")));
        assert!(!p.are_placed() && !file.exists() && p.next_change().is_none());
        // Asked for another way, it tries again.
        p.set_way(Way::Blocks);
        p.set_way(Way::Kitty);
        assert!(p.are_placed());
    }

    #[test]
    fn pictures_follow_the_size_of_the_letters() {
        let mut p = pictures(Way::Kitty).0;
        // The window's size may not divide evenly; only a change of it counts.
        for (measured, cell) in [((9, 20), (10, 20)), ((9, 20), (10, 20)), ((14, 30), (14, 30))] {
            p.measure(measured.into());
            assert_eq!(p.cell(), cell.into());
        }
    }

    #[test]
    fn cells_are_painted_where_pictures_cannot_be_placed() {
        let (mut p, mut buffer) = pictures(Way::Blocks);
        assert_eq!(p.cell(), PAINTED);
        let image = RgbaImage::from_fn(3, 4, |x, y| match (x, y) {
            (0, 0) => Rgba([9, 0, 0, 255]),
            (2, _) => Rgba([0, 0, 0, 0]),
            _ => Rgba([0, 9, 0, 255]),
        });
        let part = whole(&image);
        p.lay(&mut buffer, &Arc::new(image), (6, 1), part, Layer::Sleeve);
        assert_eq!(hung(&mut p), "");
        let cell = &buffer[(6, 1)];
        assert_eq!(
            (cell.symbol(), cell.fg, cell.bg),
            ("▀", Color::Rgb(9, 0, 0), Color::Rgb(0, 9, 0))
        );
        assert_eq!(buffer[(7, 2)].bg, Color::Rgb(0, 9, 0));
        // Nothing is painted past the edge, nor where the picture is clear.
        assert_eq!(buffer[(5, 1)].bg, Color::Reset);
    }

    #[test]
    fn sleeves_step_back_and_the_ground_does_not() {
        for way in [Way::Kitty, Way::Blocks] {
            let (mut p, mut buffer) = pictures(way);
            let image = Arc::new(RgbaImage::from_pixel(2, 4, Rgba([100, 80, 60, 255])));
            p.lay(&mut buffer, &image, (0, 0), whole(&image), Layer::Ground);
            p.lay(&mut buffer, &image, (4, 0), whole(&image), Layer::Sleeve);
            p.dim_sleeves(&mut buffer);
            if way == Way::Blocks {
                assert_eq!(buffer[(0, 0)].bg, Color::Rgb(100, 80, 60));
                assert_eq!(buffer[(4, 0)].bg, Color::Rgb(50, 40, 30));
                continue;
            }
            // The shade lies over the sleeve alone.
            let shades: Vec<&Place> = p.wanted.iter().map(|(_, place)| place).collect();
            assert_eq!((shades.len(), shades[2].x, shades[2].layer), (3, 4, Layer::Shade));
            // Something without a ground of its own takes away what is there.
            p.uncover(Rect::new(4, 0, 1, 1));
            assert_eq!(p.wanted.len(), 1);
        }
    }

    #[test]
    fn names_of_files_travel_as_letters() {
        for (bytes, letters) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("/dev/shm", "L2Rldi9zaG0="),
        ] {
            assert_eq!(base64(bytes.as_bytes()), letters);
        }
    }
}
