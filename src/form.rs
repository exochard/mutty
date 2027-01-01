//! The names, dates and numbers of songs while they are edited.

use std::sync::Arc;

use crate::command::Scope;
use crate::files::{Change, Fact, To};
use crate::library::{Date, Song};
use crate::text::fold;
use crate::typed::Typed;

pub struct Form {
    /// The songs, as the menu calls them.
    pub name: String,
    pub songs: Vec<Arc<Song>>,
    /// Whether their record has other songs too.
    has_others: bool,
    pub rows: Vec<Row>,
    /// The row that is typed in.
    pub at: usize,
}

pub struct Row {
    pub label: &'static str,
    fact: Fact,
    pub typed: Typed,
    /// What it was, or `None` where the songs differ.
    was: Option<String>,
}

impl Row {
    fn new(label: &'static str, fact: Fact, songs: &[Arc<Song>]) -> Self {
        let first = songs.first().map(|song| fact.of(song)).unwrap_or_default();
        let was = songs.iter().all(|song| fact.of(song) == first).then_some(first);
        Row {
            label,
            fact,
            typed: was.clone().unwrap_or_default().into(),
            was,
        }
    }

    /// Whether the songs differ and stay as they are.
    pub fn is_mixed(&self) -> bool {
        self.was.is_none() && self.typed.text().is_empty()
    }

    /// What it is to be, unless that is what it was.
    fn new_one(&self) -> Result<Option<String>, &'static str> {
        let text = self.typed.text().trim();
        if self.is_mixed() || self.was.as_deref() == Some(text) {
            return Ok(None);
        }
        let written = match self.fact {
            _ if text.is_empty() => String::new(),
            Fact::Number => match text.parse::<u16>() {
                Ok(number @ 1..) => number.to_string(),
                _ => return Err("A number is one like 7"),
            },
            Fact::Date => {
                let digits = |text: &str| text.replace('-', "");
                let date = Date::parse(text).map(Date::written);
                // What it cannot read it leaves out, but that was meant too.
                date.filter(|date| *date == text || digits(date) == text)
                    .ok_or("A date is one like 1970 or 1970-09-18")?
            }
            Fact::Title | Fact::Artist | Fact::Album | Fact::AlbumArtist | Fact::Genre => text.to_string(),
        };
        Ok(Some(written))
    }
}

impl Form {
    /// One song has facts of its own, songs together those of a record, and an
    /// artist has a name.
    pub fn new(name: String, songs: Vec<Arc<Song>>, scope: Scope, has_others: bool) -> Self {
        let facts: &[(&str, Fact)] = match scope {
            Scope::Artist => &[("artist", Fact::AlbumArtist)],
            Scope::Chosen if songs.len() == 1 => &[
                ("title", Fact::Title),
                ("artist", Fact::Artist),
                ("album", Fact::Album),
                ("album by", Fact::AlbumArtist),
                ("number", Fact::Number),
                ("date", Fact::Date),
                ("genre", Fact::Genre),
            ],
            Scope::Chosen | Scope::Album => &[
                ("album", Fact::Album),
                ("artist", Fact::AlbumArtist),
                ("date", Fact::Date),
                ("genre", Fact::Genre),
            ],
        };
        let rows = facts.iter().map(|(label, fact)| Row::new(label, *fact, &songs));
        Form {
            name,
            rows: rows.collect(),
            songs,
            has_others,
            at: 0,
        }
    }

    /// Go to the row before or after, and round.
    pub fn step(&mut self, by: i32) {
        self.at = (self.at as i32 + by).rem_euclid(self.rows.len() as i32) as usize;
    }

    /// What has to be written, or the row that says what cannot be.
    pub fn changes(&self) -> Result<Vec<Change>, (usize, &'static str)> {
        let mut new = Vec::new();
        for (at, row) in self.rows.iter().enumerate() {
            new.extend(row.new_one().map_err(|why| (at, why))?.map(|text| (row, text)));
        }
        let is_alone = self.rows.iter().any(|row| row.fact == Fact::Artist);
        let owner = |song: &Arc<Song>| fold(&song.album_artist);
        let is_one_owner = self.songs.windows(2).all(|two| owner(&two[0]) == owner(&two[1]));
        let change = |song: &Arc<Song>| {
            let mut facts: Vec<(Fact, To)> = Vec::new();
            for (row, text) in &new {
                let was = row.fact.of(song);
                if was == *text {
                    continue;
                }
                // Whoever made a record goes by the new name in its songs too.
                // Records of several artists only get one for them all.
                if row.fact == Fact::AlbumArtist && !is_alone && is_one_owner && !text.is_empty() {
                    let to = To::Instead {
                        of: was,
                        with: text.clone(),
                    };
                    facts.extend([(Fact::Artist, to.clone()), (Fact::AlbumArtist, to)]);
                } else {
                    facts.push((row.fact, To::Be(text.clone())));
                }
            }
            // Another artist must not carry a song off from the rest of its
            // record.
            let has = |fact| facts.iter().any(|(told, _)| *told == fact);
            if has(Fact::Artist) && !has(Fact::AlbumArtist) && self.has_others {
                facts.insert(0, (Fact::AlbumArtist, To::Stay));
            }
            (!facts.is_empty()).then(|| Change::Tell(song.clone(), facts))
        };
        Ok(self.songs.iter().filter_map(change).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, artist: &str, album_artist: &str, no: u16) -> Arc<Song> {
        let place = std::path::Path::new("/m/Tides").join(title);
        Arc::new(Song {
            title: title.into(),
            artist: artist.into(),
            album_artist: album_artist.into(),
            album: "Tides".into(),
            no,
            date: Date::parse("1999-04-05"),
            ..crate::library::by_place(&place, std::path::Path::new("/m"))
        })
    }

    fn type_in(form: &mut Form, label: &str, text: &str) {
        let row = form.rows.iter_mut().find(|row| row.label == label).unwrap();
        row.typed = text.to_string().into();
    }

    fn facts(form: &Form) -> Vec<(String, Vec<(Fact, To)>)> {
        let told = |change: Change| match change {
            Change::Tell(song, facts) => (song.title.clone(), facts),
            Change::Retell(..) | Change::Trash(..) | Change::Fetch(_) | Change::Playlist(_) => {
                panic!("a form only tells facts")
            }
        };
        form.changes().unwrap().into_iter().map(told).collect()
    }

    fn be(text: &str) -> To {
        To::Be(text.to_string())
    }

    #[test]
    fn only_what_is_new_is_written() {
        let mut form = Form::new(
            String::new(),
            vec![song("Run", "Mina", "Mina", 3)],
            Scope::Chosen,
            false,
        );
        assert!(facts(&form).is_empty());
        type_in(&mut form, "number", "03");
        assert!(facts(&form).is_empty());
        type_in(&mut form, "title", " Run On ");
        type_in(&mut form, "date", "1971");
        type_in(&mut form, "number", "");
        let told = [
            (Fact::Title, be("Run On")),
            (Fact::Number, be("")),
            (Fact::Date, be("1971")),
        ];
        assert_eq!(facts(&form), [("Run".into(), told.to_vec())]);
    }

    #[test]
    fn a_song_stays_on_its_record() {
        for has_others in [false, true] {
            let songs = vec![song("Run", "Mina", "Mina", 3)];
            let mut form = Form::new(String::new(), songs, Scope::Chosen, has_others);
            type_in(&mut form, "artist", "Mina & Otto");
            let told = [(Fact::AlbumArtist, To::Stay), (Fact::Artist, be("Mina & Otto"))];
            assert_eq!(facts(&form)[0].1, told[usize::from(!has_others)..]);
        }
    }

    #[test]
    fn a_new_name_goes_where_the_old_one_stands() {
        let songs = vec![song("Run", "Mina", "Mina", 1), song("Hide", "Otto", "Mina", 2)];
        let mut form = Form::new(String::new(), songs, Scope::Artist, false);
        type_in(&mut form, "artist", "Mína");
        let to = To::Instead {
            of: "Mina".into(),
            with: "Mína".into(),
        };
        let told = vec![(Fact::Artist, to.clone()), (Fact::AlbumArtist, to)];
        assert_eq!(facts(&form), [("Run".into(), told.clone()), ("Hide".into(), told)]);
    }

    #[test]
    fn a_new_name_reaches_every_spelling_of_the_old_one() {
        let songs = vec![song("Run", "Mina", "Mina", 1), song("Hide", "MINA", "MINA", 2)];
        let mut form = Form::new(String::new(), songs, Scope::Artist, false);
        type_in(&mut form, "artist", "Ada");
        let told = |of: &str| {
            let to = To::Instead {
                of: of.into(),
                with: "Ada".into(),
            };
            vec![(Fact::Artist, to.clone()), (Fact::AlbumArtist, to)]
        };
        assert_eq!(
            facts(&form),
            [("Run".into(), told("Mina")), ("Hide".into(), told("MINA"))]
        );
    }

    #[test]
    fn songs_of_several_artists_keep_them_on_one_record() {
        let songs = vec![song("Run", "Mina", "Mina", 1), song("Hide", "Otto", "Otto", 2)];
        let mut form = Form::new(String::new(), songs, Scope::Chosen, false);
        type_in(&mut form, "artist", "Several");
        let told = vec![(Fact::AlbumArtist, be("Several"))];
        assert_eq!(facts(&form), [("Run".into(), told.clone()), ("Hide".into(), told)]);
    }

    #[test]
    fn what_differs_stays_unless_something_is_typed() {
        let mut other = song("Hide", "Mina", "Mina", 2);
        Arc::get_mut(&mut other).unwrap().genre = "Dub".into();
        let mut form = Form::new(
            String::new(),
            vec![song("Run", "Mina", "Mina", 1), other],
            Scope::Album,
            false,
        );
        assert!(form.rows.iter().any(|row| row.label == "genre" && row.is_mixed()));
        assert!(facts(&form).is_empty());
        type_in(&mut form, "genre", "Dub");
        assert_eq!(facts(&form), [("Run".into(), vec![(Fact::Genre, be("Dub"))])]);
    }

    #[test]
    fn a_date_and_a_number_have_to_be_some() {
        for (label, text) in [
            ("date", "soon"),
            ("date", "1970-9-18"),
            ("date", "1970-13-01"),
            ("date", "1970 or so"),
            ("date", "12345"),
            ("number", "0"),
            ("number", "seven"),
        ] {
            let mut form = Form::new(
                String::new(),
                vec![song("Run", "Mina", "Mina", 3)],
                Scope::Chosen,
                false,
            );
            type_in(&mut form, label, text);
            let Err((row, _)) = form.changes() else {
                panic!("{text} went through")
            };
            assert_eq!(form.rows[row].label, label);
        }
    }
}
