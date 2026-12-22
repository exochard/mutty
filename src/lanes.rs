//! Songs side by side on lanes of time, as wide as they are long. An album
//! begins a lane of its own and goes on below.

use std::ops::Range;

/// Cells below which nothing of a song can be shown.
const LEAST: u16 = 4;

/// A song on a lane: cells from the start of the lane, and how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub song: usize,
    pub from: u16,
    pub width: u16,
}

impl Block {
    fn middle(&self) -> u16 {
        self.from + self.width / 2
    }
}

pub struct Lane {
    /// The songs of the album it belongs to.
    pub album: Range<usize>,
    pub blocks: Vec<Block>,
}

impl Lane {
    /// Whether the album begins here rather than going on.
    pub fn begins(&self) -> bool {
        self.blocks.first().is_some_and(|b| b.song == self.album.start)
    }
}

pub struct Lanes(pub Vec<Lane>);

impl Lanes {
    /// Lanes of `room` cells with so many cells to a minute. `secs` tells the
    /// length of each song.
    pub fn new(
        albums: impl Iterator<Item = Range<usize>>,
        secs: impl Fn(usize) -> f64,
        room: u16,
        minute: u16,
    ) -> Self {
        let mut lanes = Vec::new();
        let cells = |secs: f64| (secs / 60.0 * f64::from(minute)).round() as u16;
        for album in albums {
            let mut lane = Lane {
                album: album.clone(),
                blocks: Vec::new(),
            };
            // Counted in seconds, so that rounding does not add up.
            let (mut time, mut end) = (0.0, 0);
            for song in album.clone() {
                let secs = secs(song);
                let ends = |from: u16, time: f64| cells(time + secs).max(from.saturating_add(LEAST));
                if ends(end, time) > room && !lane.blocks.is_empty() {
                    let next = Lane {
                        album: album.clone(),
                        blocks: Vec::new(),
                    };
                    lanes.push(std::mem::replace(&mut lane, next));
                    (time, end) = (0.0, 0);
                }
                let to = ends(end, time).min(room);
                lane.blocks.push(Block {
                    song,
                    from: end,
                    width: to.saturating_sub(end),
                });
                // One made wider than it is long pushes on those after it.
                time = match cells(time + secs) < to {
                    true => f64::from(to) * 60.0 / f64::from(minute),
                    false => time + secs,
                };
                end = to;
            }
            lanes.push(lane);
        }
        Lanes(lanes)
    }

    /// The lane that a song is on.
    pub fn lane_of(&self, song: usize) -> usize {
        let after = self
            .0
            .partition_point(|lane| lane.blocks.first().is_some_and(|b| b.song <= song));
        after.saturating_sub(1)
    }

    /// The song that lies above or below another, so many lanes away.
    pub fn beside(&self, song: usize, by: i32) -> Option<usize> {
        let here = self.lane_of(song);
        let from = self.0.get(here)?.blocks.iter().find(|b| b.song == song)?;
        let there = here.saturating_add_signed(by as isize).min(self.0.len() - 1);
        let blocks = self.0[there].blocks.iter();
        blocks
            .min_by_key(|b| b.middle().abs_diff(from.middle()))
            .map(|b| b.song)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lanes(albums: &[Range<usize>], minutes: &[f64], room: u16) -> Lanes {
        Lanes::new(albums.iter().cloned(), |i| minutes[i] * 60.0, room, 5)
    }

    #[test]
    fn songs_lie_where_their_time_is() {
        let lanes = lanes(&[0..4, 4..5], &[3.1, 3.1, 3.1, 4.0, 90.0], 50);
        let places = |lane: usize| -> Vec<(usize, u16, u16)> {
            lanes.0[lane].blocks.iter().map(|b| (b.song, b.from, b.width)).collect()
        };
        // 3.1 minutes are 15 cells and a half: every other one gets the sixteenth.
        assert_eq!(places(0), [(0, 0, 16), (1, 16, 15), (2, 31, 16)]);
        assert_eq!(places(1), [(3, 0, 20)]);
        // An album starts anew, and nothing is wider than its lane.
        assert_eq!(places(2), [(4, 0, 50)]);
        assert_eq!((lanes.lane_of(2), lanes.lane_of(3), lanes.lane_of(4)), (0, 1, 2));
    }

    #[test]
    fn a_song_that_is_hardly_there_still_shows() {
        let lanes = lanes(std::slice::from_ref(&(0..3)), &[0.0, 0.1, 2.0], 50);
        let places: Vec<(u16, u16)> = lanes.0[0].blocks.iter().map(|b| (b.from, b.width)).collect();
        assert_eq!(places, [(0, 4), (4, 4), (8, 10)]);
        assert!(lanes_fit(&lanes, 50));
        // Nor does it matter how little room there is.
        for room in 0..9 {
            let narrow = Lanes::new(std::iter::once(0..3), |_| 60.0, room, 5);
            assert!(lanes_fit(&narrow, room));
        }
    }

    fn lanes_fit(lanes: &Lanes, room: u16) -> bool {
        lanes.0.iter().flat_map(|l| &l.blocks).all(|b| b.from + b.width <= room)
    }

    #[test]
    fn up_and_down_go_to_the_nearest_song() {
        let lanes = lanes(&[0..3, 3..5, 5..6], &[2.0, 2.0, 4.0, 4.0, 4.0, 1.0], 50);
        assert_eq!(lanes.beside(2, 1), Some(4));
        assert_eq!(lanes.beside(0, 1), Some(3));
        assert_eq!(lanes.beside(4, 1), Some(5));
        assert_eq!(lanes.beside(5, -9), Some(0));
        assert_eq!(lanes.beside(5, 1), Some(5));
        assert_eq!(Lanes(Vec::new()).beside(0, 1), None);
    }
}
