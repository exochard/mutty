//! Pictures under the text. kitty's graphics protocol lays them there, each
//! sent once and then only placed. Where there is no such protocol, or the
//! terminal is on another machine, cells are painted instead: two pixels each.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use image::{Rgba, RgbaImage};
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size};
use ratatui::style::Color;
use serde::Deserialize;

/// Below this kitty draws a picture under cells that have a ground of their own.
const UNDER_GROUNDS: i32 = -1_073_741_824;
/// A cell that is painted has one pixel above another.
const PAINTED: Size = Size { width: 1, height: 2 };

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
    Mark,
    Shade,
}

/// Which part of a picture shows, in pixels, and how many of them it is moved
/// from the corner of its first cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Part {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub right: u16,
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
    /// Pixels of a cell as the terminal has them.
    cell: Size,
    sent: Vec<Sent>,
    last_id: u32,
    wanted: Vec<(Arc<RgbaImage>, Place)>,
    /// What lies where, by the number of the picture and how many times it had
    /// been placed before.
    placed: HashMap<(u32, u32), Place>,
    files: Vec<PathBuf>,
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
            cell,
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
        self.way = way;
    }

    pub fn are_placed(&self) -> bool {
        match self.way {
            Way::Auto => self.can_place,
            Way::Kitty => true,
            Way::Blocks => false,
        }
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
        let cell = self.cell();
        let covered = Rect {
            x: at.0,
            y: at.1,
            width: (part.width + u32::from(part.right)).div_ceil(cell.width.max(1).into()) as u16,
            height: part.height.div_ceil(cell.height.max(1).into()) as u16,
        }
        .intersection(buffer.area);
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
        self.wanted.retain(|(_, place)| {
            let Part {
                width, height, right, ..
            } = place.part;
            let covered = Rect {
                x: place.x,
                y: place.y,
                width: (width + u32::from(right)).div_ceil(cell.width.max(1).into()) as u16,
                height: height.div_ceil(cell.height.max(1).into()) as u16,
            };
            !covered.intersects(area)
        });
    }

    /// Bring the terminal from what the last drawing had to what this one wants.
    pub fn hang(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.painted.clear();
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
                None => self.send(&mut orders, &image)?,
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
            return Ok(());
        }
        // Placing a picture moves the cursor.
        out.write_all(b"\x1b7")?;
        out.write_all(&orders)?;
        out.write_all(b"\x1b8")?;
        out.flush()
    }

    /// The terminal has dropped its pictures, or is about to: start over.
    pub fn forget(&mut self) {
        self.is_lost = true;
    }

    /// Hand a picture over in a file, which the terminal deletes.
    fn send(&mut self, orders: &mut Vec<u8>, image: &Arc<RgbaImage>) -> io::Result<u32> {
        self.last_id += 1;
        let id = self.last_id;
        let memory = PathBuf::from("/dev/shm");
        let folder = if memory.is_dir() { memory } else { std::env::temp_dir() };
        // kitty asks for this word in the name of a file that it may delete.
        let file = folder.join(format!("tty-graphics-protocol-mutty-{}-{id}", std::process::id()));
        self.files.retain(|file| file.exists());
        let mut options = std::fs::OpenOptions::new();
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .write(true)
            .create_new(true)
            .open(&file)?
            .write_all(image.as_raw())?;
        write!(
            orders,
            "\x1b_Ga=t,t=t,f=32,i={id},s={},v={},q=2;{}\x1b\\",
            image.width(),
            image.height(),
            base64(file.as_os_str().as_encoded_bytes())
        )?;
        self.files.push(file);
        self.sent.push(Sent {
            image: Arc::downgrade(image),
            id,
        });
        Ok(id)
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        // A terminal that never read them leaves them behind.
        for file in &self.files {
            let _ = std::fs::remove_file(file);
        }
    }
}

fn order(out: &mut Vec<u8>, id: u32, turn: u32, place: &Place) -> io::Result<()> {
    let Part {
        x,
        y,
        width,
        height,
        right,
    } = place.part;
    let depth = UNDER_GROUNDS - 9 + place.layer as i32;
    write!(
        out,
        "\x1b[{};{}H\x1b_Ga=p,i={id},p={turn},x={x},y={y},w={width},h={height},X={right},z={depth},C=1,q=2\x1b\\",
        place.y + 1,
        place.x + 1
    )
}

fn paint(buffer: &mut Buffer, image: &RgbaImage, covered: Rect, part: Part) {
    for place in covered.positions() {
        let x = u32::from(place.x - covered.x) + part.x;
        let y = u32::from(place.y - covered.y) * 2 + part.y;
        if x >= part.x + part.width {
            continue;
        }
        let cell = &mut buffer[place];
        let below = cell.bg;
        let pixel = |y: u32| {
            let pixel = image.get_pixel_checked(x, y).filter(|_| y < part.y + part.height);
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
        assert!(
            first.contains("a=t,t=t") && first.contains("\x1b[2;2H\x1b_Ga=p,i=1,p=1"),
            "{first:?}"
        );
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
        assert!(hung(&mut p).contains("a=d,d=i,i=1,p=2"));
        drop(image);
        assert!(hung(&mut p).contains("a=d,d=I,i=1"));
        let files = p.files.clone();
        assert!(files.iter().all(|f| f.exists()));
        drop(p);
        assert!(!files.iter().any(|f| f.exists()));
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
