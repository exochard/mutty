//! The target of a command. The index has separate stops for sources,
//! playlists, the phone and records. A hidden list never supplies a song.

use crate::app::App;
use crate::command::{COMMANDS, Command, Scope, Spec};
use crate::layout::Pane;
use crate::lyrics::{Lyrics, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexRow {
    Place,
    Phone,
    Album,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Focus {
    Places,
    Playlists,
    Phone,
    Albums,
    Library,
    Queue,
    Song,
    Lyrics,
    Player,
    Tuning,
}

pub enum Action {
    Here,
    Global,
    Unavailable(&'static str),
}

impl Focus {
    pub const ALL: [Self; 10] = [
        Self::Library,
        Self::Queue,
        Self::Places,
        Self::Albums,
        Self::Playlists,
        Self::Phone,
        Self::Song,
        Self::Lyrics,
        Self::Player,
        Self::Tuning,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Places => "Places",
            Self::Playlists => "Playlists",
            Self::Phone => "Phone",
            Self::Albums => "Albums",
            Self::Library => "Library",
            Self::Queue => "Queue",
            Self::Song => "Song",
            Self::Lyrics => "Lyrics",
            Self::Player => "Player",
            Self::Tuning => "Tuning",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.label().eq_ignore_ascii_case(name))
    }

    pub fn pane(self) -> Pane {
        match self {
            Self::Places | Self::Playlists | Self::Phone | Self::Albums => Pane::Index,
            Self::Library => Pane::Records,
            Self::Queue => Pane::Queue,
            Self::Lyrics => Pane::Lyrics,
            Self::Player => Pane::Wave,
            Self::Tuning => Pane::Tuning,
            Self::Song => Pane::About,
        }
    }

    /// The ordinary wording works in most places. These keys change meaning.
    pub fn description(self, command: &Command) -> Option<&'static str> {
        use Command::*;
        Some(match (self, command) {
            (Self::Queue, Play(Scope::Chosen)) => "play from this queue entry",
            (Self::Queue, Add(Scope::Chosen)) => "move behind added songs",
            (Self::Queue, AddNext(Scope::Chosen)) => "move to the front of the queue",
            (Self::Queue, Move(_)) => "move in queue",
            (Self::Library, Move(_)) => "move in playlist",
            (Self::Queue, Remove) => "remove from queue",
            (Self::Albums, Play(Scope::Chosen)) => "play from this record",
            (Self::Albums, Add(Scope::Chosen)) => "add this record to the queue",
            (Self::Places, Play(Scope::Chosen)) => "play this folder",
            (Self::Playlists, Play(Scope::Chosen)) => "play this playlist",
            (Self::Playlists, Add(Scope::Chosen)) => "add this playlist to the queue",
            (Self::Phone, Play(Scope::Chosen)) => "start or stop phone audio",
            (Self::Lyrics, Play(Scope::Chosen)) => "seek to this line",
            (Self::Lyrics, Back) => "follow the song",
            (Self::Song, Play(Scope::Chosen)) => "resume this song",
            (Self::Player, Play(Scope::Chosen)) => "pause or resume",
            (Self::Tuning, Play(Scope::Chosen)) => "compare raw and tuned",
            (Self::Lyrics | Self::Phone | Self::Player | Self::Tuning, Menu) => "pane commands",
            _ => return None,
        })
    }
}

impl App {
    pub fn editing_playlist(&self) -> bool {
        self.focus == Pane::Records && self.browser.open_playlist().is_some() && self.browser.search.is_none()
    }

    pub fn keys(&self) -> &crate::config::Keys {
        self.settings.keys_for(self.context())
    }

    pub fn context(&self) -> Focus {
        match self.focus {
            Pane::Index => match self.index_row {
                IndexRow::Phone => Focus::Phone,
                IndexRow::Place if self.browser.open_playlist().is_some() => Focus::Playlists,
                IndexRow::Place => Focus::Places,
                IndexRow::Album => Focus::Albums,
            },
            Pane::Records => Focus::Library,
            Pane::Queue => Focus::Queue,
            Pane::Lyrics => Focus::Lyrics,
            Pane::About => Focus::Song,
            Pane::Tuning => Focus::Tuning,
            _ => Focus::Player,
        }
    }

    /// Used for direct commands, key bindings, the menu and both help lists.
    pub fn action(&self, command: &Command) -> Action {
        use Action::*;
        use Command::*;
        let area = self.context();
        let music = matches!(area, Focus::Library | Focus::Albums | Focus::Song);
        let source = matches!(area, Focus::Places | Focus::Playlists);
        let queue = area == Focus::Queue;
        let selection = music || source || queue;
        let phone = || {
            if self.marked.is_empty() {
                self.here().is_some_and(|s| s.on_phone())
            } else {
                self.marked.iter().any(|s| s.on_phone())
            }
        };
        match command {
            Rename(_) | Trash(_) | Favorite | Append(_) | Verify(false) if phone() => {
                Unavailable("Phone music is read-only")
            }
            Album(_) | Artist(_) if matches!(area, Focus::Library | Focus::Albums) => Here,
            Album(_) | Artist(_) => Unavailable("Choose a song in the library"),
            Move(_) | Unlist if self.editing_playlist() => Here,
            Unlist => Unavailable("Choose a song in a playlist"),
            PlaylistName(_) | TrashPlaylist if self.editing_playlist() || area == Focus::Playlists => Here,
            PlaylistName(_) | TrashPlaylist => Unavailable("Open a playlist first"),
            Append(_) if !selection => Unavailable("Choose songs in the library or queue"),
            Append(_) if music => Here,
            Favorite if !music && !queue => Unavailable("Choose a song or a record"),
            Favorite => Here,
            Collection(_) if source => Here,
            Move(_) if !queue => Unavailable("Move songs in the queue"),
            Move(_) => Here,
            Rename(_) | Trash(_) | Verify(_) if !music => Unavailable("Choose a song or a record in the library"),
            Play(Scope::Chosen) if area == Focus::Lyrics && !self.can_seek_lyrics() => {
                Unavailable("Play a song with synced lyrics first")
            }
            ShiftLyrics(_) if !self.can_seek_lyrics() => Unavailable("Play a song with synced lyrics first"),
            Play(Scope::Chosen) | Menu => Here,
            Play(_) | Show(_) | Mark(_) if !selection || source => Unavailable("Choose a song or a record"),
            Add(Scope::Album | Scope::Artist) | AddNext(Scope::Album | Scope::Artist) if source => {
                Unavailable("Choose a song or a record")
            }
            Add(_) | AddNext(_) | Remove if !selection => Unavailable("Choose music in the library or queue"),
            Add(Scope::Chosen) | AddNext(Scope::Chosen) | Mark(Scope::Chosen) => Here,
            Remove | Clear | Save(_) | Undo if queue => Here,
            Rename(Scope::Chosen) | Verify(false) if music => Here,
            Search if music || source => Here,
            Playlist(_) | Rescan if source => Here,
            Phone(_) | PhoneFiles if area == Focus::Phone => Here,
            Lyrics(_) | ShiftLyrics(_) if area == Focus::Lyrics => Here,
            Back if area == Focus::Lyrics => Here,
            Tune | Compare | Headphones(_) if area == Focus::Tuning => Here,
            Seek(_) if self.phone.is_live() => Unavailable("Seek on the phone"),
            Pause | Skip(_) | Seek(_) | Volume(_) | Mute if area == Focus::Player => Here,
            Rows(_) | Top | Bottom | Pages(_) if matches!(area, Focus::Player | Focus::Tuning | Focus::Song) => {
                Unavailable("Choose a list to move through")
            }
            Song | Locate | Show(_) if area == Focus::Song => Here,
            _ => Global,
        }
    }

    pub fn can_seek_lyrics(&self) -> bool {
        !self.phone.is_live()
            && self.playback.is_on()
            && self
                .queue
                .current()
                .and_then(|song| self.lyrics_for(song))
                .is_some_and(|s| matches!(s,State::Ready{data:Lyrics::Synced(lines),..} if !lines.is_empty()))
    }

    pub fn command_groups(&self) -> Vec<(&'static str, Vec<&'static Spec>)> {
        let mut local = Vec::new();
        let mut rest = Vec::new();
        for &(name, specs) in COMMANDS {
            let mut other = Vec::new();
            for spec in specs {
                let Some(command) = spec.example() else { continue };
                match self.action(&command) {
                    Action::Here => local.push(spec),
                    Action::Global => other.push(spec),
                    Action::Unavailable(_) => {}
                }
            }
            if !other.is_empty() {
                let heading = if name == self.context().label() {
                    "Albums and artists"
                } else {
                    name
                };
                rest.push((heading, other));
            }
        }
        if self.context() == Focus::Queue {
            local.sort_by_key(|spec| match spec.name {
                "play" => 0,
                "move" => 1,
                "remove" => 2,
                "save" => 3,
                _ => 4,
            });
        }
        rest.insert(0, (self.context().label(), local));
        rest
    }
}
