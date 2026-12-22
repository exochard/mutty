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

fn settings(home: &Path, more: &str) {
    let folder = home.join("empty");
    let text = format!("folders = [{folder:?}]\ntheme = \"terminal\"\n{more}\n[audio]\noutput = \"null\"\n");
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
        self.screen.lock().unwrap().screen_mut().set_size(rows, columns);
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
    // Everything in it, sorted by artist. What a title brings along is text and
    // never an order to the terminal.
    assert!(
        text.contains("Songs 4") && text.contains("Artists 2") && text.contains("Albums 2"),
        "{text}"
    );
    assert!(text.contains("Long[31m Way"), "{text}");
    t.keys("G\r");
    t.see("/ 1:00");
    t.see("0:01 / 1:00");
    t.keys(" ");
    std::thread::sleep(Duration::from_millis(300));
    let paused = t.text();
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(paused, t.text(), "a paused screen stands still");
    t.keys("q");
    assert!(t.ended().success());
    t.restored();
}

#[test]
fn songs_of_every_kind_follow_each_other() {
    let mut t = Term::start("follow", &[music()]);
    settings(&t.home, "[pane.title]\ntext = \"{format}\"");
    t.see("Songs 4");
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
    let text = format!("folders = [{:?}]\n[audio]\noutput = \"nonsense\"\n", music());
    fs::write(home.join("config/mutty/config.toml"), text).unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.see("Songs 4");
    t.keys("g\r2");
    t.see("audio.output: \"nonsense\" does not work");
    let text = t.see("0:00 / 0:01");
    assert!(text.contains("Harbour  Mina"), "{text}");
    // Mended, it plays from the same song.
    settings(&t.home, "");
    t.see("Settings loaded");
    t.keys(" ");
    t.see("Queue 1 of 4");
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
    t.see("Songs 4");
    t.keys("/ott");
    let text = t.see("Songs 2");
    assert!(!text.contains("Harbour"), "{text}");
    t.keys("o orch");
    t.see("Songs 1");
    t.keys("zzz");
    t.see("Nothing matches otto orchzzz");
    t.keys("\x1b");
    t.see("Songs 4");
}

#[test]
fn the_mouse_chooses_plays_and_seeks() {
    let mut t = Term::start("mouse", &[music()]);
    t.see("Songs 4");
    let row = t.find("Long[31m Way");
    t.click(row);
    t.click(row);
    t.see("/ 1:00");
    // The wave runs along the bottom.
    t.click((60, 41));
    t.until("half a minute", |text| {
        text.contains("0:30 /") || text.contains("0:31 /")
    });
    let tab = t.find("Playing");
    t.click(tab);
    t.see("Queue 4 of 4");
}

#[test]
fn new_settings_show_at_once_and_mistakes_do_no_harm() {
    let mut t = Term::start("settings", &[music()]);
    t.see("Songs 4");
    settings(&t.home, "[pane.songs]\ntitle = \"Tracks\"");
    t.see("Tracks 4");
    settings(&t.home, "frame = \"wobbly\"");
    t.see("config.toml: ");
    t.see("Tracks 4");
    settings(&t.home, "[keys]\nz = \"view playing\"");
    t.see("Songs 4");
    t.keys("z");
    t.see("Queue ─");
    t.keys(":theme nor\t\r");
    t.keys(":dance\r");
    t.see("dance: no such command");
    let volume = |level: u32| {
        let text = format!("[pane.title]\ntext = \"at {{volume}}\"\n[audio]\noutput = \"null\"\nvolume = {level}\n");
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
    t.see("Songs 4");
}

#[test]
fn the_queue_can_be_built_and_changed() {
    let mut t = Term::start("queue", &[music()]);
    t.see("Songs 4");
    t.keys("aaa2");
    t.see("Queue 3");
    t.keys("jd");
    let text = t.see("Queue 2");
    assert!(text.contains("Harbour") && !text.contains("Lantern"), "{text}");
    t.keys("gJ");
    t.until("the first song below the second", |s| {
        s.find("Orchard") < s.find("Harbour")
    });
    t.keys("C");
    t.see("Empty");
}

#[test]
fn a_queue_plays_from_its_start() {
    let mut t = Term::start("queue-start", &[music()]);
    t.see("Songs 4");
    // The cursor moves on with every song that is added.
    t.keys("Gaakka2");
    t.see("Queue 3");
    t.keys(" ");
    t.see("Queue 1 of 3");
    t.see("/ 1:00");
}

#[test]
fn removing_the_song_that_plays_keeps_a_pause() {
    let mut t = Term::start("queue-pause", &[music()]);
    t.see("Songs 4");
    t.keys("G\r");
    t.see("/ 1:00");
    t.keys(" r2");
    t.see("Queue 4 of 4");
    t.see("paused");
    // It was the last one, and on repeat the first comes next.
    t.keys("d");
    t.see("Queue 1 of 3");
    t.see("0:00 / 0:01");
    std::thread::sleep(Duration::from_millis(1300));
    assert!(
        t.text().contains("Queue 1 of 3") && t.text().contains("paused"),
        "{}",
        t.text()
    );
}

#[test]
fn an_empty_list_has_nothing_to_play() {
    let mut t = Term::start("play-nothing", &[music()]);
    t.see("Songs 4");
    t.keys("G\r");
    t.see("/ 1:00");
    t.keys("/zzz\r\r");
    t.see("Nothing matches zzz");
    t.keys("2");
    t.see("Queue 4 of 4");
}

#[test]
fn the_page_of_keys_shields_what_it_covers() {
    let mut t = Term::start("help", &[music()]);
    t.see("Songs 4");
    t.keys("a?");
    t.see("add to the end of the queue");
    t.keys("\raaC?2");
    t.see("Queue 1 ");
    // A line to type on is worth more than the page.
    t.keys("?");
    t.see("add to the end of the queue");
    t.keys(":dance\r");
    t.see("dance: no such command");
}

#[test]
fn standing_in_a_folder_opens_it_however_deep_its_songs_are() {
    let home = home("standing");
    let album = home.join("Collection/Mina/Tides");
    fs::create_dir_all(&album).unwrap();
    fs::copy(music().join("1.mp3"), album.join("1.mp3")).unwrap();
    let t = Term::run(home, Command::new(BIN));
    let text = t.see("Harbour");
    assert!(text.contains("standing-"), "{text}");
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
fn no_window_is_too_small() {
    let mut t = Term::start("sizes", &[music()]);
    t.see("Songs 4");
    t.keys("G\r");
    t.see("/ 1:00");
    for view in ["1", "2", "?"] {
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
    t.see("Songs 4");
    t.keys("q");
    assert!(t.ended().success());
}

#[test]
fn signals_give_the_terminal_back() {
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        let mut t = Term::start(&format!("signal-{signal}"), &[music()]);
        t.see("Songs 4");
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
    t.see("Songs 4");
    t.keys("G\r");
    t.see("/ 1:00");
    t.keys("\x1a");
    t.see("stopped");
    t.restored();
    t.keys("\n");
    t.see("Songs 4");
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
