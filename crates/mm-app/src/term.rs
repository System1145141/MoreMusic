//! Terminal lifecycle: raw mode, alternate screen, panic-safe restoration.

use std::io::{self, Stdout};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

/// Terminal handle that restores the console on drop or panic.
pub struct TermGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    restored: bool,
}

impl TermGuard {
    /// Enter raw mode + alternate screen and build the ratatui terminal.
    ///
    /// Any failure after `enable_raw_mode` rolls the console back: without
    /// this, a terminal that rejects the alternate-screen/mouse escape or whose
    /// size probe fails would leave the user's shell in raw mode (or on the
    /// alternate screen) for the rest of the session.
    pub fn enter(mouse: bool) -> io::Result<Self> {
        enable_raw_mode()?;
        let setup = (|| -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
            let mut out = io::stdout();
            if mouse {
                execute!(out, EnterAlternateScreen, EnableMouseCapture, Hide)?;
            } else {
                execute!(out, EnterAlternateScreen, Hide)?;
            }
            Terminal::new(CrosstermBackend::new(out))
        })();
        let terminal = match setup {
            Ok(terminal) => terminal,
            Err(err) => {
                restore_console();
                return Err(err);
            }
        };
        install_panic_hook();
        Ok(Self {
            terminal,
            restored: false,
        })
    }

    /// The underlying ratatui terminal.
    pub fn terminal(&mut self) -> &mut Terminal<CrosstermBackend<Stdout>> {
        &mut self.terminal
    }

    /// Restore the console. Idempotent.
    pub fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            Show,
            LeaveAlternateScreen,
            DisableMouseCapture
        );
        let _ = self.terminal.show_cursor();
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Best-effort restoration through stdout when no `TermGuard` can be used
/// (failed setup or a panic unwinding).
fn restore_console() {
    let _ = disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        Show,
        LeaveAlternateScreen,
        DisableMouseCapture
    );
}

/// Toggle mouse capture at runtime (Settings row `ui.mouse`).
///
/// Only the escape sequence is sent: raw mode, alternate screen or the panic
/// restore path are untouched, and turning capture off keeps
/// `DisableMouseCapture` in the restore path idempotent.
pub fn set_mouse_capture(enabled: bool) -> io::Result<()> {
    let mut out = io::stdout();
    if enabled {
        execute!(out, EnableMouseCapture)
    } else {
        execute!(out, DisableMouseCapture)
    }
}

/// Make a crash leave the terminal usable.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_console();
        previous(info);
    }));
}
