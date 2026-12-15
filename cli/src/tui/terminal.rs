//! Real terminal: TTY check, raw mode / alternate screen guard, event loop.
//!
//! [`TerminalGuard::enter`] refuses to start without a TTY, then enables raw
//! mode and the alternate screen. The terminal is restored when the guard is
//! dropped (normal return, `?`, unwinding panic) and by the panic hook that
//! `ratatui::try_init` installs (restores before the panic message prints).

use std::io::{self, IsTerminal};

use anyhow::{Context as _, bail};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event};

use super::app::{App, Effect, Screen};

/// Checks that both stdin and stdout are terminals.
///
/// # Errors
///
/// Explains which stream is not a TTY and points to the non-interactive
/// forms (`--select`, `--list`, `--json`, `--dry-run`).
pub fn check_tty(stdin_is_tty: bool, stdout_is_tty: bool) -> anyhow::Result<()> {
    let stream = match (stdin_is_tty, stdout_is_tty) {
        (true, true) => return Ok(()),
        (false, true) => "stdin is",
        (true, false) => "stdout is",
        (false, false) => "stdin and stdout are",
    };
    bail!(
        "interactive mode needs a terminal but {stream} not a TTY; without one, use --select \
         (with --dry-run, --yes or --confirm), --list or --json; see --help"
    )
}

/// [`check_tty`] on the process streams.
///
/// # Errors
///
/// See [`check_tty`].
pub fn ensure_tty() -> anyhow::Result<()> {
    check_tty(io::stdin().is_terminal(), io::stdout().is_terminal())
}

/// Owns the terminal while the TUI runs; restores it on drop.
pub struct TerminalGuard {
    terminal: DefaultTerminal,
}

impl TerminalGuard {
    /// Checks for a TTY, then enters raw mode and the alternate screen.
    ///
    /// # Errors
    ///
    /// No TTY, or the terminal cannot be set up (it is restored first).
    pub fn enter() -> anyhow::Result<Self> {
        ensure_tty()?;
        match ratatui::try_init() {
            Ok(terminal) => Ok(Self { terminal }),
            Err(err) => {
                ratatui::restore();
                Err(err).context("cannot set up the terminal")
            }
        }
    }

    /// The underlying ratatui terminal.
    pub fn terminal(&mut self) -> &mut DefaultTerminal {
        &mut self.terminal
    }

    /// Draws `app` once (e.g. after each progress line while running).
    ///
    /// # Errors
    ///
    /// Terminal write failure.
    pub fn draw<S: Screen>(&mut self, app: &mut App<S>) -> anyhow::Result<()> {
        self.terminal
            .draw(|frame| app.render(frame))
            .context("cannot draw the terminal")?;
        Ok(())
    }

    /// Draws and feeds key events to `app` until a key returns an effect
    /// other than [`Effect::Continue`]. Resizes redraw.
    ///
    /// # Errors
    ///
    /// Terminal read or write failure.
    pub fn run<S: Screen>(&mut self, app: &mut App<S>) -> anyhow::Result<Effect> {
        loop {
            self.draw(app)?;
            if let Event::Key(key) = event::read().context("cannot read terminal events")? {
                let effect = app.handle_key(key);
                if effect != Effect::Continue {
                    return Ok(effect);
                }
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_without_a_tty() {
        assert!(check_tty(true, true).is_ok());
        let err = check_tty(false, true).unwrap_err().to_string();
        assert!(err.contains("stdin is not a TTY"), "{err}");
        assert!(err.contains("--list"), "{err}");
        let err = check_tty(true, false).unwrap_err().to_string();
        assert!(err.contains("stdout is not a TTY"), "{err}");
        let err = check_tty(false, false).unwrap_err().to_string();
        assert!(err.contains("stdin and stdout are not"), "{err}");
    }
}
