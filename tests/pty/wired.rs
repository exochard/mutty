//! Interactive desktop check. The operator handles the cable and confirms what is audible.

use super::*;
use std::sync::mpsc;
use std::thread;

fn answer(prompt: &str) -> String {
    println!("{prompt}");
    let mut line = String::new();
    assert!(
        std::io::stdin().read_line(&mut line).unwrap() > 0,
        "needs an interactive terminal"
    );
    line.trim().to_owned()
}

#[test]
fn confirmation_requires_an_explicit_answer() {
    let mut replies = ["", "maybe", "Y"].into_iter();
    assert!(confirmed(|| replies.next().unwrap().to_owned()));
    assert!(!confirmed(|| "no".to_owned()));
}

fn confirmed(mut reply: impl FnMut() -> String) -> bool {
    loop {
        match reply().trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => println!("Please type y or n, then press Enter."),
        }
    }
}

fn ask(question: &str) -> bool {
    confirmed(|| answer(&format!("{question} [y/n]")))
}

fn adb(args: &[&str]) -> String {
    let result = Command::new("adb").args(args).output().unwrap();
    assert!(
        result.status.success(),
        "ADB failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}

fn handset() -> String {
    let devices = adb(&["devices", "-l"]);
    let rows: Vec<_> = devices.lines().skip(1).filter(|s| !s.trim().is_empty()).collect();
    assert!(
        rows.len() == 1 && rows[0].contains(" usb:") && rows[0].split_whitespace().nth(1) == Some("device"),
        "Connect one authorized USB handset"
    );
    rows[0].split_whitespace().next().unwrap().to_owned()
}

struct Monitor(Child);

impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Read only the desktop playback monitor. Keep timestamps, never the audio.
fn onset(t: &mut Term, key: &str, action: &str) {
    let mut monitor = Monitor(
        Command::new("parec")
            .args([
                "--device=@DEFAULT_MONITOR@",
                "--raw",
                "--format=s16le",
                "--rate=48000",
                "--channels=2",
                "--latency-msec=10",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stream = monitor.0.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut frame = [0; 1920];
        while stream.read_exact(&mut frame).is_ok() {
            let sound = frame
                .as_chunks::<2>()
                .0
                .iter()
                .any(|s| i16::from_le_bytes(*s).unsigned_abs() > 32);
            if send.send((Instant::now(), sound)).is_err() {
                break;
            }
        }
    });
    let opened = Instant::now();
    let mut quiet = opened;
    loop {
        let (at, sound) = receive.recv_timeout(LIMIT).expect("No desktop monitor samples");
        assert!(
            at.duration_since(opened) < LIMIT,
            "Desktop did not fall quiet before {action}"
        );
        if sound {
            quiet = at;
        }
        if at.duration_since(quiet) >= Duration::from_millis(250) {
            break;
        }
    }
    let start = Instant::now();
    t.keys(key);
    loop {
        let (at, sound) = receive.recv_timeout(LIMIT).expect("Monitor stopped");
        assert!(
            at.duration_since(start) < LIMIT,
            "No output after {action}\n{}",
            t.text()
        );
        if sound && at >= start {
            println!("{action} to first non-silent desktop monitor block: {:.1?}", at - start);
            return;
        }
    }
}

pub(super) fn local(t: &Term) {
    t.until("local position", |s| s.contains("paused") && s.contains("0:30 / 1:00"));
    thread::sleep(Duration::from_secs(1));
    assert!(t.text().contains("0:30 / 1:00"), "Local position advanced");
    println!("Local track paused at 0:30");
}

pub(super) fn indexed(t: &Term, count: usize) {
    let count = count.to_string();
    t.until("phone count", |s| {
        s.lines().any(|line| {
            line.split_once("Phone music")
                .and_then(|(_, tail)| tail.split_whitespace().next())
                == Some(count.as_str())
        })
    });
}

#[test]
#[ignore = "requires an authorized handset, a desktop playback monitor and a cable operator"]
fn wired_android() {
    run(true);
}

#[test]
#[ignore = "requires an authorized handset, a desktop playback monitor and a cable operator"]
fn wired_listening() {
    run(false);
}

fn run(full: bool) {
    let serial = handset();
    let model = adb(&["-d", "shell", "getprop", "ro.product.model"]);
    let pulse = std::env::var("PULSE_SERVER")
        .unwrap_or_else(|_| format!("unix:{}/pulse/native", std::env::var("XDG_RUNTIME_DIR").unwrap()));
    let rows = adb(&[
        "-d",
        "shell",
        "content query --uri content://media/external/audio/media --projection _id --where 'is_music=1'",
    ]);
    let count = rows.lines().filter(|s| s.starts_with("Row: ")).count();
    assert!(count > 0 || rows == "No result found.", "MediaStore query failed");
    println!("Android reports {count} music files. Silence other desktop apps and set a comfortable volume.");
    println!("This run uses mutty’s normal volume. Lower the desktop volume before starting.");
    answer("Start a playlist on the phone. Press Enter when playing.");
    let dir = home(if full { "wired" } else { "wired-listening" });
    let lib = copies(&dir, "library");
    fs::write(
        dir.join("config/mutty/config.toml"),
        format!("folders = [{lib:?}]\ntheme = \"terminal\"\ndesktop = false\n{TITLE}[audio]\noutput = \"pulse\"\n"),
    )
    .unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg(lib)
        .env("PULSE_SERVER", pulse)
        .env("ANDROID_ADB_SERVER_PORT", "5037");
    let mut t = Term::run(dir, cmd);
    t.see("Orchard");
    t.keys("\x1bh");
    t.see(&model);
    if full {
        t.keys("\x1blG\r");
        t.see("0:01 / 1:00");
        t.keys(" :seek 51%\r");
        local(&t);
    }
    onset(&mut t, ":phone\r", "Live start");
    t.see("live");
    let live_clear = ask("Is the live phone audio clear and loud enough on the desktop?");
    if full {
        t.keys(" ");
        t.until("paused live", |s| {
            s.lines().any(|l| l.contains("paused") && l.contains("live"))
        });
        onset(&mut t, " ", "Live resume");
        for (key, action) in [("n", "Next"), ("p", "Previous")] {
            t.keys(key);
            assert!(
                ask(&format!("Did {action} work on the phone and speakers?")),
                "{action} failed"
            );
        }
        t.keys(":focus places\r");
        t.see(&model);
        println!("Unplug the phone now. Leave it unplugged until prompted.");
        while t.text().contains(&model) {
            assert!(t.child.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(20));
        }
        local(&t);
        t.keys(":focus places\r");
        println!("Reconnect the same phone now and unlock it.");
        while !t.text().contains(&model) {
            assert!(t.child.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(20));
        }
        let ready = Instant::now();
        if count > 0 {
            indexed(&t, count);
            println!(
                "Phone ready to {count} indexed songs on screen: {:.1?}",
                ready.elapsed()
            );
        }
        assert!(serial == handset(), "Different phone reconnected");
        local(&t);
        t.keys(":phone\r");
        t.see("Playing live audio");
    }
    t.keys(":phone stop\r");
    t.see("Phone live audio stopped");
    if full {
        local(&t);
        t.keys(" ");
        t.see("0:31 / 1:00");
        t.keys(" ");
        t.see("paused");
    } else if count > 0 {
        t.keys(":focus places\r");
        indexed(&t, count);
    }
    let mut files_clear = None;
    t.keys("P");
    if count == 0 {
        t.see("No music on the phone");
        println!("No stored songs. File playback and seeking remain untested.");
    } else {
        t.see("Phone music");
        thread::sleep(Duration::from_millis(500));
        t.keys("g");
        onset(&mut t, "\r", "First phone file Enter");
        t.keys(":seek 50%\r");
        assert!(ask("Did the song seek and continue audibly?"), "Connected seek failed");
        files_clear = Some(ask("Is the stored file clear and loud enough on the desktop?"));
        t.keys(":focus places\r");
        t.see(&model);
        answer("Unplug now, then press Enter.");
        t.until("phone removed", |s| !s.contains(&model));
        t.keys(":seek 25%\r");
        assert!(ask("Did the unplugged track seek and play?"), "Unplugged seek failed");
        println!("Stored file played and sought after disconnect.");
    }
    t.keys("q");
    assert!(t.ended().success());
    println!("Live audio clear and loud enough: {live_clear}");
    if let Some(clear) = files_clear {
        println!("Stored audio clear and loud enough: {clear}");
    }
    assert!(
        live_clear && files_clear != Some(false),
        "Audio quality needs investigation"
    );
}
