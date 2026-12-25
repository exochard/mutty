//! A music player for the terminal.

mod analysis;
mod app;
mod browser;
mod command;
mod config;
mod cover;
mod desktop;
mod engine;
mod gallery;
mod layout;
mod library;
mod mpv;
mod notes;
mod pictures;
mod queue;
mod resume;
mod template;
mod term;
mod text;
mod ui;

use std::io::stdout;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use crossterm::execute;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Size;
use ratatui::style::Color;
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Capability, Picker, ProtocolType};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use app::{App, Msg, Next};
use config::{Paint, Source};
use engine::Engine;
use gallery::Gallery;
use library::Song;
use pictures::Pictures;

const HELP: &str = "\
mutty plays music in the terminal.

mutty                 your library, or this folder when it holds songs
mutty FOLDER          the songs in a folder
mutty FILE...         play these files

  --theme NAME        use a theme for this run
  --themes            list the themes
  --settings          print the built-in settings, to copy from
  --check             test the terminal, libmpv and the settings
  -h, --help
  -V, --version";

#[derive(Default)]
struct Args {
    paths: Vec<PathBuf>,
    theme: Option<String>,
    check: bool,
}

fn main() -> Result<()> {
    let Some(args) = parse_args()? else { return Ok(()) };
    let source = Source {
        path: config::path(),
        theme: args.theme,
    };
    if args.check {
        return check(&source);
    }
    run(source, &args.paths)
}

/// `None` when an option has already been answered.
fn parse_args() -> Result<Option<Args>> {
    use lexopt::prelude::*;
    let mut args = Args::default();
    let mut parser = lexopt::Parser::from_env();
    while let Some(arg) = parser.next()? {
        match arg {
            Short('h') | Long("help") => println!("{HELP}"),
            Short('V') | Long("version") => println!("mutty {}", env!("CARGO_PKG_VERSION")),
            Long("themes") => println!("{}", config::theme_names().join("\n")),
            Long("settings") => print!("{}", config::DEFAULT),
            Long("check") => {
                args.check = true;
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

fn check(source: &Source) -> Result<()> {
    let settings = source.load()?;
    let own = source.path.exists().then(|| source.path.display().to_string());
    println!("settings  {}", own.unwrap_or_else(|| "built in".into()));
    for folder in &settings.folders {
        let state = if folder.is_dir() { "" } else { "  (not there)" };
        println!("music     {}{state}", folder.display());
    }
    engine::check_version()?;
    let (major, minor) = mpv::client_api_version();
    println!("libmpv    client API {major}.{minor}");
    let output = settings.audio.output.as_str();
    engine::check_output(output)?;
    println!("sound     {}", if output.is_empty() { "chosen by mpv" } else { output });
    let picker = ask_terminal().unwrap_or_else(|_| Picker::halfblocks());
    let mut pictures = pictures(&picker);
    pictures.set_way(settings.pictures);
    let way = if pictures.are_placed() { "kitty" } else { "blocks" };
    println!("covers    {way}");
    println!("large     {}", if has_large_text(&picker) { "yes" } else { "no" });
    Ok(())
}

/// What the terminal can show, in its own words.
fn ask_terminal() -> Result<Picker, ratatui_image::errors::Errors> {
    Picker::from_query_stdio_with_options(QueryStdioOptions {
        text_sizing_protocol: true,
        ..QueryStdioOptions::default()
    })
}

fn has_large_text(picker: &Picker) -> bool {
    // tmux passes the question on, but not the large letters.
    std::env::var_os("TMUX").is_none() && picker.capabilities().contains(&Capability::TextSizingProtocol)
}

fn pictures(picker: &Picker) -> Pictures {
    let cell = Size::new(picker.font_size().width, picker.font_size().height);
    Pictures::new(picker.protocol_type() == ProtocolType::Kitty, cell)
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
            // folder holds everything, so there it means the library.
            let here = std::env::current_dir()
                .ok()
                .filter(|d| std::env::home_dir().as_ref() != Some(d));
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
            Ok(Start {
                here: None,
                files: files.to_vec(),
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

    // The terminal answers this at once, or is one that shows no pictures.
    let picker = ask_terminal().unwrap_or_else(|_| Picker::halfblocks());
    let news = tx.clone();
    // Without a main loop there is no screen to draw them on.
    let gallery = Gallery::open(move || drop(news.send(Msg::Ready)));
    let screen = ui::Screen::new(pictures(&picker), gallery);
    let session = term::Session::enter(settings.mouse)?;
    read_input(tx.clone())?;
    watch_settings(source.path.clone(), seen, tx.clone())?;

    let mut app = App::new(settings, source, start.here, engine, has_large_text(&picker), tx);
    if start.files.is_empty() {
        app.resume();
    } else {
        app.play_songs(start.files.iter().map(|f| song(f).into()).collect(), 0);
    }
    let shown = show(&mut app, screen, &session, &rx);
    shown.and(app.keep_stand(true))
}

/// A file named on the command line, which stands for itself when unreadable.
fn song(file: &Path) -> Song {
    let within = file.ancestors().nth(2).unwrap_or(file);
    library::read_song(file, within).unwrap_or_else(|| library::by_place(file, within))
}

/// Draw, wait for something to happen, repeat.
fn show(app: &mut App, mut screen: ui::Screen, session: &term::Session, rx: &Receiver<Msg>) -> Result<()> {
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let mut background = Color::Reset;
    loop {
        let wanted = match app.settings.theme.background {
            Paint::Fixed(color) => color,
            // The shade of a record comes out of the dark.
            Paint::Cover => Color::Rgb(0, 0, 0),
        };
        if std::mem::replace(&mut background, wanted) != wanted {
            session.paint(background)?;
        }
        session.mouse(app.settings.mouse)?;
        // Before it is drawn, so that what they have to say shows.
        app.tend_desktop();
        let due = app.tend_stand();
        execute!(stdout(), BeginSynchronizedUpdate)?;
        terminal.draw(|frame| screen.draw(frame, app))?;
        let trouble = screen.hang(&mut stdout())?;
        execute!(stdout(), EndSynchronizedUpdate)?;
        if let Some(why) = trouble {
            app.complain(why);
            continue;
        }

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
                    screen.forget();
                }
            }
        }
        app.expire_message();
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
