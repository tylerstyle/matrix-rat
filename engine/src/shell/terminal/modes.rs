//! Taking the terminal for the app and handing it back as it was: raw mode, the alternate
//! screen, the mouse and paste reports, the keyboard protocol and the window title. It is
//! handed back when the app ends or panics, on Ctrl-Z, and for as long as an editor has it.
//!
//! Startup order matters: terminal queries that read replies from
//! stdin (image protocol, background colour) must run after raw mode is on, before mouse
//! and focus reports are switched on (they would arrive among the replies) and before
//! the crossterm event stream exists. `TerminalGuard::enter` turns on raw mode;
//! `alternate_screen` may follow so that a terminal that prints a query instead of
//! answering it does so where it does no harm; callers run their queries, then call
//! `activate`.
//!
//! The window title: with the `window_title` setting on, the title that was there is
//! saved on the terminal's title stack when the app takes the terminal and put back
//! whenever it hands it back (on exit, around Ctrl-Z and the editor, and from the
//! panic hook). With the setting off the title is never touched, not even saved.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode,
};
use crossterm::{execute, queue};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::layout::Rect;

use super::frame::{FrameWriter, STDOUT_BUF_BYTES};
use super::{Tui, motion};
use crate::shell::terminal::backend::TermBackend;

static RAW: AtomicBool = AtomicBool::new(false);

static ACTIVE: AtomicBool = AtomicBool::new(false);

static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

/// The keyboard protocol's flags were pushed (and so are to be popped): only by
/// `activate` and `resume`, never by the queries before them.
static KEYBOARD_PUSHED: AtomicBool = AtomicBool::new(false);

static MOUSE: AtomicBool = AtomicBool::new(true);

/// The `window_title` setting.
pub(super) static TITLE: AtomicBool = AtomicBool::new(false);

/// The title that was there is on the terminal's title stack, to be put back.
pub(super) static TITLE_PUSHED: AtomicBool = AtomicBool::new(false);

/// Kitty graphics protocol is active (`Protocol::Kitty`); [`restore`] clears cached images
/// before leaving the alternate screen so a panic does not leak terminal graphics RAM (`A7-5`).
static KITTY_GRAPHICS: AtomicBool = AtomicBool::new(false);

/// Saves the window and icon titles on the terminal's title stack (xterm's
/// `CSI 22 ; 0 t`); terminals without one ignore it.
const PUSH_TITLE: &str = "\x1b[22;0t";

/// Puts the saved titles back (`CSI 23 ; 0 t`).
const POP_TITLE: &str = "\x1b[23;0t";

/// Kitty graphics APC deleting all transmitted images quietly (`a=d,d=A,q=2`).
const KITTY_DELETE_ALL: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";

/// Restores the terminal when dropped. Also restored by the panic hook, for a panic that
/// ends the app.
#[derive(Debug)]
pub struct TerminalGuard {
    _private: (),
}

impl TerminalGuard {
    /// Step 1: raw mode only. Run stdin-reading terminal queries after this (which also
    /// learn kitty keyboard protocol support in the same single round-trip via
    /// [`TerminalGuard::set_keyboard_enhanced`]).
    /// `title`: the `window_title` setting (see the module's documentation).
    pub fn enter(mouse: bool, title: bool) -> Result<Self> {
        // `main()` installs the unified hook at process start; ensure it is active even if
        // a caller enters the terminal directly.
        crate::crash::install_panic_hook(crate::crash::CrashPart::Ui);
        MOUSE.store(mouse, Ordering::SeqCst);
        TITLE.store(title, Ordering::SeqCst);
        KEYBOARD_ENHANCED.store(false, Ordering::SeqCst);
        KITTY_GRAPHICS.store(false, Ordering::SeqCst);
        enable_raw_mode()?;
        RAW.store(true, Ordering::SeqCst);
        Ok(Self { _private: () })
    }

    /// Records whether the active image protocol uses Kitty graphics so [`restore`] clears
    /// cached images before leaving the alternate screen on panic (`A7-5`).
    pub fn set_kitty_graphics(&self, kitty: bool) {
        KITTY_GRAPHICS.store(kitty, Ordering::SeqCst);
    }

    /// Records whether the terminal answered `CSI ? <flags> u` during startup probing,
    /// before [`TerminalGuard::activate`] pushes keyboard enhancement flags.
    pub fn set_keyboard_enhanced(&self, enhanced: bool) {
        KEYBOARD_ENHANCED.store(enhanced, Ordering::SeqCst);
    }

    /// Whether the terminal speaks the kitty keyboard protocol, as answered during
    /// startup probing: the app keeps this rather than asking again (once the event
    /// stream exists, nothing else may read the terminal's input).
    pub fn keyboard_enhanced(&self) -> bool {
        KEYBOARD_ENHANCED.load(Ordering::SeqCst)
    }

    /// Optional step between the two: only the alternate screen, nothing that makes
    /// the terminal send reports. `activate` clears whatever a query left on it.
    pub fn alternate_screen(&self) -> Result<()> {
        // Set first, so that `restore` leaves the screen even if the write fails halfway.
        ACTIVE.store(true, Ordering::SeqCst);
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(())
    }

    /// Step 2: alternate screen, mouse, paste, focus events and (where supported) the
    /// kitty keyboard protocol so Shift-Enter can be told apart from Enter.
    pub fn activate(&self) -> Result<Tui> {
        write_activation()?;
        let out = FrameWriter::with_static_gate(STDOUT_BUF_BYTES, io::stdout(), &ACTIVE);
        let mut terminal = Terminal::new(TermBackend::new(out))?;
        clear(&mut terminal)?;
        Ok(terminal)
    }
}

/// Enables mouse button, wheel, and drag reporting (`?1000`, `?1002`, `?1015`, `?1006`)
/// without any-event pointer-motion reporting (`?1003`).
struct EnableMouseButtons;

impl crossterm::Command for EnableMouseButtons {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str("\x1b[?1000h\x1b[?1002h\x1b[?1015h\x1b[?1006h")
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> io::Result<()> {
        Ok(())
    }
}

/// Clears the whole screen and has the next draw write every cell again.
///
/// Not ratatui's `Terminal::clear` (which `clippy.toml` refuses): that one first asks the
/// terminal where its cursor is and waits up to two seconds for the answer. While the
/// event stream's reader thread waits for input it holds crossterm's reader, so the
/// answer cannot be read until a key, a click or a focus change comes: a repaint that no
/// input had asked for (a member list arriving for the open room) ended the app after
/// two seconds with "The cursor position could not be read within a normal duration".
/// A full-screen app has no cursor position to keep: every frame sets its own. A resize
/// to the size the screen has clears the same way and asks the terminal nothing.
pub fn clear<B: Backend>(terminal: &mut Terminal<B>) -> Result<(), B::Error> {
    let size = terminal.size()?;
    terminal.resize(Rect::new(0, 0, size.width, size.height))
}

fn write_activation() -> Result<()> {
    let mut out = io::stdout();
    // Set first: if a write below fails halfway, `restore` must still undo it.
    ACTIVE.store(true, Ordering::SeqCst);
    queue!(
        out,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
    if MOUSE.load(Ordering::SeqCst) {
        queue!(out, EnableMouseButtons)?;
    }
    if KEYBOARD_ENHANCED.load(Ordering::SeqCst) && !KEYBOARD_PUSHED.swap(true, Ordering::SeqCst) {
        queue!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    if TITLE.load(Ordering::SeqCst) && !TITLE_PUSHED.swap(true, Ordering::SeqCst) {
        write!(out, "{PUSH_TITLE}")?;
    }
    out.flush()?;
    Ok(())
}

/// Turns mouse capture on or off while running (the settings menu does this).
pub fn set_mouse(on: bool) -> Result<()> {
    if MOUSE.swap(on, Ordering::SeqCst) == on || !ACTIVE.load(Ordering::SeqCst) {
        return Ok(());
    }
    let mut out = io::stdout();
    if on {
        queue!(out, EnableMouseButtons)?;
    } else {
        queue!(out, DisableMouseCapture)?;
    }
    out.flush()?;
    Ok(())
}

/// Turns the `window_title` setting on or off while running: on, the title that is
/// there is saved first; off, it is put back and not touched again.
pub fn set_window_title(on: bool) -> Result<()> {
    if TITLE.swap(on, Ordering::SeqCst) == on || !ACTIVE.load(Ordering::SeqCst) {
        return Ok(());
    }
    let mut out = io::stdout();
    if on {
        if !TITLE_PUSHED.swap(true, Ordering::SeqCst) {
            write!(out, "{PUSH_TITLE}")?;
        }
    } else if TITLE_PUSHED.swap(false, Ordering::SeqCst) {
        write!(out, "{POP_TITLE}")?;
    }
    out.flush()?;
    Ok(())
}

/// What the terminal answered `matrix-rat doctor` (see [`ask_for_doctor`]).
#[derive(Debug, Clone, Copy)]
pub struct Asked {
    /// The keyboard protocol that tells `Shift-Enter` from `Enter` is there.
    pub keyboard_enhanced: bool,
    /// How pictures would be shown.
    pub graphics: crate::images::Graphics,
    /// Text can be drawn larger.
    pub text_sizing: bool,
    /// It named itself as one that does not draw kitty pictures right.
    pub placeholders_broken: bool,
}

/// For `matrix-rat doctor`: asks the terminal what the app asks it at start, with the
/// same code and time limits, in one round-trip on the alternate screen (where a terminal
/// that prints a question instead of answering does no harm). The terminal is handed back
/// as it was, also if a question fails.
pub fn ask_for_doctor(images: crate::config::ImageMode) -> Result<Asked> {
    // No mouse and no title: nothing is activated, only asked.
    let guard = TerminalGuard::enter(false, false)?;
    guard.alternate_screen()?;
    let (graphics, reply) = crate::images::Graphics::detect_with_term(images, false);
    guard.set_keyboard_enhanced(reply.is_some_and(|r| r.keyboard_enhanced));
    let keyboard_enhanced = guard.keyboard_enhanced();
    drop(guard);
    Ok(Asked {
        keyboard_enhanced,
        graphics,
        text_sizing: reply.is_some_and(|r| r.text_sizing),
        placeholders_broken: reply.is_some_and(|r| r.placeholders_broken),
    })
}

/// Ctrl-Z: hand the terminal back, stop the process, and set everything up again when
/// the shell resumes it with `fg`.
pub fn suspend(terminal: &mut Tui) -> Result<()> {
    restore();
    signal_hook::low_level::emulate_default_handler(signal_hook::consts::SIGTSTP)?;
    resume(terminal)
}

/// Hands the terminal back as it was before the TUI (cooked mode, main screen, no mouse
/// or paste reports, no keyboard protocol), for a child process that wants it. Undo
/// with [`resume`].
pub fn release() {
    restore();
}

/// Takes a wake-up that a dropped `EventStream` left in crossterm's reader.
///
/// Dropping the stream wakes the reader so that its thread can end. If that thread was
/// not reading just then (it rests between events), nobody takes the wake-up, and the
/// next read with a time limit returns at once with nothing: the cursor position that
/// `Terminal::clear` asked for was then "not read within a normal duration", and the app
/// ended after the first use of an editor. [`clear`] asks nothing now; the wake-up is
/// still taken, so that no later read with a time limit is cut short by it. A read that
/// waits for nothing takes it.
pub fn absorb_reader_wake() {
    let _ = crossterm::event::poll(std::time::Duration::ZERO);
}

/// Takes the terminal again after [`release`] (or a stop): raw mode, alternate screen,
/// mouse, paste, focus reports and the keyboard protocol, on a cleared screen.
pub fn resume(terminal: &mut Tui) -> Result<()> {
    enable_raw_mode()?;
    RAW.store(true, Ordering::SeqCst);
    write_activation()?;
    clear(terminal)?;
    Ok(())
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// Emits mode-teardown escape sequences when leaving an active alternate screen.
/// When `kitty_graphics` is true, deletes Kitty graphics right before `LeaveAlternateScreen`:
/// first the pictures that play (`playing`, see [`motion::ForCrash::take_down`]), which
/// "delete all" leaves alone as they are placed by text.
pub(super) fn restore_modes_to<W: Write>(
    out: &mut W,
    keyboard_pushed: bool,
    kitty_graphics: bool,
    playing: &str,
) {
    // Only what was pushed is popped: one pop more would take an entry of the
    // shell's (or of whatever runs us).
    if keyboard_pushed {
        let _ = queue!(out, PopKeyboardEnhancementFlags);
    }
    let _ = queue!(
        out,
        EndSynchronizedUpdate,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture
    );
    if kitty_graphics {
        let _ = out.write_all(playing.as_bytes());
        let _ = out.write_all(KITTY_DELETE_ALL.as_bytes());
    }
    let _ = execute!(out, LeaveAlternateScreen, crossterm::cursor::Show);
}

/// Idempotent; safe to call from the panic hook and from `Drop`.
pub fn restore() {
    let mut out = io::stdout();
    if ACTIVE.swap(false, Ordering::SeqCst) {
        let keyboard_pushed = KEYBOARD_PUSHED.swap(false, Ordering::SeqCst);
        let kitty_graphics = KITTY_GRAPHICS.load(Ordering::SeqCst);
        let playing = motion::FOR_CRASH.take_down();
        restore_modes_to(&mut out, keyboard_pushed, kitty_graphics, &playing);
    }
    if TITLE_PUSHED.swap(false, Ordering::SeqCst) {
        let _ = write!(out, "{POP_TITLE}");
        let _ = out.flush();
    }
    if RAW.swap(false, Ordering::SeqCst) {
        let _ = disable_raw_mode();
    }
}

#[cfg(test)]
mod tests;
