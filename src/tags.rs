//! Tags as the bytes they are. A file is taken apart into the items of its tag
//! and everything else, and put together again. What nobody changes is never
//! read as anything but bytes, so it cannot get lost on the way.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Seek, SeekFrom};

use anyhow::{Context, Result, bail, ensure};

use crate::text::{clean, fold_artist};

/// A file in its parts.
#[derive(Clone)]
pub struct Tagged<'a> {
    form: Form<'a>,
    /// Comments ("TITLE=Run") or frames of ID3v2, whole and in their order.
    items: Vec<Vec<u8>>,
}

#[derive(Clone)]
enum Form<'a> {
    Flac {
        /// Up to and with "fLaC".
        head: &'a [u8],
        /// The other blocks with their kinds, and before which of them the
        /// comments stand.
        blocks: Vec<(u8, &'a [u8])>,
        at: usize,
        vendor: &'a [u8],
        /// All that follows the blocks.
        sound: &'a [u8],
    },
    /// Opus and Vorbis.
    Ogg {
        first: Page<'a>,
        /// What the packet of comments begins and ends with.
        mark: &'static [u8],
        vendor: Vec<u8>,
        end: Vec<u8>,
        /// The packet that follows it in Vorbis.
        setup: Option<Vec<u8>>,
        /// Pages that both of them took.
        took: u32,
        pages: Vec<Page<'a>>,
        sound: &'a [u8],
    },
    /// MP3.
    Id3 {
        /// 3 or 4 of ID3v2.
        version: u8,
        /// Bytes that the frames had with the free ones behind them.
        room: usize,
        sound: &'a [u8],
    },
}

/// What becomes of the values of an item.
#[derive(Clone, Debug, PartialEq)]
pub enum Say {
    /// This in place of the first, which is the one that players show, or as a
    /// new one.
    First(String),
    /// The same for a number, and "of 12" stays.
    Number(String),
    /// Another name wherever this one stands.
    Instead {
        of: String,
        with: String,
    },
    Nothing,
}

/// One item in the place of another. Without a new one the old one goes, and
/// without an old one the new one comes in there.
#[derive(Clone, Debug, PartialEq)]
pub struct Swap {
    at: usize,
    old: Option<Vec<u8>>,
    new: Option<Vec<u8>>,
}

impl<'a> Tagged<'a> {
    /// Take a file apart. Anything about it that is unusual is a reason not to.
    pub fn read(bytes: &'a [u8]) -> Result<Self> {
        Self::read_parts(bytes, &[])
    }

    fn read_parts(bytes: &'a [u8], tail: &'a [u8]) -> Result<Self> {
        let tag = after_id3(bytes).context("its tag is damaged")?;
        if tag.starts_with(b"fLaC") {
            return flac(bytes, bytes.len() - tag.len() + 4, tail);
        }
        if bytes.starts_with(b"OggS") {
            return ogg(bytes, tail);
        }
        // The first frame of MPEG audio, layer 3.
        let sound = if tag.is_empty() { tail } else { tag };
        let is_mp3 = matches!(sound, [0xff, second, ..] if second & 0xe6 == 0xe2);
        ensure!(is_mp3, "mutty cannot write the tags of this kind of file");
        id3(&bytes[..bytes.len() - tag.len()], sound)
    }

    /// Whether there is no tag at all.
    fn is_bare(&self) -> bool {
        match &self.form {
            Form::Flac { vendor, .. } => vendor.is_empty() && self.items.is_empty(),
            Form::Ogg { .. } => false,
            Form::Id3 { .. } => self.items.is_empty(),
        }
    }

    /// The version of ID3v2, or none where there are comments.
    pub fn id3(&self) -> Option<u8> {
        match self.form {
            Form::Id3 { version, .. } => Some(version),
            _ => None,
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.items.iter().any(|item| self.is_called(item, name))
    }

    fn is_called(&self, item: &[u8], name: &str) -> bool {
        match self.id3() {
            Some(_) => item.starts_with(name.as_bytes()),
            None => name_of(item).eq_ignore_ascii_case(name.as_bytes()),
        }
    }

    /// Change what is said under a name, and tell what takes it back. A new item
    /// comes in before all others.
    pub fn say(&mut self, name: &str, say: &Say) -> Result<Vec<Swap>> {
        let here: Vec<usize> = (0..self.items.len())
            .filter(|at| self.is_called(&self.items[*at], name))
            .collect();
        let mut swaps = Vec::new();
        for (count, at) in here.iter().copied().enumerate() {
            let was = self.values(&self.items[at])?;
            let mut values = was.clone();
            match say {
                Say::Nothing => values.clear(),
                Say::Instead { of, with } => {
                    for value in values.iter_mut().filter(|value| is_same(value, of)) {
                        value.clone_from(with);
                    }
                    values.retain(|value| !value.is_empty() || !with.is_empty());
                }
                Say::First(_) | Say::Number(_) if count > 0 => continue,
                Say::First(text) => set_first(&mut values, text.clone()),
                Say::Number(number) => {
                    let songs = values.first().and_then(|value| value.split_once('/'));
                    let songs = songs.map(|(_, songs)| format!("/{songs}")).unwrap_or_default();
                    set_first(&mut values, format!("{number}{songs}"));
                }
            }
            // Read and written again it could be other bytes.
            if values == was {
                continue;
            }
            let old = self.items[at].clone();
            let new = if values.is_empty() {
                None
            } else {
                Some(self.item(&old, name, &values)?)
            };
            swaps.push(Swap {
                at,
                old: Some(old),
                new,
            });
        }
        if let (Say::First(text) | Say::Number(text), []) = (say, &here[..]) {
            swaps.push(Swap {
                at: 0,
                old: None,
                new: Some(self.item(&[], name, std::slice::from_ref(text))?),
            });
        }
        // From the last on, so that no place moves before its turn.
        swaps.reverse();
        self.swap(&swaps)
    }

    /// Swap items, and tell what swaps them back. An item that is not there any
    /// more has been changed by someone else.
    pub fn swap(&mut self, swaps: &[Swap]) -> Result<Vec<Swap>> {
        let name = |item: &[u8]| match self.id3() {
            Some(_) => item[..4].to_vec(),
            None => name_of(item).to_ascii_uppercase(),
        };
        let is_ours = |item: &&Vec<u8>| swaps.iter().any(|swap| swap.old.as_ref() == Some(item));
        let others: Vec<_> = { self.items.iter() }
            .filter(|item| !is_ours(item))
            .map(|item| name(item))
            .collect();
        // What was taken out comes back only where nothing else has its place.
        let is_free = |swap: &Swap| match (&swap.old, &swap.new) {
            (None, Some(new)) => !others.contains(&name(new)),
            _ => true,
        };
        ensure!(swaps.iter().all(is_free), CHANGED);
        let mut back = Vec::new();
        for Swap { at, old, new } in swaps {
            let mut at = *at.min(&self.items.len());
            if let Some(old) = old {
                let is_it = |item: &Vec<u8>| item == old;
                if !self.items.get(at).is_some_and(is_it) {
                    let found = self.items.iter().position(is_it);
                    at = found.context(CHANGED)?;
                }
                self.items.remove(at);
            }
            if let Some(new) = new {
                self.items.insert(at, new.clone());
            }
            back.push(Swap {
                at,
                old: new.clone(),
                new: old.clone(),
            });
        }
        back.reverse();
        Ok(back)
    }

    fn values(&self, item: &[u8]) -> Result<Vec<String>> {
        let Some(version) = self.id3() else {
            let text = item.get(name_of(item).len() + 1..).unwrap_or_default();
            return Ok(vec![String::from_utf8_lossy(text).into_owned()]);
        };
        // Packed, sealed or split up in some way.
        let is_packed = item[9] & if version == 3 { 0xe0 } else { 0x4f } != 0;
        ensure!(!is_packed, "its tag is packed");
        let (kind, text) = item[10..].split_first().context("its tag is damaged")?;
        let wide = |of: fn([u8; 2]) -> u16| {
            let units = text.as_chunks().0.iter().map(|pair| of(*pair));
            String::from_utf16(&units.collect::<Vec<_>>()).ok()
        };
        let text = match (kind, text) {
            (0, _) => Some(text.iter().map(|byte| char::from(*byte)).collect()),
            (1, [0xfe, 0xff, ..]) | (2, _) => wide(u16::from_be_bytes),
            (1, _) => wide(u16::from_le_bytes),
            (3, _) => String::from_utf8(text.to_vec()).ok(),
            _ => bail!("its tag has an unknown text encoding"),
        };
        let text = text.context("its tag is damaged")?;
        let value = |value: &str| value.trim_start_matches('\u{feff}').to_string();
        Ok(text.trim_end_matches('\0').split('\0').map(value).collect())
    }

    /// An item with these values. A comment keeps the name as it is written.
    fn item(&self, old: &[u8], name: &str, values: &[String]) -> Result<Vec<u8>> {
        let text = values.join("\0");
        let Some(version) = self.id3() else {
            ensure!(!text.contains('\0'), "it takes one value only");
            let name = if old.is_empty() { name.as_bytes() } else { name_of(old) };
            return Ok([name, b"=", text.as_bytes()].concat());
        };
        let mut body = Vec::new();
        if version == 4 {
            body.push(3);
            body.extend(text.as_bytes());
        } else if text.chars().all(|c| u32::from(c) < 256) {
            body.push(0);
            body.extend(text.chars().map(|c| c as u8));
        } else {
            body.push(1);
            for (i, value) in values.iter().enumerate() {
                if i > 0 {
                    body.extend([0, 0]);
                }
                body.extend([0xff, 0xfe]);
                body.extend(value.encode_utf16().flat_map(u16::to_le_bytes));
            }
        }
        let size = match version {
            4 => sync(body.len())?,
            _ => u32::try_from(body.len())?.to_be_bytes(),
        };
        Ok([name.as_bytes(), &size, &[0, 0], &body].concat())
    }

    #[cfg(test)]
    pub fn join(&self) -> Result<Vec<u8>> {
        let mut file = Vec::new();
        self.render()?.read_to_end(&mut file)?;
        Ok(file)
    }

    /// Keep a single copy of the sound. Only the new header and any changed
    /// Ogg page numbers and checksums need storage of their own.
    pub fn render(&self) -> Result<Rendered<'a>> {
        match &self.form {
            Form::Flac {
                head,
                blocks,
                at,
                vendor,
                sound,
            } => {
                let comments = comments(vendor, &self.items)?;
                let mut blocks = blocks.clone();
                if !self.is_bare() {
                    blocks.insert(*at, (4, &comments));
                }
                let mut file = head.to_vec();
                for (i, (kind, block)) in blocks.iter().enumerate() {
                    ensure!(block.len() < 1 << 24, "its tag has no room for more");
                    let last = u8::from(i + 1 == blocks.len()) << 7;
                    file.push(kind | last);
                    file.extend(&(block.len() as u32).to_be_bytes()[1..]);
                    file.extend(*block);
                }
                Ok(Rendered::new(file, sound))
            }
            Form::Ogg {
                first,
                mark,
                vendor,
                end,
                setup,
                took,
                pages,
                sound,
            } => {
                let packet = [mark, &comments(vendor, &self.items)?[..], end].concat();
                let packets: Vec<&[u8]> = [Some(&packet), setup.as_ref()]
                    .into_iter()
                    .flatten()
                    .map(|p| &p[..])
                    .collect();
                let mut file = first.0.to_vec();
                let number = first.number().wrapping_add(1);
                let takes = lace(&packets, first.stream(), number, &mut file);
                let further = takes.wrapping_sub(*took);
                let mut rendered = Rendered::new(file, sound);
                if further != 0 {
                    let mut offset = rendered.head.len();
                    for page in pages {
                        let number = page.number().wrapping_add(further).to_le_bytes();
                        let sum = [&page.0[..18], &number, &[0; 4], &page.0[26..]]
                            .into_iter()
                            .fold(0, sum_up);
                        let mut patch = [0; 8];
                        patch[..4].copy_from_slice(&number);
                        patch[4..].copy_from_slice(&sum.to_le_bytes());
                        rendered.patches.push((offset + 18, patch));
                        offset += page.0.len();
                    }
                }
                Ok(rendered)
            }
            Form::Id3 { version, room, sound } => {
                if self.items.is_empty() {
                    return Ok(Rendered::new(Vec::new(), sound));
                }
                let frames = self.items.concat();
                // Within the room there was, the sound stays where it is.
                let room = if frames.len() <= *room {
                    *room
                } else {
                    frames.len() + ROOM
                };
                let mut file = [&b"ID3"[..], &[*version, 0, 0], &sync(room)?, &frames].concat();
                file.resize(10 + room, 0);
                Ok(Rendered::new(file, sound))
            }
        }
    }

    /// Whether another file has the same in it but for the items.
    pub fn is_alike(&self, other: &Tagged) -> bool {
        self.rest().eq(&other.rest())
    }

    /// Tells songs apart by their sound.
    pub fn sound(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        match &self.form {
            Form::Flac { sound, .. } | Form::Id3 { sound, .. } => sound.hash(&mut hash),
            Form::Ogg { pages, .. } => pages.iter().for_each(|page| page.0[26..].hash(&mut hash)),
        }
        hash.finish()
    }

    fn rest(&self) -> Vec<&[u8]> {
        match &self.form {
            Form::Flac {
                head,
                blocks,
                vendor,
                sound,
                ..
            } => {
                let blocks = blocks
                    .iter()
                    .flat_map(|(kind, block)| [std::slice::from_ref(kind), block]);
                [*head, vendor, sound].into_iter().chain(blocks).collect()
            }
            Form::Ogg {
                first,
                mark,
                vendor,
                end,
                setup,
                pages,
                ..
            } => {
                let setup = setup.as_deref().unwrap_or_default();
                // All of a page but its number and its sum.
                let pages = pages.iter().flat_map(|page| [&page.0[..18], &page.0[26..]]);
                [first.0, mark, vendor, end, setup].into_iter().chain(pages).collect()
            }
            Form::Id3 { sound, .. } => vec![sound],
        }
    }
}

/// A seekable view of the bytes that will be written, also used by the tag reader.
#[derive(Debug)]
pub struct Rendered<'a> {
    head: Vec<u8>,
    tail: &'a [u8],
    patches: Vec<(usize, [u8; 8])>,
    position: usize,
}

impl<'a> Rendered<'a> {
    pub fn new(head: Vec<u8>, tail: &'a [u8]) -> Self {
        Self {
            head,
            tail,
            patches: Vec::new(),
            position: 0,
        }
    }

    pub fn check(&self, old: &Tagged) -> Result<()> {
        // The only changes to the tail are Ogg numbers and their checksums.
        // The parser verifies the original pages and is_alike ignores those fields.
        let new = Tagged::read_parts(&self.head, self.tail)?;
        ensure!(new.is_alike(old), "it would lose something");
        Ok(())
    }
}

impl Read for Rendered<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let start = self.position;
        let head = self.head.get(start..).unwrap_or_default();
        let tail = self
            .tail
            .get(start.saturating_sub(self.head.len())..)
            .unwrap_or_default();
        let first = head.len().min(out.len());
        out[..first].copy_from_slice(&head[..first]);
        let second = tail.len().min(out.len() - first);
        out[first..first + second].copy_from_slice(&tail[..second]);
        let end = start + first + second;
        let at = self.patches.partition_point(|(offset, _)| offset + 8 <= start);
        for (offset, patch) in &self.patches[at..] {
            if *offset >= end {
                break;
            }
            let from = start.max(*offset);
            let to = end.min(offset + 8);
            out[from - start..to - start].copy_from_slice(&patch[from - offset..to - offset]);
        }
        self.position = end;
        Ok(first + second)
    }
}

impl Seek for Rendered<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let relative = |base: usize, delta: i64| base.checked_add_signed(isize::try_from(delta).ok()?);
        let next = match from {
            SeekFrom::Start(at) => usize::try_from(at).ok(),
            SeekFrom::Current(delta) => relative(self.position, delta),
            SeekFrom::End(delta) => relative(self.head.len() + self.tail.len(), delta),
        };
        self.position = next.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position as u64)
    }
}

pub const CHANGED: &str = "another program has changed it since";

/// Free bytes behind the frames of a tag that grows.
const ROOM: usize = 1024;

/// Whether two names of artists are the same to a reader.
fn is_same(a: &str, b: &str) -> bool {
    fold_artist(&clean(a)) == fold_artist(&clean(b))
}

fn set_first(values: &mut Vec<String>, text: String) {
    match values.first_mut() {
        Some(first) => *first = text,
        None => values.push(text),
    }
}

// ── FLAC and comments ──────────────────────────────────────────────────────

fn flac<'a>(bytes: &'a [u8], start: usize, tail: &'a [u8]) -> Result<Tagged<'a>> {
    let (head, mut rest) = bytes.split_at(start);
    let (mut blocks, mut at, mut found) = (Vec::new(), None, None);
    loop {
        let [kind, size @ ..] = rest.first_chunk::<4>().context("it is not whole")?;
        let size = u32::from_be_bytes([0, size[0], size[1], size[2]]) as usize;
        let block = rest.get(4..4 + size).context("it is not whole")?;
        rest = &rest[4 + size..];
        if kind & 0x7f == 4 {
            ensure!(at.is_none(), "it has two tags");
            at = Some(blocks.len());
            found = Some(block);
        } else {
            blocks.push((kind & 0x7f, block));
        }
        if kind & 0x80 != 0 {
            break;
        }
    }
    // The first block tells what the sound is like.
    ensure!(blocks.first().is_some_and(|(kind, _)| *kind == 0), "it is not whole");
    if rest.is_empty() {
        rest = tail;
    }
    ensure!(at != Some(0) && rest.starts_with(&[0xff]), "it is not whole");
    let (vendor, items) = match found {
        Some(block) => {
            let said = uncomment(block)?;
            ensure!(said.end.is_empty(), "its tag is damaged");
            (said.vendor, said.items)
        }
        None => (&[][..], Vec::new()),
    };
    let form = Form::Flac {
        head,
        blocks,
        at: at.unwrap_or(1),
        vendor,
        sound: rest,
    };
    Ok(Tagged { form, items })
}

/// The comments of Vorbis, which FLAC and Opus have too.
struct Comments<'a> {
    /// The program that wrote them.
    vendor: &'a [u8],
    items: Vec<Vec<u8>>,
    /// What stands behind them.
    end: &'a [u8],
}

fn uncomment(bytes: &[u8]) -> Result<Comments<'_>> {
    fn number(bytes: &mut &[u8]) -> Option<usize> {
        let (number, rest) = bytes.split_first_chunk::<4>()?;
        *bytes = rest;
        Some(u32::from_le_bytes(*number) as usize)
    }
    fn text<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
        let size = number(bytes)?;
        let (text, rest) = bytes.split_at_checked(size)?;
        *bytes = rest;
        Some(text)
    }
    let mut end = bytes;
    let vendor = text(&mut end).context("its tag is damaged")?;
    let count = number(&mut end).context("its tag is damaged")?;
    let items = (0..count).map(|_| text(&mut end).map(<[u8]>::to_vec));
    let items = items.collect::<Option<_>>().context("its tag is damaged")?;
    Ok(Comments { vendor, items, end })
}

fn comments(vendor: &[u8], items: &[Vec<u8>]) -> Result<Vec<u8>> {
    let size = |text: &[u8]| anyhow::Ok(u32::try_from(text.len())?.to_le_bytes());
    let mut bytes = [&size(vendor)?, vendor, &u32::try_from(items.len())?.to_le_bytes()].concat();
    for item in items {
        bytes.extend(size(item)?);
        bytes.extend(item);
    }
    Ok(bytes)
}

fn name_of(comment: &[u8]) -> &[u8] {
    let end = comment.iter().position(|byte| *byte == b'=');
    &comment[..end.unwrap_or(comment.len())]
}

// ── Ogg ────────────────────────────────────────────────────────────────────

/// A page of Ogg: a head of 27 bytes, the sizes of up to 255 pieces, and those.
#[derive(Clone, Copy)]
struct Page<'a>(&'a [u8]);

impl<'a> Page<'a> {
    /// The page that the bytes begin with, and the bytes after it.
    fn read(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let count = usize::from(*bytes.get(26)?);
        let sizes = bytes.get(27..27 + count)?;
        let size = 27 + count + sizes.iter().map(|size| usize::from(*size)).sum::<usize>();
        let (page, rest) = bytes.split_at_checked(size)?;
        let page = Page(page);
        let is_whole = page.0.starts_with(b"OggS\0") && page.0[22..26] == page.sum();
        is_whole.then_some((page, rest))
    }

    fn field(&self, at: usize) -> u32 {
        u32::from_le_bytes([self.0[at], self.0[at + 1], self.0[at + 2], self.0[at + 3]])
    }

    fn stream(&self) -> u32 {
        self.field(14)
    }

    fn number(&self) -> u32 {
        self.field(18)
    }

    fn sum(&self) -> [u8; 4] {
        let (before, after) = (&self.0[..22], &self.0[26..]);
        let sum = [before, &[0; 4], after].iter().fold(0, |sum, part| sum_up(sum, part));
        sum.to_le_bytes()
    }

    /// Its pieces. One of less than 255 bytes ends a packet.
    fn pieces(&self) -> impl Iterator<Item = &'a [u8]> {
        let count = usize::from(self.0[26]);
        let mut rest = &self.0[27 + count..];
        self.0[27..27 + count].iter().map(move |size| {
            let (piece, after) = rest.split_at(usize::from(*size));
            rest = after;
            piece
        })
    }
}

/// The checksum of Ogg goes on over more bytes.
fn sum_up(sum: u32, bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut sum = (i as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                sum = (sum << 1) ^ if sum >> 31 == 1 { 0x04c1_1db7 } else { 0 };
                bit += 1;
            }
            table[i] = sum;
            i += 1;
        }
        table
    };
    bytes.iter().fold(sum, |sum, byte| {
        (sum << 8) ^ TABLE[usize::from((sum >> 24) as u8 ^ byte)]
    })
}

fn ogg<'a>(bytes: &'a [u8], tail: &'a [u8]) -> Result<Tagged<'a>> {
    let mut pages = Vec::new();
    for mut rest in [bytes, tail] {
        while !rest.is_empty() {
            let (page, after) = Page::read(rest).context("it is damaged or not whole")?;
            pages.push(page);
            rest = after;
        }
    }
    let first = pages[0];
    // The last page says so. A file that is still being written has none yet.
    ensure!(pages[pages.len() - 1].0[5] & 4 != 0, "it is not whole");
    ensure!(
        pages[1..]
            .iter()
            .all(|page| page.stream() == first.stream() && page.0[5] & 2 == 0),
        "it has several streams in it"
    );
    let head = first.pieces().next().unwrap_or_default();
    let (mark, count): (&'static [u8], usize) = match head {
        [b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', ..] => (b"OpusTags", 1),
        [1, b'v', b'o', b'r', b'b', b'i', b's', ..] => (b"\x03vorbis", 2),
        _ => bail!("mutty cannot write the tags of this kind of file"),
    };
    ensure!(first.pieces().count() == 1, "it is not made as usual");
    let (mut packets, mut whole, mut took) = (vec![Vec::new()], 0, 0);
    for page in &pages[1..] {
        ensure!(whole < count, "it is not made as usual");
        took += 1;
        for piece in page.pieces() {
            // The sound has to begin on a page of its own.
            ensure!(whole < count, "it is not made as usual");
            packets[whole].extend(piece);
            if piece.len() < 255 {
                whole += 1;
                packets.push(Vec::new());
            }
        }
        if whole == count {
            break;
        }
    }
    ensure!(whole == count, "it is not whole");
    let packet = packets[0].strip_prefix(mark).context("it is not made as usual")?;
    let said = uncomment(packet)?;
    let header = pages[..1 + took as usize]
        .iter()
        .map(|page| page.0.len())
        .sum::<usize>();
    let sound = if tail.is_empty() { &bytes[header..] } else { tail };
    let form = Form::Ogg {
        first,
        mark,
        vendor: said.vendor.to_vec(),
        end: said.end.to_vec(),
        setup: (count == 2).then(|| packets[1].clone()),
        took,
        pages: pages.split_off(1 + took as usize),
        sound,
    };
    Ok(Tagged {
        form,
        items: said.items,
    })
}

/// Lay packets out on pages, and tell how many those are.
fn lace(packets: &[&[u8]], stream: u32, first: u32, file: &mut Vec<u8>) -> u32 {
    // The size of each piece, and whether a packet begins with it.
    let mut pieces: Vec<(u8, bool)> = Vec::new();
    for packet in packets {
        let start = pieces.len();
        pieces.extend(std::iter::repeat_n((255, false), packet.len() / 255));
        pieces.push(((packet.len() % 255) as u8, false));
        pieces[start].1 = true;
    }
    let mut bytes = packets.iter().flat_map(|packet| packet.iter().copied());
    let mut number = first;
    for page in pieces.chunks(255) {
        let start = file.len();
        let goes_on = u8::from(!page[0].1);
        // A page on which no packet ends has no time.
        let time = if page.iter().any(|(size, _)| *size < 255) {
            0
        } else {
            u64::MAX
        };
        file.extend(b"OggS\0");
        file.push(goes_on);
        file.extend(time.to_le_bytes());
        file.extend(stream.to_le_bytes());
        file.extend(number.to_le_bytes());
        file.extend([0; 4]);
        file.push(page.len() as u8);
        file.extend(page.iter().map(|(size, _)| *size));
        let size = page.iter().map(|(size, _)| usize::from(*size)).sum();
        file.extend(bytes.by_ref().take(size));
        let sum = Page(&file[start..]).sum();
        file[start + 22..start + 26].copy_from_slice(&sum);
        number = number.wrapping_add(1);
    }
    number.wrapping_sub(first)
}

// ── ID3v2 ──────────────────────────────────────────────────────────────────

fn id3<'a>(tag: &'a [u8], sound: &'a [u8]) -> Result<Tagged<'a>> {
    let Some(head) = tag.first_chunk::<10>() else {
        let form = Form::Id3 {
            version: 4,
            room: 0,
            sound,
        };
        return Ok(Tagged {
            form,
            items: Vec::new(),
        });
    };
    let version = head[3];
    ensure!((3..=4).contains(&version), "its tag is of an old kind");
    ensure!(head[4..6] == [0, 0], "its tag is packed");
    let mut rest = &tag[10..];
    let room = rest.len();
    let mut items = Vec::new();
    while rest.first().is_some_and(|byte| *byte != 0) {
        let head = rest.first_chunk::<10>().context("its tag is damaged")?;
        let is_name = |byte: &u8| byte.is_ascii_uppercase() || byte.is_ascii_digit();
        ensure!(head[..4].iter().all(is_name), "its tag is damaged");
        let size = match version {
            4 => unsync(&head[4..8]),
            _ => Some(u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize),
        };
        let size = size.filter(|size| *size > 0).context("its tag is damaged")?;
        let (item, after) = rest.split_at_checked(10 + size).context("its tag is damaged")?;
        items.push(item.to_vec());
        rest = after;
    }
    ensure!(rest.iter().all(|byte| *byte == 0), "its tag is damaged");
    let form = Form::Id3 { version, room, sound };
    Ok(Tagged { form, items })
}

/// The length of a prepended tag, including the optional v2.4 footer.
pub(crate) fn id3_span(header: &[u8]) -> Option<usize> {
    if !header.starts_with(b"ID3") {
        return Some(0);
    }
    let size = unsync(header.get(6..10)?)?;
    let footer = header[3] == 4 && header[5] & 0x10 != 0;
    Some(10 + size + 10 * usize::from(footer))
}

fn after_id3(bytes: &[u8]) -> Option<&[u8]> {
    let span = id3_span(bytes)?;
    let rest = bytes.get(span..)?;
    if span == 0 {
        return Some(rest);
    }
    if bytes[3] == 4 && bytes[5] & 0x10 != 0 {
        let footer = &bytes[span - 10..span];
        if !footer.starts_with(b"3DI") || footer[3..] != bytes[3..10] {
            return None;
        }
    }
    Some(rest)
}

/// A size in bytes of seven bits.
fn unsync(bytes: &[u8]) -> Option<usize> {
    let is_one = bytes.iter().all(|byte| *byte < 128);
    is_one.then(|| bytes.iter().fold(0, |size, byte| size << 7 | usize::from(*byte)))
}

fn sync(size: usize) -> Result<[u8; 4]> {
    ensure!(size < 1 << 28, "its tag has no room for more");
    Ok([21, 14, 7, 0].map(|by| (size >> by) as u8 & 0x7f))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A FLAC file with hardly any sound in it.
    pub fn flac(items: &[&str]) -> Vec<u8> {
        let mut file = b"fLaC\x00\x00\x00\x22".to_vec();
        // Blocks of 4096 samples, 44100 a second, two channels of 16 bits.
        file.extend(b"\x10\x00\x10\x00\0\0\0\0\0\0\x0a\xc4\x42\xf0\0\0\0\0");
        file.extend([0; 16]);
        let said = said(items);
        file.push(4);
        file.extend(&(said.len() as u32).to_be_bytes()[1..]);
        file.extend(said);
        // Some free room, and a frame.
        file.extend(b"\x81\0\0\x03\0\0\0\xff\xf8sound");
        file
    }

    /// An Opus file with two packets of nothing.
    pub fn opus(items: &[&str]) -> Vec<u8> {
        let head = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
        let mut file = Vec::new();
        lace(&[head], 7, 0, &mut file);
        let tags = [&b"OpusTags"[..], &said(items)].concat();
        let next = 1 + lace(&[&tags], 7, 1, &mut file);
        let start = file.len();
        lace(&[b"\xf8one", b"\xf8two"], 7, next, &mut file);
        // The first page and the last say so, and how long it is.
        file[start + 6] = 48;
        for (page, sign) in [(0, 2), (start, 4)] {
            file[page + 5] = sign;
            let sum = Page::read_unsummed(&file[page..]).sum();
            file[page + 22..page + 26].copy_from_slice(&sum);
        }
        file
    }

    impl<'a> Page<'a> {
        fn read_unsummed(bytes: &'a [u8]) -> Self {
            let count = usize::from(bytes[26]);
            let size: usize = bytes[27..27 + count].iter().map(|size| usize::from(*size)).sum();
            Page(&bytes[..27 + count + size])
        }
    }

    fn said(items: &[&str]) -> Vec<u8> {
        let items: Vec<_> = items.iter().map(|item| item.as_bytes().to_vec()).collect();
        comments(b"mutty", &items).unwrap()
    }

    /// An MP3 file with three frames and an older tag behind it.
    pub fn mp3(version: u8, frames: &[(&str, &[u8])]) -> Vec<u8> {
        let frame = |(name, body): &(&str, &[u8])| {
            let size = (body.len() as u32).to_be_bytes();
            [name.as_bytes(), &size, &[0, 0], body].concat()
        };
        let frames: Vec<u8> = frames.iter().flat_map(frame).collect();
        let mut file = [
            &b"ID3"[..],
            &[version, 0, 0],
            &sync(frames.len() + 9).unwrap(),
            &frames,
            &[0; 9],
        ]
        .concat();
        // Layer 3, 128 kbit and 44100 samples a second.
        for _ in 0..3 {
            file.extend([0xff, 0xfb, 0x90, 0x00]);
            file.extend([0; 413]);
        }
        file.extend(b"TAGOld");
        file.extend([0; 122]);
        file
    }

    fn items(bytes: &[u8]) -> Vec<String> {
        let told = |item: &Vec<u8>| String::from_utf8_lossy(item).into_owned();
        Tagged::read(bytes).unwrap().items.iter().map(told).collect()
    }

    /// Say something, and tell the file that comes of it and the one that is
    /// there once it is taken back.
    fn change(bytes: &[u8], name: &str, say: Say) -> (Vec<u8>, Vec<u8>) {
        let mut file = Tagged::read(bytes).unwrap();
        let back = file.say(name, &say).unwrap();
        let new = file.join().unwrap();
        let mut file = Tagged::read(&new).unwrap();
        assert!(file.is_alike(&Tagged::read(bytes).unwrap()));
        file.swap(&back).unwrap();
        let old = file.join().unwrap();
        (new, old)
    }

    /// Whether two files differ in nothing but the free room in them.
    pub fn is_same_file(a: &[u8], b: &[u8]) -> bool {
        let [a, b] = [a, b].map(|file| Tagged::read(file).unwrap());
        a.items == b.items && a.is_alike(&b)
    }

    #[test]
    fn a_comment_changes_where_it_stands_and_the_others_stay() {
        let said = [
            "ORGANIZATION=A label",
            "Title=Run",
            "no name",
            "TRACKNUMBER=3/12",
            "ARTIST=Mina",
            "ARTIST=Otto",
        ];
        let first = |text: &str| Say::First(text.to_string());
        for file in [flac(&said), opus(&said)] {
            let check = |name: &str, say: Say, at: usize, item: &str| {
                let (new, old) = change(&file, name, say);
                assert!(old == file, "{name} was not taken back");
                let mut said = said.map(String::from);
                said[at] = item.into();
                assert_eq!(items(&new), said);
            };
            check("TITLE", first("Hide"), 1, "Title=Hide");
            check("TRACKNUMBER", Say::Number("4".into()), 3, "TRACKNUMBER=4/12");
            check("ARTIST", first("Ada"), 4, "ARTIST=Ada");
            let otto = Say::Instead {
                of: "otto".into(),
                with: "Ada".into(),
            };
            check("ARTIST", otto, 5, "ARTIST=Ada");

            let (new, old) = change(&file, "GENRE", first("Dub"));
            assert_eq!((&items(&new)[0], old), (&"GENRE=Dub".to_string(), file.clone()));
            let (new, old) = change(&file, "ARTIST", Say::Nothing);
            assert_eq!((&items(&new)[..], old), (&said.map(String::from)[..4], file.clone()));
        }
    }

    #[test]
    fn unknown_id3_text_encodings_are_left_alone() {
        let file = mp3(4, &[("TIT2", b"\x05Run")]);
        let mut tagged = Tagged::read(&file).unwrap();
        assert!(tagged.say("TIT2", &Say::First("Hide".into())).is_err());
        assert_eq!(tagged.join().unwrap(), file);
    }

    #[test]
    fn each_wide_id3v23_value_has_its_own_byte_order_mark() {
        let file = mp3(3, &[("TPE1", b"\0Ada\0Mina")]);
        let (new, old) = change(&file, "TPE1", Say::First("✓".into()));
        assert_eq!(old, file);
        let tagged = Tagged::read(&new).unwrap();
        let body = &tagged.items[0][10..];
        assert_eq!(body, b"\x01\xff\xfe\x13\x27\0\0\xff\xfeM\0i\0n\0a\0");
    }

    #[test]
    fn a_flac_keeps_its_prepended_id3_tag_and_footer() {
        let mut legacy = b"ID3\x04\0\x10\0\0\0\0".to_vec();
        legacy.extend(b"3DI\x04\0\x10\0\0\0\0");
        let bytes = [&legacy[..], &flac(&["TITLE=Run"])].concat();
        let (new, old) = change(&bytes, "TITLE", Say::First("Hide".into()));
        assert!(new.starts_with(&legacy));
        assert_eq!(old, bytes);
    }

    #[test]
    fn a_frame_changes_and_the_others_stay() {
        // The same in the words of both versions.
        let odd = b"\x01\xff\xfeo\0d\0d\0";
        let frames: [(&str, &[u8]); 4] = [
            ("TPE1", b"\0Mina\0Otto"),
            ("TIPL", odd),
            ("TRCK", b"\x003/12"),
            ("WOAR", b"http://mina"),
        ];
        for version in [3, 4] {
            let file = mp3(version, &frames);
            let ada = Say::Instead {
                of: "Otto".into(),
                with: "Ådá ✓".into(),
            };
            let (new, old) = change(&file, "TPE1", ada);
            let (new, was) = (Tagged::read(&new).unwrap(), Tagged::read(&file).unwrap());
            assert_eq!(new.items[1..], was.items[1..]);
            assert_eq!(new.values(&new.items[0]).unwrap(), ["Mina", "Ådá ✓"]);
            assert_eq!(Tagged::read(&old).unwrap().items, was.items);

            // The sound stays where it is when there is room before it.
            let (new, old) = change(&file, "TRCK", Say::Number("10".into()));
            assert_eq!((new.len(), old == file), (file.len(), true));
        }
    }

    #[test]
    fn a_file_without_a_tag_gets_one_and_loses_it_again() {
        let sound = [&[0xff, 0xfb, 0x90, 0x00][..], &[0; 413]].concat();
        let (new, old) = change(&sound, "TIT2", Say::First("Run".into()));
        assert!(new.starts_with(b"ID3\x04") && old == sound);

        let full = flac(&[]);
        let tag = 4 + 4 + 34;
        let bare = [&full[..tag], &full[tag + 4 + 13..]].concat();
        let (new, old) = change(&bare, "TITLE", Say::First("Run".into()));
        assert_eq!((items(&new), old == bare), (vec!["TITLE=Run".to_string()], true));
    }

    #[test]
    fn tag_rewrites_borrow_the_audio_and_seek_across_renumbered_pages() {
        let input = opus(&["TITLE=Run"]);
        let old = Tagged::read(&input).unwrap();
        let mut changed = old.clone();
        changed.say("TITLE", &Say::First("x".repeat(70_000))).unwrap();
        let mut render = changed.render().unwrap();
        render.check(&old).unwrap();
        let Form::Ogg { sound, .. } = old.form else {
            unreachable!()
        };
        assert_eq!(render.tail.as_ptr(), sound.as_ptr());
        let offset = render.head.len() + 18;
        assert_eq!(render.patches.len(), 1);
        let mut bytes = Vec::new();
        render.read_to_end(&mut bytes).unwrap();
        assert!(Tagged::read(&bytes).unwrap().is_alike(&old));
        for at in [offset - 1, offset, offset + 3, offset + 7, offset + 8] {
            render.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut part = [0; 4];
            render.read_exact(&mut part).unwrap();
            assert_eq!(part, bytes[at..at + 4]);
        }
    }

    #[test]
    fn long_comments_go_over_many_pages() {
        let long = format!("NOTE={}", "x".repeat(255 * 255 * 2 - 5));
        let file = opus(&["TITLE=Run", &long]);
        let (new, old) = change(&file, "TITLE", Say::First("y".repeat(70_000)));
        assert!(old == file && items(&new)[1] == long);
    }

    #[test]
    fn a_change_by_someone_else_stays() {
        let mut file = flac(&["TITLE=Run", "ARTIST=Mina"]);
        let mut tagged = Tagged::read(&file).unwrap();
        let title = tagged.say("TITLE", &Say::First("Hide".into())).unwrap();
        let artist = tagged.say("ARTIST", &Say::First("Ada".into())).unwrap();
        file = flac(&["GENRE=Dub", "ARTIST=Otto", "TITLE=Hide"]);
        let mut tagged = Tagged::read(&file).unwrap();
        assert!(tagged.swap(&artist).is_err());
        tagged.swap(&title).unwrap();
        file = tagged.join().unwrap();
        assert_eq!(items(&file), ["GENRE=Dub", "ARTIST=Otto", "TITLE=Run"]);
    }

    #[test]
    fn letters_of_another_time_stay() {
        // The bytes of an old encoding.
        let mut file = flac(&["ARTIST=Mina", "ARTIST=Bj??rk"]);
        let at = file.windows(2).position(|two| two == b"??").unwrap();
        file[at..at + 2].copy_from_slice(b"\xf6\xf6");
        let ada = Say::Instead {
            of: "Mina".into(),
            with: "Ada".into(),
        };
        let (new, old) = change(&file, "ARTIST", ada);
        assert!(new.windows(4).any(|part| part == b"j\xf6\xf6r") && old == file);
    }

    #[test]
    fn what_was_taken_out_comes_back_only_where_nothing_new_is() {
        let file = flac(&["TITLE=Run", "GENRE=Dub", "GENRE=Ska"]);
        let mut tagged = Tagged::read(&file).unwrap();
        let back = tagged.say("GENRE", &Say::Nothing).unwrap();
        let other = flac(&["TITLE=Run", "genre=Rock"]);
        assert!(Tagged::read(&other).unwrap().swap(&back).is_err());
        tagged.swap(&back).unwrap();
        assert!(tagged.join().unwrap() == file);
    }

    #[test]
    fn what_is_not_whole_or_not_known_is_left_alone() {
        let whole = opus(&["TITLE=Run"]);
        let mut turned = whole.clone();
        *turned.last_mut().unwrap() ^= 1;
        let last = whole.windows(4).rposition(|sign| sign == b"OggS").unwrap();
        // Another song behind the first.
        let twice = [&whole[..], &whole].concat();
        let id3 = |at: usize, byte: u8| {
            let mut file = mp3(4, &[("TIT2", b"\0Run")]);
            file[at] = byte;
            file
        };
        let bad: [&[u8]; 9] = [
            &whole[..last],
            &whole[..whole.len() - 1],
            &turned,
            &twice,
            &flac(&[])[..50],
            &id3(5, 0x80),
            &id3(3, 2),
            &id3(12, b'?'),
            b"\0\0\0\x18ftypM4A \0\0\0\0",
        ];
        for (i, file) in bad.iter().enumerate() {
            assert!(Tagged::read(file).is_err(), "{i}");
        }
        assert!(Tagged::read(b"").is_err());
    }

    #[test]
    fn a_broken_file_is_refused_or_keeps_the_rest() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut any = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let files = [
            (flac(&["TITLE=Run", "ARTIST=Mina"]), "TITLE"),
            (opus(&["TITLE=Run", "ARTIST=Mina"]), "TITLE"),
            (mp3(3, &[("TIT2", b"\0Run"), ("TPE1", b"\0Mina")]), "TIT2"),
            (mp3(4, &[("TIT2", b"\0Run"), ("TPE1", b"\0Mina")]), "TIT2"),
        ];
        for (whole, name) in &files {
            for round in 0..4000 {
                let mut file = whole.clone();
                let at = any(file.len());
                match round % 3 {
                    0 => file.truncate(at),
                    1 => file[at] = any(256) as u8,
                    _ => drop(file.drain(at..(at + any(20)).min(whole.len()))),
                }
                let Ok(old) = Tagged::read(&file) else { continue };
                let mut new = old.clone();
                let Ok(back) = new.say(name, &Say::First("Ü".repeat(any(400)))) else {
                    continue;
                };
                let told = new.join().unwrap();
                let mut read = Tagged::read(&told).expect("it reads what it wrote");
                assert!(read.is_alike(&old) && read.items == new.items, "{name} {round}");
                read.swap(&back).unwrap();
                assert!(read.items == old.items, "{name} {round} was not taken back");
            }
        }
    }
}
