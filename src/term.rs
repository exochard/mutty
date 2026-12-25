//! Taking the terminal over and giving it back, however mutty ends.

use std::cell::Cell;
use std::fs::OpenOptions;
use std::io::{self, Write, stdout};
use std::os::fd::AsRawFd;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, window_size};
use ratatui::layout::Size;
use ratatui::style::Color;

static TAKEN: AtomicBool = AtomicBool::new(false);
/// Whether the window has a background of ours, and what gives it back its own.
static PAINTED: AtomicBool = AtomicBool::new(false);
const UNPAINT: &[u8] = b"\x1b]111\x1b\\";
/// The real stderr while the terminal is ours, or -1.
static STDERR: AtomicI32 = AtomicI32::new(-1);

thread_local! {
    /// Whether this thread is inside [`contain`].
    static CONTAINED: Cell<bool> = const { Cell::new(false) };
}

/// Run code that a damaged file may trip up; `None` when it did.
pub fn contain<T>(work: impl FnOnce() -> T) -> Option<T> {
    CONTAINED.set(true);
    let result = std::panic::catch_unwind(AssertUnwindSafe(work));
    CONTAINED.set(false);
    result.ok()
}

/// While this lives the terminal is ours. Dropping it puts everything back. So
/// does a panic on any thread, unless it is contained, and ends the program:
/// half a player that goes on drawing would hide what went wrong.
pub struct Session {
    mouse: Cell<bool>,
}

impl Session {
    pub fn enter(mouse: bool) -> io::Result<Self> {
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            if CONTAINED.get() {
                return;
            }
            leave();
            report(panic);
            // SAFETY: ends the process at once, without waiting for a thread
            // that may be stuck behind the one that failed.
            unsafe { libc::_exit(101) };
        }));
        let session = Session {
            mouse: Cell::new(mouse),
        };
        session.resume()?;
        Ok(session)
    }

    pub fn resume(&self) -> io::Result<()> {
        TAKEN.store(true, Ordering::SeqCst);
        quiet_stderr();
        enable_raw_mode()?;
        execute!(stdout(), EnterAlternateScreen, Hide, EnableBracketedPaste)?;
        if self.mouse.get() {
            execute!(stdout(), EnableMouseCapture)?;
        }
        Ok(())
    }

    /// Take the mouse or leave it to the terminal.
    pub fn mouse(&self, wanted: bool) -> io::Result<()> {
        match (self.mouse.replace(wanted), wanted) {
            (false, true) => execute!(stdout(), EnableMouseCapture),
            (true, false) => execute!(stdout(), DisableMouseCapture),
            _ => Ok(()),
        }
    }

    /// Give the window the theme's background out to its very edge, beyond the
    /// cells. Terminals that cannot do this ignore it.
    pub fn paint(&self, background: Color) -> io::Result<()> {
        let mut out = stdout();
        if let Color::Rgb(r, g, b) = background {
            PAINTED.store(true, Ordering::SeqCst);
            write!(out, "\x1b]11;rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\")?;
        } else if PAINTED.swap(false, Ordering::SeqCst) {
            out.write_all(UNPAINT)?;
        }
        out.flush()
    }

    /// Pixels of a cell, going by the size of the window.
    pub fn cell() -> Option<Size> {
        let window = window_size().ok()?;
        let cell = Size {
            width: window.width.checked_div(window.columns)?,
            height: window.height.checked_div(window.rows)?,
        };
        Some(cell).filter(|cell| cell.width > 0 && cell.height > 0)
    }

    /// Hand the terminal to the shell and stop until it hands it back.
    pub fn suspend(&self) -> io::Result<()> {
        leave();
        // SAFETY: plain signals. The group's copy is ignored here, because
        // another thread could take it after this one is drawing again; the
        // raised copy stops the process before `raise` returns.
        unsafe {
            let before = libc::signal(libc::SIGTSTP, libc::SIG_IGN);
            libc::kill(0, libc::SIGTSTP);
            libc::signal(libc::SIGTSTP, before);
            libc::raise(libc::SIGTSTP);
        }
        self.resume()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        leave();
    }
}

fn leave() {
    if !TAKEN.swap(false, Ordering::SeqCst) {
        return;
    }
    // The terminal may be gone already, and there is nobody left to tell.
    if PAINTED.swap(false, Ordering::SeqCst) {
        let _ = stdout().write_all(UNPAINT);
    }
    let _ = execute!(
        stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
    let _ = stdout().flush();
    let kept = STDERR.swap(-1, Ordering::SeqCst);
    if kept >= 0 {
        // SAFETY: `quiet_stderr` left this descriptor open and to us alone.
        unsafe {
            libc::dup2(kept, libc::STDERR_FILENO);
            libc::close(kept);
        }
    }
}

/// What libraries print to the terminal goes nowhere: audio drivers write their
/// own warnings to stderr, which would scroll the screen. A stderr that leads
/// elsewhere is left alone.
fn quiet_stderr() {
    // SAFETY: isatty only inspects the descriptor.
    if unsafe { libc::isatty(libc::STDERR_FILENO) } != 1 {
        return;
    }
    let Ok(null) = OpenOptions::new().write(true).open("/dev/null") else {
        return;
    };
    // SAFETY: both descriptors are open. The copy stays open until `leave`
    // takes it out of `STDERR` and closes it.
    unsafe {
        let kept = libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 3);
        if kept >= 0 {
            libc::dup2(null.as_raw_fd(), libc::STDERR_FILENO);
            STDERR.store(kept, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contained_panic_costs_its_result_only() {
        assert_eq!(contain(|| 1), Some(1));
        assert_eq!(contain(|| -> i32 { panic!("damaged file") }), None);
        assert!(!CONTAINED.get());
    }
}
