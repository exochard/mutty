//! A music player for the Linux terminal that takes its colours from the cover of the current song.

mod analysis;
mod app;
mod art;
mod blind;
mod browser;
mod cache;
mod command;
mod config;
mod control;
mod cover;
mod desktop;
mod disk;
mod dots;
mod edges;
mod engine;
mod files;
mod focus;
#[cfg(test)]
mod folder;
mod form;
mod gallery;
mod layout;
mod library;
mod listening;
mod lyrics;
mod mpv;
mod notes;
mod phone;
mod playlist;
mod prompt;
mod queue;
mod resume;
mod sync;
mod tags;
mod template;
mod term;
mod text;
mod tuning;
mod typed;
mod ui;
mod verify;

use std::io::{ErrorKind, Write, stdout};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use crossterm::execute;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::style::Color;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use app::{App, Msg, Next};
use art::Store;
use config::Source;
use disk::Disk;
use dots::Way;
use engine::Engine;
use gallery::{Gallery, News};

const HELP: &str = "\
mutty plays the music on your disk and takes its colours from the cover of
the current song. Press ? for the keys, and : for everything it can do.

mutty                 your library, or this folder when it holds songs
mutty FOLDER          the songs in a folder
mutty FILE...         play these files

  --theme NAME        use a theme for this run
  --themes            list the themes
  --settings          print the built-in settings, to copy from
  --check             test the terminal, libmpv and the settings
  --ctl COMMAND       control a running player (status, toggle, next, prev, ...)
  --compare FROM..TO FILE DIR
                      write a blind, volume-matched A/B pair (times in seconds)
  --verify            check albums against official release track lengths
  -h, --help
  -V, --version";

#[derive(Default)]
struct Args {
    paths: Vec<PathBuf>,
    theme: Option<String>,
    check: bool,
    ctl: Option<String>,
    verify: bool,
    compare: Option<String>,
}

/// The number, and the commit when `make` built it.
fn version() -> String {
    let number = env!("CARGO_PKG_VERSION");
    match option_env!("MUTTY_BUILD").filter(|build| !build.is_empty()) {
        Some(build) => format!("mutty {number} ({build})"),
        None => format!("mutty {number}"),
    }
}

fn main() -> Result<()> {
    return_memory();
    let Some(args) = parse_args()? else { return Ok(()) };
    if let Some(cmd) = args.ctl {
        return tell(&control::send(&cmd)?);
    }
    let source = Source {
        path: config::path(),
        theme: args.theme,
    };
    if let Some(range) = args.compare {
        let [file, out] = args.paths.as_slice() else {
            bail!("Use --compare FROM..TO FILE NEW_DIRECTORY");
        };
        if args.check || args.verify {
            bail!("Run --compare separately from --check and --verify");
        }
        return tell(&tuning::compare::render(
            file,
            out,
            &range,
            &source.load()?.tuning.taste(),
        )?);
    }
    if args.check {
        return check(&source);
    }
    if args.verify {
        return verify_cli(&source, &args.paths);
    }
    run(source, &args.paths)
}

/// Songs are heard in the background with buffers of some tens of megabytes.
/// glibc learns from them to keep such memory for later, for each thread by
/// itself. With thresholds that are set it goes back to the system.
fn return_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: no other thread is running yet. A value that is refused changes
    // nothing.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 << 10);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 128 << 10);
    }
}

/// `None` when an option has already been answered.
fn parse_args() -> Result<Option<Args>> {
    use lexopt::prelude::*;
    let mut args = Args::default();
    let mut parser = lexopt::Parser::from_env();
    while let Some(arg) = parser.next()? {
        match arg {
            Short('h') | Long("help") => tell(HELP)?,
            Short('V') | Long("version") => tell(&version())?,
            Long("themes") => tell(&config::theme_names().join("\n"))?,
            Long("settings") => tell(config::DEFAULT.trim_end())?,
            Long("compare") => {
                args.compare = Some(parser.value()?.string()?);
                continue;
            }
            Long("check") => {
                args.check = true;
                continue;
            }
            Long("ctl") => {
                args.ctl = Some(parser.value()?.string()?);
                continue;
            }
            Long("verify") => {
                args.verify = true;
                continue;
            }
            Long("theme") => {
                args.theme = Some(parser.value()?.string()?);
                continue;
            }
            Value(path) => {
                args.paths.push(path.into());
                continue;
            }
            _ => return Err(arg.unexpected().into()),
        }
        return Ok(None);
    }
    Ok(Some(args))
}

/// Print lines. Whoever reads them may stop early, as `head` does.
fn tell(lines: &str) -> Result<()> {
    match writeln!(stdout(), "{lines}") {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        written => Ok(written?),
    }
}

fn check(source: &Source) -> Result<()> {
    let settings = source.load()?;
    let own = source.path.exists().then(|| source.path.display().to_string());
    tell(&format!("settings  {}", own.unwrap_or_else(|| "built in".into())))?;
    for folder in &settings.folders {
        let state = if folder.is_dir() { "" } else { "  (not there)" };
        tell(&format!("music     {}{state}", folder.display()))?;
    }
    engine::check_version()?;
    let (major, minor) = mpv::client_api_version();
    tell(&format!("libmpv    client API {major}.{minor}"))?;
    let output = settings.audio.output.as_str();
    engine::check_output(output)?;
    let resolved = engine::default_output(output);
    tell(&format!(
        "sound     {}",
        if resolved.is_empty() { "chosen by mpv" } else { resolved }
    ))?;
    let tuning = match tuning::check() {
        Ok(tuning::Mode::Equalizer) => "equalizer (no LADSPA)",
        Ok(tuning::Mode::Ladspa) => "ladspa",
        Err(_) => "unavailable",
    };
    tell(&format!("tuning    {tuning}"))?;
    let has_dots = settings.pictures.cell() == Way::Dots.cell();
    tell(&format!("pictures  {}", if has_dots { "dots" } else { "blocks" }))?;
    Ok(())
}

fn verify_cli(source: &Source, paths: &[PathBuf]) -> Result<()> {
    let settings = source.load()?;
    let start = start(paths)?;
    let songs: Vec<Arc<library::Song>> = if !start.files.is_empty() {
        start.files.iter().map(|f| library::read_alone(f).into()).collect()
    } else {
        let folders = match start.here {
            Some(here) => vec![here],
            None => settings.folders,
        };
        let (tx, rx) = channel::<library::Scanned>();
        let covers = Arc::new(Store::new(app::cache_folder().join("covers")));
        let disk = Arc::<Disk>::default();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut all = Vec::new();
        for folder in folders {
            let scanner = library::Scanner {
                cache: app::cache_file(&folder),
                covers: covers.clone(),
                folder,
                stop: stop.clone(),
                disk: disk.clone(),
            };
            scanner.run(&tx);
        }
        drop(tx);
        for scanned in rx {
            match scanned.news {
                library::ScanNews::Songs(songs) => all.extend(songs),
                library::ScanNews::Failed(why) => eprintln!("{why}"),
                library::ScanNews::Reading(..) | library::ScanNews::Playlists(_) | library::ScanNews::Replaced(_) => {}
            }
        }
        all
    };
    verify::cli_report(app::cache_folder().join("verify"), &songs)
}

/// What to open first: a folder, or files to play.
struct Start {
    here: Option<PathBuf>,
    files: Vec<PathBuf>,
}

fn start(paths: &[PathBuf]) -> Result<Start> {
    let full = |p: &PathBuf| p.canonicalize().with_context(|| p.display().to_string());
    let paths = paths.iter().map(full).collect::<Result<Vec<_>>>()?;
    match &paths[..] {
        [] => {
            // A folder that holds songs is opened by standing in it. The home
            // folder and git repositories hold unrelated files (test fixtures,
            // tmp), so there bare `mutty` opens the configured library instead.
            let here = std::env::current_dir()
                .ok()
                .filter(|d| std::env::home_dir().as_ref() != Some(d))
                .filter(|d| !d.join(".git").exists());
            Ok(Start {
                here: here.filter(|d| library::holds_songs(d)),
                files: Vec::new(),
            })
        }
        [folder] if folder.is_dir() => Ok(Start {
            here: Some(folder.clone()),
            files: Vec::new(),
        }),
        files => {
            if let Some(folder) = files.iter().find(|f| f.is_dir()) {
                bail!("{} is a folder; open one folder, or files", folder.display());
            }
            let mut expanded = Vec::new();
            for file in files {
                if playlist::is_playlist(file) {
                    let pl = playlist::parse(file)?;
                    expanded.extend(pl.tracks.into_iter().filter(|p| p.is_file()));
                } else {
                    expanded.push(file.clone());
                }
            }
            // An explicit list must never become an implicit library scan.
            if expanded.is_empty() {
                bail!("{}: no local songs found", files[0].display());
            }
            Ok(Start {
                here: None,
                files: expanded,
            })
        }
    }
}

fn run(source: Source, paths: &[PathBuf]) -> Result<()> {
    // Looked at before it is read, so no change in between goes unseen.
    let seen = stamp(&source.path);
    let settings = source.load()?;
    let start = start(paths)?;
    let (tx, rx) = channel();
    let engine = Engine::start(&settings.audio, tx.clone())?;
    watch_signals(tx.clone())?;

    let news = tx.clone();
    let covers = Arc::new(Store::new(app::cache_folder().join("covers")));
    // Without a main loop there is no screen to draw them on.
    let disk = Arc::<Disk>::default();
    let gallery = Gallery::open(covers.clone(), disk.clone(), move |more| {
        let _ = news.send(match more {
            News::Ready => Msg::Ready,
            News::Found(song, art) => Msg::Cover(song, art),
        });
    });
    let screen = ui::Screen::new(gallery);
    let session = term::Session::enter(settings.mouse)?;
    read_input(tx.clone())?;
    watch_settings(source.path.clone(), seen, tx.clone())?;

    let mut app = App::new(settings, source, start.here, engine, covers, disk, tx);
    if start.files.is_empty() {
        app.resume();
    } else {
        app.resume_choices();
        app.play_songs(start.files.iter().map(|f| library::read_alone(f).into()).collect(), 0);
    }
    let shown = show(&mut app, screen, &session, &rx);
    drop(session);
    app.finish();
    let result = shown.and(app.keep_stand(true));
    drop(rx);
    drop(app);
    result
}

/// Draw, wait for something to happen, repeat.
fn show(app: &mut App, mut screen: ui::Screen, session: &term::Session, rx: &Receiver<Msg>) -> Result<()> {
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let mut background = Color::Reset;
    loop {
        session.mouse(app.settings.mouse)?;
        // Before it is drawn, so that what they have to say shows.
        app.tend_desktop();
        let due = app.tend_stand();
        execute!(stdout(), BeginSynchronizedUpdate)?;
        terminal.draw(|frame| screen.draw(frame, app))?;
        // What the cells leave of the window goes with them.
        let wanted = screen.ground(app);
        if std::mem::replace(&mut background, wanted) != wanted {
            session.paint(background)?;
        }
        execute!(stdout(), EndSynchronizedUpdate)?;

        let waits = [due, screen.next_change(app)];
        let until = waits.into_iter().flatten().min().map(|wait| Instant::now() + wait);
        let first = match until {
            Some(until) => rx.recv_timeout(until.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let first = match first {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        // Everything that has already happened goes into one drawing.
        for msg in first.into_iter().chain(rx.try_iter()) {
            match app.update(msg) {
                Next::Go => {}
                Next::ReadCovers => screen.read_covers(),
                Next::Quit => return Ok(()),
                Next::Suspend => {
                    session.suspend()?;
                    background = Color::Reset;
                    // A new one draws everything again. Clearing the old one
                    // would ask the terminal a question that the input thread
                    // takes the answer to.
                    terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
                }
            }
        }
        app.expire_message();
        app.tend_blind();
    }
}

fn read_input(tx: Sender<Msg>) -> Result<()> {
    std::thread::Builder::new().name("input".into()).spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            if tx.send(event.into()).is_err() {
                return;
            }
        }
        // Without a terminal there is nobody left to play for.
        let _ = tx.send(Msg::End);
    })?;
    Ok(())
}

fn watch_signals(tx: Sender<Msg>) -> Result<()> {
    let mut signals = Signals::new([SIGTERM, SIGINT, SIGHUP])?;
    std::thread::Builder::new().name("signals".into()).spawn(move || {
        for _ in signals.forever() {
            if tx.send(Msg::End).is_err() {
                return;
            }
        }
    })?;
    Ok(())
}

/// What tells one state of a file from another.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = path.metadata().ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Say so whenever the settings file changes, appears or goes away.
fn watch_settings(path: PathBuf, mut seen: Stamp, tx: Sender<Msg>) -> Result<()> {
    std::thread::Builder::new().name("settings".into()).spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let now = stamp(&path);
            if now != seen && tx.send(Msg::Settings).is_err() {
                return;
            }
            seen = now;
        }
    })?;
    Ok(())
}
