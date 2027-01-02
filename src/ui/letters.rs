//! Large letters made of the same dots as the covers: eight dots wide and
//! sixteen high. They are those of Terminus Font Bold, which was drawn for
//! terminals, and stand under its own licence, `letters.LICENSE`.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::dots;

/// For every letter its code and its rows, the leftmost dot in the highest bit.
const FONT: &[u8] = include_bytes!("letters.bin");
const HIGH: usize = 16;

type Letter = [u8; HIGH];

/// What a clock needs in letters of three rows, for which Terminus has no bold
/// ones. Five dots wide and eight high, they stand on the lowest dot.
const SMALL: u16 = 3;
#[rustfmt::skip]
const CLOCK: [(char, [u8; 8]); 11] = [
    ('0', [0b01110, 0b11011, 0b11011, 0b11011, 0b11011, 0b11011, 0b11011, 0b01110]),
    ('1', [0b00110, 0b01110, 0b11110, 0b00110, 0b00110, 0b00110, 0b00110, 0b11111]),
    ('2', [0b01110, 0b11011, 0b00011, 0b00111, 0b01110, 0b11000, 0b11000, 0b11111]),
    ('3', [0b01110, 0b11011, 0b00011, 0b01110, 0b00011, 0b00011, 0b11011, 0b01110]),
    ('4', [0b00011, 0b00111, 0b01111, 0b11011, 0b11011, 0b11111, 0b00011, 0b00011]),
    ('5', [0b11111, 0b11000, 0b11000, 0b11110, 0b00011, 0b00011, 0b11011, 0b01110]),
    ('6', [0b01110, 0b11000, 0b11000, 0b11110, 0b11011, 0b11011, 0b11011, 0b01110]),
    ('7', [0b11111, 0b00011, 0b00011, 0b00110, 0b00110, 0b01100, 0b01100, 0b01100]),
    ('8', [0b01110, 0b11011, 0b11011, 0b01110, 0b11011, 0b11011, 0b11011, 0b01110]),
    ('9', [0b01110, 0b11011, 0b11011, 0b11011, 0b01111, 0b00011, 0b00011, 0b01110]),
    (':', [0b00000, 0b00000, 0b01100, 0b01100, 0b00000, 0b00000, 0b01100, 0b01100]),
];

static LETTERS: LazyLock<HashMap<char, Letter>> = LazyLock::new(|| {
    let letters = FONT.as_chunks::<{ HIGH + 2 }>().0.iter();
    letters
        .filter_map(|entry| {
            let code = u16::from_le_bytes([entry[0], entry[1]]);
            Some((char::from_u32(code.into())?, std::array::from_fn(|y| entry[y + 2])))
        })
        .collect()
});

/// The dots of a letter, if there is one of it in this size.
pub fn letter(of: char, size: u16) -> Option<Letter> {
    match of {
        _ if size == SMALL => {
            let (_, rows) = CLOCK.iter().find(|(letter, _)| *letter == of)?;
            // Of the twelve rows of dots in three cells the first four are free.
            Some(std::array::from_fn(|y| match y {
                4..12 => rows[y - 4] << 3,
                _ => 0,
            }))
        }
        ' ' => Some([0; HIGH]),
        _ => LETTERS.get(&of).copied(),
    }
}

/// Free cells before the first dot of a text, and behind the last.
pub fn bearings(text: &str, size: u16) -> [u16; 2] {
    let rows = |of: Option<char>| {
        of.and_then(|of| letter(of, size))
            .map_or(0, |rows| rows.iter().fold(0, |all, row| all | row))
    };
    let (first, last) = (rows(text.chars().next()), rows(text.chars().last()));
    // The smallest letters are less than eight dots wide.
    let beyond = 8 - (size * across(size)).min(8);
    let [before, after] = [first.leading_zeros() % 8, last.trailing_zeros() % 8].map(|dots| dots as u16);
    [before, after.saturating_sub(beyond)].map(|dots| dots / across(size))
}

/// The dots of a letter that lie side by side in a cell. In the largest size
/// each of them is two of a cell's.
fn across(size: u16) -> u16 {
    if size > 4 { 1 } else { 2 }
}

/// The sizes there are up to `size`, in rows, the largest first. A letter is as
/// many cells wide. The smallest has only what a clock needs, so nothing else
/// comes down to it.
pub fn sizes(size: u16) -> impl Iterator<Item = u16> {
    let is_one = move |one: &u16| *one <= size && (*one != SMALL || size == SMALL);
    [8, 4, SMALL].into_iter().filter(is_one)
}

/// The largest size up to `size` in which a text has room, on cells of so many
/// dots.
pub fn largest(text: &str, size: u16, room: u16, cell: [u32; 2]) -> u16 {
    let is_known = |size: u16| text.chars().all(|c| letter(c, size).is_some());
    // The smaller ones have more dots to a cell than there are blocks.
    let has = |size: &u16| *size > 4 || cell == [dots::ACROSS, dots::DOWN];
    let fits = |size: &u16| is_known(*size) && text.chars().count() * usize::from(*size) <= room.into();
    sizes(size).filter(has).find(fits).unwrap_or(1)
}

/// The rows below the line that letters of a size stand on.
pub fn below(size: u16) -> u16 {
    if size == SMALL { 0 } else { size / 4 }
}

/// The dots of one cell of a letter, as `dots::character` has them.
pub fn dots(letter: &Letter, size: u16, x: u16, y: u16) -> u8 {
    // So many of its dots lie side by side and one above the other in a cell.
    let cell = [across(size), 2 * across(size)];
    dots::which(cell.map(u32::from), |right, down| {
        let (x, y) = (x * cell[0] + right as u16, y * cell[1] + down as u16);
        letter[usize::from(y)] >> (7 - x) & 1 == 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_the_same_in_both_sizes() {
        let l = letter('L', 4).unwrap();
        let on = |size: u16| -> u32 {
            let cells = (0..size).flat_map(|y| (0..size).map(move |x| (x, y)));
            cells.map(|(x, y)| dots(&l, size, x, y).count_ones()).sum()
        };
        // Four dots stand for one in the larger size.
        assert_eq!(on(8), on(4) * 4);
        assert_eq!(on(4), l.iter().map(|row| row.count_ones()).sum::<u32>());
        assert_eq!(sizes(7).collect::<Vec<_>>(), [4]);
        assert_eq!(sizes(3).collect::<Vec<_>>(), [3]);
        // It has its stem at the left and its foot below.
        let shown = |size: u16| -> Vec<String> {
            let row = |y| (0..size).map(|x| dots::character(dots(&l, size, x, y))).collect();
            (0..size).map(row).collect()
        };
        assert_eq!(
            shown(8)[1..7],
            ["██      ", "██      ", "██      ", "██      ", "██▄▄▄▄▄ ", "        "]
        );
    }

    #[test]
    fn names_from_all_over_can_be_written_large() {
        for name in ["Björk", "Дмитрий", "Σωκράτης", "Sigur Rós – “()”"] {
            assert!(name.chars().all(|c| letter(c, 4).is_some()), "{name}");
        }
        assert!(letter('高', 4).is_none());
        // A clock can be smaller, and nothing else.
        assert_eq!(largest("1:13", 3, 80, [dots::ACROSS, dots::DOWN]), 3);
        assert_eq!(largest("Doom", 3, 80, [dots::ACROSS, dots::DOWN]), 1);
        // The free room of an L is at its right.
        let [before, after] = bearings("L", 8);
        assert!(before + after < 8 && after > 0);
        // No letter is moved over the edge by more than it leaves free.
        for size in [SMALL, 4, 8] {
            for of in "0123456789:".chars() {
                let (one, free) = (letter(of, size).unwrap(), bearings(&of.to_string(), size)[1]);
                let is_free = |x| (0..size).all(|y| dots(&one, size, x, y) == 0);
                assert!((size - free..size).all(is_free), "{of} in {size}");
            }
        }
    }
}
