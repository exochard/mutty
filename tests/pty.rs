//! The player in a fake terminal: keys and clicks go in, the screen is read
//! back. Songs are made by ffmpeg, and sound goes to mpv's null output, which
//! takes as long as the real thing.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_mutty");
const LIMIT: Duration = Duration::from_secs(10);

/// Name of the file, its codec's name on screen, seconds, and its tags.
const SONGS: [(&str, &str, u32, [&str; 4]); 4] = [
    ("1.mp3", "MP3", 1, ["Harbour", "Mina", "Tides", "1"]),
    ("2.flac", "FLAC", 1, ["Lantern", "Mina", "Tides", "2"]),
    ("3.m4a", "AAC", 1, ["Orchard", "Otto", "Fields", "1"]),
    ("4.opus", "OPUS", 60, ["Long\u{1b}[31m Way", "Otto", "Fields", "2"]),
];

/// The folder with `SONGS`, made once for all tests.
fn music() -> &'static Path {
    static MADE: OnceLock<PathBuf> = OnceLock::new();
    MADE.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("music");
        fs::create_dir_all(&dir).unwrap();
        for (name, _, secs, [title, artist, album, track]) in SONGS {
            let file = dir.join(name);
            if file.exists() {
                continue;
            }
            let part = dir.join(format!("part-{}-{name}", std::process::id()));
            let made = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("sine=frequency=440:duration={secs}"))
                .args([
                    "-metadata",
                    &format!("title={title}"),
                    "-metadata",
                    &format!("artist={artist}"),
                ])
                .args([
                    "-metadata",
                    &format!("album={album}"),
                    "-metadata",
                    &format!("track={track}"),
                ])
                .arg(&part)
                .status()
                .expect("ffmpeg makes the songs for these tests");
            assert!(made.success());
            fs::rename(part, file).unwrap();
        }
        dir
    })
}

/// A home of its own for each test, with settings that keep it silent.
fn home(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}-{}", std::process::id()));
    fs::create_dir_all(dir.join("config/mutty")).unwrap();
    fs::create_dir_all(dir.join("empty")).unwrap();
    settings(&dir, "");
    dir
}

/// All there is to say in one line, for a window of this size.
const TITLE: &str =
    "[pane.title-small]\ntext = \"{title}  {artist} | {state}  {repeat}  {number}  {elapsed} / {length}\"\n";

fn settings(home: &Path, more: &str) {
    let folder = home.join("empty");
    let title = if more.contains("[pane.title-small]") { "" } else { TITLE };
    let text = format!("folders = [{folder:?}]\ntheme = \"terminal\"\n{more}\n{title}[audio]\noutput = \"null\"\n");
    // As editors save: a new file put in the place of the old one.
    let part = home.join("part");
    fs::write(&part, text).unwrap();
    fs::rename(part, home.join("config/mutty/config.toml")).unwrap();
}

struct Term {
    keyboard: File,
    line: OwnedFd,
    before: libc::termios,
    screen: Arc<Mutex<vt100::Parser>>,
    child: Child,
    home: PathBuf,
}

fn flags(line: &OwnedFd) -> libc::termios {
    // SAFETY: termios is plain data, and the descriptor is open.
    unsafe {
        let mut termios = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(line.as_raw_fd(), &mut termios), 0);
        termios
    }
}

impl Term {
    fn start(test: &str, args: &[&Path]) -> Term {
        let mut command = Command::new(BIN);
        command.args(args);
        Term::run(home(test), command)
    }

    /// `command` as the leader of a session on a terminal of 120 by 45.
    fn run(home: PathBuf, mut command: Command) -> Term {
        let (mut keyboard, mut line) = (0, 0);
        let size = libc::winsize {
            ws_row: 45,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty fills in two new descriptors that are then ours.
        let (keyboard, line) = unsafe {
            let made = libc::openpty(&mut keyboard, &mut line, std::ptr::null_mut(), std::ptr::null(), &size);
            assert_eq!(made, 0);
            (File::from_raw_fd(keyboard), OwnedFd::from_raw_fd(line))
        };
        let before = flags(&line);
        let stdio = || Stdio::from(line.try_clone().unwrap());
        command.stdin(stdio()).stdout(stdio()).stderr(stdio());
        command
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"));
        command.env("TERM", "xterm-256color").current_dir(&home);
        // SAFETY: both calls are allowed between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(45, 120, 0)));
        let (mut reads, mut answers) = (keyboard.try_clone().unwrap(), keyboard.try_clone().unwrap());
        let shown = screen.clone();
        std::thread::spawn(move || {
            let mut bytes = [0u8; 1 << 16];
            while let Ok(count @ 1..) = reads.read(&mut bytes) {
                // The question every terminal answers, asked after those about pictures.
                if bytes[..count].windows(4).any(|w| w == b"\x1b[5n") {
                    let _ = answers.write_all(b"\x1b[?62c\x1b[0n");
                }
                shown.lock().unwrap().process(&bytes[..count]);
            }
        });
        Term {
            keyboard,
            line,
            before,
            screen,
            child,
            home,
        }
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    fn keys(&mut self, keys: &str) {
        self.keyboard.write_all(keys.as_bytes()).unwrap();
    }

    #[track_caller]
    fn until(&self, what: &str, test: impl Fn(&str) -> bool) -> String {
        let start = Instant::now();
        loop {
            let text = self.text();
            if test(&text) {
                return text;
            }
            assert!(start.elapsed() < LIMIT, "waited for {what}; the screen shows\n{text}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[track_caller]
    fn see(&self, wanted: &str) -> String {
        self.until(wanted, |text| text.contains(wanted))
    }

    /// Where a text is on screen: column and row, from 0.
    fn find(&self, wanted: &str) -> (u16, u16) {
        let screen = self.screen.lock().unwrap();
        let rows: Vec<String> = screen.screen().rows(0, 120).collect();
        let (y, row) = rows.iter().enumerate().find(|(_, r)| r.contains(wanted)).expect(wanted);
        (row[..row.find(wanted).unwrap()].chars().count() as u16, y as u16)
    }

    fn click(&mut self, (x, y): (u16, u16)) {
        self.keys(&format!("\x1b[<0;{0};{1}M\x1b[<0;{0};{1}m", x + 1, y + 1));
    }

    fn resize(&self, columns: u16, rows: u16) {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // It only grows: what is still on its way was drawn for the size before.
        {
            let mut screen = self.screen.lock().unwrap();
            let (high, wide) = screen.screen().size();
            screen.screen_mut().set_size(rows.max(high), columns.max(wide));
        }
        // SAFETY: the descriptor is open and the size outlives the call. The
        // kernel tells the program itself.
        assert_eq!(
            unsafe { libc::ioctl(self.keyboard.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
    }

    fn signal(&self, signal: i32) {
        // SAFETY: the child has not been waited for, so its number is still its own.
        assert_eq!(unsafe { libc::kill(self.child.id() as i32, signal) }, 0);
    }

    #[track_caller]
    fn ended(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(start.elapsed() < LIMIT, "it goes on; the screen shows\n{}", self.text());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The terminal is as the shell left it.
    #[track_caller]
    fn restored(&self) {
        let now = flags(&self.line);
        assert_eq!(
            (now.c_iflag, now.c_oflag, now.c_lflag),
            (self.before.c_iflag, self.before.c_oflag, self.before.c_lflag)
        );
        let screen = self.screen.lock().unwrap();
        let screen = screen.screen();
        assert!(!screen.alternate_screen() && !screen.hide_cursor() && !screen.bracketed_paste());
        assert_eq!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::None);
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn a_folder_is_listed_played_and_left() {
    let mut t = Term::start("listed", &[music()]);
    let text = t.see("Orchard");
    // Each record stands above its songs, all in the same columns. What a title
    // brings along is text and never an order to the terminal.
    let rows: Vec<&str> = text.lines().skip_while(|l| !l.contains("  Tides")).collect();
    let says = |row: &str, words: &[&str]| assert!(words.iter().all(|w| row.contains(w)), "{words:?} in\n{text}");
    says(rows[1], &["Mina", "2 songs", "0:02"]);
    says(rows[3], &["kbps", "length"]);
    says(rows[4], &[" 1     Harbour", "0:01"]);
    let rest: Vec<&&str> = rows.iter().skip_while(|l| !l.contains("  Fields")).collect();
    says(rest[1], &["Otto", "2 songs", "1:01"]);
    says(rest[5], &[" 2     Long[31m Way", "1:00"]);
    t.keys("G\r");
    t.see("4/4");
    t.see("0:01 / 1:00");
    t.keys(" ");
    t.see("paused");
    // The wave grows for as long as it is being measured.
    let start = Instant::now();
    let mut paused = t.text();
    while start.elapsed() < LIMIT {
        std::thread::sleep(Duration::from_millis(400));
        if std::mem::replace(&mut paused, t.text()) == t.text() {
            break;
        }
    }
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(paused, t.text(), "a paused screen stands still");
    t.keys("q");
    assert!(t.ended().success());
    t.restored();
}

#[test]
fn songs_of_every_kind_follow_each_other() {
    let mut t = Term::start("follow", &[music()]);
    settings(&t.home, "[pane.title-small]\ntext = \"{format}\"");
    t.see("Orchard");
    t.keys("g\r");
    for (_, codec, _, _) in SONGS {
        t.see(&format!("{codec} 4"));
    }
}

#[test]
fn files_that_do_not_play_are_named_and_passed_over() {
    let home = home("broken");
    let broken = home.join("broken.mp3");
    fs::write(&broken, "this is no music").unwrap();
    let mut command = Command::new(BIN);
    command.args([&broken, &music().join("4.opus")]);
    let t = Term::run(home, command);
    t.see("broken does not play");
    t.see("/ 1:00");
}

#[test]
fn a_broken_song_between_two_others_does_not_stop_the_music() {
    let home = home("broken-between");
    let broken = home.join("broken.mp3");
    fs::write(&broken, "this is no music").unwrap();
    let mut command = Command::new(BIN);
    let gone = home.join("gone.mp3");
    fs::write(&gone, "").unwrap();
    command.args([&music().join("1.mp3"), &broken, &gone, &music().join("4.opus")]);
    let t = Term::run(home, command);
    t.see("0:00 / 0:01");
    fs::remove_file(gone).unwrap();
    t.see("gone does not play");
    t.see("0:01 / 1:00");
}

#[test]
fn an_output_that_does_not_work_is_not_the_songs_fault() {
    let home = home("no-output");
    let text = format!("folders = [{:?}]\n{TITLE}[audio]\noutput = \"nonsense\"\n", music());
    fs::write(home.join("config/mutty/config.toml"), text).unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.see("Orchard");
    t.keys("g\r");
    t.see("audio.output: \"nonsense\" does not work");
    let text = t.see("0:00 / 0:01");
    assert!(text.contains("Harbour  "), "{text}");
    // Mended, it plays from the same song.
    settings(&t.home, "");
    t.see("Settings loaded");
    t.keys(" ");
    t.see("2/4");
}

#[test]
fn a_queue_of_broken_files_stops() {
    let home = home("all-broken");
    let files = ["a.mp3", "b.mp3"].map(|name| home.join(name));
    for file in &files {
        fs::write(file, "this is no music").unwrap();
    }
    let mut command = Command::new(BIN);
    command.args(&files);
    let mut t = Term::run(home, command);
    t.see("b does not play");
    t.keys("r");
    t.see("repeat");
    t.keys("q");
    assert!(t.ended().success());
}

#[test]
fn a_search_narrows_as_it_is_typed() {
    let mut t = Term::start("search", &[music()]);
    let found = |t: &Term, typed: &str, count: &str| {
        let says = |line: &str| line.contains(&format!("/ {typed}")) && line.trim_end().ends_with(count);
        t.until(&format!("{count} for {typed}"), |text| text.lines().any(says))
    };
    t.see("Orchard");
    t.keys("/ott");
    let text = found(&t, "ott", " 2");
    assert!(!text.contains("Lantern") && text.contains("Fields"), "{text}");
    t.keys("o orchzzz");
    found(&t, "otto orchzzz", " 0");
    // Back to where it began.
    t.keys("\x1b");
    t.see("Lantern");
    t.keys("/orch");
    found(&t, "orch", " 1");
    // The first Enter goes to the song, the next one plays it.
    t.keys("\r");
    t.until("the records again", |text| !text.contains("/ orch"));
    t.keys("\r");
    t.see("3/4");
}

#[test]
fn the_mouse_chooses_plays_and_seeks() {
    let mut t = Term::start("mouse", &[music()]);
    t.see("Orchard");
    let row = t.find("Long[31m Way");
    // The record comes up to the top between the clicks.
    t.click(row);
    t.click(row);
    t.see("4/4");
    // The middle of the wave, between the two times.
    let (end, y) = t.find("  1:00     ");
    t.click(((8 + end) / 2, y));
    t.until("half a minute", |text| {
        text.contains("0:30 /") || text.contains("0:31 /")
    });
    t.keys("h");
    t.see("Places");
    let record = t.find("■ Tides");
    t.click(record);
    t.keys("\r");
    t.see("1/4");
    let next = t.find("Lantern");
    t.click(next);
    t.click(next);
    t.until("the second song", |text| text.contains("2/4") || text.contains("3/4"));
}

#[test]
fn new_settings_show_at_once_and_mistakes_do_no_harm() {
    let mut t = Term::start("settings", &[music()]);
    t.see("Orchard");
    settings(&t.home, "[pane.records-small]\ncolumns = \"title:1fr album:20\"");
    t.see("album");
    settings(&t.home, "mouse = \"wobbly\"");
    t.see("config.toml: ");
    t.see("album");
    settings(&t.home, "[keys]\nz = \"volume 33\"");
    t.see("length");
    t.keys("z");
    t.see("Volume 33%");
    t.keys(":theme nor\t\r");
    t.keys(":dance\r");
    t.see("dance: no such command");
    let volume = |level: u32| {
        let title = "[pane.title-small]\ntext = \"at {volume}\"";
        let text = format!("{title}\n[audio]\noutput = \"null\"\nvolume = {level}\n");
        fs::write(t.home.join("config/mutty/config.toml"), text).unwrap();
        t.see(&format!("at {level}%"));
    };
    volume(40);
    volume(70);
}

#[test]
fn a_new_music_folder_is_read_without_a_restart() {
    let t = Term::start("folders", &[]);
    t.see("No songs in");
    let text = format!("folders = [{:?}]\n[audio]\noutput = \"null\"\n", music());
    fs::write(t.home.join("config/mutty/config.toml"), text).unwrap();
    t.see("Orchard");
}

#[test]
fn the_queue_can_be_built_and_changed() {
    let mut t = Term::start("queue", &[music()]);
    t.see("Orchard");
    // Below the records there is what comes next.
    let next = |t: &Term| {
        let text = t.text();
        text.split_once("  Next")
            .map_or(String::new(), |(_, next)| next.to_string())
    };
    t.keys("aaa");
    t.until("three songs", |_| next(&t).contains("Orchard"));
    t.keys("ld");
    t.until("two songs", |_| {
        let next = next(&t);
        next.contains("Lantern") && !next.contains("Harbour")
    });
    t.keys("J");
    t.until("the first song below the second", |_| {
        let next = next(&t);
        next.find("Orchard").is_some_and(|at| next.find("Lantern") > Some(at))
    });
    t.keys("C");
    t.until("nothing", |text| !text.contains("  Next"));
}

#[test]
fn a_queue_plays_from_its_start() {
    let mut t = Term::start("queue-start", &[music()]);
    t.see("Orchard");
    // The cursor moves on with every song that is added.
    t.keys("Gaakka");
    t.see("Next");
    t.keys(" ");
    t.see("1/3");
    t.see("/ 1:00");
}

#[test]
fn changing_what_comes_next_keeps_a_pause() {
    let mut t = Term::start("queue-pause", &[music()]);
    t.see("Orchard");
    t.keys("G\r");
    t.see("4/4  0:01");
    t.keys(" gajald");
    // Of the two songs that were added the first is gone.
    let text = t.see("paused  4/5");
    let title = text.lines().find(|line| line.contains("4/5")).unwrap();
    std::thread::sleep(Duration::from_millis(1300));
    t.see(title);
    // Going on to another song ends the pause.
    t.keys("n");
    t.see("5/5  0:00 / 0:01");
    t.until("music", |text| !text.contains("paused"));
}

#[test]
fn a_song_that_is_still_opening_can_be_sought() {
    let mut t = Term::start("early", &[music()]);
    t.see("Orchard");
    t.keys("G\r\x1b[1;2C\x1b[C\x1b[1;2D");
    let text = t.see("0:01 / 1:00");
    assert!(!text.contains("error"), "{text}");
    t.keys("g\rG\r:seek 40\r");
    t.see("0:41 / 1:00");
    // A change to the queue leaves the song as open as it was.
    t.keys("a:seek 20\r");
    t.see("0:21 / 1:00");
}

#[test]
fn an_empty_list_has_nothing_to_play() {
    let mut t = Term::start("play-nothing", &[music()]);
    t.see("Orchard");
    t.keys("G\r");
    t.see("4/4");
    t.keys("/zzz");
    t.until("no song", |text| !text.contains("Orchard"));
    t.keys("\r");
    t.see("Orchard");
    t.see("4/4");
}

#[test]
fn the_page_of_keys_shields_what_it_covers() {
    let mut t = Term::start("help", &[music()]);
    t.see("Orchard");
    t.keys("a?");
    t.see("add last");
    t.keys("\raaC?");
    t.until("the records again", |text| !text.contains("add last"));
    let text = t.see("  Next");
    assert!(text.split_once("  Next").unwrap().1.contains("Harbour"), "{text}");
    // A line to type on is worth more than the page.
    t.keys("?");
    t.see("add last");
    t.keys(":dance\r");
    t.see("dance: no such command");
}

#[test]
fn standing_in_a_folder_opens_it_however_deep_its_songs_are() {
    let home = home("standing");
    let album = home.join("Collection/Mina/Tides");
    fs::create_dir_all(&album).unwrap();
    fs::copy(music().join("1.mp3"), album.join("1.mp3")).unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.see("1     Harbour");
    t.keys("h");
    t.see("  standing-");
}

#[test]
fn songs_show_even_when_they_cannot_be_remembered() {
    use std::os::unix::ffi::OsStrExt;

    let home = home("no-cache");
    let folder = home.join("odd");
    fs::create_dir_all(&folder).unwrap();
    let name = std::ffi::OsStr::from_bytes(b"not \xff text.mp3");
    fs::copy(music().join("1.mp3"), folder.join(name)).unwrap();
    let text = format!("folders = [{folder:?}]\n[audio]\noutput = \"null\"\n");
    fs::write(home.join("config/mutty/config.toml"), text).unwrap();
    // A file where the folder for the cache would go.
    fs::write(home.join("cache"), "").unwrap();
    let t = Term::run(home, Command::new(BIN));
    t.see("Harbour");
    t.see("could not be saved");
}

#[test]
fn the_index_opens_beside_the_records_and_can_be_put_away() {
    let mut t = Term::start("index", &[music()]);
    t.see("Orchard");
    let (alone, _) = t.find("1     Harbour");
    // It is a drawer in a window of this size: there while the cursor is in it.
    t.keys("h");
    let text = t.see("Places");
    let place = text.lines().find(|l| l.contains("  music ")).expect(&text);
    assert!(place.contains("   4 ") && text.contains("1 / 2"), "{text}");
    assert!(t.find("1     Harbour").0 > alone);
    t.keys("j");
    t.see("2 / 2");
    t.keys("l");
    t.until("the records alone", |text| !text.contains("Places"));
    // Only what the screen has can be switched, and only that is offered.
    t.keys(":toggle ind\t\rh");
    t.see("Orchard");
    assert!(!t.text().contains("Places"), "{}", t.text());
    t.keys("bh");
    t.see("Places");
    t.keys(":toggle tabs\r");
    t.see("There is no tabs on this screen");
    settings(&t.home, "hide = [\"index\"]");
    t.until("no index", |text| !text.contains("Places"));
}

#[test]
fn a_song_that_waits_already_shows_itself() {
    let mut t = Term::start("waits", &[music()]);
    t.see("0:00 / 0:01");
    t.keys("G");
    t.see("0:00 / 1:00");
    // Its wave comes once the cursor rests, and is more than a line then.
    t.until("a wave", |text| {
        text.lines().any(|line| line.contains("0:00  ") && line.contains('█'))
    });
}

/// Every pane there is, in a row of its own, and with several screens.
const ALL: &str = "views = [\"player\", \"all\", \"half\", \"small\"]
[view.all]
draw = \"\"\"
tabs
title
wave
cover
index
records
queue
line\"\"\"";

#[test]
fn no_window_is_too_small() {
    let mut t = Term::start("sizes", &[music()]);
    settings(&t.home, ALL);
    t.see("Orchard");
    t.keys("G\r");
    t.see("/ 1:00");
    for view in ["1", "2", "3", "4", "/", "?"] {
        t.keys(view);
        for (columns, rows) in [
            (200, 60),
            (110, 40),
            (109, 39),
            (80, 24),
            (30, 8),
            (9, 3),
            (1, 1),
            (300, 2),
            (2, 100),
        ] {
            t.resize(columns, rows);
            std::thread::sleep(Duration::from_millis(40));
        }
        t.keys("\x1b");
    }
    t.resize(120, 45);
    t.keys("1");
    t.see("Orchard");
    t.keys("q");
    assert!(t.ended().success());
}

#[test]
fn signals_give_the_terminal_back() {
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        let mut t = Term::start(&format!("signal-{signal}"), &[music()]);
        t.see("Orchard");
        t.signal(signal);
        t.ended();
        t.restored();
    }
}

#[test]
fn ctrl_z_goes_to_the_shell_and_fg_comes_back() {
    let mut shell = Command::new("bash");
    shell
        .args([
            "--norc",
            "-mc",
            "\"$0\" \"$1\"; echo stopped; read -r; fg >/dev/null; echo left",
            BIN,
        ])
        .arg(music());
    let mut t = Term::run(home("suspend"), shell);
    t.see("Orchard");
    t.keys("G\r");
    t.see("/ 1:00");
    t.keys("\x1a");
    t.see("stopped");
    t.restored();
    t.keys("\n");
    t.see("Orchard");
    t.keys("q");
    t.see("left");
    t.ended();
    t.restored();
}

#[test]
fn mistakes_on_the_command_line_never_touch_the_terminal() {
    for (argument, wanted) in [
        ("--theme=blue", "Error: theme \"blue\" does not exist"),
        ("no-such-file", "no-such-file"),
    ] {
        let mut t = Term::start("mistake", &[Path::new(argument)]);
        assert!(!t.ended().success());
        t.see(wanted);
        t.restored();
    }
}
