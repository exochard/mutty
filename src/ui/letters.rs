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

static LETTERS: LazyLock<HashMap<char, Letter>> = LazyLock::new(|| {
    let letters = FONT.as_chunks::<{ HIGH + 2 }>().0.iter();
    letters
        .filter_map(|entry| {
            let code = u16::from_le_bytes([entry[0], entry[1]]);
            Some((char::from_u32(code.into())?, std::array::from_fn(|y| entry[y + 2])))
        })
        .collect()
});

/// The dots of a letter, if there is one of it.
pub fn letter(of: char) -> Option<Letter> {
    match of {
        ' ' => Some([0; HIGH]),
        _ => LETTERS.get(&of).copied(),
    }
}

/// Free cells before the first dot of a text, and behind the last.
pub fn bearings(text: &str, size: u16) -> [u16; 2] {
    let rows = |of: Option<char>| {
        of.and_then(letter)
            .map_or(0, |rows| rows.iter().fold(0, |all, row| all | row))
    };
    let (first, last) = (rows(text.chars().next()), rows(text.chars().last()));
    [first.leading_zeros() % 8, last.trailing_zeros() % 8].map(|dots| dots as u16 * size / 8)
}

/// The sizes there are up to `size`, in rows, the largest first. A letter is as
/// many cells wide. In the larger one every dot of it is two of a cell's.
pub fn sizes(size: u16) -> impl Iterator<Item = u16> {
    [8, 4].into_iter().filter(move |one| *one <= size)
}

/// The largest size up to `size` in which a text has room, on cells of so many
/// dots.
pub fn largest(text: &str, size: u16, room: u16, cell: [u32; 2]) -> u16 {
    let is_known = text.chars().all(|c| letter(c).is_some());
    // The smaller ones have more dots to a cell than there are blocks.
    let has = |size: &u16| *size > 4 || cell == [dots::ACROSS, dots::DOWN];
    let fits = |size: &u16| is_known && text.chars().count() * usize::from(*size) <= room.into();
    sizes(size).filter(has).find(fits).unwrap_or(1)
}

/// The rows below the line that letters of a size stand on.
pub fn below(size: u16) -> u16 {
    size / 4
}

/// The dots of one cell of a letter, as `dots::character` has them.
pub fn dots(letter: &Letter, size: u16, x: u16, y: u16) -> u8 {
    // So many of its dots lie side by side and one above the other in a cell.
    let cell = [8 / size, 16 / size];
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
        let l = letter('L').unwrap();
        let on = |size: u16| -> u32 {
            let cells = (0..size).flat_map(|y| (0..size).map(move |x| (x, y)));
            cells.map(|(x, y)| dots(&l, size, x, y).count_ones()).sum()
        };
        // Four dots stand for one in the larger size.
        assert_eq!(on(8), on(4) * 4);
        assert_eq!(on(4), l.iter().map(|row| row.count_ones()).sum::<u32>());
        assert_eq!(sizes(7).collect::<Vec<_>>(), [4]);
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
            assert!(name.chars().all(|c| letter(c).is_some()), "{name}");
        }
        assert!(letter('高').is_none());
        // The free room of an L is at its right.
        let [before, after] = bearings("L", 8);
        assert!(before + after < 8 && after > 0);
    }
}
