//! The player in a fake terminal: keys and clicks go in, the screen is read
//! back. Songs are made by ffmpeg, and sound goes to mpv's null output, which
//! takes as long as the real thing. The ignored wired tests use desktop audio.

#[path = "../src/folder.rs"]
mod folder;
#[path = "pty/wired.rs"]
mod wired;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use folder::Folder;
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

const BIN: &str = env!("CARGO_BIN_EXE_mutty");
const LIMIT: Duration = Duration::from_secs(60);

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

/// The same songs in a folder of their own, for a test that changes them.
fn copies(home: &Path, folder: &str) -> PathBuf {
    let folder = home.join(folder);
    fs::create_dir_all(&folder).unwrap();
    for (name, ..) in SONGS {
        fs::copy(music().join(name), folder.join(name)).unwrap();
    }
    folder
}

/// The same songs with a cover beside them.
fn with_cover(home: &Path) -> PathBuf {
    let folder = copies(home, "covers");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=64x64"])
        .args(["-frames:v", "1"])
        .arg(folder.join("cover.png"))
        .status()
        .expect("ffmpeg makes the cover for these tests");
    assert!(made.success());
    folder
}

/// A home of its own for each test, with settings that keep it silent.
fn home(test: &str) -> Arc<Folder> {
    let dir = Arc::new(Folder::new(test));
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

fn bus(home: &Path) -> String {
    fs::read_to_string(home.join("bus-address")).unwrap_or_else(|_| format!("unix:path={}", home.join("bus").display()))
}

struct Term {
    keyboard: File,
    line: OwnedFd,
    before: libc::termios,
    screen: Arc<Mutex<vt100::Parser>>,
    child: Child,
    /// It goes with the last player that has it.
    home: Arc<Folder>,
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
    fn run(home: Arc<Folder>, mut command: Command) -> Term {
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
        // A player that has the other end of its own terminal is never told that the
        // terminal is gone, and plays on when a test is killed.
        for end in [keyboard.as_fd(), line.as_fd()] {
            rustix::io::fcntl_setfd(end, rustix::io::FdFlags::CLOEXEC).unwrap();
        }
        let before = flags(&line);
        let stdio = || Stdio::from(line.try_clone().unwrap());
        command.stdin(stdio()).stdout(stdio()).stderr(stdio());
        // Nobody listens there, unless a test starts a bus or fake ADB of its own.
        let has_bus = command.get_envs().any(|(name, _)| name == "DBUS_SESSION_BUS_ADDRESS");
        if !has_bus {
            command.env("DBUS_SESSION_BUS_ADDRESS", bus(&home));
        }
        let has_adb = command.get_envs().any(|(name, _)| name == "ANDROID_ADB_SERVER_PORT");
        if !has_adb {
            command.env("ANDROID_ADB_SERVER_PORT", "0");
        }
        command
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("XDG_STATE_HOME", home.join("state"))
            // The trash is in it.
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_RUNTIME_DIR", home.join("run"));
        command.env("TERM", "xterm-256color").current_dir(&**home);
        // SAFETY: both calls are allowed between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let screen = Arc::new(Mutex::new(vt100::Parser::new(45, 120, 0)));
        let mut reads = keyboard.try_clone().unwrap();
        let shown = screen.clone();
        // From here on the player ends with the test.
        let term = Term {
            keyboard,
            line,
            before,
            screen,
            child: command.spawn().unwrap(),
            home,
        };
        std::thread::spawn(move || {
            let mut bytes = [0u8; 1 << 16];
            let mut held = Vec::new();
            while let Ok(count @ 1..) = reads.read(&mut bytes) {
                // A drawing shows once all of it is there.
                held.extend(&bytes[..count]);
                let last = |mark: &[u8]| held.windows(mark.len()).rposition(|w| w == mark);
                let (begun, ended) = (last(b"\x1b[?2026h"), last(b"\x1b[?2026l"));
                let whole = begun.filter(|begun| ended.is_none_or(|ended| ended < *begun));
                let whole = whole.unwrap_or(held.len());
                shown.lock().unwrap().process(&held[..whole]);
                held.drain(..whole);
            }
        });
        term
    }

    /// Quit, and start once more with what was kept.
    #[track_caller]
    fn again(self, args: &[&Path]) -> Term {
        self.again_after(args, || {})
    }

    /// With something done while no player runs.
    fn again_after(mut self, args: &[&Path], change: impl FnOnce()) -> Term {
        // One that has ended already no longer hears it.
        let _ = self.keyboard.write_all(b"q");
        self.ended();
        change();
        let mut command = Command::new(BIN);
        command.args(args);
        Term::run(self.home.clone(), command)
    }

    /// Wait until a folder has been read whole. Its first songs show before that,
    /// and what is known of it is written last.
    #[track_caller]
    fn has_read(&self, folder: &Path) {
        let mut name = folder.strip_prefix("/").unwrap().as_os_str().to_owned();
        name.push(".songs");
        let kept = self.home.join("cache/mutty").join(name);
        let start = Instant::now();
        while !kept.exists() {
            assert!(start.elapsed() < LIMIT, "waited for {}", kept.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// What the screen says. The lines around it say nothing.
    fn text(&self) -> String {
        let screen = self.screen.lock().unwrap().screen().contents();
        screen.replace(|c: char| "─│┌┐└┘├┤┬┴┼".contains(c), " ")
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

    /// For what the text does not tell, like which cells are lit.
    #[track_caller]
    fn until_screen(&self, what: &str, test: impl Fn(&vt100::Screen) -> bool) {
        self.until(what, |_| test(self.screen.lock().unwrap().screen()));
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

    fn scroll(&mut self, (x, y): (u16, u16), down: bool) {
        let code = if down { 65 } else { 64 };
        self.keys(&format!("\x1b[<{code};{0};{1}M", x + 1, y + 1));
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

/// Who still runs in the session of this leader.
fn session(leader: u32) -> Vec<OwnedFd> {
    let of = |process: fs::DirEntry| {
        let number: i32 = process.file_name().to_str()?.parse().ok()?;
        // Taken before the look at it: the number may pass to another process.
        let handle = pidfd_open(Pid::from_raw(number)?, PidfdFlags::empty()).ok()?;
        let stat = fs::read_to_string(process.path().join("stat")).ok()?;
        // Behind the name, which may hold anything: state, parent, group, session.
        let mut facts = stat.rsplit_once(") ")?.1.split(' ');
        let (state, session) = (facts.next()?, facts.nth(2)?);
        (state != "Z" && session == leader.to_string()).then_some(handle)
    };
    let all = fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter_map(of).collect()
}

impl Drop for Term {
    fn drop(&mut self) {
        // A player outlives its shell long enough to save its place, which
        // would make its home anew.
        loop {
            let members = session(self.child.id());
            if members.is_empty() {
                break;
            }
            for member in members {
                // It may have ended by itself.
                let _ = pidfd_send_signal(member, Signal::KILL);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // Waited for last, which keeps its number from passing to another.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_home_goes_with_its_test_however_that_ends() {
    for fails in [false, true] {
        let mut place = PathBuf::new();
        // No player has it yet: what fails here is what comes before one.
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let home = home("goes");
            place = home.to_path_buf();
            assert!(place.join("config/mutty/config.toml").exists());
            assert!(!fails, "a failure that is meant");
        }));
        assert_eq!(ended.is_err(), fails);
        assert!(place.is_absolute() && !place.exists());
    }
}

#[test]
fn a_folder_is_listed_played_and_left() {
    let mut t = Term::start("listed", &[music()]);
    let text = t.see("Orchard");
    // Each record stands above its songs, all in the same columns. What a title
    // brings along is text and never an order to the terminal.
    let rows: Vec<&str> = text.lines().skip_while(|l| !l.contains("0:02")).collect();
    let says = |row: &str, words: &[&str]| assert!(words.iter().all(|w| row.contains(w)), "{words:?} in\n{text}");
    says(rows[0], &["Mina", "2 songs", "0:02"]);
    says(rows[3], &["length", "kbps"]);
    says(rows[4], &[" 1    0:01       Harbour"]);
    let rest: Vec<&&str> = rows.iter().skip_while(|l| !l.contains("  Fields")).collect();
    says(rest[1], &["Otto", "2 songs", "1:01"]);
    says(rest[6], &[" 2    1:00       Long[31m Way"]);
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
        let wanted = format!("{codec} 4").to_lowercase();
        t.until(&wanted, |text| text.to_lowercase().contains(&wanted));
    }
}

#[test]
fn blind_comparison_writes_aligned_level_matched_audio_and_preserves_prior_trials() {
    let dir = home("blind");
    let trial = dir.join("trial");
    let run = |range: &str| {
        Command::new(BIN)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .args(["--compare", range])
            .arg(music().join("2.flac"))
            .arg(&trial)
            .output()
            .unwrap()
    };
    assert!(!run("2..1").status.success());
    assert!(!run("NaN..1").status.success());
    assert!(!run("3..4").status.success());
    assert!(!trial.exists());
    let done = run("0..1");
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    let levels = ["A.wav", "B.wav"].map(|file| {
        let bytes = fs::read(trial.join(file)).unwrap();
        assert_eq!(&bytes[36..40], b"fact");
        assert_eq!(u32::from_le_bytes(bytes[44..48].try_into().unwrap()), 48000);
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(trial.join(file))
            .args(["-f", "f32le", "-"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 48000 * 8);
        let meter = Command::new("ffmpeg")
            .args(["-hide_banner", "-nostats", "-i"])
            .arg(trial.join(file))
            .args(["-af", "ebur128", "-f", "null", "-"])
            .output()
            .unwrap();
        assert!(meter.status.success());
        String::from_utf8_lossy(&meter.stderr)
            .lines()
            .rev()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("I:")?
                    .trim()
                    .strip_suffix(" LUFS")?
                    .parse::<f64>()
                    .ok()
            })
            .unwrap()
    });
    assert!(
        levels[0].is_finite() && (levels[0] - levels[1]).abs() <= 0.101,
        "{levels:?}"
    );
    let key = fs::read_to_string(trial.join("key.txt")).unwrap();
    assert!(key.contains("raw") && key.contains("tuned"));
    assert!(!run("0..1").status.success());
    assert_eq!(fs::read_to_string(trial.join("key.txt")).unwrap(), key);
}

#[test]
fn whoever_reads_the_settings_may_stop_early() {
    let home = home("read-early");
    for option in ["--settings", "--themes", "--help", "--check"] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut command = Command::new(BIN);
        command.arg(option).env("XDG_CONFIG_HOME", home.join("config"));
        let told = command.stdout(writer).output().unwrap();
        assert!(
            told.status.success(),
            "{option}: {}",
            String::from_utf8_lossy(&told.stderr)
        );
        assert!(told.stderr.is_empty());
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
fn a_song_is_tuned_and_compared_with_itself() {
    let home = home("tuned");
    settings(&home, "");
    let kept = home.join("cache/mutty/tuning");
    let mut command = Command::new(BIN);
    command.arg(music().join("4.opus"));
    let mut t = Term::run(home, command);
    t.see("/ 1:00");
    t.keys("c");
    t.see("Nothing to compare");
    t.keys("S");
    t.see("tuned");
    let start = Instant::now();
    while !kept.exists() {
        assert!(start.elapsed() < LIMIT, "the song was never heard");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.keys("c");
    t.see("Raw, equally loud");
    // The filter made for another place in the song knows it too.
    t.keys("0");
    t.see("0:00 / 1:00");
    t.keys("c");
    t.see("Tuned");
    t.keys("S");
    t.see("The song as it is");
    t.see("0:01 / 1:00");
}

#[test]
fn a_blind_test_changes_nothing_without_steady_picks_and_gives_the_song_back() {
    let home = home("by-ear");
    settings(&home, "");
    let songs: Vec<PathBuf> = ["a", "b", "c", "d", "e", "f", "g", "h"]
        .map(|name| home.join(name).with_extension("opus"))
        .into();
    for song in &songs {
        fs::copy(music().join("4.opus"), song).unwrap();
    }
    let mut command = Command::new(BIN);
    command.args(&songs);
    let mut t = Term::run(home, command);
    t.see("0:01 / 1:00");
    t.keys(":blind\r");
    t.see("1 of 32");
    t.see("No difference");
    let shown = t.text().to_lowercase();
    for name in ["raw", "tuned", "strength", "bass", "treble"] {
        assert!(!shown.contains(name), "{name} gives it away:\n{shown}");
    }
    std::thread::sleep(Duration::from_millis(600));
    // One key that is held down is one answer.
    t.keys("\r\r\r");
    t.see("2 of 32");
    std::thread::sleep(Duration::from_millis(300));
    assert!(t.text().contains("2 of 32"));
    t.keys("l ");
    t.see("3 of 32");
    t.keys("\x1b");
    t.see("Nothing changes");
    t.see("2 of 32 answered");
    assert!(!t.text().contains("Use it"));
    t.keys("\x1b");
    // It goes on from where it was.
    t.see("0:02 / 1:00");
}

#[test]
fn a_blind_test_says_when_too_few_songs_can_be_heard() {
    let home = home("too-few");
    settings(&home, "");
    let mut command = Command::new(BIN);
    command.arg(music().join("4.opus"));
    for name in ["b", "c", "d", "e", "f", "g", "h"] {
        let broken = home.join(name).with_extension("mp3");
        fs::write(&broken, "this is no music").unwrap();
        command.arg(broken);
    }
    let mut t = Term::run(home, command);
    t.see("0:01 / 1:00");
    t.keys(":blind\r");
    for at in 1..=4 {
        t.see(&format!("{at} of 32"));
        std::thread::sleep(Duration::from_millis(300));
        t.keys(" ");
    }
    t.see("1 of 8 songs could be used");
}

#[test]
fn a_blind_test_has_the_audio_output_for_itself() {
    let home = home("blind-alone");
    settings(&home, "");
    let mut command = Command::new(BIN);
    for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        let song = home.join(name).with_extension("opus");
        fs::copy(music().join("4.opus"), &song).unwrap();
        command.arg(song);
    }
    let mut t = Term::run(home, command);
    t.see("0:02 / 1:00");
    let tasks = PathBuf::from(format!("/proc/{}/task", t.child.id()));
    // mpv has a thread of this name for every output that is open. One that ends
    // while they are counted is none.
    let outputs = || {
        let threads = fs::read_dir(&tasks).unwrap().flatten();
        let names = threads.filter_map(|thread| fs::read_to_string(thread.path().join("comm")).ok());
        names.filter(|name| matches!(name.trim(), "ao" | "mpv/ao")).count()
    };
    assert_eq!(outputs(), 1);
    t.keys(":blind\r");
    t.see("1 of 32");
    assert_eq!(outputs(), 1, "that of the song is still open");
    t.keys("\x1b");
    t.see("0:03 / 1:00");
    // Also when the song has only just been asked for.
    t.keys(":next\r:blind\r");
    t.see("1 of 32");
    assert_eq!(outputs(), 1);
    t.keys("\x1b");
    t.see("2/8");
    t.see("0:02 / 1:00");
    assert!(!t.text().contains("does not play"));
}

#[test]
fn a_blind_test_without_an_output_asks_nothing() {
    let home = home("blind-mute");
    settings(&home, "");
    let config = home.join("config/mutty/config.toml");
    let text = fs::read_to_string(&config).unwrap().replace("null", "nonsense");
    fs::write(config, text).unwrap();
    let mut command = Command::new(BIN);
    for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        let song = home.join(name).with_extension("opus");
        fs::copy(music().join("4.opus"), &song).unwrap();
        command.arg(song);
    }
    let mut t = Term::run(home, command);
    t.see("does not work");
    t.keys(":blind\r");
    t.see("Listening to your songs");
    let shown = t.until("the end of it", |text| {
        text.contains("does not work") || text.contains("of 32")
    });
    assert!(!shown.contains("of 32"), "{shown}");
}

#[test]
fn a_blind_test_is_done_with_a_finger() {
    let home = home("by-finger");
    settings(&home, "touch = \"on\"\n[tuning]\non = true");
    let songs: Vec<PathBuf> = ["a", "b", "c", "d", "e", "f", "g", "h"]
        .map(|name| home.join(name).with_extension("opus"))
        .into();
    for song in &songs {
        fs::copy(music().join("4.opus"), song).unwrap();
    }
    let mut command = Command::new(BIN);
    command.args(&songs);
    let mut t = Term::run(home, command);
    t.resize(48, 48);
    t.see("···");
    if !t.text().contains("‹ Back") {
        t.keys("f");
    }
    // The page of the song also draws what the tuning does to it. A table of words
    // like "detail: clearer" is no part of it.
    t.see("Hz");
    let shown = t.text();
    for word in ["loudness", "sharper", "clearer", "wider"] {
        assert!(!shown.contains(word), "{word}:\n{shown}");
    }
    let more = t.find("···");
    t.click(more);
    t.see("Blind test");
    let entry = t.find("Blind test");
    t.click(entry);
    t.see("1 of 32");
    std::thread::sleep(Duration::from_millis(300));
    // A button is as high as a finger: the row above its name is part of it.
    let above = |(x, y): (u16, u16)| (x, y - 1);
    // On its side with the keys open there is no room for them, but for answers.
    // Every size waits for what the one before did not show.
    let is_row = |text: &str| text.contains("No difference space   End esc");
    t.resize(100, 12);
    t.until("a row of answers", is_row);
    t.resize(26, 48);
    t.until("one below the other", |text| text.contains("End esc") && !is_row(text));
    t.resize(8, 24);
    t.until("hardly anything", |text| !text.contains("No difference"));
    t.resize(26, 11);
    t.until("the words and all answers", |text| {
        [" A ", " B ", "1 of 32", "This one", "No difference", "End esc"]
            .iter()
            .all(|word| text.contains(word))
    });
    t.resize(100, 12);
    t.until("a row of answers", is_row);
    for (wide, high) in [(100, 11), (100, 12)] {
        t.resize(wide, high);
        // Both sizes show the same words. Only the row tells which one is drawn.
        t.until("both versions and a row of answers", |text| {
            text.lines().nth(usize::from(high) - 2).is_some_and(is_row) && text.contains(" A ") && text.contains(" B ")
        });
    }
    let low = t.find("This one");
    t.click(low);
    t.see("2 of 32");
    std::thread::sleep(Duration::from_millis(600));
    t.resize(48, 48);
    t.until("the buttons", |text| {
        !text.contains("enter") && text.contains("This one")
    });
    let pick = above(t.find("This one"));
    t.click(pick);
    t.see("3 of 32");
    let end = above(t.find("End"));
    t.click(end);
    t.see("Nothing changes");
    std::thread::sleep(Duration::from_millis(300));
    t.resize(8, 24);
    t.until("hardly anything", |text| !text.contains("Nothing changes"));
    // However small the window is, all of the picks can be reached.
    let versions = [
        ("sound", ["raw", "tuned"]),
        ("strength", ["60%", "140%"]),
        ("bass", ["-2 dB", "+2 dB"]),
        ("treble", ["-2 dB", "+2 dB"]),
    ];
    let named: Vec<&str> = versions
        .iter()
        .flat_map(|(label, [less, more])| [*label, less, "#", more, "#", "same", "#"])
        .flat_map(str::split_whitespace)
        .collect();
    let is_number = |word: &str| word.parse::<u32>().is_ok() && !word.starts_with('+');
    // The rows of the table: they hold nothing but its words and numbers.
    let rows = |text: &str| -> Vec<String> {
        let rows = text.lines().map(|row| row.replace(['│', '↑', '↓'], " "));
        rows.map(|row| row.replace("Close esc", " ").trim().to_string())
            .filter(|row| !row.is_empty())
            .filter(|row| {
                row.split_whitespace()
                    .all(|word| named.contains(&word) || is_number(word))
            })
            .collect()
    };
    let sizes = [
        (37, 48),
        (30, 48),
        (30, 20),
        (22, 24),
        (16, 24),
        (12, 24),
        (10, 24),
        (60, 10),
        (30, 10),
        (60, 6),
        (30, 5),
        (12, 6),
        (60, 3),
    ];
    for size in sizes {
        t.resize(5, 24);
        t.until("hardly anything", |text| !text.contains("Close"));
        t.resize(size.0, size.1);
        if size.1 > 3 {
            t.until("the way out", |text| text.contains("Close"));
        }
        t.keys(&"k".repeat(40));
        let mut text = t.until("the first", |text| {
            rows(text).first().is_some_and(|row| row.starts_with("sound")) && !text.contains('↑')
        });
        let mut seen = rows(&text);
        while text.contains('↓') {
            let shown = rows(&text);
            t.keys("j");
            text = t.until("the next row", |text| rows(text) != shown);
            // One further, and nothing is passed over.
            let now = rows(&text);
            assert_eq!(now[..now.len() - 1], shown[1..], "{size:?}\n{text}");
            seen.extend(now.last().cloned());
        }
        let words: Vec<&str> = seen.iter().flat_map(|row| row.split_whitespace()).collect();
        let told: Vec<&str> = words
            .iter()
            .map(|word| if is_number(word) { "#" } else { word })
            .collect();
        assert_eq!(told, named, "{size:?}\n{}", t.text());
        let picks = words.iter().filter(|word| is_number(word));
        let picks: u32 = picks.map(|word| word.parse::<u32>().unwrap()).sum();
        assert_eq!(picks, 2, "{size:?}: {words:?}");
    }
    t.resize(5, 24);
    t.until("hardly anything", |text| !text.contains("Close"));
    t.resize(48, 15);
    t.see("Close esc");
    t.resize(48, 48);
    t.until("the button", |text| !text.contains("esc") && text.contains("Close"));
    let close = above(t.find("Close"));
    t.click(close);
    t.until("the blind test closed", |text| !text.contains("Nothing changes"));
}

#[test]
fn a_blind_test_takes_over_what_is_picked_by_ear() {
    let songs = [
        "1.flac", "2.flac", "3.flac", "4.flac", "5.flac", "6.flac", "7.flac", "8.flac",
    ];
    let (mut t, sound) = tones("ear-picks", &songs, 20, "[tuning]\non = false", "", 0);
    t.keys(":blind\r");
    // How much bass the version has that sounds now.
    let bass = || {
        let heard = || sound.0.lock().unwrap().len();
        // The output `pcm` holds up to 1.4 s of the version before, and holds more of
        // it the less time the player gets.
        let after = heard() + 3 * Sound::RATE;
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < LIMIT, "nothing is heard");
            std::thread::sleep(Duration::from_millis(2));
            if heard() < after {
                continue;
            }
            let last = sound
                .0
                .lock()
                .unwrap()
                .last_chunk::<{ Sound::STRETCH }>()
                .copied()
                .unwrap();
            let edges = last.chunks(Sound::RATE / 50);
            // Between two rounds of the passage there is silence.
            let is_whole = edges
                .map(|part| part.iter().fold(0f32, |most, v| most.max(v.abs())))
                .all(|peak| peak > 0.02);
            // Of the same stretch: a later one may have a silence in it.
            if is_whole {
                return Sound::difference_in(&last);
            }
        }
    };
    for at in 1..=32 {
        t.see(&format!("{at} of 32"));
        std::thread::sleep(Duration::from_millis(250));
        let a = bass();
        // In the block of A, which is lit while A is heard.
        let (x, y) = t.find("This one");
        t.keys("l");
        // What sounds follows the screen by what the buffers hold. It would follow
        // the key by that and by however long the player takes to get to it.
        t.until_screen("B is heard", |screen| !screen.cell(y - 4, x).unwrap().inverse());
        let b = bass();
        t.keys(match b - a {
            more if more > 0.5 => "\r",
            more if more < -0.5 => "h\r",
            _ => " ",
        });
    }
    let shown = t.see("32 of 32 answered").to_lowercase();
    assert!(shown.contains("bass +2 db"), "{shown}");
    std::thread::sleep(Duration::from_millis(300));
    t.keys("\r");
    t.until("the end of it", |text| !text.contains("answered"));
    t.keys(":bass");
    t.see("bass 2");
}

#[test]
fn strength_and_tone_set_by_hand_hold_after_a_restart() {
    let home = home("knobs");
    settings(&home, "[tuning]\non = true");
    let mut command = Command::new(BIN);
    command.arg(music());
    let mut t = Term::run(home, command);
    t.see("Tides");
    t.keys(":bass -2\r");
    t.see("Bass: -2 dB");
    t.keys(":strength 140\r");
    t.see("Strength: 140%");
    t.keys(":room 40\r");
    t.see("Room: 40%");
    let mut t = t.again(&[music()]);
    t.see("Tides");
    t.keys(":room");
    t.see("room 40");
    t.keys("\x03");
    t.keys(":bass");
    t.see("bass -2");
    // Until the settings file asks for something else.
    t.keys("\x03");
    settings(&t.home, "[tuning]\non = true\nbass = 3");
    t.see("Settings loaded");
    t.keys(":bass");
    t.see("bass 3");
}

#[test]
fn a_song_is_heard_before_it_is_chosen() {
    let home = home("before");
    settings(&home, "[tuning]\non = true");
    let kept = home.join("cache/mutty/tuning");
    let mut command = Command::new(BIN);
    command.arg(music());
    let _t = Term::run(home, command);
    let start = Instant::now();
    let folder = music().as_os_str().as_encoded_bytes();
    // A song that cannot be heard is not among those that are kept.
    let is_heard = || fs::read(&kept).is_ok_and(|kept| kept.windows(folder.len()).any(|part| part == folder));
    while !is_heard() {
        assert!(start.elapsed() < LIMIT, "it waits to be chosen");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What mutty plays: mpv writes it into a pipe, which is read twenty times as
/// fast as it would be heard: until it has been, mpv answers to nothing.
struct Sound(Arc<Mutex<Vec<f32>>>);

impl Sound {
    /// Samples in a second, and in the stretch that is looked at.
    const RATE: usize = 48_000;
    const STRETCH: usize = Sound::RATE / 5;
    /// The song is two tones, which the tuning gives different gains.
    const TONES: [f64; 2] = [75.0, 1000.0];

    fn of(home: &Path) -> Sound {
        // The name mpv gives to what its output `pcm` writes.
        let pipe = home.join("audiodump.wav");
        let name = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: the name outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let kept = heard.clone();
        std::thread::spawn(move || {
            // mpv opens it anew for each kind of samples.
            while let Ok(pipe) = File::open(&pipe) {
                let mut pipe = std::io::BufReader::new(pipe);
                let mut integer = false;
                let mut frame = [0; 8];
                let mut samples = Vec::with_capacity(Sound::RATE / 50);
                while pipe.read_exact(&mut frame).is_ok() {
                    // A second writer may open the FIFO before the reader
                    // sees EOF. Its WAVE header is not a stereo sample.
                    if &frame[..4] == b"RIFF" {
                        let mut header = [0; 60];
                        if pipe.read_exact(&mut header).is_err() {
                            break;
                        }
                        assert_eq!(&header[..4], b"WAVE");
                        if header[26] != 32 {
                            let _ = std::io::copy(&mut pipe, &mut std::io::sink());
                            break;
                        }
                        integer = header[36] == 1;
                        continue;
                    }
                    let bytes = frame[..4].try_into().unwrap();
                    samples.push(if integer {
                        i32::from_le_bytes(bytes) as f32 / 2147483648.
                    } else {
                        f32::from_le_bytes(bytes)
                    });
                    if samples.len() == Sound::RATE / 50 {
                        kept.lock().unwrap().append(&mut samples);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                kept.lock().unwrap().append(&mut samples);
            }
        });
        Sound(heard)
    }

    /// Decibels that the first tone has over the second in what was heard last.
    fn difference(&self) -> Option<f64> {
        self.0.lock().unwrap().last_chunk().map(Sound::difference_in)
    }

    fn difference_in(last: &[f32; Sound::STRETCH]) -> f64 {
        let [low, high] = Sound::TONES.map(|tone| {
            let turn = std::f64::consts::TAU * tone / Sound::RATE as f64;
            let waves = last.iter().enumerate();
            let (sin, cos) = waves.fold((0.0, 0.0), |(sin, cos), (i, v)| {
                let (s, c) = (turn * i as f64).sin_cos();
                (sin + s * f64::from(*v), cos + c * f64::from(*v))
            });
            sin.hypot(cos)
        });
        20.0 * (low / high).log10()
    }

    #[track_caller]
    fn until(&self, what: &str, test: &impl Fn(f64) -> bool) {
        let start = Instant::now();
        while !self.difference().is_some_and(test) {
            assert!(start.elapsed() < LIMIT, "waited for {what}: {:?}", self.difference());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait for eight seconds of song. mpv is ahead of the pipe by more than one.
    #[track_caller]
    fn goes_on(&self) {
        let heard = || self.0.lock().unwrap().len();
        let (start, before) = (Instant::now(), heard());
        while heard() < before + 8 * Sound::RATE {
            assert!(start.elapsed() < LIMIT, "it stopped");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The largest bend from one sample to the next. A tear is a sharp one.
    fn sharpest(&self) -> f32 {
        let heard = self.0.lock().unwrap();
        let bends = heard.windows(3).map(|w| (w[0] - 2.0 * w[1] + w[2]).abs());
        bends.fold(0.0, f32::max)
    }
}

/// mutty playing songs of two tones over and over, tuned, and with much more bass
/// than they have. Each runs on into the next.
fn tuned(test: &str, songs: &[&str], secs: u32) -> (Term, Sound) {
    tones(test, songs, secs, "[tuning]\non = true\nbass = 9", "", 0)
}

fn tones(test: &str, songs: &[&str], secs: u32, tuning: &str, audio: &str, gain: i32) -> (Term, Sound) {
    let home = home(test);
    let mut command = Command::new(BIN);
    for (at, name) in songs.iter().enumerate() {
        let song = home.join(name);
        let [low, high] = Sound::TONES;
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(format!(
                "aevalsrc=0.1*sin(2*PI*{low}*t)+0.1*sin(2*PI*{high}*t):s={}:d={secs}:c=stereo",
                Sound::RATE
            ))
            .args(["-metadata", "album=Tones", "-metadata", &format!("track={}", at + 1)])
            // mpv 0.37 takes a gain only with a peak beside it.
            .args(["-metadata", &format!("REPLAYGAIN_TRACK_GAIN={gain} dB")])
            .args(["-metadata", "REPLAYGAIN_TRACK_PEAK=0.2"])
            .arg(&song)
            .status();
        assert!(made.unwrap().success());
        command.arg(song);
    }
    // In a room a steady tone gets louder or softer by its pitch, and here two of
    // them are weighed against each other.
    settings(&home, &tuning.replace("[tuning]", "[tuning]\nroom = 0"));
    let config = home.join("config/mutty/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(config, text.replace("\"null\"", &format!("\"pcm\"\n{audio}"))).unwrap();
    let sound = Sound::of(&home);
    let mut t = Term::run(home, command);
    t.see("0:0");
    if audio.is_empty() {
        t.keys("r");
    }
    (t, sound)
}

#[test]
fn live_replaygain_follows_the_tuning_switch() {
    let (mut t, sound) = tones(
        "live-rg",
        &["1.flac"],
        60,
        "[tuning]\non = false",
        "volume = 100\nreplaygain = \"track\"",
        -12,
    );
    // Its 60 s are over in three, and a song that has ended takes no gain.
    t.keys("r");
    let peak = || {
        sound
            .0
            .lock()
            .unwrap()
            .last_chunk::<{ Sound::STRETCH }>()
            .map(|s| s.iter().map(|v| v.abs()).fold(0., f32::max))
            .unwrap_or_default()
    };
    sound.until("tag gain", &|_| peak() > 0. && peak() < 0.06);
    let config = t.home.join("config/mutty/config.toml");
    let original = fs::read_to_string(&config).unwrap();
    let reload = |text: &str| {
        let next = t.home.join("next");
        fs::write(&next, text).unwrap();
        fs::rename(next, &config).unwrap();
    };
    reload(&original.replace("replaygain = \"track\"", "replaygain = \"no\""));
    sound.until("tag gain disabled by settings", &|_| peak() > 0.10);
    reload(&original);
    sound.until("tag gain restored by settings", &|_| peak() > 0. && peak() < 0.06);
    t.keys("S");
    t.see("Tuned");
    sound.until("live gain removed", &|_| peak() > 0.10);
    t.keys("S");
    sound.until("live gain restored", &|_| peak() < 0.06);
}

#[test]
fn the_gain_of_the_tags_waits_until_no_tuned_sound_is_left() {
    // Raw, and raised by its tags, the song goes up to 0.8. Tuned it is louder, and
    // what mpv has ready of it would go far beyond full scale with that gain.
    let (mut t, sound) = tones(
        "late-rg",
        &["1.flac"],
        60,
        "[tuning]\non = true",
        "volume = 100\nreplaygain = \"track\"",
        12,
    );
    let peak = |of: &[f32]| of.iter().fold(0f32, |most, v| most.max(v.abs()));
    let last = || {
        sound
            .0
            .lock()
            .unwrap()
            .last_chunk::<{ Sound::STRETCH }>()
            .map_or(0., |s| peak(s))
    };
    // It is read much faster than it would be heard, and must not end.
    t.keys("r");
    for _ in 0..3 {
        sound.until("tuned", &|_| (0.3..0.7).contains(&last()));
        sound.goes_on();
        t.keys("S");
        sound.until("the gain of its tags", &|_| last() > 0.72);
        t.keys("S");
    }
    let most = peak(&sound.0.lock().unwrap());
    assert!(most < 0.95, "{most}");
}

#[test]
fn live_tuning_reload_reaches_the_playing_song() {
    let (t, sound) = tuned("live-taste", &["1.flac"], 60);
    sound.until("bass", &|d| d > 5.);
    let path = t.home.join("config/mutty/config.toml");
    let text = fs::read_to_string(&path).unwrap().replace("bass = 9", "bass = -9");
    fs::write(t.home.join("next"), text).unwrap();
    fs::rename(t.home.join("next"), path).unwrap();
    t.see("Settings loaded");
    sound.until("new bass", &|d| d < -4.);
}

#[test]
fn a_room_reaches_the_playing_song() {
    let (mut t, sound) = tuned("live-room", &["1.flac"], 60);
    sound.until("bass", &|d| d > 5.);
    // The tuning is still coming in.
    let start = Instant::now();
    let mut dry = sound.difference().unwrap();
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let now = sound.difference().unwrap();
        if (now - dry).abs() < 0.01 {
            break;
        }
        assert!(start.elapsed() < LIMIT, "it never settles: {now}");
        dry = now;
    }
    t.keys(":room 200\r");
    t.see("Room: 200%");
    sound.until("the room", &|d| (d - dry).abs() > 1.);
    t.keys(":room 0\r");
    t.see("Room: 0%");
    sound.until("no room", &|d| (d - dry).abs() < 0.1);
}

#[test]
fn headphones_carry_over_to_the_next_song_and_survive_reload() {
    let (mut t, sound) = tones(
        "live-profile",
        &["1.flac", "2.flac"],
        30,
        "views = [\"meter\"]\n[view.meter]\nrows = \"1 1fr\"\ndraw = \"title-small\\ntuning\"\n[tuning]\non = true\nbass = 9",
        "",
        0,
    );
    sound.until("bass", &|d| d > 5.);
    fs::write(t.home.join("phones.txt"), "GraphicEQ: 20 0; 500 0; 1000 -12; 20000 -12").unwrap();
    t.keys(":headphones phones.txt\r");
    t.see("Headphones: phones.txt");
    // Bass that a profile takes is given back, so this one takes from the rest.
    sound.until("profile", &|d| d > 15.);
    let path = t.home.join("config/mutty/config.toml");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(t.home.join("next"), format!("{text}\n# reload")).unwrap();
    fs::rename(t.home.join("next"), path).unwrap();
    t.see("Settings loaded");
    assert!(t.see("2/2").contains("phones"));
    sound.goes_on();
    // It begins as it is, until it has been measured for these headphones.
    sound.until("profile in the next song", &|d| d > 15.);
}

#[test]
fn songs_that_run_on_do_so_while_they_are_tuned() {
    let (t, sound) = tuned("runs-on", &["1.flac", "2.flac"], 20);
    // The first time round they begin as they are, and go over once heard.
    for place in ["1/2", "2/2", "1/2", "2/2"] {
        t.see(place);
        sound.until(place, &|d| d > 5.0);
    }
    sound.goes_on();
    assert!(sound.sharpest() < 0.01, "a tear: {}", sound.sharpest());
}

#[test]
fn songs_with_encoder_silence_join_without_a_gap() {
    let home = home("join-trim");
    let album = home.join("medley");
    fs::create_dir_all(&album).unwrap();
    let first = album.join("1.mp3");
    let second = album.join("2.mp3");
    // Without a Xing header the decoder cannot tell how much padding to skip.
    for (file, expr, track) in [
        (
            &first,
            "aevalsrc=if(lt(t\\,20.0)\\,0.2*sin(2*PI*440*t)\\,0):s=48000:d=20.015:c=stereo",
            "1",
        ),
        (&second, "aevalsrc=0.2*sin(2*PI*440*t):s=48000:d=10:c=stereo", "2"),
    ] {
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", expr])
            .args(["-q:a", "4", "-write_xing", "0"])
            .args(["-metadata", "artist=Band", "-metadata", "album=Medley"])
            .args(["-metadata", &format!("track={track}")])
            .arg(file)
            .status();
        assert!(made.unwrap().success());
    }
    settings(&home, "");
    let config = home.join("config/mutty/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(config, text.replace("\"null\"", "\"pcm\"")).unwrap();
    let sound = Sound::of(&home);
    let mut command = Command::new(BIN);
    command.arg(&album);
    let mut t = Term::run(home.clone(), command);
    t.see("Medley");
    // Start track 1 and pause immediately while `edges` measures both tracks.
    t.keys("g\r ");
    t.see("paused");
    t.see("1/2");
    let edges_cache = home.join("cache/mutty/edges");
    let start = Instant::now();
    // Wait until both tracks are recorded in the edges cache, by their paths.
    let is_known = |name: &str| {
        let kept = fs::read(&edges_cache).unwrap_or_default();
        kept.windows(name.len()).any(|part| part == name.as_bytes())
    };
    while !(is_known("medley/1.mp3") && is_known("medley/2.mp3")) {
        assert!(start.elapsed() < LIMIT, "waited for edges cache");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Restart from 0 so the full trimmed join plays out cleanly.
    t.keys("0 ");
    t.see("2/2");
    let start = Instant::now();
    while sound.0.lock().unwrap().len() < 25 * Sound::RATE {
        assert!(start.elapsed() < LIMIT, "waited for sound past join");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(t);
    let samples = sound.0.lock().unwrap();
    // Every 15 ms window around the join at 20 s. The pause and the seek at the
    // start leave a gap of their own.
    let rate = Sound::RATE;
    let win = rate * 15 / 1000;
    let end = samples.len().min(rate * 25);
    let mut quietest = (f32::MAX, 0usize);
    let begin = rate * 5;
    for (idx, chunk) in samples[begin..end].chunks_exact(win).enumerate() {
        let rms = (chunk.iter().map(|v| v * v).sum::<f32>() / chunk.len() as f32).sqrt();
        if rms < quietest.0 {
            quietest = (rms, idx * win + begin);
        }
    }
    assert!(
        quietest.0 > 0.05,
        "audible gap across consecutive tracks: quietest 15ms RMS = {:.4} at {:.3}s (total {:.3}s)",
        quietest.0,
        quietest.1 as f64 / rate as f64,
        samples.len() as f64 / rate as f64
    );
}

#[test]
fn what_is_heard_follows_the_keys_without_a_tear() {
    let (mut t, sound) = tuned("sound", &["song.flac"], 60);
    let (tuned, raw) = (|d: f64| d > 5.0, |d: f64| d.abs() < 0.3);
    sound.until("tuned once it was heard", &tuned);
    t.keys("c");
    sound.until("raw", &raw);
    t.keys("c");
    sound.until("tuned again", &tuned);
    assert!(sound.sharpest() < 0.01, "a tear: {}", sound.sharpest());
    // mpv makes a new filter for another place in the song, with the recipe the
    // song began with.
    t.keys("c");
    sound.until("raw before the seek", &raw);
    let mut paused = |keys: &str| {
        t.keys(" ");
        t.see("paused");
        t.keys(keys);
        t.see("0:00 / 1:00");
        t.keys(" ");
    };
    // Repeating is over: the next time round would mend what is wrong.
    paused("rr0");
    sound.goes_on();
    assert!(raw(sound.difference().unwrap()));
    // What is sent to a filter that is paused never reaches it.
    paused("c0");
    sound.until("tuned after a pause", &tuned);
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
    t.has_read(music());
    t.see("Orchard");
    t.keys("g\r");
    t.see("audio.output: \"nonsense\" does not work");
    let text = t.see("1/4");
    assert!(text.contains("Harbour  "), "{text}");
    // Mended, it plays from the same song.
    settings(&t.home, "");
    t.see("Settings loaded");
    t.keys(" ");
    t.see("2/4");
    // The second at which one was is not lost either.
    t.keys("G\r");
    t.see("4/4  0:0");
    t.keys(":seek 30\r");
    t.see("4/4  0:3");
    let text = fs::read_to_string(t.home.join("config/mutty/config.toml")).unwrap();
    fs::write(
        t.home.join("config/mutty/config.toml"),
        text.replace("null", "nonsense"),
    )
    .unwrap();
    let mut t = t.again(&[music()]);
    t.see("paused  4/4  0:3");
    t.keys(" ");
    t.see("does not work");
    t.see("paused  4/4  0:3");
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
    t.keys(":history\r");
    t.see("No plays in this library yet");
    t.keys("r");
    t.see("repeat");
    t.keys("q");
    assert!(t.ended().success());
}

#[test]
fn a_search_narrows_as_it_is_typed() {
    let mut t = Term::start("search", &[music()]);
    let found = |t: &Term, typed: &str, count: &str| {
        let says = |line: &str| line.contains(&format!("/{typed}")) && line.trim_end().ends_with(count);
        t.until(&format!("{count} for {typed}"), |text| text.lines().any(says))
    };
    t.see("Orchard");
    t.keys("/ott");
    let text = found(&t, "ott", "1 artist · 2 songs");
    assert!(!text.contains("Lantern") && text.contains("Fields"), "{text}");
    t.keys("o orchzzz");
    found(&t, "otto orchzzz", "  0 songs");
    // Back to where it began.
    t.keys("\x1b");
    t.see("Lantern");
    t.keys("/orch");
    found(&t, "orch", "  1 song");
    // The first Enter goes to the song, the next one plays it.
    t.keys("\r");
    t.until("the records again", |text| !text.contains("/orch"));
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
    // The middle of the wave, which is below the title and as wide as that.
    let (end, _) = t.find("/ 1:00");
    let (start, y) = t.find("Otto · Fields");
    t.click(((start + end + 6) / 2, y + 1));
    t.until("half a minute", |text| {
        text.contains("0:30 /") || text.contains("0:31 /")
    });
    t.keys("\x1bh");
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
fn a_click_beside_what_was_found_ends_the_search() {
    let mut t = Term::start("search-mouse", &[music()]);
    t.see("Orchard");
    t.keys("G\rga");
    t.see("+1  ");
    t.keys("/orch");
    t.see("/orch");
    let queued = t.find("+1  Harbour ");
    t.click(queued);
    t.until("the records again", |text| !text.contains("/orch"));
    // The records are shorter than what was found. One click more, long after
    // the first, plays nothing.
    let queued = t.find("+1  Harbour ");
    std::thread::sleep(Duration::from_millis(450));
    t.click(queued);
    std::thread::sleep(Duration::from_millis(450));
    t.see("4/5");
    t.click(queued);
    t.click(queued);
    t.see("Harbour  Mina");
}

#[test]
fn a_search_keeps_the_cursor_until_it_ends() {
    let mut t = Term::start("search-cursor", &[music()]);
    t.see("Orchard");
    t.keys("G\rga");
    t.see("+1  ");
    t.keys("/orch");
    t.see("/orch");
    // The wheel turns the list below it, and a search has only one.
    let queued = t.find("+1  Harbour ");
    t.keys(&format!("\x1b[<65;{};{}M", queued.0 + 1, queued.1 + 1));
    t.keys("\ra");
    t.see("Orchard added, +2");
    // Another place is searched next, unless a menu is asked for there.
    t.resize(150, 60);
    t.see("Places");
    t.keys("/way");
    t.see("  1 song");
    let empty = t.find("empty ");
    t.click(empty);
    t.see("  0 songs");
    let all = t.find("All songs ");
    t.click(all);
    t.see("  1 song");
    t.keys(&format!("\x1b[<2;{};{}M", all.0 + 1, all.1 + 1));
    let text = t.see("Play next");
    assert!(text.contains("4 songs") && !text.contains("/way"), "{text}");
}

#[test]
fn the_menu_plays_what_a_search_has_found() {
    let mut t = Term::start("search-menu", &[music()]);
    t.see("Orchard");
    t.keys("G/harb");
    t.see("  1 song");
    let found = t.find("Harbour ");
    t.keys(&format!("\x1b[<2;{};{}M", found.0 + 1, found.1 + 1));
    t.see("Play next");
    t.keys("\ru");
    t.see("Undone: Harbour");
}

#[test]
fn new_settings_show_at_once_and_mistakes_do_no_harm() {
    let mut t = Term::start("settings", &[music()]);
    t.see("Orchard");
    // Without numbers behind the titles the row still has the artist and the rest.
    settings(&t.home, "[pane.records-small]\ncolumns = \"no:2 time:6 title:1fr\"");
    t.until("the artist", |text| {
        !text.contains("kbps") && text.contains("   Otto   ") && text.contains("2 songs      1:01")
    });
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
    t.see("Open a folder");
    t.see("mutty ~/Music");
    let text = format!("folders = [{:?}]\n[audio]\noutput = \"null\"\n", music());
    fs::write(t.home.join("config/mutty/config.toml"), text).unwrap();
    t.see("Orchard");
}

/// What stands below "Next", without the pictures.
fn next(text: &str) -> Vec<String> {
    let after = text.lines().skip_while(|line| !line.contains("  Next")).skip(1);
    let words = after.map(|line| {
        line.trim_start_matches([' ', '▀', '▄', '█'])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    });
    // Each name has who made it and the record below it.
    words.filter(|line| !line.is_empty() && !line.contains(" · ")).collect()
}

#[test]
fn what_is_added_comes_next_and_can_be_taken_back() {
    let mut t = Term::start("queue", &[music()]);
    let comes = |t: &Term, wanted: &[&str]| {
        t.until(&format!("{wanted:?} next"), |text| {
            let next = next(text);
            wanted
                .iter()
                .enumerate()
                .all(|(i, wanted)| next.get(i).is_some_and(|line| line.starts_with(wanted)))
        })
    };
    t.see("Orchard");
    t.keys("G\r");
    t.see("4/4");
    // One behind the other, and one before both of them.
    t.keys("gaa");
    t.see("Lantern added, +2");
    comes(&t, &["+1 Harbour 0:01", "+2 Lantern 0:01"]);
    t.keys("A");
    t.see("Orchard plays next");
    let text = comes(&t, &["+1 Orchard 0:01", "+2 Harbour", "+3 Lantern"]);
    // The record shows it too.
    assert!(text.contains(" 1    0:01    +1 Orchard"), "{text}");
    // They stay when something else is played, before the rest of that list.
    t.keys("g\r");
    t.see("1/6");
    comes(&t, &["+1 Orchard", "+2 Lantern", "Lantern"]);
    // In the queue a song moves instead of being there twice.
    t.keys("\x1bjja");
    comes(&t, &["+1 Orchard", "+2 Lantern"]);
    t.keys("kJ");
    comes(&t, &["+1 Lantern", "+2 Orchard"]);
    t.keys("d");
    t.see("Orchard removed");
    comes(&t, &["+1 Lantern 0:01", "Lantern 0:01"]);
    t.keys("uu");
    t.see("Undone: Orchard moved");
    comes(&t, &["+1 Orchard", "+2 Lantern"]);
    // Everything goes, and then the music too.
    t.keys("C");
    t.see("Cleared what comes next");
    t.until("nothing", |text| {
        next(text)
            .iter()
            .all(|line| line.starts_with("Cleared") || line.starts_with("Nothing queued"))
    });
    t.keys("u");
    comes(&t, &["+1 Orchard"]);
}

#[test]
fn the_cursor_stays_at_the_end_when_the_last_song_goes() {
    let mut t = Term::start("queue-end", &[music()]);
    t.see("Orchard");
    t.keys("G\rgaaa");
    t.see("Orchard added, +3");
    t.keys("\x1bjGd");
    t.see("Orchard removed");
    t.keys("d");
    t.see("Lantern removed");
    assert!(next(&t.text())[0].starts_with("+1 Harbour"), "{}", t.text());
}

#[test]
fn the_cursor_never_goes_where_there_is_no_row() {
    let mut t = Term::start("queue-empty", &[music()]);
    t.see("Orchard");
    // With nothing queued the next list is the index, which opens for it.
    t.keys("\t");
    t.see("Places");
    t.keys("\tG\rga\tC");
    t.see("4/4");
    // What was to come is gone, so the cursor is back on the record it left.
    t.until("an empty queue", |text| {
        !text.contains("+1") && !text.contains("Places")
    });
    t.keys("\ru");
    t.see("Undone: Lantern");
}

#[test]
fn a_song_cut_off_by_mistake_goes_on_where_it_was() {
    let mut t = Term::start("undo", &[music()]);
    t.see("Orchard");
    t.keys("u");
    t.see("Nothing to undo");
    t.keys("G\r");
    t.see("4/4");
    t.keys(":seek 30\r");
    t.see("0:31 / 1:00");
    t.keys("g\r");
    t.see("Harbour  Mina");
    t.keys("u");
    t.see("4/4  0:3");
    // The same for one that was stopped, and one that was paused.
    t.keys(" ");
    t.see("paused");
    t.keys("CC");
    t.until("silence", |text| !text.contains("4/4"));
    t.keys("u");
    t.see("paused  4/4  0:3");
}

#[test]
fn a_song_of_the_queue_played_by_mistake_is_taken_back() {
    let mut t = Term::start("undo-queue", &[music()]);
    t.see("Orchard");
    t.keys("G\r");
    t.see("4/4");
    t.keys(":seek 30\rga");
    t.see("Harbour added, +1");
    t.keys("\t\r");
    t.see("Harbour  Mina");
    t.keys("u");
    let text = t.see("Undone: Harbour");
    assert!(text.contains("4/5") && text.contains("0:3"), "{text}");
    assert!(next(&text)[0].starts_with("+1 Harbour"), "{text}");
}

#[test]
fn taking_back_what_was_added_never_stops_the_music() {
    let mut t = Term::start("undo-add", &[music()]);
    t.see("Orchard");
    t.keys("g\rGa");
    t.see("added, +1");
    // It begins by itself.
    t.see("Long[31m Way  Otto");
    t.keys(":seek 30\ru");
    t.see("Undone: Long[31m Way");
    t.see("0:32");
}

#[test]
fn nothing_is_taken_back_where_nothing_changed() {
    let mut t = Term::start("undo-nothing", &[music()]);
    t.see("Orchard");
    t.keys("G\rgaa");
    t.see("Lantern added, +2");
    // The first cannot go up, and it is the next one already.
    t.keys("\tgKA");
    t.see("Harbour plays next");
    t.keys("u");
    t.see("Undone: Lantern");
}

#[test]
fn the_cursor_of_the_queue_stays_on_its_song() {
    let mut t = Term::start("queue-cursor", &[music()]);
    t.see("Orchard");
    t.keys("G\rgaaa\tgj");
    t.see("Orchard added, +3");
    // A song goes that is above it, taken out from the record.
    t.keys("\x1b[Zgd");
    t.see("Harbour removed");
    t.keys("\td");
    t.see("Lantern removed");
    // The same for marked ones above it, with another below.
    t.keys("uu");
    t.see("Undone: Harbour removed");
    t.keys("\x1b[ZGA\tgvvd");
    t.see("2 songs removed");
    t.keys("d");
    t.see("Lantern removed");
}

#[test]
fn a_queue_that_ran_out_goes_back_too() {
    let mut t = Term::start("undo-end", &[music()]);
    t.see("Orchard");
    // Orchard and nothing after it but what is added.
    t.keys("Gkv\rga");
    t.see("Harbour added, +1");
    t.until("silence", |text| text.contains("2/2  0:01"));
    t.keys("u");
    t.see("Undone: Harbour");
    t.see("1/1");
}

#[test]
fn moving_there_and_back_is_no_change() {
    let mut t = Term::start("undo-moves", &[music()]);
    t.see("Orchard");
    t.keys("G\rgaa\tgJ");
    t.until("the move", |text| {
        next(text).first().is_some_and(|row| row.starts_with("+1 Lantern"))
    });
    t.keys("Ku");
    t.see("Undone: Lantern");
}

#[test]
fn a_song_that_begins_leaves_enter_without_harm() {
    let mut t = Term::start("queue-last", &[music()]);
    t.see("Orchard");
    t.keys("gv\rGag\t");
    // The last song begins by itself, and the cursor was on it.
    t.until("the last song", |text| {
        text.contains("Long[31m Way  Otto") && !text.contains("+1")
    });
    t.keys("\ru");
    t.see("Undone: Long[31m Way");
}

#[test]
fn marks_go_with_their_files() {
    let folder = Folder::new("marks-files-music");
    for name in ["1.mp3", "2.flac"] {
        fs::copy(music().join(name), folder.join(name)).unwrap();
    }
    let mut t = Term::start("marks-files", &[&folder]);
    t.see("Lantern");
    t.keys("vv");
    t.see("2 songs marked");
    fs::remove_file(folder.join("1.mp3")).unwrap();
    t.keys("R");
    t.see("1 song marked");
}

#[test]
fn marked_rows_of_the_queue_move() {
    let mut t = Term::start("queue-marks", &[music()]);
    t.see("Orchard");
    t.keys("G\rgaaa\tgjvvA");
    t.see("2 songs play next");
    let queue = next(&t.text());
    assert_eq!(queue.iter().filter(|row| row.starts_with('+')).count(), 3, "{queue:?}");
    for (row, name) in queue.iter().zip(["+1 Lantern", "+2 Orchard", "+3 Harbour"]) {
        assert!(row.starts_with(name), "{queue:?}");
    }
}

#[test]
fn the_menu_goes_with_its_song() {
    let mut t = Term::start("menu-song", &[music()]);
    t.see("Orchard");
    t.keys("G\rgaa");
    t.see("Lantern added, +2");
    t.keys("\tgx");
    t.see("Move down");
    // Its song begins to play: the keys for the music work all the while.
    t.keys("\x1b[1;2C");
    let text = t.until("no menu", |text| !text.contains("Move down"));
    assert!(next(&text)[0].starts_with("+1 Lantern"), "{text}");
}

#[test]
fn the_menu_does_what_its_rows_say() {
    let mut t = Term::start("menu", &[music()]);
    t.see("Orchard");
    t.keys("x");
    let text = t.see("Add to queue");
    // For the song, its record and its artist.
    let rows = |label: &str| text.matches(label).count();
    assert_eq!((rows("Play next"), rows("Show")), (3, 1), "{text}");
    // The key of a row works while the menu is open.
    t.keys("a");
    t.see("Harbour added, +1");
    // To the record beside it: play it next.
    t.keys("xlj\r");
    t.see("Tides, 2 songs play next");
    // The second mouse button asks for it where it points.
    let row = t.find("Long[31m Way");
    t.keys(&format!("\x1b[<2;{};{}M", row.0 + 1, row.1 + 1));
    t.see("Add to queue");
    let play = t.find("Play  ");
    t.click(play);
    t.see("4/7");
    // Any other key and any other place close it.
    for close in ["\x1b", "s", "Z", "\x1b[<0;2;2M\x1b[<0;2;2m"] {
        t.keys("x");
        t.see("Add to queue");
        t.keys(close);
        t.until("no menu", |text| !text.contains("Add to queue"));
    }
}

#[test]
fn the_song_that_plays_has_a_screen_of_its_own() {
    let mut t = Term::start("song-screen", &[music()]);
    t.see("Orchard");
    // There is none until a song plays.
    t.keys("f");
    t.see("Nothing plays");
    t.keys("G\r");
    t.see("/ 1:00");
    let is_open = |text: &str| text.contains("samples  48 kHz") && !text.contains("Orchard");
    t.keys("f");
    t.until("its facts", is_open);
    // Its keys act on that song, wherever the cursor is in the lists.
    t.keys("x");
    let text = t.see("Add to queue");
    assert!(!text.contains("Its screen"), "{text}");
    t.keys("a");
    t.see("Way added, +1");
    // Escape goes back, and so does the key that opened it.
    t.keys("\x1b");
    t.see("Orchard");
    t.keys("f");
    t.until("its facts again", is_open);
    t.keys("f");
    t.see("Orchard");
    // What is not on it is shown where it is.
    for keys in ["/orch\r", "o", ":show album\r"] {
        t.keys("f");
        t.until("its facts", is_open);
        t.keys(keys);
        t.see("Orchard");
    }
    // The mouse asks for the menu anywhere on it, and a click on the cover closes it.
    t.keys("f");
    t.until("its facts", is_open);
    let (x, y) = t.find("samples");
    t.keys(&format!("\x1b[<2;{};{}M", x + 1, y + 1));
    t.see("Add to queue");
    t.keys("\x1b");
    t.until("no menu", |text| !text.contains("Add to queue"));
    t.click((8, 6));
    t.see("Orchard");
}

#[test]
fn the_menu_moves_what_is_in_the_queue() {
    let mut t = Term::start("menu-queue", &[music()]);
    t.see("Orchard");
    t.keys("gaaa\tgx");
    let text = t.see("Move down");
    // It plays next already, and there is nothing above it.
    let rows = |label: &str| text.matches(label).count();
    assert_eq!((rows("Move behind added"), rows("Move up")), (1, 0), "{text}");
    // Only its record and its artist can.
    assert_eq!((rows("Play next"), rows("Add to queue")), (2, 2), "{text}");
    t.keys("a");
    t.see("Harbour moved, +3");
    let queue = next(&t.text());
    for (row, name) in queue.iter().zip(["+1 Lantern", "+2 Orchard", "+3 Harbour"]) {
        assert!(row.starts_with(name), "{queue:?}");
    }
}

#[test]
fn a_long_record_keeps_its_name_in_sight() {
    let folder = Folder::new("long-music");
    for i in 10..70 {
        fs::copy(music().join("3.m4a"), folder.join(format!("{i}.m4a"))).unwrap();
    }
    let mut t = Term::start("long", &[&folder]);
    t.see("60 songs");
    let name = t.find("Fields");
    t.keys("G");
    // The last of them stands at the end of the list, under the same name.
    t.until("the last song", |text| {
        let songs = text.lines().filter(|line| line.contains("Orchard")).count();
        songs < 60 && text.contains("60 songs")
    });
    assert_eq!(t.find("Fields"), name);
}

#[test]
fn marked_songs_go_together() {
    let mut t = Term::start("marks", &[music()]);
    t.see("Orchard");
    t.keys("vjv");
    let text = t.see("2 songs marked  0:02");
    assert!(text.contains(" 1    0:01     ● Orchard"), "{text}");
    t.keys("a");
    t.see("2 songs added, +1");
    t.until("no marks", |text| !text.contains('●'));
    t.keys("gV");
    t.see("2 songs marked");
    t.keys("\x1b");
    t.until("no marks", |text| !text.contains("marked") && !text.contains('●'));
    t.keys("G:mark artist\r\r");
    t.until("the marked songs", |text| text.contains("1/3") || text.contains("2/3"));
}

#[test]
fn marks_stay_until_they_are_used_or_let_go() {
    let mut t = Term::start("marks-stay", &[music()]);
    t.see("Orchard");
    // They are told of at once, whatever was told before.
    let since = Instant::now();
    t.keys("av");
    t.see("1 song marked");
    assert!(since.elapsed() < Duration::from_secs(4));
    for close in ["Z", "\x1b"] {
        t.keys("x");
        t.see("Let go");
        t.keys(close);
        t.until("no menu", |text| !text.contains("Let go"));
        t.see("1 song marked");
    }
    // A double click is about the row below it.
    let row = t.find("Long[31m Way");
    t.click(row);
    t.click(row);
    let text = t.see("▶ Long[31m Way");
    assert!(text.contains("1 song marked"), "{text}");
}

#[test]
fn a_queue_plays_from_its_start() {
    let mut t = Term::start("queue-start", &[music()]);
    t.see("Orchard");
    // The cursor moves on with every song that is added.
    t.keys("Gaakka");
    t.see("  Next");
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
    t.keys(" gaja\x1bjd");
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
    t.see("add to queue");
    t.keys("\raaCuv?");
    t.until("the records again", |text| !text.contains("add to queue"));
    let text = t.see("  Next");
    assert!(next(&text)[0].starts_with("+1 Harbour"), "{text}");
    // A line to type on is worth more than the page.
    t.keys("?");
    t.see("add to queue");
    t.keys(":dance\r");
    t.see("dance: no such command");
}

#[test]
fn short_key_help_keeps_each_heading_with_its_first_command() {
    let mut t = Term::start("short-help", &[music()]);
    t.see("Orchard");
    t.resize(90, 27);
    t.keys("\r?");
    let page = t.see("pane below");
    assert!(!page.contains("Files"), "{page}");
    t.keys("j");
    let page = t.see("to the trash");
    assert!(page.contains("Files"), "{page}");
}

#[test]
fn pane_keys_override_global_keys_only_in_their_pane() {
    let home = home("pane-keys");
    settings(
        &home,
        "[keys]\nz = \"add\"\n[keys.queue]\nz = \"move down\"\nJ = \"\"\nd = \"\"",
    );
    let mut cmd = Command::new(BIN);
    cmd.arg(music());
    let mut t = Term::run(home, cmd);
    t.see("Orchard");
    t.keys("G\r gzz:focus queue\rgdz:");
    let screen = t.see("Queue ·");
    assert!(
        screen
            .lines()
            .any(|s| s.contains("move down") && s.trim_end().ends_with('z')),
        "{screen}"
    );
    t.keys("\x1b");
    t.until("queue binding", |s| {
        !s.contains("commands") && next(s).first().is_some_and(|s| s.starts_with("+1 Lantern"))
    });
    settings(&t.home, "[keys.queue]\nz = \"remove\"");
    t.see("Settings");
    t.keys("z");
    t.see("Harbour removed");
}

#[test]
fn cancelling_search_returns_to_the_queue_or_song() {
    let mut t = Term::start("cancel-search", &[music()]);
    t.see("Orchard");
    t.keys("G\r gaaa:focus queue\rgj/orch");
    t.see("/orch");
    t.keys("\x1b");
    t.until("search closed", |s| !s.contains("/orch"));
    t.keys("d");
    t.see("Lantern removed");
    t.keys("f");
    t.see("format   Opus");
    t.keys("/orch");
    t.see("/orch");
    t.keys("\x1b");
    t.until("back to song", |s| {
        !s.contains("/orch") && s.contains("format   Opus") && !s.contains("Library")
    });
}

#[test]
fn h_and_l_seek_and_leave_the_cursor_where_it_is() {
    let mut t = Term::start("seek-keys", &[music()]);
    t.see("Orchard");
    // Paused, so that only the keys move the time.
    t.keys("G\r 0");
    t.see("paused");
    // A seek may end a frame before the second.
    let at = |t: &Term, secs: u32| {
        t.until(&format!("{secs} seconds"), |text| {
            [secs.saturating_sub(1), secs]
                .iter()
                .any(|s| text.contains(&format!("0:{s:02} / 1:00")))
        })
    };
    at(&t, 0);
    t.keys("l");
    at(&t, 5);
    t.keys("ll");
    at(&t, 15);
    t.keys("h");
    let text = at(&t, 10);
    assert!(!text.contains("Places"), "{text}");
    t.keys(":");
    t.see("Library ·");
    t.keys("\x1b");
    t.until("no commands", |text| !text.contains("commands"));
    // The page of keys covers a list, and the song goes on below it.
    t.keys("?");
    t.see("back, forward 5 s");
    t.keys("l");
    at(&t, 15);
    t.keys("?");
    t.until("no keys", |text| !text.contains("back, forward 5 s"));
    // In the menu they go from one column to the next, and the song stays.
    t.keys("gxl");
    t.see("Add to queue");
    t.keys("\x1b");
    t.until("no menu", |text| !text.contains("Add to queue"));
    t.keys("l");
    at(&t, 20);
}

#[test]
fn alt_opens_what_the_window_has_shut() {
    let mut t = Term::start("alt-drawer", &[music()]);
    t.see("Orchard");
    t.keys("\x1bh");
    t.see("Places");
    t.keys("\x1bl:");
    let text = t.see("Library ·");
    assert!(!text.contains("Places"), "{text}");
    t.keys("\x1b");
    t.until("no commands", |text| !text.contains("commands"));
    // Switched off, it stays away.
    t.keys("b\x1bh:");
    let text = t.see("Library ·");
    assert!(!text.contains("Places"), "{text}");
}

#[test]
fn alt_turns_the_pages_of_a_narrow_window() {
    let mut t = Term::start("alt-pages", &[music()]);
    t.see("Orchard");
    t.resize(48, 36);
    t.see("···");
    t.keys("\x1bh:");
    t.see("Albums ·");
    t.keys("\x1b");
    t.until("no commands", |text| !text.contains("commands"));
    t.keys("\x1bl:");
    t.see("Library ·");
    t.keys("\x1b");
    t.until("no commands", |text| !text.contains("commands"));
    // From a queue that has just become empty too.
    t.keys("ga\x1bl");
    t.see("+1");
    t.keys("d");
    t.see("removed");
    t.keys("\x1bh:");
    t.see("Library ·");
}

#[test]
fn a_short_window_shows_what_was_found_first() {
    let mut t = Term::start("short-search", &[music()]);
    t.see("Orchard");
    t.resize(80, 15);
    t.keys("/a");
    t.see("/a");
    std::thread::sleep(Duration::from_millis(300));
    let screen = t.screen.lock().unwrap();
    let screen = screen.screen();
    let is_marked = |y: u16| (0..80).any(|x| screen.cell(y, x).is_some_and(|cell| cell.inverse()));
    assert!((0..14).any(is_marked), "{}", screen.contents());
}

#[test]
fn directions_reach_the_player_and_return_to_the_list_below() {
    let mut t = Term::start("move-by-layout", &[music()]);
    t.see("Orchard");
    t.keys("G\r \x1bk:");
    t.see("Player ·");
    t.keys("\x1b");
    t.until("player", |s| !s.contains("commands"));
    t.keys("\x1bj:");
    t.see("Library ·");
}

#[test]
fn commands_follow_the_focused_pane() {
    let mut t = Term::start("scoped", &[music()]);
    t.see("Orchard");
    t.keys("gaa:focus queue\r:");
    t.see("Queue ·");
    t.see("save the queue as a new playlist");
    t.keys("rename");
    t.see("0 commands");
    t.keys("\r");
    t.see("Choose a song or a record");
    t.keys("?");
    let keys = t.see("move in queue");
    assert!(!keys.contains("to the trash"), "{keys}");
    t.keys("?:focus places\r:");
    t.see("Places ·");
    t.see("play this folder");
    t.keys("\x1b");
    t.until("places again", |text| !text.contains("commands"));
    t.keys(":focus albums\r:");
    t.see("Albums ·");
    t.see("play from this record");
    t.keys("\x1b");
    t.until("records again", |text| !text.contains("commands"));
    t.keys(":focus library\r:move up\r");
    t.see("Move songs in the queue");
    t.keys(":focus player\r:");
    t.see("Player ·");
    t.see("go to a moment");
}

#[test]
fn narrow_panes_still_show_their_commands() {
    let mut t = Term::start("narrow-commands", &[music()]);
    t.see("Orchard");
    t.resize(90, 22);
    t.keys("G\rgaa\tg:");
    t.see("Queue ·");
    t.see("save the queue as a new playlist");
    t.keys("move down\r");
    // Without room for two sleeves each song has one row.
    t.see("+2  Harbour  Mina · Tides");
}

#[test]
fn the_mark_on_the_wave_moves_in_even_steps() {
    let mut t = Term::start("even-steps", &[music()]);
    t.see("Orchard");
    // A minute on the cells of the wave: about two steps in three seconds.
    t.keys("gj\r");
    t.see("0:01 /");
    // It is the only cell of the wave in a colour of its own.
    let mark = || {
        let screen = t.screen.lock().unwrap();
        let screen = screen.screen();
        let ink = |y: u16, x: u16| {
            screen
                .cell(y, x)
                .filter(|c| "▄█".contains(c.contents()) && c.has_contents())
        };
        let y = (0..12).find(|y| (20..120).filter(|x| ink(*y, *x).is_some()).count() > 80)?;
        let inks: Vec<_> = (20..120).filter_map(|x| Some((x, ink(y, x)?.fgcolor()))).collect();
        let is_alone = |(_, color): &&(u16, _)| inks.iter().filter(|(_, other)| other == color).count() == 1;
        inks.iter().find(is_alone).map(|(x, _)| *x)
    };
    let (mut last, mut steps, until) = (mark(), Vec::new(), Instant::now() + Duration::from_secs(9));
    while Instant::now() < until {
        let now = mark();
        if now != last {
            (last, _) = (now, steps.push(Instant::now()));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let gaps: Vec<u128> = steps.windows(2).map(|w| (w[1] - w[0]).as_millis()).collect();
    assert!(gaps.len() > 6, "{gaps:?}");
    // A busy machine may hold one of them back.
    let mut sorted = gaps.clone();
    sorted.sort_unstable();
    let usual = sorted[sorted.len() / 2];
    let uneven = gaps.iter().filter(|gap| gap.abs_diff(usual) > 150).count();
    assert!(uneven * 4 <= gaps.len(), "{gaps:?}");
}

#[test]
fn navigate_lyrics_and_seek_without_moving_the_library_cursor() {
    let dir = home("lyrics-cursor");
    let lib = copies(&dir, "music");
    fs::write(lib.join("4.lrc"), "[00:00.00]First verse\n[00:30.50]Second verse\n").unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.keys("G\r ");
    t.see("paused");
    t.keys(":focus lyrics\r");
    t.see("Second verse");
    t.until("each synced line has its seek time", |s| {
        s.lines().any(|r| r.contains("0:30") && r.contains("Second verse"))
    });
    t.keys("j:");
    t.see("Lyrics ·");
    t.see("seek to this line");
    t.keys("\x1b");
    t.until("lyrics again", |text| !text.contains("commands"));
    t.keys("\r");
    t.see("0:30 / 1:00");
    t.keys(":focus library\ra");
    t.see("Long[31m Way added");
    t.resize(162, 66);
    t.keys("Sf:focus lyrics\r");
    t.until("lyrics alongside song details", |s| {
        s.contains("Second verse") && s.contains("format   Opus") && s.contains("Tuning")
    });
}

#[test]
fn shifted_lyrics_are_sought_shifted_and_stay_so() {
    let dir = home("lyrics-shift");
    let lib = copies(&dir, "music");
    fs::write(lib.join("4.lrc"), "[00:00.00]First verse\n[00:30.50]Second verse\n").unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.keys("G\r ");
    t.see("paused");
    t.keys(":focus lyrics\r");
    t.see("Second verse");
    t.keys(",");
    t.see("Lyrics 0.25 s sooner");
    t.keys("....");
    t.see("Lyrics 0.75 s later");
    let at = |time: &'static str| move |s: &str| s.lines().any(|r| r.contains(time) && r.contains("Second verse"));
    t.until("the time of the shifted line", at("0:31"));
    t.keys("j\r");
    t.see("0:31 / 1:00");
    // Another player of this home reads it from the disk.
    let mut t = t.again(&[]);
    t.until("still shifted", at("0:31"));
    t.keys(":lyrics reset\r");
    t.see("Lyrics at their own times");
    t.until("as marked", at("0:30"));
}

#[test]
fn a_shorter_lyric_file_seeks_to_the_line_shown_after_restart() {
    let dir = home("lyrics-restart");
    let folder = copies(&dir.join(".music"), "songs");
    let lrc = folder.join("4.lrc");
    fs::write(&lrc, "[00:00.00]Start\n[00:20.00]Middle\n[00:40.00]End\n").unwrap();
    fs::write(
        dir.join("config/mutty/config.toml"),
        format!("folders = [{folder:?}]\ntheme = \"terminal\"\n{TITLE}[audio]\noutput = \"null\"\n"),
    )
    .unwrap();
    let mut t = Term::run(dir, Command::new(BIN));
    t.see("Orchard");
    t.keys("G\r :focus lyrics\r");
    t.see("0:40");
    t.see("paused");
    t.keys("jjq");
    t.ended();
    fs::write(lrc, "[00:00.00]Start\n[00:20.00]Middle\n").unwrap();
    let mut t = t.again(&[]);
    t.see("Middle");
    t.keys(":focus lyrics\r\r");
    t.see("0:20 / 1:00");
}

#[test]
fn the_commands_are_listed_while_one_is_typed() {
    let mut t = Term::start("commands", &[music()]);
    t.see("Orchard");
    t.keys(":");
    let text = t.see("Playing");
    assert!(text.contains("play what the cursor is on"), "{text}");
    // The words that tell of a command find it too.
    t.keys("silence");
    t.see("1 command ");
    t.keys("\r");
    t.until("the list again", |text| !text.contains("silence"));
    // Another row than the first.
    t.keys("G:cle\x7f\x7f\x7fplay\x1b[B\x1b[B\r");
    t.see("2/2  0:0");
    // The first of the list, although it is not typed to its end.
    t.keys(":add al");
    t.see("add everything of its album");
    t.keys("\r");
    t.see("Fields, 2 songs added");
    // One that takes a word waits for it.
    t.keys(":G\x7fvolu\r30\r");
    t.until("no list", |text| !text.contains("commands"));
    let row = |t: &mut Term| {
        t.keys(":clear");
        t.see("empty what comes next");
        t.find("empty what")
    };
    // A click runs a row, and one beside the list closes it.
    let place = row(&mut t);
    t.click(place);
    t.see("Cleared what comes next");
    row(&mut t);
    t.click((2, 1));
    t.until("no list", |text| !text.contains("empty what"));
}

#[test]
fn standing_in_a_folder_opens_it_however_deep_its_songs_are() {
    let home = home("standing");
    let album = home.join("Collection/Mina/Tides");
    fs::create_dir_all(&album).unwrap();
    fs::copy(music().join("1.mp3"), album.join("1.mp3")).unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.see("0:01       Harbour");
    t.keys("\x1bh");
    t.see("  standing-");
}

#[test]
fn standing_in_a_git_repo_opens_the_library_instead() {
    let home = home("git-repo");
    fs::create_dir_all(home.join(".git")).unwrap();
    let fixture = home.join("tmp/fixture");
    fs::create_dir_all(&fixture).unwrap();
    fs::copy(music().join("1.mp3"), fixture.join("1.mp3")).unwrap();
    let t = Term::run(home, Command::new(BIN));
    t.see("No songs");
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

/// A desktop's bus, and what is said on it about a player.
struct Bus {
    daemon: Child,
    connection: zbus::blocking::Connection,
    said: Arc<Mutex<String>>,
    /// What it listens on is in there.
    _home: Arc<Folder>,
}

impl Bus {
    fn start(home: &Arc<Folder>) -> Bus {
        let mut daemon = Command::new("dbus-daemon");
        // A sandbox may allow loopback but deny Unix sockets. Keep the
        // bus private with a nonce file and run the same MPRIS assertions.
        let restricted = std::os::unix::net::UnixStream::connect(home.join("bus"))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        if restricted {
            let config = home.join("bus.conf");
            fs::write(
                &config,
                r#"<busconfig>
                <type>session</type>
                <listen>nonce-tcp:host=127.0.0.1,port=0,family=ipv4</listen>
                <auth>ANONYMOUS</auth><allow_anonymous/>
                <policy context="default">
                    <allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/>
                </policy>
            </busconfig>"#,
            )
            .unwrap();
            daemon
                .arg(format!("--config-file={}", config.display()))
                .env("TMPDIR", &***home);
        } else {
            daemon.arg("--session").arg(format!("--address={}", bus(home)));
        }
        daemon.args(["--nofork", "--print-address"]).stdout(Stdio::piped());
        let mut daemon = daemon.spawn().expect("dbus-daemon is the bus for this test");
        let mut address = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(daemon.stdout.take().unwrap()),
            &mut address,
        )
        .unwrap();
        let address = address.trim().to_owned();
        assert!(!address.is_empty(), "private bus failed to start");
        fs::write(home.join("bus-address"), &address).unwrap();
        let connect = || zbus::blocking::connection::Builder::address(address.as_str())?.build();
        let connection: zbus::Result<_> = connect();
        let connection = connection.unwrap();
        let said = Arc::new(Mutex::new(String::new()));
        let (ears, heard) = (connection.clone(), said.clone());
        let rule = "type='signal',path='/org/mpris/MediaPlayer2'";
        let signals = zbus::blocking::MessageIterator::for_match_rule(rule, &ears, None).unwrap();
        std::thread::spawn(move || {
            for signal in signals.flatten() {
                let (name, body) = (signal.header().member().unwrap().to_string(), signal.body());
                let body = body.deserialize::<zbus::zvariant::Structure>();
                let told = body.map_or_else(|_| String::new(), |body| format!("{body:?}"));
                heard.lock().unwrap().push_str(&format!("{name} {told}\n"));
            }
        });
        Bus {
            daemon,
            connection,
            said,
            _home: home.clone(),
        }
    }

    fn player(&self, name: &str) -> zbus::blocking::Proxy<'static> {
        let name = format!("org.mpris.MediaPlayer2.{name}");
        let (path, player) = ("/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2.Player");
        zbus::blocking::proxy::Builder::new(&self.connection)
            .destination(name)
            .and_then(|proxy| proxy.path(path)?.interface(player))
            .unwrap()
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .unwrap()
    }

    #[track_caller]
    fn hear(&self, wanted: &str) {
        let start = Instant::now();
        while !self.said.lock().unwrap().contains(wanted) {
            let said = self.said.lock().unwrap().clone();
            assert!(start.elapsed() < LIMIT, "waited for {wanted}; what was said is\n{said}");
            std::thread::sleep(Duration::from_millis(10));
        }
        self.said.lock().unwrap().clear();
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// What a player says of its song.
type Data = std::collections::HashMap<String, zbus::zvariant::OwnedValue>;

#[test]
fn media_keys_and_the_panel_work() {
    let home = home("desktop");
    let bus = Bus::start(&home);
    let mut command = Command::new(BIN);
    command.arg(music());
    let mut t = Term::run(home, command);
    t.see("Orchard");
    t.keys("G\r");
    t.see("4/4");
    bus.hear("Playing");
    let player = bus.player("mutty");
    let ask = |what: &str| player.call_method(what, &()).unwrap();
    let is = |what: &str| player.get_property::<String>(what).unwrap();
    assert_eq!(is("PlaybackStatus"), "Playing");
    ask("PlayPause");
    t.see("paused");
    bus.hear("Paused");
    // Twice is as good as once.
    ask("Pause");
    ask("Play");
    bus.hear("Playing");
    ask("Play");
    assert_eq!(is("PlaybackStatus"), "Playing");
    // However fast they come, the last one counts.
    for _ in 0..30 {
        ask("Pause");
        ask("Play");
    }
    ask("PlayPause");
    ask("PlayPause");
    t.until("the music", |text| !text.contains("paused"));
    let before = player.get_property::<i64>("Position").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(player.get_property::<i64>("Position").unwrap() > before + 200_000);

    let data: Data = player.get_property("Metadata").unwrap();
    let told = format!("{data:?}");
    for wanted in ["Long[31m Way", "Otto", "Fields", "/music/4.opus", "I64(6000"] {
        assert!(told.contains(wanted), "{wanted} in {told}");
    }
    let track: zbus::zvariant::ObjectPath = data["mpris:trackid"].downcast_ref().unwrap();
    player.call_method("SetPosition", &(&track, 30_000_000i64)).unwrap();
    bus.hear("Seeked");
    t.see("4/4  0:3");
    assert!((30_000_000..40_000_000).contains(&player.get_property::<i64>("Position").unwrap()));
    // One that has long gone is not sought.
    let gone = zbus::zvariant::ObjectPath::try_from("/mutty/entry/999").unwrap();
    player.call_method("SetPosition", &(gone, 50_000_000i64)).unwrap();
    player.call_method("Seek", &(-20_000_000i64)).unwrap();
    t.see("4/4  0:1");

    player.set_property("Volume", 0.4).unwrap();
    t.see("Volume 40%");
    // What is no number changes nothing.
    player.set_property("Volume", f64::NAN).unwrap();
    assert_eq!(player.get_property::<f64>("Volume").unwrap(), 0.4);
    player.set_property("LoopStatus", "Playlist").unwrap();
    t.see("repeat all");
    assert_eq!(is("LoopStatus"), "Playlist");
    ask("Next");
    t.see("Harbour  Mina");
    bus.hear("Harbour");
    ask("Stop");
    bus.hear("Stopped");

    let place = "/org/mpris/MediaPlayer2";
    let root = zbus::blocking::Proxy::new(
        &bus.connection,
        "org.mpris.MediaPlayer2.mutty",
        place,
        "org.mpris.MediaPlayer2",
    );
    root.unwrap().call_method("Quit", &()).unwrap();
    assert!(t.ended().success());
}

#[test]
fn a_cover_reaches_the_panel_and_a_second_player_has_its_own_name() {
    let home = home("desktop-two");
    let bus = Bus::start(&home);
    let folder = home.join("covers");
    fs::create_dir_all(&folder).unwrap();
    fs::copy(music().join("4.opus"), folder.join("4.opus")).unwrap();
    let picture = folder.join("cover.png");
    cover(&picture, [200, 20, 30]);
    let mut command = Command::new(BIN);
    command.arg(folder.join("4.opus"));
    let mut t = Term::run(home, command);
    t.see("1/1  0:0");
    bus.hear("mpris:artUrl");
    let data: Data = bus.player("mutty").get_property("Metadata").unwrap();
    let told: &str = data["mpris:artUrl"].downcast_ref().unwrap();
    // The panel gets the copy on this machine, not the file on a disk that may go.
    let cover = Path::new(told.strip_prefix("file://").unwrap());
    assert!(cover.starts_with(t.home.join("cache/mutty/covers")), "{told}");
    assert_eq!(fs::read(cover).unwrap(), fs::read(picture).unwrap());

    let mut command = Command::new(BIN);
    command.arg(music());
    let second = self::home("desktop-second");
    command.env("DBUS_SESSION_BUS_ADDRESS", self::bus(&t.home));
    let other = Term::run(second, command);
    other.see("Orchard");
    let name = format!("mutty.instance{}", other.child.id());
    let status = |name: &str| bus.player(name).get_property::<String>("PlaybackStatus");
    let start = Instant::now();
    while status(&name).is_err() {
        assert!(start.elapsed() < LIMIT, "{name} is not there");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        (status(&name).unwrap(), status("mutty").unwrap()),
        ("Stopped".into(), "Playing".into())
    );
    // Switched off, it is no longer there.
    settings(&t.home, "desktop = false");
    t.see("Settings loaded");
    let start = Instant::now();
    while status("mutty").is_ok() {
        assert!(start.elapsed() < LIMIT, "it is still there");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.keys("q");
    assert!(t.ended().success());
}

/// A picture of one colour.
fn cover(file: &Path, color: [u8; 3]) {
    let picture = image::RgbImage::from_pixel(8, 8, image::Rgb(color));
    picture.save(file).unwrap();
}

#[test]
fn a_file_from_elsewhere_has_its_own_cover() {
    let home = home("own-cover");
    let bus = Bus::start(&home);
    // The same record is in the library too, with another cover.
    for (folder, color) in [("empty", [200, 20, 30]), ("elsewhere", [20, 30, 200])] {
        let folder = home.join(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::copy(music().join("4.opus"), folder.join("4.opus")).unwrap();
        cover(&folder.join("cover.png"), color);
    }
    let own = fs::read(home.join("elsewhere/cover.png")).unwrap();
    let mut command = Command::new(BIN);
    command.arg(home.join("elsewhere/4.opus"));
    let t = Term::run(home, command);
    t.see("1/1  0:0");
    bus.hear("mpris:artUrl");
    let start = Instant::now();
    loop {
        let data: Data = bus.player("mutty").get_property("Metadata").unwrap();
        let told = data.get("mpris:artUrl").map(|url| url.downcast_ref::<&str>().unwrap());
        let shown = told.and_then(|url| fs::read(url.strip_prefix("file://")?).ok());
        if shown.as_ref() == Some(&own) {
            break;
        }
        assert!(start.elapsed() < LIMIT, "it is shown with {told:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn it_goes_on_where_it_was() {
    let mut t = Term::start("resume", &[music()]);
    t.see("Orchard");
    t.keys("G\rga:seek 30\r");
    t.see("4/5  0:3");
    let mut t = t.again(&[music()]);
    let text = t.see("paused  4/5  0:3");
    assert!(next(&text)[0].starts_with("+1 Harbour"), "{text}");
    // The cursor is back on its song, too.
    t.see("Lantern");
    t.keys("a");
    t.see("Lantern added, +2");
    t.keys(" ");
    t.until("the music", |text| {
        text.contains("4/6  0:3") && !text.contains("paused")
    });
    // The same when the terminal is closed, and for one that is sought first.
    t.signal(libc::SIGHUP);
    t.ended();
    let mut t = t.again(&[music()]);
    t.see("paused  4/6  0:3");
    t.keys(":seek 50\r");
    t.see("paused  4/6  0:50");
    let mut t = t.again(&[music()]);
    t.see("paused  4/6  0:50");
    t.keys(" ");
    t.see("4/6  0:51");
    // It is taken back like one that plays.
    let mut t = t.again(&[music()]);
    t.see("paused  4/6  0:5");
    // Before the records are there, there is none to go to.
    t.see("2 records");
    t.keys("g\r");
    t.see("Harbour  Mina");
    t.keys("u");
    t.see("Undone: Harbour");
    t.see("paused  4/6  0:5");
}

#[test]
fn a_song_that_is_gone_is_passed_over_the_next_time() {
    let home = home("resume-gone");
    let folder = home.join("songs");
    fs::create_dir_all(&folder).unwrap();
    for name in ["1.mp3", "4.opus"] {
        fs::copy(music().join(name), folder.join(name)).unwrap();
    }
    let mut command = Command::new(BIN);
    command.arg(&folder);
    let mut t = Term::run(home, command);
    t.see("Harbour");
    t.keys("G\rga");
    t.see("2/3");
    fs::remove_file(folder.join("4.opus")).unwrap();
    let mut t = t.again(&[&folder]);
    t.see("paused  2/3");
    t.keys(" ");
    t.see("does not play");
    t.see("Harbour  Mina");
}

#[test]
fn a_disk_that_is_away_keeps_the_place() {
    away("resume-away", false);
}

#[test]
fn an_empty_folder_loses_its_songs_and_not_the_place() {
    away("resume-emptied", true);
}

fn away(test: &str, stays_empty: bool) {
    let home = home(test);
    let (disk, away) = (home.join(".disk"), home.join(".away"));
    fs::create_dir_all(&disk).unwrap();
    for name in ["2.flac", "3.m4a", "4.opus"] {
        fs::copy(music().join(name), disk.join(name)).unwrap();
    }
    let text = format!("folders = [{disk:?}]\n{TITLE}[audio]\noutput = \"null\"\n");
    fs::write(home.join("config/mutty/config.toml"), text).unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.has_read(&disk);
    t.see("Lantern");
    t.keys("G\rga:seek 30\r");
    t.see("3/4  0:3");
    let mut t = t.again_after(&[], || {
        fs::rename(&disk, &away).unwrap();
        if stays_empty {
            fs::create_dir(&disk).unwrap();
        }
    });
    if !stays_empty {
        t.see("No such file or directory");
    }
    // What is known of a disk still shows.
    t.until("the place, and the songs of a disk only", |text| {
        text.contains("paused  3/4  0:3") && text.contains("Orchard") != stays_empty
    });
    t.keys(" ");
    t.see("does not play");
    t.see("paused  3/4  0:3");
    if stays_empty {
        fs::remove_dir(&disk).unwrap();
    }
    fs::rename(&away, &disk).unwrap();
    t.keys(" ");
    t.until("the music", |text| {
        text.contains("3/4  0:3") && !text.contains("paused")
    });
    if !stays_empty {
        t.see("Reading the music folders again");
    }
}

#[test]
fn a_run_of_songs_that_fail_ends_where_it_began() {
    let home = home("resume-run");
    let folder = home.join(".songs");
    fs::create_dir_all(&folder).unwrap();
    for name in ["2.flac", "3.m4a", "4.opus"] {
        fs::copy(music().join(name), folder.join(name)).unwrap();
    }
    let mut command = Command::new(BIN);
    command.arg(&folder);
    let mut t = Term::run(home, command);
    t.has_read(&folder);
    t.see("Lantern");
    // The long one first, with the two others after it.
    t.keys("G\rgaa:seek 30\r");
    t.see("3/5  0:3");
    let mut t = t.again_after(&[&folder], || {
        for name in ["2.flac", "3.m4a", "4.opus"] {
            fs::write(folder.join(name), "no longer music").unwrap();
        }
    });
    t.see("paused  3/5  0:3");
    t.keys(" ");
    t.see("Orchard does not play");
    let text = t.see("paused  3/5  0:3");
    // What was added still counts as that.
    let next = next(&text);
    assert!(
        next[0].starts_with("+1 Lantern") && next[1].starts_with("+2 Orchard"),
        "{text}"
    );
}

#[test]
fn the_player_closed_last_is_the_one_that_is_kept() {
    let mut first = Term::start("resume-two", &[music()]);
    first.see("Orchard");
    first.keys("G\r:seek 30\r");
    first.see("4/4  0:3");
    let mut first = first.again(&[music()]);
    first.see("paused  4/4  0:3");
    // Another one on the same home.
    let mut command = Command::new(BIN);
    command.arg(music());
    let mut second = Term::run(first.home.clone(), command);
    second.see("paused  4/4  0:3");
    second.see("2 records");
    second.keys("g\r");
    second.see("Harbour  Mina");
    second.keys("q");
    second.ended();
    drop(second);
    first.keys(":seek 40\r");
    first.see("paused  4/4  0:40");
    first.again(&[music()]).see("paused  4/4  0:40");
}

#[test]
fn only_a_folder_goes_on_and_only_where_that_is_wanted() {
    let mut t = Term::start("resume-off", &[music()]);
    t.see("Orchard");
    t.keys("G\r:seek 30\r");
    t.see("4/4  0:3");
    // A file is played for once.
    let file = music().join("4.opus");
    let t = t.again(&[&file]);
    t.see("1/1  0:0");
    let t = t.again(&[music()]);
    t.see("paused  4/4  0:3");
    settings(&t.home, "resume = false");
    t.see("Settings loaded");
    let mut t = t.again(&[music()]);
    let text = t.see("Orchard");
    assert!(!text.contains("4/4"), "{text}");
    t.keys("g\r");
    t.see("/4");
    settings(&t.home, "resume = true");
    t.see("Settings loaded");
}

#[test]
fn queue_cursor_survives_a_restart_and_an_unfocused_queue_keeps_its_page() {
    let mut t = Term::start("queue-page", &[music()]);
    t.see("Orchard");
    t.keys("G\r g");
    t.keys(&"ag".repeat(24));
    t.keys("ja:focus queue\rG");
    t.see("+25");
    t.keys(":focus library\r:volume 43\r");
    t.see("Volume 43%");
    t.see("+25");
    let mut t = t.again(&[music()]);
    t.see("+25");
    t.keys(":focus queue\rd");
    t.see("Lantern removed");
}

#[test]
fn empty_results_name_the_place_and_leave_the_song_alone() {
    let mut t = Term::start("no-results", &[music()]);
    t.see("Orchard");
    t.keys("G\r g/unlisted");
    t.see("No matches in music");
    t.keys("\r");
    t.until("no matches", |s| !s.contains("/unlisted") && s.contains("paused"));
    t.keys("a");
    t.see("Harbour added");
}

#[test]
fn the_index_keeps_the_selected_folder_and_its_records_on_screen() {
    let home = home("many-folders");
    let dirs: Vec<_> = (0..35)
        .map(|i| copies(&home.join(".music"), &format!("record-{i:02}")))
        .collect();
    fs::write(
        home.join("config/mutty/config.toml"),
        format!("folders = {dirs:?}\n[audio]\noutput = \"null\"\n"),
    )
    .unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.see("70 songs");
    t.resize(105, 28);
    t.keys(":focus places\rg");
    t.see("All songs");
    t.keys(&"j".repeat(dirs.len()));
    t.until("last folder visible in index", |s| {
        s.lines().any(|l| l.trim_start().starts_with("record-34"))
    });
    t.keys("j");
    t.until("its record", |s| s.contains("Records") && s.contains("1 / 2"));
}

#[test]
fn a_playlist_loaded_after_startup_keeps_both_library_positions() {
    let dir = home("playlist-pages");
    let folder = copies(&dir.join(".music"), "songs");
    fs::write(folder.join("Walk.m3u8"), "1.mp3\n2.flac\n1.mp3\n4.opus\n").unwrap();
    fs::write(
        dir.join("config/mutty/config.toml"),
        format!("folders = [{folder:?}]\ntheme = \"terminal\"\n{TITLE}[audio]\noutput = \"null\"\n"),
    )
    .unwrap();
    let mut t = Term::run(dir, Command::new(BIN));
    t.see("Orchard");
    t.keys("G:pl Walk\r");
    t.see("Playlist: Walk");
    t.keys("gjj");
    let mut t = t.again(&[]);
    t.see("Walk");
    t.keys("\r ");
    t.see("3/4");
    t.keys(":focus places\r:focus library\ra");
    t.see("Long[31m Way added");
}

#[test]
fn the_open_place_is_open_the_next_time() {
    let home = home("resume-place");
    let folders = [("one", "1.mp3"), ("two", "3.m4a")].map(|(folder, name)| {
        let folder = home.join(".music").join(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::copy(music().join(name), folder.join(name)).unwrap();
        folder
    });
    let text = format!("folders = {folders:?}\n[audio]\noutput = \"null\"\n");
    fs::write(home.join("config/mutty/config.toml"), text).unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.until("both", |text| text.contains("Harbour") && text.contains("Orchard"));
    t.keys("\x1bhG");
    t.see("Places");
    t.keys("gjj");
    let one = |text: &str| text.contains("Orchard") && !text.contains("Harbour");
    t.until("the second folder", one);
    let t = t.again(&[]);
    t.see("Orchard");
    t.until("the second folder", one);
}

#[test]
fn headphone_choice_survives_restart_until_the_file_changes() {
    let dir = home("remember-phones");
    let config = dir.join("config/mutty/config.toml");
    let text = format!(
        "folders = [{:?}]\nviews=[\"meter\"]\n[view.meter]\nrows=\"1 1fr\"\ndraw=\"title-small\\ntuning\"\n[tuning]\non=true\n[audio]\noutput=\"null\"\n",
        music()
    );
    fs::write(&config, &text).unwrap();
    let mut t = Term::run(dir.clone(), Command::new(BIN));
    t.see("Harbour");
    t.keys(":headphones cmf-buds-pro-2\r");
    t.see("EQ + cmf-buds-pro-2");
    let t = t.again(&[]);
    t.see("EQ + cmf-buds-pro-2");
    fs::write(dir.join("new.txt"), "GraphicEQ: 20 -3; 1000 0").unwrap();
    fs::write(
        dir.join("changed"),
        text.replace("on=true", "on=true\nheadphones=\"new.txt\""),
    )
    .unwrap();
    fs::rename(dir.join("changed"), config).unwrap();
    t.see("EQ + new");
}

#[test]
fn volume_and_choices_stay_across_songs_and_restarts() {
    let home = home("resume-choices");
    let base = |vol: Option<u32>| {
        let extra_vol = vol.map_or(String::new(), |v| format!("volume = {v}\n"));
        format!(
            "folders = [{:?}]\ntheme = \"terminal\"\nviews = [\"player\", \"plain\"]\n\
             [view.plain]\nrows = \"1 1fr 1\"\ndraw = \"title-small\\nqueue\\nline\"\n\
             [pane.title-small]\ntext = \"vol {{volume}} | {{state}} | {{title}}\"\n\
             [audio]\noutput = \"null\"\n{extra_vol}",
            music()
        )
    };
    fs::write(home.join("config/mutty/config.toml"), base(None)).unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.see("vol 80%");
    t.see("Orchard");
    // Set volume, play a song, skip to the next: volume stays 42% and `:volume` shows it.
    t.keys(":volume 42\r");
    t.see("vol 42%");
    t.keys("g\r");
    t.see("Harbour");
    t.keys("n");
    t.see("Lantern");
    t.see("vol 42%");
    t.keys(":vol");
    t.see("volume 42");
    t.keys("\x1b");
    t.until("closed prompt", |text| !text.contains("how loud"));
    // Change other user choices: mute, tune, theme, toggle index, switch tab.
    t.keys("mS");
    t.see("muted  tuned");
    t.keys(":theme nord\r");
    t.until("closed theme prompt", |text| !text.contains("colours:"));
    t.keys("b");
    t.keys("]");
    t.until("second view", |text| !text.contains("2 records"));

    // Exit and reopen: every choice is remembered.
    let mut t = t.again(&[]);
    t.see("vol 42%");
    t.see("paused  muted  tuned");
    t.until("still on second view", |text| !text.contains("2 records"));
    // Switch back to first view and check `:volume`, `:theme` and hidden index.
    t.keys("[");
    t.see("2 records");
    t.keys(":vol");
    t.see("volume 42");
    t.keys("\x1b");
    t.until("closed prompt", |text| !text.contains("how loud"));
    t.keys(":them");
    t.see("theme nord");
    t.keys("\x1b");
    t.until("closed prompt", |text| !text.contains("colours:"));
    // Index stays hidden when pressing `Alt-h`.
    t.keys("\x1bh");
    assert!(!t.text().contains("Places"));

    // CLI `--theme` overrides for that run without forgetting `:theme nord`.
    let home = t.home.clone();
    t.keys("q");
    t.ended();
    drop(t);
    let mut cmd = Command::new(BIN);
    cmd.args(["--theme", "paper"]);
    let mut t = Term::run(home, cmd);
    t.see("vol 42%");
    t.keys(":them");
    t.see("theme paper");
    t.keys("\x1b");
    t.until("closed prompt", |text| !text.contains("colours:"));
    let mut t = t.again(&[]);
    t.keys(":them");
    t.see("theme nord");
    t.keys("\x1b");
    t.until("closed prompt", |text| !text.contains("colours:"));

    // Opening a single file uses the saved volume without touching the saved queue.
    let file = music().join("4.opus");
    let t = t.again(&[&file]);
    t.see("vol 42%");
    t.see("Long");
    let mut t = t.again(&[]);
    t.see("vol 42%");
    t.see("Lantern");

    // Live-reloading config.toml: unrelated edits keep `:theme nord`; changing `theme` wins.
    let with_theme = |theme: &str, vol: Option<u32>| {
        let extra_vol = vol.map_or(String::new(), |v| format!("volume = {v}\n"));
        format!(
            "folders = [{:?}]\ntheme = {theme:?}\nviews = [\"player\", \"plain\"]\n\
             [view.plain]\nrows = \"1 1fr 1\"\ndraw = \"title-small\\nqueue\\nline\"\n\
             [pane.title-small]\ntext = \"vol {{volume}} | {{state}} | {{title}}\"\n\
             [audio]\noutput = \"null\"\n{extra_vol}",
            music()
        )
    };
    fs::write(t.home.join("config/mutty/config.toml"), with_theme("paper", None)).unwrap();
    t.see("Settings loaded");
    t.keys(":them");
    t.see("theme paper");
    t.keys("\x1b");
    t.until("closed prompt", |text| !text.contains("colours:"));

    // Editing `audio.volume` in config.toml while closed overrides the remembered volume,
    // while untouched settings (tuning, muted) still stay remembered.
    let home = t.home.clone();
    t.keys("q");
    t.ended();
    drop(t);
    fs::write(home.join("config/mutty/config.toml"), base(Some(65))).unwrap();
    let t = Term::run(home, Command::new(BIN));
    t.see("vol 65%");
    t.see("paused  muted  tuned");
}

#[test]
fn the_index_opens_beside_the_records_and_can_be_put_away() {
    let mut t = Term::start("index", &[music()]);
    t.see("Orchard");
    let (alone, _) = t.find("0:01       Harbour");
    // It is a drawer in a window of this size: there while the cursor is in it.
    t.keys("\x1bh");
    let text = t.see("Places");
    let is_place = |line: &str| line.contains("  music ") && line.contains("   4 ");
    assert!(text.lines().any(is_place) && text.contains("1 / 2"), "{text}");
    assert!(t.find("0:01       Harbour").0 > alone);
    t.keys("j");
    t.see("2 / 2");
    // It says how many songs of a record were added, not which.
    t.keys("\x1blGaka\x1bh");
    t.until("two of Fields", |text| {
        text.lines()
            .any(|line| line.contains("■ Fields") && line.contains("  2 next"))
    });
    t.keys("\x1bl");
    t.until("the records alone", |text| !text.contains("Places"));
    // Only what the screen has can be switched, and only that is offered.
    t.keys(":toggle ind\t\r\x1bh");
    t.see("Orchard");
    assert!(!t.text().contains("Places"), "{}", t.text());
    t.keys("b\x1bh");
    t.see("Places");
    t.keys(":toggle tabs\r");
    t.see("This screen has no tabs");
    // They need more room than there is here.
    t.keys("N");
    t.see("This screen has no notes");
    settings(&t.home, "hide = [\"index\"]");
    t.until("no index", |text| !text.contains("Places"));
}

#[test]
fn a_song_that_waits_already_shows_itself() {
    let mut t = Term::start("waits", &[music()]);
    // How long it is, and no moment of it.
    let text = t.until("a title", |text| {
        text.lines().any(|line| line.contains("  Harbour  Mina   "))
    });
    assert!(!text.contains("0:00"), "{text}");
    t.keys("G");
    // Its wave comes once the cursor rests, and is more than a line then.
    t.until("a wave", |text| {
        text.lines().any(|line| line.contains('▄') && line.contains('█'))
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

/// Everything ffprobe finds in a file, line by line, and what its sound is.
fn probed(file: &Path) -> (Vec<String>, String) {
    let run = |program: &str, args: &[&str]| {
        let ran = Command::new(program).args(["-v", "error"]).args(args).output().unwrap();
        String::from_utf8(ran.stdout).unwrap()
    };
    let file = file.to_str().unwrap();
    let tags = run(
        "ffprobe",
        &["-show_entries", "stream_tags:format_tags", "-of", "default=nw=1", file],
    );
    let mut tags: Vec<String> = tags.lines().map(String::from).collect();
    tags.sort();
    (
        tags,
        run("ffmpeg", &["-i", file, "-map", "0:a", "-c", "copy", "-f", "md5", "-"]),
    )
}

#[test]
fn songs_get_other_names_and_their_old_ones_back() {
    let home = home("rename");
    let folder = copies(&home, "songs");
    let files = SONGS.map(|(name, ..)| folder.join(name));
    let before = files.each_ref().map(|file| probed(file));
    let mut command = Command::new(BIN);
    command.arg(&folder);
    let mut t = Term::run(home, command);
    t.see("Orchard");
    // The long one plays on while its file changes.
    t.keys("G\re");
    t.see("album by");
    t.keys("\x15Short Way");
    // The arrows and the tab key go through the rows; the third is the album.
    t.keys("\x1b[B\tMe");
    t.see("FieldsMe");
    t.keys("\r");
    t.see("edited");
    let text = t.see("Short Way  Otto");
    assert!(text.contains("FieldsMe"), "{text}");
    let (tags, sound) = probed(&files[3]);
    assert!(tags.iter().any(|tag| tag.ends_with("=Short Way")), "{tags:?}");
    assert_eq!(sound, before[3].1);
    // It was read from the file, and is what the next start knows.
    t.keys("u");
    t.see("Undone");
    t.see("Way  Otto");
    // All of an artist, in files of two kinds.
    t.keys("g:rename artist\r");
    t.see("Mina, 2 songs");
    t.keys("\x15Ada & Bo\r");
    t.see("Mina, 2 songs edited");
    // The record's artist stands below its name.
    t.until("the new name", |text| !text.contains("Mina  "));
    for (file, before) in files.iter().zip(&before).take(2) {
        let (tags, sound) = probed(file);
        assert!(tags.iter().any(|tag| tag.ends_with("=Ada & Bo")), "{tags:?}");
        assert_eq!(sound, before.1);
    }
    t.keys("u");
    t.see("Undone: Mina, 2 songs edited");
    // What was typed by mistake is not written.
    t.keys("ge\x1b[A\x1b[Asoon\r");
    t.see("A date is one like 1970");
    t.keys("\x1b");
    t.until("no form", |text| !text.contains("album by"));
    for (file, before) in files.iter().zip(&before) {
        assert_eq!(probed(file), *before);
    }
    // Quitting waits for what has begun, and drops nothing of it.
    t.keys("ge\x15Port\rq");
    assert!(t.ended().success());
    let (tags, _) = probed(&files[0]);
    assert!(tags.iter().any(|tag| tag.ends_with("=Port")), "{tags:?}");
}

#[test]
fn what_cannot_be_written_stays_as_it_is() {
    let home = home("protected");
    let folder = copies(&home, "songs");
    let file = folder.join("2.flac");
    let mut rights = fs::metadata(&file).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&file, rights).unwrap();
    if fs::OpenOptions::new().write(true).open(&file).is_ok() {
        // Nothing is protected from root, which containers run as.
        return;
    }
    let mut command = Command::new(BIN);
    command.arg(&folder);
    let mut t = Term::run(home, command);
    t.see("Orchard");
    t.keys("g:rename album\r");
    t.see("Tides, 2 songs");
    t.keys("\x15Meadows\r");
    t.see("2.flac stays as it is: Permission denied");
    let text = t.see("Meadows");
    assert!(text.contains("Tides"), "{text}");
    t.keys("u");
    t.see("Undone");
    t.until("the old name", |text| !text.contains("Meadows"));
    // This kind of file cannot be, and a whole folder is not meant.
    t.keys("Gke");
    t.see("The tags of M4A files cannot be edited");
}

/// The name of a song in the queue changes with its file, wherever that lies.
#[test]
fn a_song_from_elsewhere_gets_another_name() {
    let home = home("elsewhere");
    let file = copies(&home, "songs").join("4.opus");
    let mut command = Command::new(BIN);
    command.arg(&file);
    let mut t = Term::run(home, command);
    t.see("Way");
    // Nothing but the screen of the song has it.
    t.keys("f:rename album\r");
    t.see("genre");
    t.keys("\x15Meadows\r");
    t.see("edited");
    t.see("Meadows");
    t.keys("u");
    t.see("Undone");
    t.until("the old name", |text| {
        text.contains("Fields") && !text.contains("Meadows")
    });
}

#[test]
fn songs_go_to_the_trash_and_come_back() {
    let home = home("trash");
    let folder = copies(&home, "songs");
    let mut command = Command::new(BIN);
    command.arg(&folder);
    let mut t = Term::run(home, command);
    let (files, notes) = (t.home.join("data/Trash/files"), t.home.join("data/Trash/info"));
    t.see("Orchard");
    // It is asked first, and escape keeps it.
    t.keys("D");
    t.see("Move to the trash");
    t.keys("\x1b");
    t.until("no question", |text| !text.contains("Move to the trash"));
    assert!(folder.join("1.mp3").exists() && !files.exists());
    // The song that plays goes, and with it what was the last.
    t.keys("G\r");
    t.see("4/4");
    t.keys("D\r");
    t.see("Way moved to the trash");
    t.until("one song less", |text| {
        text.contains("3 songs") || !text.contains("Way  Otto")
    });
    assert!(!folder.join("4.opus").exists() && files.join("4.opus").exists());
    let note = fs::read_to_string(notes.join("4.opus.trashinfo")).unwrap();
    let path = folder.join("4.opus");
    assert!(
        note.starts_with("[Trash Info]\nPath=/") && note.contains("/songs/4.opus\nDeletionDate=20"),
        "{note}"
    );
    // Another file of that name gets another one there.
    fs::copy(music().join("4.opus"), &path).unwrap();
    t.keys("R");
    t.until("both songs", |text| text.contains("1:01") && text.contains("2 songs"));
    t.keys("G:trash album\r");
    t.see("Move to the trash");
    t.keys("\r");
    t.see("2 songs moved to the trash");
    t.until("no such record", |text| !text.contains("Fields"));
    assert!(files.join("4.opus.2").exists() && files.join("3.m4a").exists());
    // Both come back, the last first.
    t.keys("u");
    t.see("Undone: Fields, 2 songs moved to the trash");
    t.see("Orchard");
    assert!(path.exists() && folder.join("3.m4a").exists());
    // Where another one has its place it stays in the trash.
    t.keys("u");
    t.see("4.opus stays as it is: another file has its place");
    fs::remove_file(&path).unwrap();
    t.keys("u");
    t.see("Undone");
    assert!(path.exists());
    let left = |folder: &Path| fs::read_dir(folder).unwrap().count();
    assert_eq!((left(&files), left(&notes)), (0, 0));
}

#[test]
fn the_next_song_plays_when_the_file_of_one_goes() {
    let home = home("trash-next");
    let folder = copies(&home, "songs");
    // A long one before another long one.
    fs::copy(folder.join("4.opus"), folder.join("3.m4a")).unwrap();
    fs::rename(folder.join("3.m4a"), folder.join("3.opus")).unwrap();
    let mut command = Command::new(BIN);
    command.arg(&folder);
    let mut t = Term::run(home, command);
    let trash = t.home.join("data/Trash");
    t.see("Fields");
    t.keys("Gk\r");
    t.see("3/4");
    // What comes before it goes along, but nothing else.
    t.keys("Ga");
    t.see("added");
    t.keys("kD\r");
    t.see("moved to the trash");
    t.until("the next one", |text| text.contains("3/4") && text.contains("/ 1:00"));
    assert!(!folder.join("3.opus").exists() && folder.join("4.opus").exists());
    // What cannot come back does not stand in the way of what can.
    fs::remove_dir_all(&trash).unwrap();
    for _ in 0..2 {
        t.keys("u");
        t.see("3.opus stays as it is: it is no longer in the trash");
        t.keys("j");
        t.until("no message", |text| !text.contains("no longer in the trash"));
    }
    t.keys("u");
    t.see("Undone: Long");
}

#[test]
fn a_whole_folder_is_never_meant() {
    let home = home("whole");
    let folder = copies(&home, "songs");
    let mut command = Command::new(BIN);
    command.arg(&folder);
    let mut t = Term::run(home, command);
    t.see("Orchard");
    // Up from the first record of the index are the places.
    t.keys("\x1bhggk");
    t.keys("D");
    t.see("Choose a song or a record");
    t.keys("e");
    t.see("Choose a song or a record");
    t.keys("x");
    let text = t.see("Add");
    assert!(!text.contains("To the trash"), "{text}");
}

#[test]
fn no_window_is_too_small() {
    let home = home("sizes");
    let folder = with_cover(&home);
    let mut command = Command::new(BIN);
    command.arg(folder);
    let mut t = Term::run(home, command);
    settings(&t.home, ALL);
    t.see("Orchard");
    t.keys("G\r");
    t.see("/ 1:00");
    for view in ["1", "2", "3", "4", "/", "?", "f", "ge", "x"] {
        t.keys(view);
        for (columns, rows) in [
            (200, 60),
            (110, 40),
            (109, 39),
            (80, 24),
            (30, 8),
            (6, 75),
            (9, 3),
            (1, 1),
            (300, 2),
            (2, 100),
        ] {
            t.resize(columns, rows);
            std::thread::sleep(Duration::from_millis(40));
        }
        t.keys("\x1b");
        // Followed at once by a letter it would be another key.
        std::thread::sleep(Duration::from_millis(100));
    }
    t.resize(120, 45);
    t.keys("1");
    t.see("Orchard");
    t.keys("q");
    assert!(t.ended().success());
}

#[test]
fn a_small_song_screen_keeps_audio_facts_beside_the_record() {
    let mut t = Term::start("song-columns", &[music()]);
    t.see("Orchard");
    t.keys("G\r f");
    t.see("Song");
    t.resize(90, 29);
    t.until("two columns of facts", |s| {
        s.lines().any(|r| r.contains("album") && r.contains("Opus"))
    });
    t.resize(142, 61);
    t.keys("S");
    t.see("Tuning");
    t.see("kHz");
    t.see("dB");
}

#[test]
fn a_low_window_still_names_the_song() {
    let mut t = Term::start("low", &[music()]);
    t.see("Orchard");
    // As it is built in: letters four rows high, where there is room for them.
    settings(&t.home, "[pane.title-small]\ntext = \"4x *{title}* | 4x ~{elapsed}~\"");
    t.see("Settings loaded");
    t.keys("G\rf");
    t.see("samples");
    for (columns, rows) in [(60, 20), (60, 18), (46, 16), (40, 12)] {
        t.resize(columns, rows);
        t.until("the song and no more facts", |text| {
            text.contains("Long") && !text.contains("samples")
        });
    }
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

#[test]
fn an_empty_playlist_never_verifies_the_configured_library() {
    let dir = home("empty-playlist");
    let list = dir.join("Missing.m3u8");
    fs::write(&list, "#EXTM3U\ngone.opus\n").unwrap();
    let result = Command::new(BIN)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .arg("--verify")
        .arg(&list)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("Missing.m3u8") && error.contains("no local songs"),
        "{error}"
    );
    assert!(!dir.join("cache").exists());
}

#[test]
fn collections_survive_restart_and_keep_replays_separate() {
    let dir = home("listening");
    let lib = copies(&dir, ".music/songs");
    fs::write(
        dir.join("config/mutty/config.toml"),
        format!("folders = [{lib:?}]\ntheme = \"terminal\"\n{TITLE}[audio]\noutput = \"null\"\n"),
    )
    .unwrap();
    let mut t = Term::run(dir.clone(), Command::new(BIN));
    t.see("Orchard");
    t.keys("G*");
    t.see("Added to favorites");
    t.keys("\r");
    t.see("0:01 / 1:00");
    t.keys("  :seek 20\r");
    t.see("0:21 / 1:00");
    t.keys("\r");
    t.see("0:01 / 1:00");
    t.keys(" :history\r");
    t.see("History");
    t.see("2 songs");
    t.keys(":recent\r");
    t.see("Recently played");
    t.see("1 song");
    t.keys(":favorites\r");
    t.see("Favorites");
    t.keys("q");
    assert!(t.ended().success());
    fs::copy(lib.join("1.mp3"), lib.join("late.mp3")).unwrap();
    let mut t = Term::run(dir, Command::new(BIN));
    t.see("Favorites");
    t.see("1 song");
    t.keys("*");
    t.see("No favorites yet");
    t.keys(":added\r");
    t.see("Recently added");
    t.see("5 songs");
    t.keys("ga");
    t.see("Harbour added");
    t.keys(" ");
    t.see("0:02 / 1:00");
    t.keys(":history\r");
    t.see("2 songs");
}

#[test]
fn favorites_have_a_cell_beside_every_status() {
    let mut t = Term::start("heart-status", &[music()]);
    t.see("Orchard");
    t.keys("G*\r");
    t.see("♥   ▶ Long");
    t.keys("g*a");
    t.see("♥  +1 Harbour");
    t.keys("*");
    t.see("♥     Lantern");
    t.keys("j*v");
    t.see("♥   ● Orchard");
}

#[test]
fn favorites_follow_folders_out_of_the_library_and_back_in() {
    let dir = home("favorite-folders");
    // Keep the terminal's working directory out of the sources under test.
    let lib = copies(&dir, ".music/library");
    let other = dir.join(".music/other");
    fs::create_dir_all(&other).unwrap();
    fs::copy(lib.join("4.opus"), other.join("4.opus")).unwrap();
    let folders = |path: &Path| {
        let text = format!("folders = [{path:?}]\n{TITLE}[audio]\noutput = \"null\"\n");
        fs::write(dir.join("new-config"), text).unwrap();
        fs::rename(dir.join("new-config"), dir.join("config/mutty/config.toml")).unwrap();
    };
    folders(&lib);
    let mut t = Term::run(dir.clone(), Command::new(BIN));
    t.see("Orchard");
    t.keys("g*F");
    t.see("Favorites");
    t.see("1 song");
    t.see("♥");
    folders(&other);
    t.see("No favorites yet");
    folders(&lib);
    t.see("Harbour");
    t.see("1 song");
}

#[test]
fn unreadable_listening_data_survives_an_edit_and_playback_continues() {
    let dir = home("listening-corrupt");
    let file = dir.join("state/mutty/listening");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, b"unknown state").unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(music());
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.keys("G*");
    t.see("Cannot update");
    t.keys("\r");
    t.see("0:01 / 1:00");
    assert_eq!(fs::read(file).unwrap(), b"unknown state");
}

#[test]
fn jumping_between_albums_artists_and_search_results() {
    let mut t = Term::start("library-jumps", &[music()]);
    t.see("Orchard");
    t.keys("g}a");
    t.see("Orchard added");
    t.keys("(a");
    t.see("Harbour added");
    t.keys(")a");
    t.see("Orchard added");
    t.keys("/otto\x1b[1;5F\ra");
    t.see("Way added");
    t.keys("/otto\x1b[1;5H\ra");
    t.see("Orchard added");
}

#[test]
fn editing_a_playlist_preserves_hidden_rows_and_undo_restores_the_bytes() {
    let dir = home("playlist-edit");
    let lib = copies(&dir, "lib");
    let file = lib.join("Set.m3u8");
    let original = "#EXTM3U\n#EXTINF:1,First\n1.mp3\ngone.mp3\n3.m4a\n#EXTINF:1,Last\n1.mp3\n";
    fs::write(&file, original).unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.keys(":pl Set\rG:unlist\r");
    t.see("Removed from Set");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        original.split("#EXTINF:1,Last").next().unwrap()
    );
    t.see("2 songs");
    t.keys("u");
    t.see("Undone: Removed from Set");
    t.see("3 songs");
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    t.keys("GK");
    t.see("Moved in Set");
    t.keys("a");
    t.see("Harbour added");
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .ends_with("gone.mp3\n#EXTINF:1,Last\n1.mp3\n3.m4a\n")
    );
    t.keys(":playlist-name Night Set\r");
    t.see("Named Night Set");
    t.see("Night Set");
    t.keys(":focus places\r:focus library\rG:append Night Set\r");
    t.see("Added to Night Set");
    assert!(fs::read_to_string(&file).unwrap().ends_with("\n4.opus\n"));
    t.keys(":pl Night Set\r");
    t.see("4 songs");
    fs::write(&file, "external.mp3\n").unwrap();
    // Undo and an open question go by what was there when they came up. The list
    // itself is read again after every change, so it can know the new text.
    t.keys("u");
    t.see("playlist changed");
    assert_eq!(fs::read_to_string(&file).unwrap(), "external.mp3\n");
    t.keys(":pl Set\r");
    t.see("Playlist: ");
    t.keys(":trash-playlist\r");
    t.see("Move to the trash");
    fs::write(&file, "another.mp3\n").unwrap();
    t.keys("\r");
    t.see("playlist changed");
    assert_eq!(fs::read_to_string(&file).unwrap(), "another.mp3\n");
}

#[test]
fn trashing_a_playlist_and_undoing_it_updates_the_index() {
    let dir = home("playlist-trash");
    let lib = copies(&dir, "lib");
    let file = lib.join("Set.m3u8");
    fs::write(&file, "1.mp3\n").unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.keys(":pl Set\r:trash-playlist\r");
    t.see("Move to the trash");
    t.keys("\r");
    t.see("Set moved to the trash");
    assert!(!file.exists() && lib.join("1.mp3").exists());
    t.keys(":pl Set\r");
    t.see("No playlist matching");
    t.keys("u");
    t.see("Undone:");
    assert_eq!(fs::read_to_string(&file).unwrap(), "1.mp3\n");
    t.keys(":pl Set\r");
    t.see("Playlist: Set");
}

#[test]
fn save_queue_as_a_new_playlist() {
    let dir = home("save-queue");
    let lib = copies(&dir, "music");
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.keys(":save Nothing\r");
    t.see("The queue is empty");
    t.keys("G\r ga");
    t.see("Harbour added");
    t.keys(":save ../bad\r");
    t.see("Choose a playlist name");
    assert!(!lib.join("bad.m3u8").exists());
    t.keys(":save Late Mix\r");
    t.see("Saved Late Mix");
    let file = lib.join("Playlists/Late Mix.m3u8");
    let saved = fs::read_to_string(&file).unwrap();
    let tracks: Vec<_> = saved
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.rsplit('/').next().unwrap())
        .collect();
    assert_eq!(tracks, ["1.mp3", "2.flac", "3.m4a", "4.opus", "1.mp3"]);
    assert!(
        saved.lines().any(|line| line == "../1.mp3"),
        "expected portable relative path in saved playlist:\n{saved}"
    );
    t.keys("C:save Late Mix\r");
    t.see("already exists");
    assert_eq!(fs::read_to_string(file).unwrap(), saved);
    t.keys(":pl Late Mix\r");
    t.see("Playlist: Late Mix");
    t.see("5 songs");
}

#[test]
fn m3u8_playlists_keep_order_and_resume() {
    let dir = home("m3u8");
    let songs = Folder::new("m3u8-lib");
    let lib = copies(&songs, "music");
    let playlists = lib.join("Playlists");
    fs::create_dir_all(&playlists).unwrap();
    fs::write(
        playlists.join("Late.m3u8"),
        "#EXTM3U\n#PLAYLIST:Late Mix\n#EXTINF:1,Otto - Orchard\n../3.m4a\n../missing.opus\n#EXTINF:1,Mina - Harbour\n../1.mp3\n",
    )
    .unwrap();
    fs::write(
        dir.join("config/mutty/config.toml"),
        format!("folders = [{lib:?}]\ntheme = \"terminal\"\n{TITLE}[audio]\noutput = \"null\"\n"),
    )
    .unwrap();

    let mut t = Term::run(dir.clone(), Command::new(BIN));
    t.see("Orchard");
    // Open Index drawer, step into Playlists, and check exact track order.
    t.keys("\x1bh");
    t.see("Playlists");
    t.see("Late Mix");
    t.keys("k");
    t.until("playlist opens in track order", |screen| {
        let Some(orchard) = screen.rfind("Orchard") else {
            return false;
        };
        let Some(harbour) = screen.rfind("Harbour") else {
            return false;
        };
        screen.contains("2 songs") && screen.contains("2 artists") && orchard < harbour
    });
    // Playing from the playlist plays in playlist order (Orchard 1/2 -> Harbour 2/2).
    t.keys("\r");
    t.see("1/2");
    t.see("Orchard");
    t.keys("q");
    t.ended();

    // Restarting remembers the open playlist once scanned.
    let mut t = Term::run(dir, Command::new(BIN));
    t.until("reopened on playlist", |screen| {
        screen.contains("Late Mix") && screen.contains("2 songs")
    });
    t.keys("q");
    t.ended();
}

#[test]
fn opt_in_lyrics_stay_hidden_until_toggled_and_read_sidecar_lrc() {
    let dir = home("lyrics");
    let songs = Folder::new("lyrics-lib");
    let lib = copies(&songs, "music");
    fs::write(
        lib.join("1.lrc"),
        "[00:00.00]Harbour lights at dusk\n[00:00.50]Waves against the pier\n",
    )
    .unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    // Open full-screen song view on a 120x45 terminal (where lyrics lives in song-text / song-side).
    t.see("Harbour");
    t.keys("\r");
    t.see("1/4");
    t.keys("f");
    t.see("Song");
    // Lyrics stay hidden until explicitly toggled on.
    assert!(
        !t.screen
            .lock()
            .unwrap()
            .screen()
            .contents()
            .contains("Harbour lights at dusk")
    );
    t.keys("L");
    t.see("Harbour lights at dusk");
    t.keys("L");
    t.until("lyrics hidden again", |screen| {
        !screen.contains("Harbour lights at dusk")
    });
    t.keys("q");
    t.ended();
}

mod phone {
    use super::*;
    use std::io;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Sender, channel};
    use std::thread::{sleep, spawn};

    fn serve(
        mut s: std::net::TcpStream,
        which: &str,
        tx: Sender<String>,
        gate: Arc<AtomicBool>,
        swap: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        end: Arc<AtomicBool>,
    ) -> io::Result<()> {
        fn request(s: &mut std::net::TcpStream) -> io::Result<String> {
            let mut len = [0u8; 4];
            s.read_exact(&mut len)?;
            let mut buf = vec![0; usize::from_str_radix(std::str::from_utf8(&len).unwrap(), 16).unwrap()];
            s.read_exact(&mut buf)?;
            Ok(String::from_utf8(buf).unwrap())
        }
        let id = request(&mut s)?;
        s.write_all(b"OKAY")?;
        if id == "host:track-devices" {
            if matches!(which, "unauthorized" | "offline") {
                let row = format!("A\t{which}\n");
                write!(s, "{:04x}{row}", row.len())?;
                return s.read(&mut [0u8]).map(|_| ());
            }
            s.write_all(b"0009A\tdevice\n")?;
            while !stop.load(Ordering::Relaxed) && !swap.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(10));
            }
            if which == "swap" {
                s.write_all(b"0009B\tdevice\n")?;
                return s.read(&mut [0u8]).map(|_| ());
            }
            s.write_all(b"0000")?;
            while swap.load(Ordering::SeqCst) && !stop.load(Ordering::Relaxed) {
                sleep(Duration::from_millis(10));
            }
            s.write_all(b"0009A\tdevice\n")?;
            let _ = s.read(&mut [0u8]);
            return Ok(());
        }
        let cmd = request(&mut s)?;
        if cmd.starts_with("exec:CLASSPATH=") && end.load(Ordering::Relaxed) {
            return s.write_all(b"FAIL0006failed");
        }
        if cmd.starts_with("localabstract:") {
            let _ = tx.send("socket".into());
            while !stop.load(Ordering::Relaxed) && !gate.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(10));
            }
            s.write_all(b"OKAY")?;
            while !end.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                s.write_all(&[0x0f; 3840])?;
                sleep(Duration::from_millis(20));
            }
            drop(s);

            return Ok(());
        }
        s.write_all(b"OKAY")?;
        let file = match which {
            "progressive" => Path::new(env!("CARGO_TARGET_TMPDIR"))
                .join(format!("progressive-{}", std::process::id()))
                .join("growing.wav"),
            "tail-index" => music().join("3.m4a"),
            "phone-cover" => Path::new(env!("CARGO_TARGET_TMPDIR"))
                .join(format!("{which}-{}", std::process::id()))
                .join("cover.mp3"),
            _ => music().join("4.opus"),
        };
        if cmd.starts_with("exec:content query ") {
            match which {
                "denied" => return s.write_all(b"SecurityException\nmutty-done\n"),
                "empty-phone" => return s.write_all(b"No result found.\nmutty-done\n"),
                "interrupted" => return s.write_all(b"Row: 0 _id=42, _data=/storage/0/"),
                _ => {}
            }
            let column = cmd
                .split("--projection _id:")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            let size = fs::metadata(&file)?.len().to_string();
            let value = match column {
                "_data" => "/storage/emulated/0/Music/It's, $1.opus",
                "title" if which == "stale-list" && !end.load(Ordering::Acquire) => "Old catalog",
                "title" => "Cherry, artist=Red\u{1b}🍒",
                "artist" | "album_artist" => "The Trio",
                "album" => "Midnight",
                "_size" => &size,
                "duration" => "60000",
                "track" => "1",
                _ => panic!("{column}"),
            };
            if which == "stale-list" && column == "track" && !end.swap(true, Ordering::SeqCst) {
                let _ = tx.send("pending".into());
                while !gate.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                    sleep(Duration::from_millis(10));
                }
                writeln!(s, "Row: 0 _id=42, {column}={value}\nmutty-done")?;
                let _ = tx.send("released".into());
                return Ok(());
            }
            writeln!(s, "Row: 0 _id=42, {column}={value}")?;
            if which == "prefetch" {
                let second = match column {
                    "_data" => "/storage/emulated/0/Music/next.opus",
                    "title" => "Second track",
                    "track" => "2",
                    _ => value,
                };
                writeln!(s, "Row: 1 _id=43, {column}={second}")?;
            }
            writeln!(s, "mutty-done")?;
        } else if cmd == "sync:" {
            loop {
                let mut h = [0; 8];
                s.read_exact(&mut h)?;
                if &h[..4] == b"DONE" {
                    break;
                }
                let n = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
                let mut bytes = vec![0; n];
                s.read_exact(&mut bytes)?;
                if &h[..4] == b"RECV" {
                    if which == "prefetch" && bytes == b"/storage/emulated/0/Music/next.opus" {
                        let _ = tx.send("fetching next".into());
                    } else {
                        assert_eq!(bytes, b"/storage/emulated/0/Music/It's, $1.opus");
                    }
                    for (i, chunk) in fs::read(&file)?.chunks(65536).enumerate() {
                        if which == "progressive" && i == 16 {
                            let _ = tx.send("held".into());
                            while !gate.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                                sleep(Duration::from_millis(10));
                            }
                        }
                        if which == "short-copy" && i == 1 {
                            return Ok(());
                        }
                        s.write_all(b"DATA")?;
                        s.write_all(&(chunk.len() as u32).to_le_bytes())?;
                        s.write_all(chunk)?;
                    }
                    return s.write_all(b"DONE\0\0\0\0");
                }
            }
            s.write_all(b"OKAY\0\0\0\0")?;
        } else if cmd == "exec:getprop ro.product.model" {
            s.write_all(if id.ends_with(":A") {
                b"DeviceAlpha\n"
            } else {
                b"DeviceBeta\n"
            })?;
        } else if cmd.starts_with("exec:CLASSPATH=") {
            let _ = s.read(&mut [0u8]);
        } else if cmd == "exec:dumpsys media_session" {
            s.write_all(b"active=true\nstate=PlaybackState {state=3, position=4000, speed=1}\nmetadata: size=3, description=RemoteFixture, OtherArtist, Band\n")?;
        } else if cmd.starts_with("exec:cmd media_session") || cmd.starts_with("exec:rm ") {
            let _ = tx.send(format!("{id} {cmd}"));
            if which == "swap" && cmd.starts_with("exec:rm ") {
                // ADB still holds the old transport after the device changed.
                // Keep the response open until the player exits.
                while !stop.load(Ordering::Acquire) {
                    s.write_all(b" ")?;
                    sleep(Duration::from_millis(100));
                }
            }
        }
        Ok(())
    }

    fn exercise(which: &'static str) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = channel();
        let [gate, swap, end, stop] = std::array::from_fn(|_| Arc::new(AtomicBool::new(false)));
        let (g, w, e, done) = (gate.clone(), swap.clone(), end.clone(), stop.clone());
        let server = spawn(move || {
            for s in listener.incoming().flatten() {
                if done.load(Ordering::Relaxed) {
                    break;
                }
                let (t, g, w, d, e) = (tx.clone(), g.clone(), w.clone(), done.clone(), e.clone());
                spawn(move || {
                    let _ = serve(s, which, t, g, w, d, e);
                });
            }
        });
        let finish = |mut t: Term| {
            t.keys("q");
            assert!(t.ended().success());
            stop.store(true, Ordering::Relaxed);
            let _ = std::net::TcpStream::connect(("127.0.0.1", port));
            server.join().unwrap();
        };
        let dir = home(which);
        if which == "phone-cover" {
            cover(&dir.join("art.png"), [40, 90, 190]);
            let made = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-i"])
                .arg(music().join("4.opus"))
                .arg("-i")
                .arg(dir.join("art.png"))
                .args(["-map", "0:a", "-map", "1:v", "-c:v", "copy", "-id3v2_version", "3"])
                .arg(dir.join("cover.mp3"))
                .status()
                .unwrap();
            assert!(made.success());
        }
        if which == "progressive" {
            assert!(
                Command::new("ffmpeg")
                    .args(["-v", "error", "-y", "-i"])
                    .arg(music().join("4.opus"))
                    .arg(dir.join("growing.wav"))
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let lib = copies(&dir, "library");
        let scrcpy = dir.join("scrcpy");
        fs::write(&scrcpy, b"#!/bin/sh\necho scrcpy 5.2\n").unwrap();
        fs::set_permissions(&scrcpy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.join("server.jar"), b"fixture").unwrap();
        settings(
            &dir,
            &format!("desktop=false\n[phone]\nscrcpy_server={:?}\n", dir.join("server.jar")),
        );
        let mut cmd = Command::new(BIN);
        cmd.arg(&lib)
            .env("ANDROID_ADB_SERVER_PORT", port.to_string())
            .env("PATH", &**dir);
        let mut t = Term::run(dir, cmd);
        t.see("Orchard");
        t.keys("\x1bh");
        if matches!(which, "unauthorized" | "offline") {
            let badge = if which == "offline" {
                "offline"
            } else {
                "allow on phone"
            };
            t.see(badge);
            t.keys("P");
            t.see(&format!("Android phone · {badge}"));
            return finish(t);
        }
        t.see("DeviceAlpha");
        t.see("ready");
        t.keys("\x1blG\r");
        t.see("4/4");
        t.keys(" :seek 51%\r");
        t.see("0:30 / 1:00");
        if matches!(
            which,
            "denied" | "empty-phone" | "interrupted" | "progressive" | "tail-index" | "short-copy" | "phone-cover"
        ) {
            t.keys(":phone files\r");
            match which {
                "denied" => t.see("Check media access"),
                "empty-phone" => t.see("No music on the phone"),
                "interrupted" => t.see("Phone music list interrupted"),
                _ => {
                    t.see("Cherry, artist=Red");
                    t.keys("e");
                    t.see("Phone music is read-only");
                    t.keys("\r");
                    match which {
                        "phone-cover" => {
                            let frame = t.see("0:01 / 1:00");
                            let picture = fs::read(t.home.join("art.png")).unwrap();
                            let found = fs::read_dir(t.home.join("cache/mutty/covers"))
                                .into_iter()
                                .flatten()
                                .flatten()
                                .any(|entry| fs::read(entry.path()).is_ok_and(|bytes| bytes == picture));
                            assert!(found, "the phone track's embedded cover was not read");
                            frame
                        }
                        "tail-index" => t.see("0:00 / 0:01"),
                        // Which one stays depends on how far mpv had come.
                        "short-copy" => t.until("what went wrong", |text| {
                            text.contains("Cherry, artist=Red🍒 does not play")
                                || text.contains("Cherry, artist=Red🍒 · ")
                        }),
                        _ => {
                            assert_eq!(rx.recv_timeout(LIMIT).unwrap(), "held");
                            t.see("0:01 / 1:00");
                            t.keys(":seek 75%\r");
                            t.see("0:45 / 1:00");
                            gate.store(true, Ordering::Release);
                            t.see("0:46 / 1:00")
                        }
                    }
                }
            };
            return finish(t);
        }
        if which == "stale-list" {
            assert_eq!(rx.recv_timeout(LIMIT).unwrap(), "pending");
            swap.store(true, Ordering::SeqCst);
            t.see("Phone disconnected");
            t.keys(":focus places\r");
            swap.store(false, Ordering::SeqCst);
            t.see("DeviceAlpha");
            t.keys("P");
            t.see("Cherry, artist=Red");
            gate.store(true, Ordering::Release);
            assert_eq!(rx.recv_timeout(LIMIT).unwrap(), "released");
            t.keys(" ");
            let page = t.see("0:31 / 1:00");
            assert!(
                page.contains("Cherry, artist=Red") && !page.contains("Old catalog"),
                "{page}"
            );
            return finish(t);
        }
        if which == "files" {
            t.keys(":phone files\r");
            t.see("Cherry, artist=Red");
            t.keys("\r");
            t.see("0:01 / 1:00");
            swap.store(true, Ordering::SeqCst);
            t.see("Phone disconnected");
            t.keys(":seek 50%\r");
            t.see("0:30 / 1:00");
            swap.store(false, Ordering::SeqCst);
            t.keys(":focus places\r");
            t.see("DeviceAlpha");
            t.keys(":phone files\r");
            t.see("Midnight");
            return finish(t);
        }
        if which == "undo-late" {
            // It goes on without its phone, from its copy, until another one begins.
            t.keys(":phone files\r");
            t.see("Cherry, artist=Red");
            t.keys("\r");
            t.see("0:01 / 1:00");
            swap.store(true, Ordering::SeqCst);
            t.see("Phone disconnected");
            t.keys(":focus places\rg\x1blg\r");
            t.see("1/4");
            t.keys("u");
            t.see("Undone");
            std::thread::sleep(Duration::from_millis(500));
            let text = t.text();
            assert!(!text.contains("does not") && !text.contains("/ 1:00"), "{text}");
            return finish(t);
        }
        if which == "save-gone" {
            t.keys(":phone files\r");
            t.see("Cherry, artist=Red");
            t.keys("\r");
            t.see("0:01 / 1:00");
            t.keys(":focus places\rg\x1blgjjja");
            t.see("Way added, +1");
            swap.store(true, Ordering::SeqCst);
            t.see("Phone disconnected");
            t.keys("n");
            t.see("Way  Otto");
            t.keys(":save Mix\r");
            t.see("Saved Mix · 1 songs");
            return finish(t);
        }
        if which == "undo-gone" {
            t.keys(":phone files\r");
            t.see("Cherry, artist=Red");
            t.keys("\r");
            t.see("0:01 / 1:00");
            t.keys(":seek 30\r");
            t.see("0:31 / 1:00");
            // A song of this machine waits behind it, and then another one begins.
            t.keys(":focus places\rg\x1blgjjja");
            t.see("Way added, +1");
            t.keys("g\r");
            t.see("1/6");
            swap.store(true, Ordering::SeqCst);
            t.see("Phone disconnected");
            t.keys("u");
            t.see("Undone");
            std::thread::sleep(Duration::from_millis(500));
            let text = t.text();
            assert!(!text.contains("0:3"), "{text}");
            return finish(t);
        }
        if which == "prefetch" {
            t.keys("P");
            t.see("Second track");
            t.keys("g\r");
            t.see("1/2");
            assert_eq!(rx.recv_timeout(LIMIT).unwrap(), "fetching next");
            t.keys("n");
            t.see("2/2");
            t.see("0:01 / 1:00");
            assert!(rx.try_recv().is_err());
            return finish(t);
        }
        end.store(which == "failed", Ordering::Relaxed);
        if which == "stop-live" {
            t.keys(":focus phone\rkj:");
            t.see("Phone ·");
            t.see("start or stop phone audio");
            t.keys("\x1b");
            t.until("phone row", |text| !text.contains("commands"));
            t.keys("\r");
        } else {
            t.keys(":phone\r");
        }
        t.see("Connecting to wired");
        if which == "failed" {
            t.see("Phone audio failed");
        } else {
            assert_eq!(rx.recv_timeout(LIMIT).unwrap(), "socket");
        }
        match which {
            "cancel" => {
                t.keys(":phone stop\r");
                t.see("Phone live audio stopped");
            }
            "local" => {
                t.keys("G\r");
                t.see("0:00 / 1:00");
            }
            _ => {}
        }
        gate.store(true, Ordering::SeqCst);
        if !matches!(which, "cancel" | "local" | "failed") {
            t.see("RemoteFixture");
            t.keys("n");
            assert_eq!(
                rx.recv_timeout(LIMIT).unwrap(),
                "host:transport:A exec:cmd media_session dispatch next"
            );
            match which {
                "swap" => {
                    swap.store(true, Ordering::SeqCst);
                    t.see("Phone disconnected");
                    t.keys("\x1bh");
                    t.see("DeviceBeta");
                }
                "reconnect" => {
                    swap.store(true, Ordering::SeqCst);
                    t.see("Phone disconnected");
                    t.see("0:30 / 1:00");
                    assert!(rx.recv_timeout(LIMIT).unwrap().contains("exec:rm -f"));
                    swap.store(false, Ordering::SeqCst);
                    t.keys(":focus places\r");
                    t.see("DeviceAlpha");
                    super::wired::indexed(&t, 1);
                    super::wired::local(&t);
                    t.keys(":phone\r");
                    assert_eq!(rx.recv_timeout(LIMIT).unwrap(), "socket");
                    t.see("RemoteFixture");
                    t.keys(":phone stop\r");
                    assert!(rx.recv_timeout(LIMIT).unwrap().ends_with("dispatch pause"));
                }
                "eof" => {
                    end.store(true, Ordering::SeqCst);
                    t.see("Phone audio ended");
                }
                _ => {
                    // The local song that waits is not the one that shows.
                    t.resize(48, 36);
                    t.see("‹‹");
                    let heart = t.find("♥");
                    t.click(heart);
                    t.see("Choose local songs for favorites");
                    t.resize(120, 40);
                    t.keys(":phone stop\r");
                    t.see("Phone live audio stopped");
                    assert_eq!(
                        rx.recv_timeout(LIMIT).unwrap(),
                        "host:transport:A exec:cmd media_session dispatch pause"
                    );
                }
            }
        }
        let cleanup = rx.recv_timeout(LIMIT).unwrap();
        assert!(
            cleanup.starts_with("host:transport:A exec:rm -f /data/local/tmp/mutty-"),
            "{cleanup}"
        );
        if which != "local" {
            t.see("0:30 / 1:00");
            t.keys(" ");
            t.see("0:31 / 1:00");
        }
        finish(t);
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn helper_start_failure() {
        exercise("failed");
    }
    #[test]
    fn cancel_during_connect() {
        exercise("cancel");
    }
    #[test]
    fn local_play_during_connect() {
        exercise("local");
    }
    #[test]
    fn resume_after_stop() {
        exercise("stop-live");
    }
    #[test]
    fn stream_ended() {
        exercise("eof");
    }
    #[test]
    fn another_device() {
        exercise("swap");
    }
    #[test]
    fn reconnect_same_serial() {
        exercise("reconnect");
    }
    #[test]
    fn undo_after_unplug_starts_no_other_song() {
        exercise("undo-gone");
        exercise("undo-late");
    }
    #[test]
    fn a_queue_is_saved_once_its_phone_song_is_over() {
        exercise("save-gone");
    }
    #[test]
    fn play_phone_file_after_unplug() {
        exercise("files");
    }
    #[test]
    fn the_upcoming_phone_track_is_fetched_once_in_advance() {
        exercise("prefetch");
    }
    #[test]
    fn reconnect_rejects_an_old_catalog_for_the_same_serial() {
        exercise("stale-list");
    }
    #[test]
    fn a_phone_track_brings_its_embedded_cover() {
        exercise("phone-cover");
    }
    #[test]
    fn inaccessible_phones_explain_why() {
        exercise("unauthorized");
        exercise("offline");
    }
    #[test]
    fn phone_library_errors_and_empty_results() {
        for case in ["denied", "empty-phone", "interrupted", "short-copy"] {
            exercise(case);
        }
    }
    #[test]
    fn seekable_phone_music_starts_before_the_last_bytes() {
        exercise("progressive");
        exercise("tail-index");
    }
}

#[test]
fn portrait_phone_layout_renders_library_and_song_views() {
    let dir = home("portrait-phone");
    let lib = copies(&dir, "music");
    fs::create_dir_all(dir.join("config/mutty")).unwrap();
    fs::write(
        dir.join("config/mutty/config.toml"),
        "touch = \"on\"\n[audio]\noutput = \"null\"\n",
    )
    .unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    t.see("Harbour");
    // Portrait phone dimensions trigger [view.phone] (< 76 cols) with nav and controls.
    t.resize(48, 36);
    t.see("Places");
    t.see("Library");
    t.see("Next");
    t.see("Search");
    t.see("···");

    // Tapping Places opens the full-height Places / Records browser; tapping a
    // record jumps back into Library.
    let places_btn = t.find("Places");
    t.click(places_btn);
    t.see("Favorites");
    t.see("Records");
    let fields = t.find("Fields");
    t.click(fields);
    t.see("Orchard");

    // Tapping a song in touch mode plays immediately on the first tap.
    let orchard = t.find("Orchard");
    t.click(orchard);
    t.see("⏸");

    // Tapping Next shows the dedicated queue page.
    let next_btn = t.find("Next");
    t.click(next_btn);
    t.see("Next");

    // Tapping Search opens search, and tapping a song hit plays it and closes search.
    let search_btn = t.find("Search");
    t.click(search_btn);
    t.see("✕ Search");
    t.keys("Harbour");
    t.see("1 song");
    let prompt = t.find("/Harbour");
    t.click((prompt.0 + 2, prompt.1 + 1));
    t.until("search closed", |text| !text.contains("✕ Search"));
    t.see("⏸");

    // Full-screen portrait song view ([view.song-phone]) with Back and Lyrics.
    t.keys("f");
    t.see("‹ Back");
    t.see("Lyrics");
    t.see("left");
    // Soft-keyboard-open height switches to [view.song-phone-short] and stays readable.
    t.resize(48, 20);
    t.until("short song view", |text| {
        text.contains("‹ Back") && !text.contains("left")
    });
    t.resize(48, 36);
    t.see("left");
    let back = t.find("‹ Back");
    t.click(back);
    t.see("Places");
    t.keys("q");
    assert!(t.ended().success());
}

#[test]
fn the_button_to_play_begins_what_was_queued() {
    let dir = home("touch-queued");
    fs::write(
        dir.join("config/mutty/config.toml"),
        "touch = \"on\"\n[audio]\noutput = \"null\"\n",
    )
    .unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(music());
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.resize(48, 36);
    t.see("···");
    // The cursor goes on to the long one.
    t.keys("Gka");
    t.see("Orchard added, +1");
    let play = t.find("▶");
    t.click(play);
    t.see("⏸");
    t.see("▶ Orchard");
}

#[test]
fn touch_mode_supports_one_tap_play_row_menu_controls_and_direct_scroll() {
    let dir = home("touch-mode");
    let lib = copies(&dir, "music");
    fs::create_dir_all(dir.join("config/mutty")).unwrap();
    fs::write(
        dir.join("config/mutty/config.toml"),
        "touch = \"on\"\n[audio]\noutput = \"null\"\n",
    )
    .unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.resize(48, 36);
    t.see("···");
    t.see("Orchard");

    // Single tap on a song row starts playback immediately.
    let orchard = t.find("Orchard");
    t.click(orchard);
    t.see("⏸");

    // Single tap on the per-row ⋮ button opens the song bottom sheet without
    // leaving the current screen; tapping outside dismisses it.
    let dots = t.find("⋮");
    t.click(dots);
    t.see("Add to queue");
    t.click((4, 1));
    t.until("row menu dismissed", |text| !text.contains("Add to queue"));

    // Single tap on ♥ in the bottom transport bar favorites the playing song.
    let heart = t.find("♥");
    t.click(heart);
    t.see("Added to favorites");

    // Single tap on ··· in controls opens the player bottom sheet.
    let more = t.find("···");
    t.click(more);
    t.see("Shuffle");
    t.see("Quit");
    t.click((4, 1));
    t.until("player menu dismissed", |text| !text.contains("Shuffle"));

    // Touch scrolling over chrome does not change volume, and scrolling over the
    // library list keeps playback intact.
    t.scroll((4, 1), true);
    t.scroll((10, 12), true);
    t.see("⏸");

    t.keys("q");
    assert!(t.ended().success());
}

/// mutty with songs below `lib`, and a folder that it shares.
fn sharing(home: &Arc<Folder>, lib: &Path, shared: &Path) -> Term {
    let text = format!("folders = [{lib:?}]\nsync = {shared:?}\n[audio]\noutput = \"null\"\n");
    fs::write(home.join("config/mutty/config.toml"), text).unwrap();
    Term::run(home.clone(), Command::new(BIN))
}

#[test]
fn favorites_reach_another_device_also_from_before_they_were_shared() {
    let (desk, phone) = (home("sync-desk"), home("sync-phone"));
    let shared = Folder::new("sync-shared");
    let libs = [&desk, &phone].map(|home| copies(home, "songs"));
    for lib in &libs {
        fs::rename(lib.join("1.mp3"), lib.join("Wait...what.mp3")).unwrap();
    }
    let mut command = Command::new(BIN);
    command.arg(&libs[0]);
    let mut t = Term::run(desk.clone(), command);
    t.see("Harbour");
    t.keys("/Harbour\r");
    t.see("songs");
    t.keys("*");
    t.see("Added to favorites");
    t.keys("q");
    assert!(t.ended().success());
    let mut t = sharing(&desk, &libs[0], &shared);
    t.see("Harbour");
    t.keys("q");
    assert!(t.ended().success());
    let mut t = sharing(&phone, &libs[1], &shared);
    t.see("Harbour");
    t.keys("F");
    t.until("the favorite of the other device", |text| {
        text.contains("Harbour") && !text.contains("Orchard")
    });
    t.keys("q");
    assert!(t.ended().success());
    // Taken away here while nothing is shared, it does not come back.
    let mut t = sharing(&desk, &libs[0], Path::new(""));
    t.see("Harbour");
    t.keys("/Harbour\r");
    t.see("songs");
    t.keys("*");
    t.see("Removed from favorites");
    t.keys("q");
    assert!(t.ended().success());
    for (home, lib) in [(&desk, &libs[0]), (&phone, &libs[1])] {
        let mut t = sharing(home, lib, &shared);
        t.see("Harbour");
        t.keys("F");
        t.until("no favorite", |text| !text.contains("Harbour"));
        t.keys("q");
        assert!(t.ended().success());
    }
}

#[test]
fn two_players_of_one_device_share_the_plays_of_both() {
    let home = home("sync-two");
    let shared = Folder::new("sync-two-shared");
    let lib = copies(&home, "songs");
    let mut players = [(); 2].map(|()| sharing(&home, &lib, &shared));
    // A play is there at once, and both players write the one file.
    let files = || fs::read_dir(&*shared).unwrap().map(|file| file.unwrap().path());
    let histories = || files().filter(|file| file.extension().is_some_and(|end| end == "json"));
    let plays = || {
        let text = histories().next().and_then(|file| fs::read_to_string(file).ok());
        text.map_or(0, |text| text.matches(".mp3").count())
    };
    for (t, count) in players.iter_mut().zip(1..) {
        t.see("Harbour");
        t.keys("/Harbour\r");
        t.see("songs");
        t.keys("\r");
        let start = Instant::now();
        while plays() < count {
            assert!(start.elapsed() < LIMIT, "waited for play {count}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    for mut t in players {
        t.keys("q");
        assert!(t.ended().success());
    }
    assert_eq!((histories().count(), plays()), (1, 2));
}

#[test]
fn mutty_ends_when_its_control_socket_is_gone() {
    let mut t = Term::start("no-socket", &[&music().join("4.opus")]);
    t.see("Long");
    let socket = t.home.join("run/mutty.sock");
    assert!(socket.exists());
    fs::remove_file(socket).unwrap();
    t.keys("q");
    assert!(t.ended().success());
}

#[test]
fn a_view_without_a_navigation_bar_keeps_its_panes_in_a_narrow_window() {
    let home = home("narrow-own-view");
    let view = "views = [\"mine\"]\n[view.mine]\nrows = \"1fr 1fr 1\"\ndraw = \"\"\"\nrecords\nqueue\nline\n\"\"\"";
    settings(&home, view);
    let mut command = Command::new(BIN);
    command.arg(music());
    let t = Term::run(home, command);
    t.see("Harbour");
    t.see("Queue empty");
    t.resize(70, 30);
    t.until("the narrow window", |text| {
        text.lines().take(30).all(|line| line.trim_end().chars().count() <= 70) && text.contains("Harbour")
    });
    t.see("Queue empty");
}

#[test]
fn songs_keep_their_order_while_what_comes_next_changes() {
    let home = home("order");
    let mut command = Command::new(BIN);
    // Each is known by how much louder its first tone is.
    for (name, low) in [("1.flac", 0.05), ("2.flac", 0.1), ("3.flac", 0.2)] {
        let song = home.join(name);
        let [first, second] = Sound::TONES;
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(format!(
                "aevalsrc={low}*sin(2*PI*{first}*t)+0.1*sin(2*PI*{second}*t):s={}:d=4:c=stereo",
                Sound::RATE
            ))
            .arg(&song)
            .status();
        assert!(made.unwrap().success());
        command.arg(song);
    }
    settings(&home, "[tuning]\non = true\nstrength = 0\nroom = 0");
    let config = home.join("config/mutty/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(config, text.replace("\"null\"", "\"pcm\"")).unwrap();
    let sound = Sound::of(&home);
    let mut t = Term::run(home, command);
    t.see("1/3");
    t.keys("r");
    // Each time mpv is told anew what comes next, which stays the same.
    let start = Instant::now();
    while sound.0.lock().unwrap().len() < 40 * Sound::RATE {
        assert!(start.elapsed() < 3 * LIMIT, "it stopped");
        t.keys("c");
        std::thread::sleep(Duration::from_millis(7));
    }
    let heard = sound.0.lock().unwrap().clone();
    let mut order: Vec<(i32, usize)> = Vec::new();
    for part in heard.as_chunks::<{ Sound::STRETCH }>().0 {
        let difference = Sound::difference_in(part);
        let song = [-6.02, 0.0, 6.02].iter().position(|d| (difference - d).abs() < 1.5);
        let Some(song) = song.map(|song| song as i32 + 1) else {
            continue;
        };
        match order.last_mut() {
            Some((last, count)) if *last == song => *count += 1,
            _ => order.push((song, 1)),
        }
    }
    assert!(order.len() > 6, "{order:?}");
    for pair in order.windows(2) {
        assert_eq!(pair[1].0, pair[0].0 % 3 + 1, "{order:?}");
    }
    let whole = 4 * Sound::RATE / Sound::STRETCH;
    let (_, passed) = order.split_last().unwrap();
    assert!(passed.iter().all(|(_, count)| count.abs_diff(whole) <= 1), "{order:?}");
}

/// A player with so many songs of a minute, the first of which plays.
fn long_ones(test: &str, more: &str, count: u32) -> Term {
    let home = home(test);
    settings(&home, more);
    let mut command = Command::new(BIN);
    for at in 1..=count {
        let song = home.join(format!("{at}.opus"));
        fs::copy(music().join("4.opus"), &song).unwrap();
        command.arg(song);
    }
    let t = Term::run(home, command);
    t.see(&format!("1/{count}  0:0"));
    t
}

#[test]
fn the_menu_of_the_song_screen_closes_when_another_song_begins() {
    let mut t = long_ones("menu-song-screen", "", 2);
    t.keys("fx");
    t.see("Add to queue");
    t.keys("n");
    t.until("no menu", |text| !text.contains("Add to queue"));
}

#[test]
fn going_back_to_a_song_is_not_another_play() {
    let mut t = Term::start("undo-history", &[music()]);
    t.see("Orchard");
    t.keys("G\r");
    t.see("0:01 / 1:00");
    t.keys("g\r");
    t.see("1/4");
    t.keys("u");
    t.see("Undone");
    t.see("4/4  0:0");
    t.keys(":seek 20\r");
    t.see("0:21 / 1:00");
    t.keys(":history\r");
    t.see("History");
    let plays = |text: &str| text.matches("Long[31m Way").count();
    // In its title and once in the list.
    let text = t.until("the list", |text| text.contains("Harbour"));
    assert_eq!(plays(&text), 2, "{text}");
}

#[test]
fn volume_by_steps_from_outside_counts_every_step() {
    use std::os::unix::net::UnixStream;
    let t = long_ones("ctl-steps", "", 1);
    let socket = t.home.join("run/mutty.sock");
    let down = || {
        let mut s = UnixStream::connect(&socket).unwrap();
        s.write_all(b"volume -5\n").unwrap();
        let mut told = String::new();
        s.read_to_string(&mut told).unwrap();
        assert!(told.contains("ok"), "{told}");
    };
    (0..10).for_each(|_| down());
    t.see("Volume 30%");
}

#[test]
fn a_song_that_does_not_play_is_passed_over_when_one_repeats() {
    let home = home("repeat-broken");
    settings(&home, "");
    let broken = home.join("broken.mp3");
    fs::write(&broken, "this is no music").unwrap();
    let mut command = Command::new(BIN);
    command.args([&music().join("4.opus"), &broken, &music().join("4.opus")]);
    let mut t = Term::run(home, command);
    t.see("1/3  0:0");
    t.keys("rr");
    t.see("repeat one");
    t.keys("n");
    t.see("broken does not play");
    t.see("3/3  0:0");
}

#[test]
fn repeat_goes_on_with_the_first_song_when_the_last_disk_is_away() {
    let home = home("repeat-away");
    let (here, disk, away) = (home.join(".here"), home.join(".disk"), home.join(".gone"));
    for (folder, name) in [(&here, "1.mp3"), (&disk, "4.opus")] {
        fs::create_dir_all(folder).unwrap();
        fs::copy(music().join(name), folder.join(name)).unwrap();
    }
    let text = format!("folders = [{here:?}, {disk:?}]\n{TITLE}[audio]\noutput = \"null\"\n");
    fs::write(home.join("config/mutty/config.toml"), text).unwrap();
    let mut t = Term::run(home, Command::new(BIN));
    t.has_read(&here);
    t.has_read(&disk);
    t.see("Harbour");
    t.see("Long");
    t.keys("r");
    t.see("repeat all");
    t.keys("g\r ");
    t.see("paused");
    t.see("1/2");
    let mut t = t.again_after(&[], || fs::rename(&disk, &away).unwrap());
    t.see("No such file or directory");
    t.see("paused");
    t.keys("n");
    t.see("does not play");
    t.until("the first song", |text| {
        text.contains("1/2") && !text.contains("paused")
    });
    // With one song repeating too.
    t.keys("r ");
    t.see("repeat one");
    t.see("paused");
    t.keys("n");
    t.see("does not play");
    t.until("the first song again", |text| {
        text.contains("1/2") && !text.contains("paused")
    });
}

#[test]
fn a_blind_test_takes_the_volume_of_the_settings() {
    let songs = [
        "1.flac", "2.flac", "3.flac", "4.flac", "5.flac", "6.flac", "7.flac", "8.flac",
    ];
    let (mut t, sound) = tones("ear-volume", &songs, 20, "[tuning]\non = false", "volume = 100", 0);
    t.keys(":blind\r");
    t.see("1 of 32");
    let last = || {
        let heard = sound.0.lock().unwrap();
        let last = heard.last_chunk::<{ Sound::STRETCH }>();
        last.map_or(0., |s| s.iter().fold(0f32, |most, v| most.max(v.abs())))
    };
    sound.until("the passage", &|_| last() > 0.05);
    let config = t.home.join("config/mutty/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(t.home.join("next"), text.replace("volume = 100", "volume = 30")).unwrap();
    fs::rename(t.home.join("next"), config).unwrap();
    sound.until("the lower volume", &|_| (0.0001..0.03).contains(&last()));
}

#[test]
fn a_record_keeps_together_when_a_song_is_edited_from_a_playlist() {
    let dir = home("edit-in-list");
    let lib = dir.join(".lib");
    fs::create_dir_all(&lib).unwrap();
    for (at, title) in ["One", "Two"].iter().enumerate() {
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(music().join("2.flac"))
            .args([
                "-map_metadata",
                "-1",
                "-metadata",
                "artist=Mina",
                "-metadata",
                "album=Pair",
            ])
            .args([
                "-metadata",
                &format!("title={title}"),
                "-metadata",
                &format!("track={}", at + 1),
            ])
            .arg(lib.join(format!("{at}.flac")))
            .status();
        assert!(made.unwrap().success());
    }
    fs::write(lib.join("Set.m3u8"), "#EXTM3U\n0.flac\n").unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(&lib);
    let mut t = Term::run(dir, cmd);
    t.see("Two");
    t.keys(":pl Set\r");
    t.until("the list", |text| !text.contains("Two"));
    t.keys("ge");
    t.see("album by");
    t.keys("\x1b[B\x15Ada\r");
    t.see("edited");
    t.keys(":focus places\rg");
    let text = t.until("both", |text| text.contains("Two") && text.contains("Ada"));
    assert!(!text.contains("2 records"), "{text}");
}

#[test]
fn the_last_song_is_heard_to_its_end() {
    // Silence and then a tone for the last 20 ms, at a rate that is not the usual one.
    let home = home("whole-end");
    let song = home.join("1.flac");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i"])
        .arg("aevalsrc=if(gte(t\\,1.98)\\,0.5*sin(2*PI*1000*t)\\,0):s=44100:d=2:c=stereo")
        .arg(&song)
        .status();
    assert!(made.unwrap().success());
    settings(&home, "[tuning]\non = true\nstrength = 0\nroom = 0");
    let config = home.join("config/mutty/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(config, text.replace("\"null\"", "\"pcm\"")).unwrap();
    let sound = Sound::of(&home);
    let mut command = Command::new(BIN);
    command.arg(song);
    let _t = Term::run(home, command);
    // The tone goes up to a quarter of full scale for 882 samples.
    let heard = || sound.0.lock().unwrap().iter().filter(|v| v.abs() > 0.05).count();
    let start = Instant::now();
    while heard() < 700 {
        assert!(start.elapsed() < LIMIT, "{} samples of the tone", heard());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_song_that_cannot_be_measured_again_plays_as_it_is() {
    let (mut t, sound) = tones("unmeasured", &["1.flac"], 240, "[tuning]\non = true\nbass = 9", "", 0);
    sound.until("bass", &|d| d > 5.);
    fs::remove_file(t.home.join("1.flac")).unwrap();
    t.keys(":bass 3\r");
    t.see("Bass: +3 dB");
    sound.until("the song as it is", &|d| d.abs() < 0.3);
}

#[test]
fn a_pick_waits_until_its_version_was_heard() {
    let songs = [
        "1.flac", "2.flac", "3.flac", "4.flac", "5.flac", "6.flac", "7.flac", "8.flac",
    ];
    let (mut t, _sound) = tones("ear-early", &songs, 20, "[tuning]\non = false", "", 0);
    t.keys(":blind\r");
    t.see("1 of 32");
    std::thread::sleep(Duration::from_millis(600));
    t.keys("l\r");
    std::thread::sleep(Duration::from_millis(600));
    let text = t.text();
    assert!(text.contains("1 of 32"), "{text}");
    // Both are known by now, also right after going back.
    let start = Instant::now();
    while !t.text().contains("2 of 32") {
        assert!(start.elapsed() < LIMIT, "it is never picked");
        t.keys("h\r");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn shuffle_from_outside_counts_every_time() {
    use std::os::unix::net::UnixStream;
    let t = long_ones("ctl-shuffle", "", 2);
    let socket = t.home.join("run/mutty.sock");
    let ask = |what: &[u8]| {
        let mut s = UnixStream::connect(&socket).unwrap();
        s.write_all(what).unwrap();
        let mut told = String::new();
        s.read_to_string(&mut told).unwrap();
        told
    };
    for _ in 0..10 {
        assert!(ask(b"shuffle\n").contains("ok"));
        assert!(ask(b"shuffle\n").contains("ok"));
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        while !ask(b"status\n").contains("\"shuffled\":false") {
            assert!(start.elapsed() < LIMIT, "one of two was not counted");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn a_recipe_goes_with_the_recording_it_was_made_for() {
    let home = home("same-size");
    let lib = home.join("lib");
    fs::create_dir(&lib).unwrap();
    for (name, size) in [("lib/1.wav", 0.01), ("loud.wav", 0.3)] {
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(format!("aevalsrc={size}*sin(2*PI*440*t):s=48000:d=6:c=stereo"))
            .arg(home.join(name))
            .status();
        assert!(made.unwrap().success());
    }
    settings(&home, "[tuning]\non = true");
    let kept = home.join("cache/mutty/tuning");
    // One that was only dropped leaves a shorter file.
    let until_kept = |before: &[u8]| {
        let start = Instant::now();
        loop {
            match fs::read(&kept) {
                Ok(now) if now != before && now.len() >= before.len() => return now,
                _ => assert!(start.elapsed() < LIMIT, "it was not measured"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let mut command = Command::new(BIN);
    command.arg(&lib);
    let t = Term::run(home.clone(), command);
    let quiet = until_kept(&[]);
    t.has_read(&lib);
    let _t = t.again_after(&[&lib], || {
        fs::rename(home.join("loud.wav"), lib.join("1.wav")).unwrap()
    });
    until_kept(&quiet);
}
