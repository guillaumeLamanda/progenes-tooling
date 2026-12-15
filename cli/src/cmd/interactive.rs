//! Terminal session of interactive commands, injectable for tests.
//!
//! A handler asks [`Context::ui`](super::Context) for a [`Ui`]: the real one
//! ([`RealUiProvider`]) owns the terminal and watches signals; tests use
//! [`ScriptedUi`] (a `TestBackend` and a queue of scripted inputs) or [`NoUi`]
//! (no terminal, like a pipe).
//!
//! # Signals
//!
//! While a [`RealUi`] is open, SIGINT, SIGTERM and SIGHUP do not kill the
//! process: `signal-hook` stores the signal number in an atomic, and
//! - [`Ui::next_input`] (browsing) polls crossterm events every 100 ms and
//!   returns [`Input::Signal`] as soon as one is stored;
//! - [`Ui::poll_interrupt`] (executing) is called between actions: it returns
//!   the stored signal, or SIGINT when Ctrl-C was typed (raw mode turns Ctrl-C
//!   into a key, not a signal).
//!
//! The caller then stops before the next item, drops the [`Ui`] (terminal
//! restored) and exits with 128 + signal. A **second** signal while the UI is
//! open exits at once with 128 + signal (escape hatch when a subprocess
//! hangs; the terminal may then need `reset`). Handlers are unregistered when
//! the UI is dropped, so default signal behaviour applies outside the TUI.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context as _, bail};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{Frame, Terminal};
use signal_hook::SigId;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use crate::sys::exec::Runner;
use crate::tui::app::{App, Effect, Screen};
use crate::tui::keymap::Keymap;
use crate::tui::terminal::{TerminalGuard, ensure_tty};

/// One input of the UI loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Key(KeyEvent),
    /// The terminal was resized: redraw.
    Resize,
    /// A signal number (SIGINT, SIGTERM, SIGHUP).
    Signal(i32),
}

/// An open full-screen session. Dropping it restores the terminal.
pub trait Ui {
    /// Draws one frame.
    ///
    /// # Errors
    ///
    /// Terminal write failure.
    fn draw(&mut self, render: &mut dyn FnMut(&mut Frame<'_>)) -> anyhow::Result<()>;

    /// Blocks until a key, a resize or a signal.
    ///
    /// # Errors
    ///
    /// Terminal read failure (or an exhausted script in tests).
    fn next_input(&mut self) -> anyhow::Result<Input>;

    /// Non-blocking, between actions while executing: a pending signal, or
    /// SIGINT when Ctrl-C was typed. Other keys are dropped.
    ///
    /// # Errors
    ///
    /// Terminal read failure.
    fn poll_interrupt(&mut self) -> anyhow::Result<Option<i32>>;
}

/// Opens [`Ui`]s for interactive commands.
pub trait UiProvider {
    /// Checks that a UI can be opened (a TTY), before any slow work.
    ///
    /// # Errors
    ///
    /// No terminal: the message points to `--list` / `--json`.
    fn check(&self) -> anyhow::Result<()>;

    /// Opens the UI.
    ///
    /// # Errors
    ///
    /// No terminal, or the terminal or signal handlers cannot be set up.
    fn open(&mut self) -> anyhow::Result<Box<dyn Ui + '_>>;

    /// Keyboard layout of the TUI, resolved once just before [`Self::open`]
    /// (never for `--list` / `--json`). Warnings go to `err`.
    fn keymap(&self, runner: &dyn Runner, err: &mut dyn Write) -> Keymap;
}

/// Whether `key` is a Ctrl-C press.
#[must_use]
pub fn is_ctrl_c(key: &KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c' | 'C'))
}

// ---- real terminal -------------------------------------------------------

/// The process terminal ([`RealUi`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct RealUiProvider;

impl UiProvider for RealUiProvider {
    fn check(&self) -> anyhow::Result<()> {
        ensure_tty()
    }

    fn open(&mut self) -> anyhow::Result<Box<dyn Ui + '_>> {
        Ok(Box::new(RealUi::open()?))
    }

    fn keymap(&self, runner: &dyn Runner, err: &mut dyn Write) -> Keymap {
        let env = |name: &str| std::env::var(name).ok();
        Keymap::detect(runner, std::env::consts::OS, &env, err)
    }
}

/// Raw mode + alternate screen ([`TerminalGuard`]) and signal flags.
pub struct RealUi {
    /// Signal number received, 0 = none.
    signal: Arc<AtomicUsize>,
    ids: Vec<SigId>,
    guard: TerminalGuard,
}

const POLL: Duration = Duration::from_millis(100);

impl RealUi {
    /// Registers the signal handlers, then enters the TUI.
    ///
    /// # Errors
    ///
    /// No TTY, or setting up handlers or the terminal failed (handlers are
    /// removed again).
    pub fn open() -> anyhow::Result<Self> {
        ensure_tty()?;
        let signal = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(AtomicBool::new(false));
        let mut ids = Vec::new();
        let registered = (|| -> std::io::Result<()> {
            for sig in [SIGINT, SIGTERM, SIGHUP] {
                // Order matters: the shutdown checks `seen` before the flag
                // sets it, so only a second signal exits.
                ids.push(signal_hook::flag::register_conditional_shutdown(
                    sig,
                    128 + sig,
                    Arc::clone(&seen),
                )?);
                ids.push(signal_hook::flag::register(sig, Arc::clone(&seen))?);
                ids.push(signal_hook::flag::register_usize(
                    sig,
                    Arc::clone(&signal),
                    usize::try_from(sig).unwrap_or(0),
                )?);
            }
            Ok(())
        })();
        if let Err(err) = registered {
            unregister(&ids);
            return Err(err).context("cannot install signal handlers");
        }
        match TerminalGuard::enter() {
            Ok(guard) => Ok(Self { signal, ids, guard }),
            Err(err) => {
                unregister(&ids);
                Err(err)
            }
        }
    }

    fn take_signal(&self) -> Option<i32> {
        match self.signal.swap(0, Ordering::SeqCst) {
            0 => None,
            sig => i32::try_from(sig).ok(),
        }
    }
}

fn unregister(ids: &[SigId]) {
    for id in ids {
        signal_hook::low_level::unregister(*id);
    }
}

impl Drop for RealUi {
    fn drop(&mut self) {
        // The guard (a field) restores the terminal right after this.
        unregister(&self.ids);
    }
}

impl Ui for RealUi {
    fn draw(&mut self, render: &mut dyn FnMut(&mut Frame<'_>)) -> anyhow::Result<()> {
        self.guard
            .terminal()
            .draw(|frame| render(frame))
            .context("cannot draw the terminal")?;
        Ok(())
    }

    fn next_input(&mut self) -> anyhow::Result<Input> {
        loop {
            if let Some(sig) = self.take_signal() {
                return Ok(Input::Signal(sig));
            }
            if !event::poll(POLL).context("cannot read terminal events")? {
                continue;
            }
            match event::read().context("cannot read terminal events")? {
                Event::Key(key) => return Ok(Input::Key(key)),
                Event::Resize(..) => return Ok(Input::Resize),
                _ => {}
            }
        }
    }

    fn poll_interrupt(&mut self) -> anyhow::Result<Option<i32>> {
        if let Some(sig) = self.take_signal() {
            return Ok(Some(sig));
        }
        while event::poll(Duration::ZERO).context("cannot read terminal events")? {
            if let Event::Key(key) = event::read().context("cannot read terminal events")?
                && is_ctrl_c(&key)
            {
                return Ok(Some(SIGINT));
            }
        }
        Ok(None)
    }
}

// ---- no terminal ---------------------------------------------------------

/// No terminal (stdin/stdout are pipes): interactive commands fail with the
/// TTY message.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoUi;

impl UiProvider for NoUi {
    fn check(&self) -> anyhow::Result<()> {
        crate::tui::terminal::check_tty(false, false)
    }

    fn open(&mut self) -> anyhow::Result<Box<dyn Ui + '_>> {
        self.check()?;
        bail!("no terminal")
    }

    fn keymap(&self, _runner: &dyn Runner, _err: &mut dyn Write) -> Keymap {
        Keymap::Qwerty
    }
}

// ---- scripted (tests) ----------------------------------------------------

/// A [`TestBackend`] fed with scripted inputs. Records every frame as text.
pub struct ScriptedUi {
    width: u16,
    height: u16,
    inputs: VecDeque<Input>,
    /// `(n, signal)`: the `n`-th call (1-based) of [`Ui::poll_interrupt`]
    /// returns `signal`.
    signal_on_poll: Option<(usize, i32)>,
    polls: usize,
    keymap: Keymap,
    /// Text of every drawn frame (lines without trailing spaces).
    pub frames: Vec<String>,
    /// How many times the UI was opened.
    pub opened: usize,
}

impl ScriptedUi {
    /// Empty script, `width` × `height` cells.
    #[must_use]
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            inputs: VecDeque::new(),
            signal_on_poll: None,
            polls: 0,
            keymap: Keymap::Qwerty,
            frames: Vec::new(),
            opened: 0,
        }
    }

    /// Uses `keymap` instead of the default qwerty (no detection in tests).
    #[must_use]
    pub fn with_keymap(mut self, keymap: Keymap) -> Self {
        self.keymap = keymap;
        self
    }

    /// Appends a key press without modifiers.
    #[must_use]
    pub fn key(mut self, code: KeyCode) -> Self {
        self.inputs
            .push_back(Input::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        self
    }

    /// Appends `n` presses of `code`.
    #[must_use]
    pub fn repeat(self, code: KeyCode, n: usize) -> Self {
        (0..n).fold(self, |ui, _| ui.key(code))
    }

    /// Appends one key press per character.
    #[must_use]
    pub fn text(self, text: &str) -> Self {
        text.chars().fold(self, |ui, c| ui.key(KeyCode::Char(c)))
    }

    /// Appends Ctrl-C.
    #[must_use]
    pub fn ctrl_c(mut self) -> Self {
        self.inputs.push_back(Input::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        self
    }

    /// Appends a signal.
    #[must_use]
    pub fn signal(mut self, signal: i32) -> Self {
        self.inputs.push_back(Input::Signal(signal));
        self
    }

    /// The `n`-th [`Ui::poll_interrupt`] call (1-based) returns `signal`.
    #[must_use]
    pub fn signal_on_poll(mut self, n: usize, signal: i32) -> Self {
        self.signal_on_poll = Some((n, signal));
        self
    }

    /// Inputs not consumed yet.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.inputs.len()
    }

    /// The last drawn frame.
    #[must_use]
    pub fn last_frame(&self) -> Option<&str> {
        self.frames.last().map(String::as_str)
    }
}

impl UiProvider for ScriptedUi {
    fn check(&self) -> anyhow::Result<()> {
        Ok(())
    }

    fn open(&mut self) -> anyhow::Result<Box<dyn Ui + '_>> {
        self.opened += 1;
        let terminal = Terminal::new(TestBackend::new(self.width, self.height))?;
        Ok(Box::new(ScriptedSession { ui: self, terminal }))
    }

    fn keymap(&self, _runner: &dyn Runner, _err: &mut dyn Write) -> Keymap {
        self.keymap
    }
}

struct ScriptedSession<'a> {
    ui: &'a mut ScriptedUi,
    terminal: Terminal<TestBackend>,
}

impl Ui for ScriptedSession<'_> {
    fn draw(&mut self, render: &mut dyn FnMut(&mut Frame<'_>)) -> anyhow::Result<()> {
        self.terminal.draw(|frame| render(frame))?;
        let buffer = self.terminal.backend().buffer();
        let width = usize::from(buffer.area.width.max(1));
        let text: Vec<String> = buffer
            .content
            .chunks(width)
            .map(|row| {
                row.iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        self.ui.frames.push(text.join("\n"));
        Ok(())
    }

    fn next_input(&mut self) -> anyhow::Result<Input> {
        self.ui
            .inputs
            .pop_front()
            .context("scripted UI: no more input")
    }

    fn poll_interrupt(&mut self) -> anyhow::Result<Option<i32>> {
        self.ui.polls += 1;
        if let Some((n, sig)) = self.ui.signal_on_poll
            && n == self.ui.polls
        {
            return Ok(Some(sig));
        }
        match self.ui.inputs.front() {
            Some(Input::Signal(sig)) => {
                let sig = *sig;
                self.ui.inputs.pop_front();
                Ok(Some(sig))
            }
            Some(Input::Key(key)) if is_ctrl_c(key) => {
                self.ui.inputs.pop_front();
                Ok(Some(SIGINT))
            }
            _ => Ok(None),
        }
    }
}

// ---- generic loops -------------------------------------------------------

/// How browsing ended ([`browse`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseEnd {
    /// `q`/`Esc`: leave without running anything.
    Quit,
    /// Ctrl-C (SIGINT) or a signal: leave without running anything.
    Interrupted(i32),
    /// The review was confirmed for these row ids; the app is `Running`.
    Confirmed(Vec<usize>),
}

/// Draws `app` and feeds it inputs until the user quits, confirms, presses
/// Ctrl-C or a signal arrives.
///
/// # Errors
///
/// Terminal failure.
pub fn browse<S: Screen>(ui: &mut dyn Ui, app: &mut App<S>) -> anyhow::Result<BrowseEnd> {
    loop {
        ui.draw(&mut |frame| app.render(frame))?;
        match ui.next_input()? {
            Input::Signal(sig) => return Ok(BrowseEnd::Interrupted(sig)),
            Input::Resize => {}
            Input::Key(key) if is_ctrl_c(&key) => return Ok(BrowseEnd::Interrupted(SIGINT)),
            Input::Key(key) => match app.handle_key(key) {
                Effect::Continue => {}
                Effect::Quit => return Ok(BrowseEnd::Quit),
                Effect::Confirmed(ids) => return Ok(BrowseEnd::Confirmed(ids)),
            },
        }
    }
}

/// After [`App::finish`]: shows the summary until a key (other than log
/// scrolling) is pressed. Returns the signal if one arrives instead
/// (Ctrl-C counts as a key here: execution is over).
///
/// # Errors
///
/// Terminal failure.
pub fn wait_done<S: Screen>(ui: &mut dyn Ui, app: &mut App<S>) -> anyhow::Result<Option<i32>> {
    loop {
        ui.draw(&mut |frame| app.render(frame))?;
        match ui.next_input()? {
            Input::Signal(sig) => return Ok(Some(sig)),
            Input::Resize => {}
            Input::Key(key) if is_ctrl_c(&key) => return Ok(None),
            Input::Key(key) => {
                if app.handle_key(key) != Effect::Continue {
                    return Ok(None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_ui_points_to_list() {
        let err = NoUi.check().unwrap_err().to_string();
        assert!(err.contains("--list"), "{err}");
        assert!(NoUi.open().is_err());
    }

    #[test]
    fn scripted_poll_takes_signals_and_ctrl_c_only() {
        let mut ui = ScriptedUi::new(10, 2)
            .key(KeyCode::Char('x'))
            .signal_on_poll(2, SIGTERM);
        let mut session = ui.open().unwrap();
        assert_eq!(session.poll_interrupt().unwrap(), None);
        assert_eq!(session.poll_interrupt().unwrap(), Some(SIGTERM));
        assert_eq!(
            session.next_input().unwrap(),
            Input::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
        );
        assert!(session.next_input().is_err(), "script exhausted");
        drop(session);
        let mut ui = ui.ctrl_c().signal(SIGHUP);
        let mut session = ui.open().unwrap();
        assert_eq!(session.poll_interrupt().unwrap(), Some(SIGINT));
        assert_eq!(session.poll_interrupt().unwrap(), Some(SIGHUP));
        assert_eq!(session.poll_interrupt().unwrap(), None);
    }
}
