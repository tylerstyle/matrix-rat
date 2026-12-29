//! The terminal's shell: the event loop ([`run`]), which carries out what the app asks
//! of the terminal and the machine and hands it what happens there, and entering and
//! leaving the terminal's TUI state, in one place.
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

pub(crate) mod backend;
pub mod external_editor;
pub(crate) mod fs_runner;
pub mod icon_cache;
mod motion;
pub mod termquery;

use std::collections::VecDeque;
use std::io::{self, Stdout, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, Event as CrosstermEvent, KeyboardEnhancementFlags,
    MouseEventKind as CrosstermMouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    SetTitle, disable_raw_mode, enable_raw_mode,
};
use crossterm::{execute, queue};
use futures::{FutureExt, StreamExt};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::layout::Rect;
use tokio::signal::unix::{SignalKind, signal};

use self::backend::TermBackend;
use crate::app::{App, OsRequest};
use crate::config::Config;
use crate::matrix::{self, MatrixEvent};
use crate::paths::Paths;
use crate::rt::{self, MissedTickBehavior};
use crate::time::Instant;
use crate::ui;

pub type Tui = Terminal<TermBackend<FrameWriter<Stdout>>>;

enum ActiveGate {
    Static(&'static AtomicBool),
    #[cfg(test)]
    Owned(std::sync::Arc<AtomicBool>),
}

impl ActiveGate {
    fn is_suppressed(&self) -> bool {
        let active = match self {
            Self::Static(flag) => flag.load(Ordering::SeqCst),
            #[cfg(test)]
            Self::Owned(flag) => flag.load(Ordering::SeqCst),
        };
        !active || std::thread::panicking()
    }
}

/// Buffered frame writer whose `Drop`, `write`, and `flush` discard unflushed bytes once
/// the alternate screen has been restored (`!ACTIVE`) or while unwinding (`A7-1`).
///
/// Every complete frame calls [`Write::flush`] explicitly. If `ui::draw` panics mid-frame
/// (for instance when the cursor is hidden on the room list or timeline), the panic hook
/// calls [`restore`] before stack unwinding; ratatui's `Terminal::drop` then calls
/// `backend.show_cursor()` via `execute!`, which calls `write` + `flush`. Checking both
/// `ACTIVE` and `std::thread::panicking()` ensures neither `Drop` nor `Terminal::drop`'s
/// `show_cursor()` can ever flush buffered `\x1b[?2026h` (`BeginSynchronizedUpdate`),
/// `\x1b[?25h`, or `SetTitle` onto the restored terminal.
pub struct FrameWriter<W: Write> {
    inner: W,
    buf: Vec<u8>,
    gate: ActiveGate,
}

impl<W: Write> FrameWriter<W> {
    fn with_static_gate(cap: usize, inner: W, active: &'static AtomicBool) -> Self {
        Self {
            inner,
            buf: Vec::with_capacity(cap),
            gate: ActiveGate::Static(active),
        }
    }

    #[cfg(test)]
    fn with_active_flag(cap: usize, inner: W, active: std::sync::Arc<AtomicBool>) -> Self {
        Self {
            inner,
            buf: Vec::with_capacity(cap),
            gate: ActiveGate::Owned(active),
        }
    }

    fn flush_buf(&mut self) -> io::Result<()> {
        if self.gate.is_suppressed() {
            self.buf.clear();
            return Ok(());
        }
        let mut written = 0usize;
        while written < self.buf.len() {
            match self.inner.write(&self.buf[written..]) {
                Ok(0) => {
                    self.buf.drain(..written);
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write buffered terminal frame",
                    ));
                }
                Ok(n) => written += n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    self.buf.drain(..written);
                    return Err(err);
                }
            }
        }
        self.buf.clear();
        Ok(())
    }
}

impl<W: Write> Write for FrameWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.gate.is_suppressed() {
            self.buf.clear();
            return Ok(data.len());
        }
        let cap = self.buf.capacity();
        if self.buf.len() + data.len() > cap {
            self.flush_buf()?;
            if data.len() >= cap {
                return self.inner.write(data);
            }
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.gate.is_suppressed() {
            self.buf.clear();
            return Ok(());
        }
        self.flush_buf()?;
        self.inner.flush()
    }
}

/// Output buffer size for terminal frames (replaces Rust's 1 KiB `LineWriter` on `Stdout`
/// so a frame and Kitty payloads go out in far fewer `write(2)` syscalls / SSH packets).
const STDOUT_BUF_BYTES: usize = 64 * 1024;
/// Maximum queued input events drained per loop turn before drawing.
const DRAIN_MAX_INPUT: usize = 64;
/// Maximum queued `MatrixEvent`s drained per loop turn before drawing.
const DRAIN_MAX_MATRIX: usize = 64;
/// Time cap on one non-blocking event-drain pass so continuous bursts still paint frames.
const DRAIN_BUDGET: Duration = Duration::from_millis(4);
/// Short yield before drawing the next progressive image-encode batch (native
/// `NATIVE_ENCODE_PER_FRAME` budget), keeping input responsive without waiting 250 ms.
const PROGRESSIVE_DRAW_WAIT: Duration = Duration::from_millis(8);
/// At quit, how long the worker's answer to a message sent a moment ago is waited for
/// (it normally takes a few milliseconds: the message is written to the send queue).
const TEXT_ANSWER_WAIT: Duration = Duration::from_secs(2);
/// After a panic of the interface, how long the worker is given to store the draft
/// before the app ends.
const PANIC_SAVE_WAIT: Duration = Duration::from_secs(2);

static RAW: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);
/// The keyboard protocol's flags were pushed (and so are to be popped): only by
/// `activate` and `resume`, never by the queries before them.
static KEYBOARD_PUSHED: AtomicBool = AtomicBool::new(false);
static MOUSE: AtomicBool = AtomicBool::new(true);
/// The `window_title` setting.
static TITLE: AtomicBool = AtomicBool::new(false);
/// The title that was there is on the terminal's title stack, to be put back.
static TITLE_PUSHED: AtomicBool = AtomicBool::new(false);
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

/// Puts text on the system clipboard through the terminal (OSC 52), which also works
/// over SSH. Terminals that do not support it ignore it.
pub fn copy_to_clipboard(text: &str) -> Result<()> {
    let mut out = io::stdout();
    // What is copied can be a secret (a recovery key): its encoded form is wiped too.
    let encoded = zeroize::Zeroizing::new(base64(text.as_bytes()));
    write!(out, "\x1b]52;c;{}\x1b\\", encoded.as_str())?;
    out.flush()?;
    Ok(())
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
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
fn restore_modes_to<W: Write>(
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

/// Hands a link or a file to the desktop's program for it. Best effort; the login
/// form also shows the address to open by hand.
fn open_in_browser(url: &str) {
    let _ = open_with("xdg-open", url);
}

/// Starts `program` with `target` and waits for its end in the background: a program
/// that ended and was never waited for stays in the process table for as long as the
/// app runs, one for each link opened. It runs in a process group of its own, so that
/// the terminal's hang-up and keys do not reach what it opens (a browser it starts, for
/// one); and it is not killed with the app, as what it opened is the user's. Returns
/// its number, if it started.
fn open_with(program: &str, target: &str) -> Option<u32> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut command = Command::new(program);
    command
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = match tokio::process::Command::from(command).spawn() {
        Ok(child) => child,
        Err(err) => {
            // The kind only: not the program, nor what was to be opened.
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not open a link or a file");
            return None;
        }
    };
    let id = child.id();
    crate::rt::spawn(async move {
        let _ = child.wait().await;
    });
    id
}

/// Does what the app asked of the desktop. `notice_icons`: the icon files of desktop
/// notifications; `crash_note_file`: `<log_dir>/last-crash.txt` cleared on request.
/// Returns `Some(cleared)` when `OsRequest::ClearCrashNote` was handled so `App` can
/// confirm or report deletion failure.
fn carry_out(
    requests: Vec<OsRequest>,
    notice_icons: &Arc<icon_cache::IconCache>,
    crash_note_file: &std::path::Path,
) -> Option<bool> {
    let mut cleared_crash_note = None;
    for request in requests {
        match request {
            OsRequest::Open(target) => open_in_browser(&target),
            OsRequest::RaiseWindow(command) => crate::focus::raise_window(&command),
            OsRequest::ClearNoticeIcons => {
                let _ = notice_icons.clear_in_background();
            }
            OsRequest::ClearCrashNote => {
                cleared_crash_note = Some(crate::crash::remove_note_file(crash_note_file).is_ok());
            }
            // Never asked here: the terminal takes paths, writes into its download
            // folder, and has no such permission.
            OsRequest::RequestNotificationPermission
            | OsRequest::PickFiles { .. }
            | OsRequest::Download { .. }
            | OsRequest::DownloadSecret { .. }
            | OsRequest::ReadClipboard { .. }
            | OsRequest::EstimateStorage { .. } => {}
            // The browser's: the terminal's app never asks for them.
            OsRequest::Navigate(_)
            | OsRequest::PushSubscribe { .. }
            | OsRequest::PushUnsubscribe { .. }
            | OsRequest::Reload
            | OsRequest::ApplyUpdate
            | OsRequest::DecodeImage { .. }
            | OsRequest::StoreAnimBlob { .. }
            | OsRequest::DownscaleAvatar { .. }
            | OsRequest::SampleBitmapRgba { .. }
            | OsRequest::ReleaseImages(_)
            | OsRequest::UnlockAudio { .. }
            | OsRequest::ReleaseAudio
            | OsRequest::PlayAudio { .. }
            | OsRequest::PlayVoicePreview { .. }
            | OsRequest::AudioControl { .. }
            | OsRequest::UnlockVideo
            | OsRequest::ReleaseVideo
            | OsRequest::PlayVideo { .. }
            | OsRequest::DownloadVideo { .. }
            | OsRequest::CloseVideo
            | OsRequest::StartRecording { .. }
            | OsRequest::RecordControl { .. } => {}
        }
    }
    cleared_crash_note
}

/// Names mpv's control socket in `dir`, the private folder of sounds, before the player
/// starts: other players get none.
fn name_socket(request: &mut crate::audio::Request, dir: &std::path::Path) {
    if request.player.controllable() {
        request.socket = crate::audio::socket_path(dir);
    }
}

/// Tells the terminal to free every picture, before it is handed to somebody else: nothing
/// plays on there. Written between frames, never during a draw.
fn flush_images<W: Write>(app: &mut App, backend: &mut TermBackend<W>) {
    let sequence = app.image_cleanup(true);
    let _ = backend
        .finish_frame()
        .and_then(|()| backend.send_graphics(&sequence))
        .and_then(|()| Write::flush(backend));
    backend.remember([]);
}

/// Waits up to `grace` for `tasks` to end on their own. Returns `false` if any task
/// outlived the grace and had to be aborted (after aborting, drains briefly so drop
/// handlers — such as killing child process groups — run before returning).
async fn drain_or_abort(tasks: &mut rt::JoinSet<()>, grace: Duration) -> bool {
    if tasks.is_empty() {
        return true;
    }
    let done = async { while tasks.join_next().await.is_some() {} };
    if rt::timeout(grace, done).await.is_ok() {
        return true;
    }
    tasks.abort_all();
    let aborted = async { while tasks.join_next().await.is_some() {} };
    let _ = rt::timeout(Duration::from_millis(500), aborted).await;
    false
}

/// Draws the app, and writes what goes with the frame.
fn draw_frame<W: Write>(terminal: &mut Terminal<TermBackend<W>>, app: &mut App) -> io::Result<()> {
    queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    terminal.draw(|frame| ui::draw(frame, app))?;
    app.after_draw();
    let cleanup = app.image_cleanup(false);
    // Only when the count changed, and never with the setting off.
    let title = app.take_window_title();
    let title_active = TITLE.load(Ordering::SeqCst) && TITLE_PUSHED.load(Ordering::SeqCst);
    write_frame_tail(
        terminal.backend_mut(),
        &cleanup,
        title.as_deref(),
        title_active,
    )?;
    terminal.backend_mut().remember(app.images.ids_in_motion());
    Ok(())
}

/// Appends Kitty image cleanup, optional window title update, and DEC Mode 2026
/// `EndSynchronizedUpdate` to the frame's buffered output and flushes. Ratatui's
/// `Terminal::draw` flushes the cell diff itself; visual atomicity across cells,
/// cleanup, and title comes from bracketing the whole frame with Mode 2026.
fn write_frame_tail<W: Write>(
    out: &mut TermBackend<W>,
    cleanup: &str,
    title: Option<&str>,
    title_active: bool,
) -> io::Result<()> {
    out.send_graphics(cleanup)?;
    if title_active && let Some(title) = title {
        queue!(out, SetTitle(title))?;
    }
    queue!(out, EndSynchronizedUpdate)?;
    Write::flush(out)
}

/// Collapses consecutive `Resize` events and consecutive same-button `Drag` events while
/// preserving every key, paste, scroll, click, and focus event in order.
fn coalesce_terminal_events(events: Vec<CrosstermEvent>) -> Vec<CrosstermEvent> {
    let mut out: Vec<CrosstermEvent> = Vec::with_capacity(events.len());
    for event in events {
        match (&event, out.last_mut()) {
            (CrosstermEvent::Resize(..), Some(last @ CrosstermEvent::Resize(..))) => {
                *last = event;
            }
            (CrosstermEvent::Mouse(cur), Some(CrosstermEvent::Mouse(prev)))
                if matches!(cur.kind, CrosstermMouseEventKind::Drag(_))
                    && cur.kind == prev.kind =>
            {
                *prev = *cur;
            }
            _ => out.push(event),
        }
    }
    out
}

/// Applies coalesced terminal input events from `batch` to `app`, stopping early
/// whenever `app` needs a shell-loop turn before more input.
///
/// - On quit or an external editor request (`Action::ComposeInEditor`), remaining
///   events in the batch are dropped so keys typed ahead for `$EDITOR` never land in
///   the composer or send a draft prematurely.
/// - On other single-slot shell hand-offs (suspend, paste, playback, recording,
///   catch-up summary, clipboard copy), remaining events stay in `pending` so the next
///   loop turn serves the hand-off first and then applies them in order.
fn apply_input_batch(
    batch: Vec<CrosstermEvent>,
    pending: &mut VecDeque<CrosstermEvent>,
    app: &mut App,
) {
    pending.extend(coalesce_terminal_events(batch));
    apply_input_queue(pending, app);
}

fn apply_input_queue(pending: &mut VecDeque<CrosstermEvent>, app: &mut App) {
    while let Some(event) = pending.pop_front() {
        app.on_event(event.into());
        if app.should_quit() || app.editor_requested() {
            pending.clear();
            break;
        }
        if app.wants_shell_turn() {
            break;
        }
    }
}

/// What one turn of the loop read from the terminal: the events that were there, in
/// order, and whether the input ended after them. No `Debug`: the events are what was
/// typed, and the error is the system's text.
#[derive(Default)]
struct InputBatch {
    events: Vec<CrosstermEvent>,
    end: Option<InputEnd>,
}

enum InputEnd {
    Closed,
    Failed(io::Error),
}

/// Waits for the terminal's next input event and takes every one already behind it (up
/// to [`DRAIN_MAX_INPUT`]) in the same poll, so a burst is handled in one frame.
///
/// Every poll of `events` here is made with the waker of the task that awaits this
/// future, also the one that finds nothing more: crossterm's `EventStream` keeps the
/// waker of the first poll that found nothing and wakes only that one when the next key
/// comes, ignoring the wakers of later polls until then. A poll with a waker of no task
/// (`now_or_never`) left nobody to wake, and every key after it waited for the loop's
/// next tick, up to 250 ms (1.7.0).
fn next_input_batch<S>(events: &mut S) -> impl Future<Output = InputBatch> + '_
where
    S: futures::Stream<Item = io::Result<CrosstermEvent>> + Unpin,
{
    std::future::poll_fn(move |cx| {
        let mut batch = InputBatch::default();
        while batch.events.len() < DRAIN_MAX_INPUT {
            match events.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(event))) => batch.events.push(event),
                Poll::Ready(Some(Err(err))) => {
                    batch.end = Some(InputEnd::Failed(err));
                    break;
                }
                Poll::Ready(None) => {
                    batch.end = Some(InputEnd::Closed);
                    break;
                }
                Poll::Pending if batch.events.is_empty() => return Poll::Pending,
                Poll::Pending => break,
            }
        }
        Poll::Ready(batch)
    })
}

/// The terminal's input, in a module of its own so that the rest of this file cannot
/// reach the stream inside it.
mod input {
    use crossterm::event::EventStream;

    use super::{InputBatch, next_input_batch};

    /// crossterm's input stream behind the one way the loop may read it,
    /// [`next_input_batch`] on the loop's own waker. Its field is private to this module:
    /// polling the stream with a borrowed waker (`now_or_never`, as 1.7.0 did) does not
    /// compile outside it.
    pub(super) struct TerminalInput(EventStream);

    impl TerminalInput {
        /// Starts crossterm's reader of the terminal (on its first poll).
        pub(super) fn new() -> Self {
            Self(EventStream::new())
        }

        /// The next batch of input; see [`next_input_batch`].
        pub(super) fn next_batch(&mut self) -> impl Future<Output = InputBatch> + '_ {
            next_input_batch(&mut self.0)
        }
    }
}

/// Why `drain_matrix_events` stopped early so the shell can run crash or fence handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerDrainStop {
    Continue,
    Crashed,
    NeedsRestart,
}

/// Drains and applies a coalesced batch of Matrix events from `events` (and any `$EDITOR`-
/// held events) with a single-pass `HeldEvents` deduplication within [`DRAIN_BUDGET`].
///
/// Stops immediately on [`MatrixEvent::WorkerCrashed`] or [`MatrixEvent::WorkerNeedsRestart`]
/// so the shell can run its bounded restart or manual-restart handler.
fn drain_matrix_events(
    first: MatrixEvent,
    held: &mut external_editor::HeldEvents,
    events: Option<&mut crate::matrix::MatrixEventRx>,
    app: &mut App,
) -> WorkerDrainStop {
    drain_matrix_events_with(first, held, events, app, DRAIN_MAX_MATRIX, DRAIN_BUDGET)
}

fn drain_matrix_events_with(
    first: MatrixEvent,
    held: &mut external_editor::HeldEvents,
    events: Option<&mut crate::matrix::MatrixEventRx>,
    app: &mut App,
    max_events: usize,
    budget: Duration,
) -> WorkerDrainStop {
    if matches!(first, MatrixEvent::WorkerCrashed) {
        return WorkerDrainStop::Crashed;
    }
    if matches!(first, MatrixEvent::WorkerNeedsRestart) {
        return WorkerDrainStop::NeedsRestart;
    }
    let started = Instant::now();
    let mut applied = 0usize;
    if held.is_empty() {
        // `first` came straight from `events`: push it so any newer snapshot already
        // queued in `events` replaces it before `app.on_matrix` runs.
        held.push(first);
    } else {
        // `first` was popped from the front of older `$EDITOR`-held events: apply it in
        // order before draining newer channel events behind the remaining held queue.
        app.on_matrix(first);
        applied = 1;
    }
    if let Some(rx) = events {
        for _ in 0..max_events {
            match rx.try_recv() {
                Ok(event) => held.push(event),
                Err(_) => break,
            }
        }
    }
    while applied < max_events {
        if app.should_quit() || started.elapsed() >= budget {
            break;
        }
        let Some(event) = held.pop() else {
            break;
        };
        if matches!(event, MatrixEvent::WorkerCrashed) {
            return WorkerDrainStop::Crashed;
        }
        if matches!(event, MatrixEvent::WorkerNeedsRestart) {
            return WorkerDrainStop::NeedsRestart;
        }
        app.on_matrix(event);
        applied += 1;
    }
    WorkerDrainStop::Continue
}

/// Sliding-window restart budget for unexpected Matrix worker exits (`A4-1`): at most 3
/// automatic restarts within 5 minutes with exponential backoff `2 s -> 5 s -> 15 s`.
const WORKER_RESTART_WINDOW: Duration = Duration::from_secs(300);
const WORKER_RESTART_BACKOFFS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
];

#[derive(Default)]
struct WorkerRestartBudget {
    recent: VecDeque<Instant>,
}

impl WorkerRestartBudget {
    /// Records a worker crash at `now` and returns the backoff delay before the next
    /// automatic restart, or `None` once 3 restarts have already occurred inside the
    /// sliding 5-minute window.
    fn record_crash(&mut self, now: Instant) -> Option<Duration> {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= WORKER_RESTART_WINDOW)
        {
            self.recent.pop_front();
        }
        let delay = *WORKER_RESTART_BACKOFFS.get(self.recent.len())?;
        self.recent.push_back(now);
        Some(delay)
    }

    fn reset(&mut self) {
        self.recent.clear();
    }
}

/// The most of what a worker that went said before it, applied at a quit: what is held
/// and the channel are bounded already, this only bounds the loop.
const QUIT_ANSWERS_MOST: usize = 4096;
/// Maximum grace time to wait for a crashed worker's previous `Client` (and its
/// SingleProcess SQLite/crypto stores) to finish dropping before respawning.
const WORKER_CLIENT_DROP_FENCE: Duration = Duration::from_secs(4);
/// Non-blocking poll interval while waiting on `WORKER_CLIENT_DROP_FENCE`.
const WORKER_CLIENT_FENCE_POLL: Duration = Duration::from_millis(50);

struct WorkerLoopState {
    matrix: Option<matrix::MatrixHandle>,
    events: Option<crate::matrix::MatrixEventRx>,
    alive: bool,
    held: external_editor::HeldEvents,
    budget: WorkerRestartBudget,
    restart_at: Option<Instant>,
    /// Weak `Client` slot from the crashed worker; respawn is fenced until `!is_alive()`
    /// so we never open a second `Client` on the same SingleProcess SQLite stores.
    dying_client: Option<matrix::ActiveClientSlot>,
    /// Deadline after which an un-dropped `dying_client` transitions directly to `Stopped`
    /// with a manual-restart notice instead of auto-respawning.
    fence_deadline: Option<Instant>,
}

impl WorkerLoopState {
    fn on_crash(&mut self, paths: &Paths, app: &mut App, now: Instant) {
        let prev_slot = self.matrix.take().map(|handle| handle.client_slot());
        if self
            .dying_client
            .as_ref()
            .is_none_or(|slot| !slot.is_alive())
        {
            self.dying_client = prev_slot;
        }
        self.events = None;
        self.alive = false;
        self.held = external_editor::HeldEvents::default();
        self.fence_deadline = None;
        // Tiny bounded local file read (~300 B `last-crash.txt` in data dir).
        app.reload_crash_note_if_new(
            crate::crash::read_note_file(&paths.crash_note_file()).map(|note| note.format()),
        );
        match self.budget.record_crash(now) {
            Some(delay) => {
                self.restart_at = Some(now + delay);
                app.on_worker_crashed(true);
            }
            None => {
                self.restart_at = None;
                app.on_worker_crashed(false);
            }
        }
    }

    /// At quit: a worker whose command channel has closed has crashed, though its
    /// `WorkerCrashed` may still be held back until its stores' files close. The app
    /// takes it as down now, so the quit writes the open draft and the recent saves to
    /// `pending-drafts.json` instead of sending them into the closed channel. What the
    /// worker said before it went is applied first, as at a quit with a live worker
    /// (`wait_for_text_answers`): a message the send queue holds already is not given
    /// back, to be sent at the next start and stand in its composer too.
    fn take_gone_worker_at_quit(&mut self, app: &mut App) {
        if !self
            .matrix
            .as_ref()
            .is_some_and(matrix::MatrixHandle::is_gone)
        {
            return;
        }
        let prev_slot = self.matrix.take().map(|handle| handle.client_slot());
        if self
            .dying_client
            .as_ref()
            .is_none_or(|slot| !slot.is_alive())
        {
            self.dying_client = prev_slot;
        }
        let mut events = self.events.take();
        let mut held = std::mem::take(&mut self.held);
        for _ in 0..QUIT_ANSWERS_MOST {
            let Some(event) = held
                .pop()
                .or_else(|| events.as_mut().and_then(|events| events.try_recv().ok()))
            else {
                break;
            };
            if matches!(
                event,
                MatrixEvent::WorkerCrashed | MatrixEvent::WorkerNeedsRestart
            ) {
                break;
            }
            app.on_matrix(event);
        }
        self.alive = false;
        self.restart_at = None;
        app.on_worker_crashed(false);
    }

    /// Handles [`MatrixEvent::WorkerNeedsRestart`] without scheduling an auto-restart or
    /// flashing a contradictory `"restarting…"` toast.
    fn on_needs_restart(&mut self, app: &mut App) {
        let prev_slot = self.matrix.take().map(|handle| handle.client_slot());
        if self
            .dying_client
            .as_ref()
            .is_none_or(|slot| !slot.is_alive())
        {
            self.dying_client = prev_slot;
        }
        self.events = None;
        self.alive = false;
        self.held = external_editor::HeldEvents::default();
        self.restart_at = None;
        self.fence_deadline = None;
        app.on_worker_stopped_with(
            "Previous connection did not finish shutting down; please restart matrix-rat.",
        );
    }

    fn try_respawn(
        &mut self,
        paths: &Paths,
        secret_store: crate::matrix::SecretStoreMode,
        app: &mut App,
        now: Instant,
    ) -> bool {
        let options = matrix::WorkerOptions::app(secret_store, app.search_history_enabled());
        self.try_respawn_with(paths, app, now, || {
            matrix::spawn_with(paths.clone(), options)
        })
    }

    fn try_respawn_with<F>(
        &mut self,
        paths: &Paths,
        app: &mut App,
        now: Instant,
        spawn_fn: F,
    ) -> bool
    where
        F: FnOnce() -> (matrix::MatrixHandle, crate::matrix::MatrixEventRx),
    {
        // Single fence for every respawn path: never start a second worker while one is
        // still alive/starting, or while the previous Client/SQLite stores have not dropped.
        if self.alive || self.matrix.is_some() {
            self.restart_at = None;
            return false;
        }
        if let Some(slot) = &self.dying_client
            && slot.is_alive()
        {
            let deadline = *self
                .fence_deadline
                .get_or_insert(now + WORKER_CLIENT_DROP_FENCE);
            if now >= deadline {
                tracing::error!(
                    "previous Client stayed alive past respawn fence; refusing auto-respawn"
                );
                self.restart_at = None;
                self.fence_deadline = None;
                app.on_worker_stopped_with(
                    "Previous connection did not finish shutting down; please restart matrix-rat.",
                );
            } else {
                self.restart_at = Some(now + WORKER_CLIENT_FENCE_POLL);
            }
            return false;
        }
        self.dying_client = None;
        self.fence_deadline = None;
        self.restart_at = None;
        let (handle, rx) = spawn_fn();
        self.matrix = Some(handle.clone());
        self.events = Some(rx);
        self.alive = true;
        app.attach_worker(handle);
        // Tiny bounded local file read (~300 B `last-crash.txt` in data dir).
        app.reload_crash_note_if_new(
            crate::crash::read_note_file(&paths.crash_note_file()).map(|note| note.format()),
        );
        true
    }
}

/// Bound for reading, writing, or sweeping `pending-drafts.json` off async threads so
/// a hung data directory never stalls startup, login, or quit.
const PENDING_DRAFTS_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Removes an applied `pending-drafts.json` of `owner`, falling back to setting it aside
/// if unlink fails, and to emptying it where it is if that fails too, so the same file
/// cannot be re-merged on a subsequent run.
fn remove_or_set_aside_pending_drafts_sync(path: &std::path::Path, owner: &str) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(
                why = %crate::logsafe::kind(&err),
                "could not remove applied pending offline drafts file; setting aside"
            );
            if let Err(err) = crate::storage::set_aside_path(path, "flushed") {
                tracing::warn!(
                    why = %crate::logsafe::kind(&err),
                    "could not set aside applied pending offline drafts file; emptying it"
                );
                if let Err(err) = crate::app::empty_pending_drafts_in_place(path, owner) {
                    tracing::warn!(
                        why = %crate::logsafe::kind(&err),
                        "could not empty applied pending offline drafts file"
                    );
                }
            }
        }
    }
}

/// Applies the result of a bounded `load_pending_drafts_for_user` read to `app`.
fn apply_loaded_pending_drafts(
    app: &mut App,
    user_id: &str,
    loaded: Result<crate::app::PendingDraftsLoad, ()>,
) {
    match loaded {
        Ok(crate::app::PendingDraftsLoad::Ready(drafts)) => {
            app.clear_pending_drafts_file_locked();
            app.restore_and_flush_pending_drafts(user_id, drafts);
        }
        Ok(crate::app::PendingDraftsLoad::Locked) => app.mark_pending_drafts_file_locked(),
        Ok(
            crate::app::PendingDraftsLoad::Missing
            | crate::app::PendingDraftsLoad::OtherOwner
            | crate::app::PendingDraftsLoad::DamagedSetAside,
        ) => app.no_pending_drafts_file(user_id),
        Err(()) => {
            tracing::warn!("timed out or failed reading pending offline drafts");
            // Prevent a later quit write from overwriting an unreadable/unread file.
            app.mark_pending_drafts_file_locked();
        }
    }
}

/// One bounded read of `pending-drafts.json` for `owner`, off the UI loop: `Err` when it
/// did not finish in time (a hung data folder).
async fn load_pending_drafts_bounded(
    path: &std::path::Path,
    owner: String,
) -> Result<crate::app::PendingDraftsLoad, ()> {
    let read_path = path.to_path_buf();
    rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            crate::app::load_pending_drafts_for_user(&read_path, &owner)
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or(())
}

/// The files with drafts that an earlier run left beside `pending-drafts.json` for want of room in
/// it, of which the user is told now. Asked at the start only, and bounded as well: at a quit
/// nobody could read it.
async fn left_out_drafts_bounded(
    path: &std::path::Path,
    owner: String,
    loaded: &Result<crate::app::PendingDraftsLoad, ()>,
) -> Vec<String> {
    match loaded {
        Ok(
            crate::app::PendingDraftsLoad::Ready(_)
            | crate::app::PendingDraftsLoad::Missing
            | crate::app::PendingDraftsLoad::DamagedSetAside,
        ) => {}
        // They are those of another account, or the folder does not answer.
        Ok(crate::app::PendingDraftsLoad::OtherOwner | crate::app::PendingDraftsLoad::Locked)
        | Err(()) => return Vec::new(),
    }
    let path = path.to_path_buf();
    rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || crate::app::keep_left_out_drafts(&path, &owner)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default()
}

/// What a read of `pending-drafts.json` sends back: the account it was read for,
/// what was found, and the files with drafts beside it ([`left_out_drafts_bounded`]).
type PendingDraftsLoaded = (
    String,
    Result<crate::app::PendingDraftsLoad, ()>,
    Vec<String>,
);

/// The terminal's `pending-drafts.json` work, all of it off the UI loop: the load once
/// an account is `LoggedIn`, what is left of it as the store takes its drafts, the removal
/// after a logout, and what is still due at quit. The loop and its tests use this one
/// path.
struct PendingDraftsIo {
    path: std::path::PathBuf,
    back: tokio::sync::mpsc::UnboundedSender<PendingDraftsLoaded>,
    loaded: tokio::sync::mpsc::UnboundedReceiver<PendingDraftsLoaded>,
    /// A load was started and has not come back.
    in_flight: bool,
    tasks: rt::JoinSet<()>,
    /// What changes the file, one after the other: a late write must not bring back what
    /// was removed since. Nor is it read meanwhile, as that may put another one in its place.
    change: rt::JoinSet<()>,
}

impl PendingDraftsIo {
    fn new(path: std::path::PathBuf) -> Self {
        let (back, loaded) = tokio::sync::mpsc::unbounded_channel();
        Self {
            path,
            back,
            loaded,
            in_flight: false,
            tasks: rt::JoinSet::new(),
            change: rt::JoinSet::new(),
        }
    }

    /// Starts what the app asked for since: the change of the file once the store holds
    /// drafts of it, or its removal after a logout, the load after a `LoggedIn` (one at a
    /// time).
    fn start_requested(&mut self, app: &mut App) {
        self.change_file(app);
        if !self.in_flight
            && self.change.is_empty()
            && let Some(user_id) = app.take_pending_drafts_load_user()
        {
            self.in_flight = true;
            let read_path = self.path.clone();
            let back = self.back.clone();
            self.tasks.spawn(async move {
                let loaded = load_pending_drafts_bounded(&read_path, user_id.clone()).await;
                let left_out = left_out_drafts_bounded(&read_path, user_id.clone(), &loaded).await;
                let _ = back.send((user_id, loaded, left_out));
            });
        }
        reap_shell_join_set("shell::pending_drafts", &mut self.tasks);
    }

    /// A load came back: merged into the app, which hands its drafts to the worker.
    fn on_loaded(&mut self, app: &mut App, (user_id, loaded, left_out): PendingDraftsLoaded) {
        self.in_flight = false;
        let damaged = matches!(loaded, Ok(crate::app::PendingDraftsLoad::DamagedSetAside));
        apply_loaded_pending_drafts(app, &user_id, loaded);
        app.tell_of_drafts_not_back(&user_id, damaged, &left_out);
    }

    /// Removes the file after a logout, or leaves in it what the store does not hold yet,
    /// once the change before is done, or the load.
    fn change_file(&mut self, app: &mut App) {
        reap_shell_join_set("shell::pending_drafts", &mut self.change);
        if self.in_flight || !self.change.is_empty() {
            return;
        }
        let path = self.path.clone();
        if app.take_pending_drafts_remove_request() {
            self.change
                .spawn(async move { remove_pending_drafts_bounded(&path).await });
        } else if let Some(left) = app.take_pending_drafts_left() {
            self.change.spawn(leave_pending_drafts_bounded(path, left));
        }
    }

    /// A change of the file has ended: the next can begin.
    async fn changed(&mut self) -> Option<()> {
        self.change.join_next().await.map(drop)
    }

    /// At quit, before the drafts are written: a load still on its way gets a moment;
    /// a file the quit would write over unread (that load's too, when it is late) is
    /// read now, bounded, its drafts kept below this run's, and one that cannot be read
    /// counts as locked, so the quit write never replaces unread drafts; a read that was
    /// started gets up to 500 ms to end.
    async fn finish_at_quit(mut self, app: &mut App) {
        if self.in_flight
            && let Ok(Some(loaded)) =
                rt::timeout(Duration::from_millis(250), self.loaded.recv()).await
        {
            self.on_loaded(app, loaded);
        }
        // A change of the file under way ends first, or it could go over what the quit
        // writes: it takes no longer than its own bound. (What else is to be changed is part
        // of the quit's write, or done after it.)
        while self.changed().await.is_some() {}
        if let Some(owner) = app.pending_drafts_to_read_before_quit() {
            match load_pending_drafts_bounded(&self.path, owner.clone()).await {
                Ok(crate::app::PendingDraftsLoad::Ready(drafts)) => {
                    app.keep_unmerged_pending_drafts(&owner, drafts);
                }
                Ok(crate::app::PendingDraftsLoad::Locked) | Err(()) => {
                    app.mark_pending_drafts_file_locked();
                }
                // Nothing of this account's there (any more).
                Ok(
                    crate::app::PendingDraftsLoad::Missing
                    | crate::app::PendingDraftsLoad::OtherOwner
                    | crate::app::PendingDraftsLoad::DamagedSetAside,
                ) => {}
            }
        }
        let _ = rt::timeout(Duration::from_millis(500), async {
            while self.tasks.join_next().await.is_some() {}
        })
        .await;
    }
}

/// Writes `left` as `pending-drafts.json`, the drafts of it that the store does not hold yet,
/// or removes the file if there is none, within a bounded blocking step.
async fn leave_pending_drafts_bounded(
    path: std::path::PathBuf,
    left: crate::app::PendingDraftsFile,
) {
    let _ = rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            // (Their file, though that of another account may have taken its place since.)
            let theirs = crate::app::bring_back_pending_drafts(&path, &left.owner);
            if !left.drafts.is_empty() {
                crate::app::write_pending_drafts(&path, &left);
            } else if theirs {
                remove_or_set_aside_pending_drafts_sync(&path, &left.owner);
            }
        }),
    )
    .await;
}

/// Removes `pending-drafts.json` and any set-aside or half-written sibling files within
/// a bounded blocking step (used on explicit logout).
async fn remove_pending_drafts_bounded(path: &std::path::Path) {
    let sweep = path.to_path_buf();
    let _ = rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            crate::storage::remove_with_siblings(&sweep);
        }),
    )
    .await;
}

/// Writes any unsaved offline drafts at quit via `storage::write_whole` inside a bounded
/// blocking step so a stuck data directory cannot hang shutdown.
async fn persist_pending_drafts_on_quit(app: &mut App, path: &std::path::Path) {
    let payload = app.take_unsaved_drafts_for_quit();
    let write_path = path.to_path_buf();
    let _ = rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            if let Some(payload) = payload {
                crate::app::write_pending_drafts(&write_path, &payload);
            }
            // Cut-off write halves go after this write, never during it: a write that
            // outlives the timeout keeps its half until it renames it.
            crate::storage::remove_written_halves(&write_path);
        }),
    )
    .await;
}

/// The quit's last steps for the drafts and the worker, in this order: a worker that
/// crashed without its crash being told yet is taken as down; what is still due for
/// `pending-drafts.json` is read; the drafts are written and the worker stopped, both
/// bounded.
async fn finish_drafts_and_worker_at_quit(
    app: &mut App,
    mut worker: WorkerLoopState,
    drafts_io: PendingDraftsIo,
    pending_drafts_path: &std::path::Path,
    demo: bool,
) {
    worker.take_gone_worker_at_quit(app);
    // What is still due for `pending-drafts.json` before the drafts are written: a load
    // on its way, a file the write would replace unread, removals that were started.
    if !demo {
        drafts_io.finish_at_quit(app).await;
    } else {
        drop(drafts_io);
    }
    // Let the worker finish handing any queued files to the send queue, or saving a
    // login (`matrix::saving`), and stop syncing cleanly, while `app` stays alive so
    // temporary voice and picture files stay on disk until the worker has read them. Also
    // wait (bounded) for any dying crashed `Client` slot so `runtime.shutdown_timeout`
    // never cuts a SQLite store write mid-flight.
    let wait = if app.sends_out() || app.login_open() {
        Duration::from_secs(7)
    } else {
        Duration::from_secs(3)
    };
    finish_worker_shutdown(app, worker, pending_drafts_path, demo, wait).await;
}

/// Persists any unsaved offline drafts, shuts down the active worker, drains any final
/// `LoggedOut` event, and awaits the active or previously dying `Client` slot drop within
/// `wait` so runtime shutdown does not cut a store write mid-flight.
async fn finish_worker_shutdown(
    app: &mut App,
    mut worker: WorkerLoopState,
    pending_drafts_path: &std::path::Path,
    demo: bool,
    wait: Duration,
) {
    if !demo {
        if app.take_pending_drafts_remove_request() {
            remove_pending_drafts_bounded(pending_drafts_path).await;
        }
        persist_pending_drafts_on_quit(app, pending_drafts_path).await;
    }
    let mut final_slot = worker.dying_client.take();
    if let (Some(matrix), Some(mut events)) = (worker.matrix.take(), worker.events.take()) {
        let live_slot = matrix.client_slot();
        if final_slot.as_ref().is_none_or(|slot| !slot.is_alive()) {
            final_slot = Some(live_slot);
        }
        wait_for_text_answers(app, &mut worker.held, &mut events, TEXT_ANSWER_WAIT).await;
        // The worker takes commands in order: the draft is written before it stops.
        app.shut_down_worker();
        // Close every command sender so the worker also sees the channel end.
        drop(matrix);
        let _ = rt::timeout(wait, drain_at_close(app, &mut worker.held, &mut events)).await;
        if !demo && app.take_pending_drafts_remove_request() {
            remove_pending_drafts_bounded(pending_drafts_path).await;
        }
    }
    // Drafts of the file were stored, just now or before; or some were refused just now.
    if !demo && let Some(left) = app.take_pending_drafts_at_close() {
        leave_pending_drafts_bounded(pending_drafts_path.to_path_buf(), left).await;
    }
    if let Some(slot) = final_slot
        && slot.is_alive()
    {
        let _ = slot.wait_until_dropped(wait).await;
    }
}

/// Shuts down an already-spawned Matrix worker if terminal/signal initialization fails
/// before the main loop starts, so the worker is never dropped mid-store-write.
async fn stop_worker_early(
    matrix: Option<matrix::MatrixHandle>,
    matrix_events: Option<crate::matrix::MatrixEventRx>,
) {
    if let Some(matrix) = matrix {
        matrix.shut_down();
        let _ = rt::timeout(Duration::from_secs(3), matrix.stopped()).await;
    }
    drop(matrix_events);
}

pub async fn run(paths: &Paths, config: &Config, demo: bool, target: Option<String>) -> Result<()> {
    // Spawn the Matrix worker before D-Bus portal and stdin terminal queries so keyring,
    // SQLite store opens, and SyncService setup overlap with OS/SSH round-trips. Any
    // startup error below explicitly shuts the worker down before returning.
    let (matrix, matrix_events) = if demo {
        (None, None)
    } else {
        // The app always has the back-pagination queue; the setting says only whether
        // the search history is fetched.
        let options = matrix::WorkerOptions::app(config.secret_store, config.search_history);
        let (handle, events) = matrix::spawn_with(paths.clone(), options);
        (Some(handle), Some(events))
    };

    let init = async {
        let (portal_scheme, scheme_watch) = crate::portal::SchemeWatch::start().await;
        let guard = TerminalGuard::enter(config.mouse, config.window_title)?;
        // Terminal queries (image protocol, kitty keyboard protocol, background colour)
        // go here in a single round-trip: on the alternate screen, where a terminal that
        // prints a question instead of answering does no harm, before mouse/focus reports
        // and before the event stream.
        guard.alternate_screen()?;
        let (graphics, term_reply) =
            crate::images::Graphics::detect_with_term(config.images, portal_scheme.is_none());
        guard.set_kitty_graphics(matches!(
            graphics.protocol,
            Some(crate::images::Protocol::Kitty { .. })
        ));
        guard.set_keyboard_enhanced(term_reply.is_some_and(|r| r.keyboard_enhanced));
        let initial_scheme = crate::portal::resolve_initial_scheme(portal_scheme, term_reply);
        let text_sizing = term_reply.is_some_and(|r| r.text_sizing);
        let placeholders_broken = term_reply.is_some_and(|r| r.placeholders_broken);
        let terminal = guard.activate()?;
        // Without these, a kill or a closed terminal window would skip all cleanup.
        let sigterm = signal(SignalKind::terminate())?;
        let sighup = signal(SignalKind::hangup())?;
        let theme_watch = crate::watch::ThemeWatch::start(paths)?;
        Ok::<_, anyhow::Error>((
            guard,
            terminal,
            graphics,
            text_sizing,
            placeholders_broken,
            initial_scheme,
            scheme_watch,
            sigterm,
            sighup,
            theme_watch,
        ))
    }
    .await;

    let (
        guard,
        mut terminal,
        graphics,
        text_sizing,
        placeholders_broken,
        initial_scheme,
        mut scheme_watch,
        mut sigterm,
        mut sighup,
        mut theme_watch,
    ) = match init {
        Ok(parts) => parts,
        Err(err) => {
            stop_worker_early(matrix, matrix_events).await;
            return Err(err);
        }
    };

    let mut events = input::TerminalInput::new();
    let mut tick = rt::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut app = App::new_in_scheme(
        config,
        Box::new(crate::storage::FsStorage::new(paths)),
        Box::new(crate::probes::NativeProbes),
        matrix.clone(),
        initial_scheme,
    );
    // As the terminal answered before the event stream existed: never asked again.
    app.set_keyboard_enhanced(guard.keyboard_enhanced());
    app.set_text_sizing(text_sizing);
    app.set_placeholders_broken(placeholders_broken);
    // Offload `/upload` completion/stat, avatar preparation, and key export/import stat
    // checks onto FsRunner's bounded detached threads so a hung mount (NFS/SSHFS/FUSE)
    // cannot freeze the UI thread or starve Tokio's blocking pool.
    app.set_async_fs_queries(true);
    // The demo is for looking around: what is changed there is not written into the
    // real configuration, and any local crash note from a real run is not loaded.
    if !demo {
        app.set_config_stored(true);
        // Read when a session is up: whose list it is must be known first.
        app.set_saved_stored(true);
        app.set_crash_note(
            crate::crash::read_note_file(&paths.crash_note_file()).map(|note| note.format()),
        );
    }
    app.set_startup_target(target);
    // Copies of sounds and mpv's sockets, and converted videos; what an earlier run left
    // there goes now. Kept synchronous before the loop rather than deferred to a
    // background task: a deferred sweep could delete fresh temp sounds, mpv sockets, or
    // converted videos created by this run.
    crate::audio::remove_leftovers(&paths.audio_dir());
    crate::transcode::remove_leftovers(&paths.video_dir());
    // So do pictures pasted from the clipboard that a killed run left unsent, and the
    // files of an editor open when it was killed.
    crate::clipboard::remove_leftovers(&paths.compose_dir());
    crate::editor::remove_leftovers(&paths.compose_dir());
    // And what a download or an archive being written left in the download folder: a
    // hidden, decrypted `.part` of a run that was killed (`files::remove_leftovers`). In
    // the background: that folder may be large, or on a slow network share, and the
    // first frame need not wait for it. What this run writes meanwhile is never taken
    // for a leftover (its process runs).
    if !demo {
        let downloads = app.download_dir();
        drop(tokio::task::spawn_blocking(move || {
            crate::files::remove_leftovers(&downloads);
        }));
        // Sweep cut-off `pending-drafts.json.<pid>-<n>.new` write halves without
        // touching `pending-drafts.json` itself (safe for profiles held as newer),
        // bounded: a hung data folder does not hold the start.
        let drafts_file = paths.pending_drafts_file();
        let _ = rt::timeout(
            PENDING_DRAFTS_IO_TIMEOUT,
            tokio::task::spawn_blocking(move || {
                crate::storage::remove_written_halves(&drafts_file);
            }),
        )
        .await;
    }
    app.set_audio_dir(paths.audio_dir());
    // The demo keeps no notes in a file, as it writes no settings. Offline drafts from a
    // prior disconnected quit stay untouched on disk until a session reaches `LoggedIn`.
    if !demo {
        app.keep_notes_stored(paths.audio_dir());
    }
    if demo {
        app.add_demo_space();
        app.maybe_open_startup_target();
    }
    let notify_icons = Arc::new(icon_cache::IconCache::new(paths.notify_icons_dir()));
    struct NotifyCacheGuard(Arc<icon_cache::IconCache>);
    impl Drop for NotifyCacheGuard {
        fn drop(&mut self) {
            self.0.clear();
        }
    }
    let _notify_cache_guard = NotifyCacheGuard(Arc::clone(&notify_icons));
    let mut encoded_images = app.start_images(graphics);
    // Bound newly-encoded inline pictures per draw frame so media-heavy rooms stream in
    // smoothly across a few frames instead of stalling the UI thread.
    app.images
        .set_encode_budget(Some(crate::images::NATIVE_ENCODE_PER_FRAME));
    // Clicks on desktop notifications come back here, as the room to open.
    let (notice_clicks, mut clicked) =
        tokio::sync::mpsc::unbounded_channel::<crate::notify::Click>();
    // Pictures read from the clipboard come back here.
    let (pasted, mut pasted_back) = tokio::sync::mpsc::unbounded_channel();
    // What the audio players say comes back here; their tasks end with them.
    let (player_news, mut player_back) = tokio::sync::mpsc::unbounded_channel();
    let mut players = rt::JoinSet::new();
    // And what a recording says; kept separate so releasing the terminal for `$EDITOR`
    // can drain recordings without disturbing playback.
    let (record_news, mut record_back) = tokio::sync::mpsc::unbounded_channel();
    let mut recorders = rt::JoinSet::new();
    // So do the programs that transcribe and translate, and what they wrote.
    let (note_news, mut note_back) = tokio::sync::mpsc::unbounded_channel();
    let mut note_programs = rt::JoinSet::new();
    // The same for the summary command of "catch up".
    let (summary_news, mut summary_back) = tokio::sync::mpsc::unbounded_channel();
    let mut summaries = rt::JoinSet::new();
    // And how the looks at attached videos, and their conversions, go.
    let (video_news, mut video_back) = tokio::sync::mpsc::unbounded_channel();
    let mut conversions = rt::JoinSet::new();
    // Temporary WAV files created off-thread for audio transcription (`A4-9`).
    let (wav_news, mut wav_back) = tokio::sync::mpsc::unbounded_channel();
    let mut wav_tasks = rt::JoinSet::new();
    // Background filesystem queries (`/upload`, avatar fields, key file stat checks) run on
    // dedicated detached `std::thread`s capped globally so a stale NFS/SSHFS mount cannot
    // starve Tokio's blocking pool (SQLite / `$EDITOR` / image decoding) or runtime shutdown.
    let (fs_news, mut fs_back) = tokio::sync::mpsc::unbounded_channel();
    let fs_runner = fs_runner::FsRunner::new(fs_news);
    // Asynchronous load/remove tasks for `pending-drafts.json` so a hung data folder
    // never stalls terminal input or drawing after `LoggedIn`.
    let mut drafts_io = PendingDraftsIo::new(paths.pending_drafts_file());
    // Worker handle, event receiver, `$EDITOR`-held events, and bounded restart budget.
    let mut worker = WorkerLoopState {
        alive: matrix_events.is_some(),
        matrix,
        events: matrix_events,
        held: external_editor::HeldEvents::default(),
        budget: WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };
    // The frames of pictures that play go out between the draws.
    let mut pace = motion::Pace::new(crate::portal::in_ssh_session());
    // Coalesced input events paused mid-batch while a single-slot shell hand-off runs.
    let mut pending_input: VecDeque<CrosstermEvent> = VecDeque::new();

    // The Enter that started the app in the shell may still be down.
    app.enter_may_be_down();
    // An error ends the loop, not the function: what runs after it (players stopped,
    // the worker shut down cleanly) runs for an error too, and the error is returned
    // then. Returned at once, it dropped the runtime under the worker, whose store
    // write in flight was cancelled; matrix-sdk-sqlite panics over that. A panic ends
    // the app, but not before the draft is saved (see `save_draft_after_panic`).
    let outcome = catching_panic(async {
        while !app.should_quit() {
            if !demo {
                drafts_io.start_requested(&mut app);
            }
            if !demo && app.take_worker_restart_request() && !worker.alive {
                worker.budget.reset();
                let _ = worker.try_respawn(paths, config.secret_store, &mut app, Instant::now());
            }
            // What the app asked of the desktop, as soon as it asked.
            if let Some(cleared) = carry_out(
                app.take_os_requests(),
                &notify_icons,
                &paths.crash_note_file(),
            ) {
                app.finish_clear_crash_note(cleared);
            }
            if app.suspend_requested {
                app.suspend_requested = false;
                // What played or recorded was told to stop: wait for them to end, and abort
                // any that outlive the grace so no child process group stays alive across
                // SIGTSTP (they are not stopped with the terminal).
                let _ = drain_or_abort(&mut players, Duration::from_secs(1)).await;
                if !drain_or_abort(&mut recorders, Duration::from_secs(2)).await {
                    app.cancel_recording();
                }
                // The terminal frees its copies of the pictures now, in case we are
                // never resumed; they are sent again when drawn.
                flush_images(&mut app, terminal.backend_mut());
                // A video being converted is not given up: its ffmpeg (a process group
                // of its own, too) stops with us and goes on when we are back. So do
                // the programs run for a message (transcribing, translating) and the
                // summary command, whose time waits meanwhile.
                crate::child::hold_programs(true);
                crate::transcode::hold(true);
                crate::audio::hold_programs(true);
                let suspended = suspend(&mut terminal);
                crate::audio::hold_programs(false);
                crate::transcode::hold(false);
                crate::child::hold_programs(false);
                suspended?;
                app.terminal_is_back();
                app.mark_dirty();
            }
            if let Some(request) = app.take_editor_request() {
                // A running recording was told to stop when the editor was requested; wait
                // for it to finish (or kill it) before giving the terminal to the editor.
                if !drain_or_abort(&mut recorders, Duration::from_secs(2)).await {
                    app.cancel_recording();
                }
                // As for Ctrl-Z: the terminal frees its copies of the pictures now.
                flush_images(&mut app, terminal.backend_mut());
                // Its reader thread would take the keys meant for the editor: the stream
                // is dropped, and a new one is read from once we are back.
                pending_input.clear();
                drop(std::mem::replace(&mut events, input::TerminalInput::new()));
                rt::sleep(Duration::from_millis(50)).await;
                absorb_reader_wake();
                release();
                // The file goes into a folder of its own in the profile's private folder
                // (swept at start and at the end), with what the editor puts beside it.
                let dir = paths.compose_dir();
                // What is too long to take is kept with the profile's data, not there.
                let keep_in = paths.kept_edits_dir();
                let editor = crate::editor::Editor::default();
                let runner = editor.clone();
                // A blocking child: the worker, a task of its own, goes on syncing; what it
                // says meanwhile is held, each snapshot once, and handled when we are back.
                let task = tokio::task::spawn_blocking(move || {
                    crate::editor::edit_keeping(&request, &dir, &keep_in, |argv, file| {
                        runner.run(argv, file)
                    })
                });
                // Told to end meanwhile (a logout, the terminal window closed), the app
                // tells the editor and ends after it.
                let asked = async {
                    tokio::select! {
                        _ = sigterm.recv() => libc::SIGTERM,
                        _ = sighup.recv() => libc::SIGHUP,
                    }
                };
                let (outcome, asked_to_end) = external_editor::hold_events_while(
                    external_editor::end_on_signal(
                        task,
                        &editor,
                        asked,
                        external_editor::EDITOR_GRACE,
                    ),
                    worker.events.as_mut(),
                    &mut worker.held,
                )
                .await;
                let (outcome, kept) = outcome.unwrap_or((
                    crate::editor::Outcome::Failed(crate::editor::Failure::Launch),
                    None,
                ));
                let ends = external_editor::back_from_editor(
                    &mut app,
                    (outcome, kept.as_ref()),
                    asked_to_end,
                    || {
                        absorb_reader_wake();
                        resume(&mut terminal)
                    },
                )?;
                if ends {
                    continue;
                }
            }
            if let Some(request) = app.take_paste_request() {
                // Off the UI thread: the tool may take its time (up to its limit), and the
                // picture is decoded to check it. Messages and keys are handled meanwhile.
                // The picture goes into the profile's private folder, swept at start and
                // at the end.
                let dir = paths.compose_dir();
                let back = pasted.clone();
                rt::spawn(async move {
                    let id = request.id;
                    let result = tokio::task::spawn_blocking(move || {
                        crate::clipboard::paste(&request, &dir, crate::clipboard::run_tool)
                    })
                    .await
                    .unwrap_or(Err(crate::clipboard::Failure::Failed));
                    // Nobody to take it only once the app has ended: then the picture's
                    // file is removed as the answer is dropped.
                    let _ = back.send(crate::clipboard::Done { id, result });
                });
            }
            if let Some(mut request) = app.take_audio_start() {
                name_socket(&mut request, &paths.audio_dir());
                // A task on the async threads, which live as long as the app: the player is
                // started from there (see `audio::play`).
                let id = request.id;
                let news = player_news.clone();
                let news_fail = player_news.clone();
                players.spawn(spawn_guarded_shell_child(
                    "shell::player",
                    crate::audio::run(request, news),
                    news_fail,
                    move || crate::audio::PlayerUpdate {
                        id,
                        event: crate::audio::PlayerEvent::Ended(crate::audio::End::Failed),
                    },
                ));
            }
            if let Some(request) = app.take_record_start() {
                // As the players: the programs are tied to the thread that starts them.
                let id = request.id;
                let news = record_news.clone();
                let news_fail = record_news.clone();
                recorders.spawn(spawn_guarded_shell_child(
                    "shell::recorder",
                    crate::audio::record::run(request, news),
                    news_fail,
                    move || crate::audio::record::RecordUpdate {
                        id,
                        event: crate::audio::record::RecordEvent::Failed(
                            crate::audio::record::Failure::Unexpected,
                        ),
                    },
                ));
            }
            reap_shell_join_set("shell::player", &mut players);
            reap_shell_join_set("shell::recorder", &mut recorders);
            // A transcription's converted sound gets its file next to the fetched one,
            // created off the UI thread so a slow runtime directory never stalls input.
            for request in app.take_wav_requests() {
                spawn_wav_temp_file(request, wav_news.clone(), &mut wav_tasks);
            }
            reap_shell_join_set("shell::wav_temp", &mut wav_tasks);
            for query in app.take_fs_queries() {
                fs_runner.submit(query);
            }
            for request in app.take_note_starts() {
                let id = request.id;
                let news = note_news.clone();
                let news_fail = note_news.clone();
                note_programs.spawn(spawn_guarded_shell_child(
                    "shell::note",
                    crate::textcmd::run(request, news),
                    news_fail,
                    move || crate::textcmd::Done {
                        id,
                        result: Err(crate::textcmd::Failure::Unexpected),
                    },
                ));
            }
            reap_shell_join_set("shell::note", &mut note_programs);
            if let Some(request) = app.take_summary_start() {
                let id = request.id;
                let news = summary_news.clone();
                let news_fail = summary_news.clone();
                summaries.spawn(spawn_guarded_shell_child(
                    "shell::summary",
                    crate::catchup::run(request, news),
                    news_fail,
                    move || crate::catchup::Done {
                        id,
                        outcome: crate::catchup::Outcome::Failed(crate::catchup::Failure::Exit),
                    },
                ));
            }
            reap_shell_join_set("shell::summary", &mut summaries);
            for request in app.take_transcode_starts() {
                // As the players: ffmpeg is tied to the thread that starts it. The
                // converted video goes into the profile's own folder, on disk.
                let dir = paths.video_dir();
                let id = request.id;
                let news = video_news.clone();
                let news_fail = video_news.clone();
                conversions.spawn(spawn_guarded_shell_child(
                    "shell::transcode",
                    crate::transcode::run(request, dir, news),
                    news_fail,
                    move || crate::transcode::Update {
                        id,
                        event: crate::transcode::Event::Failed,
                    },
                ));
            }
            reap_shell_join_set("shell::transcode", &mut conversions);
            set_mouse(app.mouse_on())?;
            set_window_title(app.window_title_on())?;
            if app.take_repaint() {
                // As after a resize: pictures are sent again with the fresh screen.
                app.images.forget_encoded();
                clear(&mut terminal)?;
                app.mark_dirty();
            }
            // A recovery key goes this way too: wiped once it is written.
            if let Some(text) = app.take_pending_copy() {
                copy_to_clipboard(&text)?;
            }
            let ready = app.take_notices_with_icons();
            // The icon files are written for the session they are made in: a job
            // still waiting when the session ends writes none.
            let icon_cache = Some((Arc::clone(&notify_icons), notify_icons.epoch()));
            for (notice, icon) in &ready.items {
                crate::notify::show(
                    ready.mode,
                    notice,
                    ready.preview,
                    icon,
                    icon_cache.clone(),
                    Some(&notice_clicks),
                );
            }
            for (notice, icon) in &ready.reminders {
                crate::notify::show_reminder(
                    ready.mode,
                    notice,
                    ready.preview,
                    icon,
                    icon_cache.clone(),
                    Some(&notice_clicks),
                );
            }
            if app.take_dirty() {
                draw_frame(&mut terminal, &mut app)?;
            }
            if !pending_input.is_empty() {
                apply_input_queue(&mut pending_input, &mut app);
                continue;
            }
            tokio::select! {
                batch = events.next_batch() => {
                    apply_input_batch(batch.events, &mut pending_input, &mut app);
                    match batch.end {
                        None => {}
                        Some(InputEnd::Closed) => break,
                        Some(InputEnd::Failed(err)) => return Err(err.into()),
                    }
                }
                event = external_editor::next_matrix_event(
                    &mut worker.held,
                    worker.events.as_mut(),
                ), if worker.alive => match event {
                    Some(event) => match drain_matrix_events(
                        event,
                        &mut worker.held,
                        worker.events.as_mut(),
                        &mut app,
                    ) {
                        WorkerDrainStop::Continue => {}
                        WorkerDrainStop::Crashed => {
                            worker.on_crash(paths, &mut app, Instant::now());
                        }
                        WorkerDrainStop::NeedsRestart => {
                            worker.on_needs_restart(&mut app);
                        }
                    },
                    None => worker.on_crash(paths, &mut app, Instant::now()),
                },
                () = rt::until(worker.restart_at), if !demo => {
                    let _ = worker.try_respawn(
                        paths,
                        config.secret_store,
                        &mut app,
                        Instant::now(),
                    );
                }
                Some(click) = clicked.recv() => app.on_matrix(MatrixEvent::NoticeClicked {
                    room_id: click.room_id,
                    event: click.event,
                }),
                Some(done) = pasted_back.recv() => app.finish_paste(done),
                Some(update) = player_back.recv() => app.on_audio(update),
                Some(done) = note_back.recv() => app.on_note_done(done),
                Some(done) = summary_back.recv() => app.on_summary(done),
                Some(update) = video_back.recv() => app.on_transcode(update),
                Some(update) = record_back.recv() => app.on_recording(update),
                Some((request, wav)) = wav_back.recv() => app.on_wav_file(request, wav),
                Some(reply) = fs_back.recv() => app.on_fs_reply(reply),
                Some(loaded) = drafts_io.loaded.recv() => drafts_io.on_loaded(&mut app, loaded),
                // The next change of the file starts at the top of the loop.
                Some(_) = drafts_io.change.join_next() => {}
                _ = theme_watch.changed() => app.reload_theme(),
                scheme = scheme_watch.changed() => app.on_color_scheme(scheme),
                Some(done) = encoded_images.recv() => app.on_image_encoded(done),
                () = rt::until(pace.due(terminal.backend(), &app.images)) => {
                    pace.turn(terminal.backend_mut(), &mut app.images, motion::writable)?;
                }
                // Progressive image-encode budget (or overwritten emoji) requested another
                // frame: yield briefly to input events, then paint without waiting 250 ms.
                () = rt::sleep(PROGRESSIVE_DRAW_WAIT), if app.dirty => {}
                _ = rt::until(app.fs_query_deadline()) => {
                    fs_runner.promote_expired();
                    app.tick_fs_queries();
                }
                _ = rt::until(app.search_debounce_deadline()) => app.tick_global_search(),
                _ = rt::until(app.user_search_debounce_deadline()) => app.tick_user_search(),
                _ = rt::until(app.dir_search_debounce_deadline()) => app.tick_dir_search(),
                _ = tick.tick() => app.on_tick(),
                _ = tokio::signal::ctrl_c() => app.quit(),
                _ = sigterm.recv() => app.quit(),
                _ = sighup.recv() => app.quit(),
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;
    // A clipboard tool (or ffmpeg asked what it can do) that still runs, on a blocking
    // thread the runtime would wait for at its end, is killed now.
    crate::clipboard::stop_tools();
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(panic) => {
            save_draft_after_panic(&mut app, worker.matrix.as_ref(), PANIC_SAVE_WAIT).await;
            std::panic::resume_unwind(panic);
        }
    };
    flush_images(&mut app, terminal.backend_mut());
    // What plays stops with the app, and its file goes; a player that does not end in
    // time is killed as its task is dropped.
    app.stop_audio();
    // So do the programs that transcribe and translate, and a recording.
    app.stop_notes();
    app.cancel_recording();
    // And a conversion: ffmpeg is killed, its file removed.
    app.stop_conversions();
    let stopped = async {
        while players.join_next().await.is_some() {}
        while recorders.join_next().await.is_some() {}
        while note_programs.join_next().await.is_some() {}
        while conversions.join_next().await.is_some() {}
    };
    let _ = rt::timeout(Duration::from_secs(2), stopped).await;
    drop(players);
    drop(recorders);
    drop(note_programs);
    drop(conversions);
    // A summary command that still runs is killed as its task is dropped.
    drop(summaries);
    finish_drafts_and_worker_at_quit(
        &mut app,
        worker,
        drafts_io,
        &paths.pending_drafts_file(),
        demo,
    )
    .await;
    drop(app);
    crate::audio::remove_leftovers(&paths.audio_dir());
    crate::transcode::remove_leftovers(&paths.video_dir());
    crate::clipboard::remove_leftovers(&paths.compose_dir());
    crate::editor::remove_leftovers(&paths.compose_dir());
    outcome
}

/// Runs the interface's loop, catching a panic in it for [`save_draft_after_panic`].
async fn catching_panic<T>(app_loop: impl Future<Output = T>) -> std::thread::Result<T> {
    std::panic::AssertUnwindSafe(app_loop).catch_unwind().await
}

/// The interface's loop panicked: the hook has handed the terminal back and printed the
/// panic. What was being written goes to the worker, which still runs, and the worker
/// is given up to `wait` to store it before the app ends (a draft is otherwise saved
/// only after a pause in typing).
async fn save_draft_after_panic(
    app: &mut App,
    matrix: Option<&matrix::MatrixHandle>,
    wait: Duration,
) {
    app.shut_down_worker();
    if let Some(matrix) = matrix {
        let _ = rt::timeout(wait, matrix.stopped()).await;
    }
}

/// At quit: a message sent a moment ago is still the stored draft until the worker says
/// the send queue holds it. Its answer is waited for, up to `wait`, so that the draft is
/// removed if it went (it would come back at the next start), and written again with
/// the text if it did not. What the worker said already and was held (while the
/// external editor had the terminal, or past a batch's budget) comes first: the answer
/// may be among it.
async fn wait_for_text_answers(
    app: &mut App,
    held: &mut external_editor::HeldEvents,
    events: &mut crate::matrix::MatrixEventRx,
    wait: Duration,
) {
    let answered = async {
        while app.texts_out() {
            match external_editor::next_matrix_event(held, Some(&mut *events)).await {
                Some(event) => app.on_matrix(event),
                None => break,
            }
        }
    };
    let _ = rt::timeout(wait, answered).await;
}

/// Once the worker was told to stop: what it says until it has, held events first. A
/// logout that ends while the app closes still takes along what the account kept here, and
/// what is stored meanwhile leaves the drafts file, or comes into it if it is refused.
async fn drain_at_close(
    app: &mut App,
    held: &mut external_editor::HeldEvents,
    events: &mut crate::matrix::MatrixEventRx,
) {
    while let Some(event) = external_editor::next_matrix_event(held, Some(&mut *events)).await {
        if matches!(
            event,
            MatrixEvent::LoggedOut
                | MatrixEvent::DraftSaved { .. }
                | MatrixEvent::DraftNotSaved { .. }
                | MatrixEvent::DraftsKept { .. }
        ) {
            app.on_matrix(event);
        }
    }
}

/// Runs a shell child task (`audio`, `record`, `textcmd`, `catchup`, `transcode`) with
/// panic recovery so a panic delivers `on_panic()` instead of wedging UI guards.
async fn spawn_guarded_shell_child<F, T>(
    label: &'static str,
    work: F,
    news: tokio::sync::mpsc::UnboundedSender<T>,
    on_panic: impl FnOnce() -> T,
) where
    F: std::future::Future<Output = ()>,
{
    crate::reply_guard::run_or_reply_on_panic(label, work, move || {
        let _ = news.send(on_panic());
    })
    .await;
}

/// Creates a transcription WAV temp file off the async UI thread via `spawn_blocking`.
fn spawn_wav_temp_file(
    request: crate::app::WavRequest,
    back: tokio::sync::mpsc::UnboundedSender<(
        crate::app::WavRequest,
        std::io::Result<crate::audio::TempAudio>,
    )>,
    wav_tasks: &mut rt::JoinSet<()>,
) {
    wav_tasks.spawn(async move {
        let dir = request.dir.clone();
        let wav = tokio::task::spawn_blocking(move || create_wav_temp_file_sync(&dir))
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("wav temp file task failed")));
        let _ = back.send((request, wav));
    });
}

#[cfg(test)]
static LAST_WAV_THREAD: std::sync::Mutex<Option<std::thread::ThreadId>> =
    std::sync::Mutex::new(None);

fn create_wav_temp_file_sync(dir: &std::path::Path) -> std::io::Result<crate::audio::TempAudio> {
    #[cfg(test)]
    {
        *crate::locks::lock_or_recover(&LAST_WAV_THREAD) = Some(std::thread::current().id());
    }
    crate::audio::TempAudio::create(dir, Some("audio/wav"), &[])
}

/// Reaps completed shell child tasks, logging a sanitized warning if any panicked past
/// its inner guard (for example, during drop).
fn reap_shell_join_set(label: &'static str, set: &mut rt::JoinSet<()>) {
    while let Some(res) = set.try_join_next() {
        if let Err(err) = res
            && err.is_panic()
        {
            tracing::warn!(task = label, "shell child task panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::Command;
    use ratatui::Terminal;
    use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Size};
    use ratatui::widgets::Paragraph;

    use super::{
        EnableMouseButtons, FrameWriter, KITTY_DELETE_ALL, POP_TITLE, PUSH_TITLE, base64,
        restore_modes_to,
    };

    /// A6-8: what opened a link is waited for once it ends, in a process group of its
    /// own. Before, it was started and forgotten: each link opened left a zombie behind
    /// for as long as the app ran (`becomes` below then waits in vain), and it shared
    /// the app's group.
    #[tokio::test]
    async fn what_opened_a_link_is_waited_for_and_has_a_group_of_its_own() {
        let pid = super::open_with("sleep", "1").expect("it started");
        let pid = libc::pid_t::try_from(pid).unwrap();
        // SAFETY: a plain system call; the program runs for a second.
        assert_eq!(unsafe { libc::getpgid(pid) }, pid);
        assert!(
            crate::audio::becomes(pid, |state| state.is_none()).await,
            "it was waited for"
        );
        assert_eq!(super::open_with("/nonexistent/opener", "x"), None);
    }

    /// A terminal that cannot say where its cursor is, as while the event stream's reader
    /// thread waits: asking returns an error instead of the two-second wait.
    struct NoCursorAnswer(TestBackend);

    impl Backend for NoCursorAnswer {
        type Error = std::io::Error;

        fn draw<'a, I>(&mut self, content: I) -> std::io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.0.draw(content).map_err(|never| match never {})
        }
        fn hide_cursor(&mut self) -> std::io::Result<()> {
            self.0.hide_cursor().map_err(|never| match never {})
        }
        fn show_cursor(&mut self) -> std::io::Result<()> {
            self.0.show_cursor().map_err(|never| match never {})
        }
        fn get_cursor_position(&mut self) -> std::io::Result<Position> {
            Err(std::io::Error::other("not read within a normal duration"))
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> std::io::Result<()> {
            self.0
                .set_cursor_position(position)
                .map_err(|never| match never {})
        }
        fn clear(&mut self) -> std::io::Result<()> {
            self.0.clear().map_err(|never| match never {})
        }
        fn clear_region(&mut self, clear_type: ClearType) -> std::io::Result<()> {
            self.0
                .clear_region(clear_type)
                .map_err(|never| match never {})
        }
        fn size(&self) -> std::io::Result<Size> {
            self.0.size().map_err(|never| match never {})
        }
        fn window_size(&mut self) -> std::io::Result<WindowSize> {
            self.0.window_size().map_err(|never| match never {})
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush().map_err(|never| match never {})
        }
    }

    fn screen(terminal: &Terminal<NoCursorAnswer>) -> String {
        let buffer = terminal.backend().0.buffer();
        buffer.content().iter().map(Cell::symbol).collect()
    }

    #[test]
    fn clearing_asks_the_terminal_nothing_and_the_next_draw_writes_every_cell() {
        let mut terminal = Terminal::new(NoCursorAnswer(TestBackend::new(12, 2))).unwrap();
        let draw = |terminal: &mut Terminal<NoCursorAnswer>| {
            terminal
                .draw(|frame| frame.render_widget(Paragraph::new("hello"), frame.area()))
                .unwrap();
        };
        draw(&mut terminal);
        assert!(screen(&terminal).starts_with("hello"));
        // ratatui's own clear would fail here: it asks where the cursor is first.
        super::clear(&mut terminal).expect("clearing must not ask for the cursor");
        assert_eq!(screen(&terminal).trim(), "", "the screen is cleared");
        // The same frame again: written in full, not left out as unchanged.
        draw(&mut terminal);
        assert!(screen(&terminal).starts_with("hello"));
    }

    #[test]
    fn mouse_capture_enables_buttons_and_drag_without_any_motion() {
        let mut ansi = String::new();
        EnableMouseButtons.write_ansi(&mut ansi).unwrap();
        assert!(ansi.contains("\x1b[?1000h"));
        assert!(ansi.contains("\x1b[?1002h"));
        assert!(ansi.contains("\x1b[?1015h"));
        assert!(ansi.contains("\x1b[?1006h"));
        assert!(!ansi.contains("1003"));
    }

    #[test]
    fn the_title_is_saved_and_put_back_on_the_terminals_title_stack() {
        // xterm's window manipulation: 22 saves, 23 restores; 0 is both the window
        // and the icon title, which the title we set (OSC 0) changes together.
        assert_eq!(PUSH_TITLE, "\x1b[22;0t");
        assert_eq!(POP_TITLE, "\x1b[23;0t");
    }

    /// A7-1 (Finding #1): a panic inside `terminal.draw(...)` after queuing
    /// `BeginSynchronizedUpdate` when the cursor is hidden MUST NOT flush `\x1b[?2026h` or
    /// `\x1b[?25h` during `ratatui::Terminal::drop` (`show_cursor()` -> `execute!`).
    #[test]
    fn frame_writer_discards_buffered_begin_sync_update_on_panic_after_restore() {
        use std::io::{self, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        use ratatui::TerminalOptions;
        use ratatui::Viewport;

        #[derive(Clone, Default)]
        struct SharedSink(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedSink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // Exercise a real `Terminal<TermBackend<FrameWriter<_>>>`:
        // 1. Render one frame without setting a cursor (so ratatui marks `hidden_cursor = true`
        //    and its `Drop` will call `backend.show_cursor()` -> `execute!` -> `flush()`).
        // 2. Queue `BeginSynchronizedUpdate` + `SetTitle("stale")` for the next frame.
        // 3. Simulate the panic hook calling `restore()` (clearing `active`) right before
        //    panicking inside `terminal.draw(...)` with `terminal` moved into `catch_unwind`.
        let sink = SharedSink::default();
        let active = Arc::new(AtomicBool::new(true));
        let restore_sink = sink.clone();
        let restore_active = Arc::clone(&active);
        let inspect_sink = sink.clone();

        let out = FrameWriter::with_active_flag(64 * 1024, sink, Arc::clone(&active));
        let mut terminal = Terminal::with_options(
            super::TermBackend::new(out),
            TerminalOptions {
                viewport: Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 20, 4)),
            },
        )
        .unwrap();
        // Frame 1: no cursor position -> ratatui hides cursor so `Terminal::drop` will try
        // to emit `Show` (`\x1b[?25h`) and flush `FrameWriter` when dropped.
        terminal
            .draw(|f| f.render_widget(Paragraph::new("frame 1"), f.area()))
            .unwrap();
        inspect_sink.0.lock().unwrap().clear();

        let restore_end = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let record_restore_end = Arc::clone(&restore_end);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            crossterm::queue!(
                terminal.backend_mut(),
                crossterm::terminal::BeginSynchronizedUpdate,
                crossterm::terminal::SetTitle("stale")
            )
            .unwrap();
            let _ = terminal.draw(|_frame| {
                // Panic hook runs *before* stack unwinding drops `terminal`.
                restore_active.store(false, Ordering::SeqCst);
                let mut hook_out = restore_sink.clone();
                restore_modes_to(&mut hook_out, false, false, "");
                record_restore_end.store(restore_sink.0.lock().unwrap().len(), Ordering::SeqCst);
                panic!("simulated ui::draw panic");
            });
        }));
        assert!(caught.is_err());

        let emitted = String::from_utf8(inspect_sink.0.lock().unwrap().clone()).unwrap();
        let after_restore = restore_end.load(Ordering::SeqCst);
        let end_sync = emitted
            .find("\x1b[?2026l")
            .expect("restore emitted EndSynchronizedUpdate");
        assert!(
            emitted.contains("\x1b[?1049l"),
            "restore emitted LeaveAlternateScreen"
        );
        assert_eq!(
            &emitted[after_restore..],
            "",
            "Terminal::drop leaked bytes after restore(): {:?}",
            &emitted[after_restore..]
        );
        assert!(
            !emitted[end_sync..].contains("\x1b[?2026h"),
            "BeginSynchronizedUpdate flushed after EndSynchronizedUpdate: {emitted:?}"
        );
        assert!(
            !emitted.contains("\x1b[?2026h"),
            "unflushed BeginSynchronizedUpdate must be discarded on drop: {emitted:?}"
        );
        assert!(
            !emitted.contains("stale"),
            "unflushed SetTitle must be discarded on drop: {emitted:?}"
        );

        // Normal complete frames flush all buffered bytes cleanly when active.
        let ok_sink = SharedSink::default();
        let ok_active = Arc::new(AtomicBool::new(true));
        {
            let mut out = FrameWriter::with_active_flag(64 * 1024, ok_sink.clone(), ok_active);
            crossterm::queue!(out, crossterm::terminal::BeginSynchronizedUpdate).unwrap();
            out.write_all(b"CELLS").unwrap();
            crossterm::queue!(out, crossterm::terminal::EndSynchronizedUpdate).unwrap();
            out.flush().unwrap();
        }
        let ok_text = String::from_utf8(ok_sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            ok_text.contains("\x1b[?2026hCELLS\x1b[?2026l"),
            "{ok_text:?}"
        );
    }

    /// A7-5: `restore()` clears Kitty graphics right before `LeaveAlternateScreen` iff
    /// `KITTY_GRAPHICS` is active.
    #[test]
    fn restore_emits_kitty_delete_all_before_leave_alt_screen_only_when_active() {
        let mut with_kitty = Vec::new();
        let playing = "\x1b_Ga=d,d=I,q=2,i=7\x1b\\";
        restore_modes_to(&mut with_kitty, true, true, playing);
        let with_kitty = String::from_utf8(with_kitty).unwrap();
        let end_sync = with_kitty
            .find("\x1b[?2026l")
            .expect("EndSynchronizedUpdate");
        let kitty_del = with_kitty
            .find(KITTY_DELETE_ALL)
            .expect("KITTY_DELETE_ALL when kitty graphics active");
        let leave_alt = with_kitty
            .find("\x1b[?1049l")
            .expect("LeaveAlternateScreen");
        assert!(
            end_sync < kitty_del && kitty_del < leave_alt,
            "expected EndSync < KittyDeleteAll < LeaveAlt: {with_kitty:?}"
        );
        // On the screen they are on, too: the main screen has pictures of its own.
        let animation = with_kitty.find(playing).expect("the picture that plays");
        assert!(end_sync < animation && animation < kitty_del);

        let mut without_kitty = Vec::new();
        restore_modes_to(&mut without_kitty, false, false, "");
        let without_kitty = String::from_utf8(without_kitty).unwrap();
        assert!(
            !without_kitty.contains(KITTY_DELETE_ALL),
            "must not emit Kitty graphics delete when inactive: {without_kitty:?}"
        );
        assert!(without_kitty.contains("\x1b[?1049l"));
    }

    #[test]
    fn base64_pads_correctly() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("ünï", "w7xuw68="),
        ] {
            assert_eq!(base64(plain.as_bytes()), encoded);
        }
    }

    #[tokio::test]
    async fn drain_or_abort_waits_for_quick_tasks_and_aborts_hung_ones() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct OnDrop(Arc<AtomicBool>);
        impl Drop for OnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let mut quick = tokio::task::JoinSet::new();
        let finished = Arc::new(AtomicBool::new(false));
        let mark = Arc::clone(&finished);
        quick.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            mark.store(true, Ordering::SeqCst);
        });
        assert!(super::drain_or_abort(&mut quick, std::time::Duration::from_secs(1)).await);
        assert!(finished.load(Ordering::SeqCst));

        let mut hung = tokio::task::JoinSet::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = OnDrop(Arc::clone(&dropped));
        hung.spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        // Let the spawned task start so the drop guard lives inside its future.
        tokio::task::yield_now().await;
        assert!(!super::drain_or_abort(&mut hung, std::time::Duration::from_millis(30)).await);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(hung.is_empty());
    }

    /// When a session ends the app asks for the icon files of its desktop
    /// notifications to go: the folder goes, and a file still waiting to be written
    /// for that session is not written any more.
    #[test]
    fn the_end_of_a_session_clears_the_icon_files_of_notifications() {
        use crate::notify::NotifyIcon;
        let root = crate::notify::tests::TempDir::new("shell-notice-icons");
        let dir = root.0.join("icons");
        let cache = std::sync::Arc::new(super::icon_cache::IconCache::new(dir.clone()));
        let tile = NotifyIcon::Tile {
            ch: 'A',
            bg: [10, 20, 30],
            fg: [240, 240, 240],
        };
        let epoch = cache.epoch();
        assert!(cache.ensure_file(&tile, epoch).is_some());
        let crash_file = root.0.join("last-crash.txt");
        std::fs::write(&crash_file, "note").unwrap();
        let cleared = super::carry_out(
            vec![
                crate::app::OsRequest::ClearNoticeIcons,
                crate::app::OsRequest::ClearCrashNote,
            ],
            &cache,
            &crash_file,
        );
        assert_eq!(cleared, Some(true));
        assert!(!dir.exists());
        assert!(!crash_file.exists());
        // Failed clear (e.g. path is a directory) reports `Some(false)`.
        let bogus_dir = root.0.join("crash-is-dir");
        std::fs::create_dir_all(&bogus_dir).unwrap();
        assert_eq!(
            super::carry_out(
                vec![crate::app::OsRequest::ClearCrashNote],
                &cache,
                &bogus_dir,
            ),
            Some(false)
        );
        assert_eq!(cache.ensure_file(&tile, epoch), None);
        assert!(!dir.exists());
    }

    /// mpv gets a control socket in the private folder of sounds, where a path that
    /// long can be a socket's address (the test's folder may be too deep for one);
    /// other players get none.
    #[test]
    fn mpv_gets_its_socket_named_by_the_shell() {
        use crate::audio::{Kind, Player, Request, TempAudio};
        let root = crate::notify::tests::TempDir::new("shell-socket");
        let request = |kind| {
            let file = TempAudio::create(&root.0, Some("audio/ogg"), b"OggS").unwrap();
            let (_control, receiver) = tokio::sync::mpsc::unbounded_channel();
            Request {
                id: 1,
                player: Player::for_test("/bin/true".into(), kind),
                file: std::sync::Arc::new(file),
                socket: None,
                speed: crate::audio::PlaybackSpeed::X1,
                control: receiver,
            }
        };
        let mut mpv = request(Kind::Mpv);
        super::name_socket(&mut mpv, &root.0);
        assert_eq!(
            mpv.socket.is_some(),
            crate::audio::socket_path(&root.0).is_some()
        );
        assert!(
            mpv.socket
                .as_ref()
                .is_none_or(|socket| socket.starts_with(&root.0))
        );
        let mut other = request(Kind::PwPlay);
        super::name_socket(&mut other, &root.0);
        assert!(other.socket.is_none());
    }

    #[test]
    fn synchronized_frame_tail_brackets_cleanup_and_title_before_end_marker() {
        let mut buf: Vec<u8> = Vec::new();
        crossterm::queue!(&mut buf, crossterm::terminal::BeginSynchronizedUpdate).unwrap();
        buf.extend_from_slice(b"FRAME");
        super::write_frame_tail(
            &mut super::TermBackend::new(&mut buf),
            "\x1b_Ga=d,d=I,i=7\x1b\\",
            Some("matrix-rat (2)"),
            true,
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        let begin = text.find("\x1b[?2026h").expect("BeginSynchronizedUpdate");
        let frame = text.find("FRAME").expect("frame");
        let cleanup = text.find("\x1b_Ga=d,d=I,i=7\x1b\\").expect("kitty cleanup");
        let title = text.find("matrix-rat (2)").expect("window title");
        let end = text.find("\x1b[?2026l").expect("EndSynchronizedUpdate");
        assert!(begin < frame && frame < cleanup && cleanup < title && title < end);

        // With title inactive, title is omitted while EndSynchronizedUpdate still lands.
        let mut no_title: Vec<u8> = Vec::new();
        super::write_frame_tail(
            &mut super::TermBackend::new(&mut no_title),
            "",
            Some("matrix-rat (2)"),
            false,
        )
        .unwrap();
        let no_title = String::from_utf8(no_title).unwrap();
        assert!(!no_title.contains("matrix-rat (2)"));
        assert!(no_title.contains("\x1b[?2026l"));
    }

    #[test]
    fn coalesce_terminal_events_collapses_resizes_and_drags_only() {
        use crossterm::event::{
            Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        let drag = |col| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: col,
                row: 5,
                modifiers: KeyModifiers::NONE,
            })
        };
        let scroll = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        let key = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let coalesced = super::coalesce_terminal_events(vec![
            Event::Resize(80, 24),
            Event::Resize(90, 24),
            Event::Resize(100, 30),
            scroll.clone(),
            scroll.clone(),
            drag(20),
            drag(25),
            drag(30),
            key.clone(),
            Event::Resize(120, 40),
        ]);
        assert_eq!(
            coalesced,
            vec![
                Event::Resize(100, 30),
                scroll.clone(),
                scroll,
                drag(30),
                key,
                Event::Resize(120, 40),
            ]
        );
    }

    /// A stand-in for crossterm's `EventStream`: what is pushed is read in order and, as
    /// there, only the first poll that finds nothing has its waker kept, until the next
    /// event wakes it; the wakers of the polls after it are not looked at.
    #[derive(Default)]
    struct ArmOnce {
        queued: std::collections::VecDeque<std::io::Result<crossterm::event::Event>>,
        armed: Option<std::task::Waker>,
        closed: bool,
    }

    impl ArmOnce {
        fn push(&mut self, event: std::io::Result<crossterm::event::Event>) {
            self.queued.push_back(event);
            if let Some(waker) = self.armed.take() {
                waker.wake();
            }
        }
    }

    impl futures::Stream for ArmOnce {
        type Item = std::io::Result<crossterm::event::Event>;

        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            if let Some(event) = self.queued.pop_front() {
                return std::task::Poll::Ready(Some(event));
            }
            if self.closed {
                return std::task::Poll::Ready(None);
            }
            if self.armed.is_none() {
                self.armed = Some(cx.waker().clone());
            }
            std::task::Poll::Pending
        }
    }

    /// A waker that counts how often the loop's task was woken.
    struct Woken(std::sync::atomic::AtomicUsize);

    impl futures::task::ArcWake for Woken {
        fn wake_by_ref(arc_self: &std::sync::Arc<Self>) {
            arc_self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn typed(letter: char) -> std::io::Result<crossterm::event::Event> {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        Ok(Event::Key(KeyEvent::new(
            KeyCode::Char(letter),
            KeyModifiers::NONE,
        )))
    }

    /// One turn of the loop: `next_input_batch` polled once with the loop's waker.
    fn turn(input: &mut ArmOnce, cx: &mut std::task::Context<'_>) -> Option<super::InputBatch> {
        let mut next = std::pin::pin!(super::next_input_batch(input));
        match std::future::Future::poll(next.as_mut(), cx) {
            std::task::Poll::Ready(batch) => Some(batch),
            std::task::Poll::Pending => None,
        }
    }

    #[test]
    fn the_next_key_wakes_the_loop_that_read_the_last_one() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let woken = Arc::new(Woken(AtomicUsize::new(0)));
        let waker = futures::task::waker(Arc::clone(&woken));
        let mut cx = std::task::Context::from_waker(&waker);
        let mut input = ArmOnce::default();

        // Nothing typed yet: the loop waits, and the first key wakes it.
        assert!(turn(&mut input, &mut cx).is_none());
        input.push(typed('a'));
        assert_eq!(woken.0.load(Ordering::SeqCst), 1);

        // The key is read, and the poll behind it that finds nothing more arms the
        // stream: with the loop's waker, so the next key, typed while the loop waits in
        // `select!` (whose own poll is not looked at), wakes it again. Armed with a waker
        // of no task (`now_or_never`), nothing woke the loop until its next tick.
        for (n, letter) in "bcd".chars().enumerate() {
            let batch = turn(&mut input, &mut cx).expect("the key typed");
            assert_eq!(batch.events.len(), 1);
            assert!(batch.end.is_none());
            assert!(
                turn(&mut input, &mut cx).is_none(),
                "nothing more was typed"
            );
            input.push(typed(letter));
            assert_eq!(
                woken.0.load(Ordering::SeqCst),
                n + 2,
                "{letter} woke the loop"
            );
        }
    }

    #[test]
    fn a_burst_is_read_in_one_turn_up_to_its_cap_and_the_end_of_the_input_with_it() {
        let waker = futures::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        let mut input = ArmOnce::default();
        for _ in 0..super::DRAIN_MAX_INPUT + 6 {
            input.push(typed('x'));
        }
        let first = turn(&mut input, &mut cx).unwrap();
        assert_eq!(first.events.len(), super::DRAIN_MAX_INPUT);
        assert_eq!(turn(&mut input, &mut cx).unwrap().events.len(), 6);
        assert!(turn(&mut input, &mut cx).is_none());

        // What was read before an error or the end is handed on with it.
        input.push(typed('y'));
        input.push(Err(std::io::Error::other("gone")));
        input.push(typed('z'));
        let failed = turn(&mut input, &mut cx).unwrap();
        assert_eq!(failed.events.len(), 1);
        assert!(matches!(failed.end, Some(super::InputEnd::Failed(_))));
        input.closed = true;
        let closed = turn(&mut input, &mut cx).unwrap();
        assert_eq!(closed.events, vec![typed('z').unwrap()]);
        assert!(matches!(closed.end, Some(super::InputEnd::Closed)));
    }

    #[test]
    fn input_batch_stops_for_editor_and_queues_remainder_for_single_slot_handoffs() {
        use std::collections::VecDeque;

        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        use crate::action::{Action, Pane};
        use crate::app::App;
        use crate::config::Config;
        use crate::matrix::MatrixHandle;
        use crate::model::{Room, RoomKind};
        use crate::probes::{Probes, TestProbes};
        use crate::theme::ColorScheme;

        struct FakeEditorProbes(TestProbes);

        impl Probes for FakeEditorProbes {
            fn truecolor(&self) -> bool {
                self.0.truecolor()
            }
            fn no_color(&self) -> bool {
                self.0.no_color()
            }
            fn ssh(&self) -> bool {
                self.0.ssh()
            }
            fn notify_auto(&self) -> crate::notify::NotifyMode {
                self.0.notify_auto()
            }
            fn player(&self, s: &str) -> Result<crate::audio::Player, crate::audio::NoPlayer> {
                self.0.player(s)
            }
            fn recorder(
                &self,
                s: &str,
                ssh: bool,
            ) -> Result<crate::audio::recorder::Recorder, crate::audio::recorder::NoRecorder>
            {
                self.0.recorder(s, ssh)
            }
            fn transcriber(
                &self,
                c: &str,
                m: &str,
            ) -> Result<crate::notes::Transcriber, crate::notes::NoTranscriber> {
                self.0.transcriber(c, m)
            }
            fn translator(
                &self,
                c: &str,
            ) -> Result<crate::notes::Translator, crate::notes::NoTranslator> {
                self.0.translator(c)
            }
            fn summary(
                &self,
                s: &str,
            ) -> Result<crate::catchup::Command, crate::catchup::NoCommand> {
                self.0.summary(s)
            }
            fn editor(&self) -> Result<Vec<String>, crate::editor::Failure> {
                Ok(vec!["fake-editor".to_owned()])
            }
            fn clipboard_tools(&self) -> Vec<crate::clipboard::Tool> {
                self.0.clipboard_tools()
            }
            fn environment(&self) -> crate::doctor::Facts {
                self.0.environment()
            }
        }

        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::FsStorage::default()),
            Box::new(FakeEditorProbes(TestProbes::default())),
            Some(handle),
            ColorScheme::Dark,
        );
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.perform(Action::Focus(Pane::Composer));
        app.composer.insert("draft");
        while commands.try_recv().is_ok() {}

        let key = |code, mods| Event::Key(KeyEvent::new(code, mods));
        let mut pending = VecDeque::new();
        // Alt-V requests `$EDITOR`; trailing keys meant for the editor must be dropped,
        // leaving the draft untouched and sending nothing to the room.
        super::apply_input_batch(
            vec![
                key(KeyCode::Char('v'), KeyModifiers::ALT),
                key(KeyCode::Char('x'), KeyModifiers::NONE),
                key(KeyCode::Enter, KeyModifiers::NONE),
            ],
            &mut pending,
            &mut app,
        );
        assert!(app.editor_requested());
        assert!(pending.is_empty());
        assert_eq!(app.composer.text(), "draft");
        while let Ok(command) = commands.try_recv() {
            assert!(!format!("{command:?}").starts_with("Send"), "{command:?}");
        }
        assert!(app.take_editor_request().is_some());

        // Single-slot shell hand-offs (such as Ctrl-Z suspend) pause the batch so the
        // shell loop serves the hand-off first, preserving trailing keys for next turn.
        super::apply_input_batch(
            vec![
                key(KeyCode::Char('z'), KeyModifiers::CONTROL),
                key(KeyCode::Char('a'), KeyModifiers::NONE),
                key(KeyCode::Char('b'), KeyModifiers::NONE),
            ],
            &mut pending,
            &mut app,
        );
        assert!(app.suspend_requested);
        assert_eq!(app.composer.text(), "draft");
        assert_eq!(pending.len(), 2);

        app.suspend_requested = false;
        super::apply_input_queue(&mut pending, &mut app);
        assert!(pending.is_empty());
        assert_eq!(app.composer.text(), "draftab");
    }

    /// A panic in the interface's loop is caught long enough to send what was
    /// being written to the worker, then the order to stop. Before, the panic ended the
    /// app with only what the last pause in typing had saved.
    #[tokio::test]
    async fn a_panic_in_the_loop_still_saves_the_draft() {
        use std::time::Duration;

        use crate::action::{Action, Pane};
        use crate::app::App;
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixHandle};
        use crate::model::{Room, RoomKind};
        use crate::probes::TestProbes;
        use crate::theme::ColorScheme;

        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(TestProbes::default()),
            Some(handle.clone()),
            ColorScheme::Dark,
        );
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.perform(Action::Focus(Pane::Composer));
        app.composer.insert("typed a moment ago");
        let caught = super::catching_panic(async {
            if app.composer.text().starts_with("typed") {
                panic!("the interface broke");
            }
        })
        .await;
        assert!(caught.is_err());
        super::save_draft_after_panic(&mut app, Some(&handle), Duration::from_millis(20)).await;
        let mut said = Vec::new();
        while let Ok(command) = commands.try_recv() {
            match command {
                MatrixCmd::SaveDraft { text, .. } => said.push(text),
                MatrixCmd::Shutdown => said.push("shutdown".to_owned()),
                _ => {}
            }
        }
        assert_eq!(said, ["typed a moment ago", "shutdown"]);
    }

    /// The same for files sent with a caption a moment before quitting: the caption is
    /// the stored draft until the send queue holds them, and their answer is waited for.
    /// Before, only a message's was: the caption of files sent just before quitting came
    /// back at the next start, although it was sent.
    #[tokio::test]
    async fn quitting_waits_briefly_for_the_answer_to_files_just_sent() {
        use std::time::Duration;

        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        use crate::action::{Action, Pane};
        use crate::app::App;
        use crate::config::Config;
        use crate::files::{Picked, Source};
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
        use crate::model::{Room, RoomKind};
        use crate::probes::TestProbes;
        use crate::theme::ColorScheme;

        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(TestProbes::default()),
            Some(handle),
            ColorScheme::Dark,
        );
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.perform(Action::Focus(Pane::Composer));
        app.on_files(vec![Picked::Read(Source::Bytes {
            name: "notes.txt".to_owned(),
            mime: String::new(),
            data: b"notes".as_slice().into(),
            video: None,
            small: None,
        })]);
        app.composer.insert("the notes");
        super::apply_input_batch(
            vec![Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))],
            &mut std::collections::VecDeque::new(),
            &mut app,
        );
        let mut send = None;
        let mut saved = Vec::new();
        while let Ok(command) = commands.try_recv() {
            match command {
                MatrixCmd::SendFiles { send: number, .. } => send = Some(number),
                MatrixCmd::SaveDraft { text, .. } => saved.push(text),
                _ => {}
            }
        }
        assert_eq!(saved, ["the notes"]);
        assert!(app.texts_out());
        let (worker, mut events) = crate::matrix::matrix_event_channel();
        worker
            .send(MatrixEvent::FilesSent(send.expect("the files")))
            .unwrap();
        let mut held = super::external_editor::HeldEvents::default();
        super::wait_for_text_answers(&mut app, &mut held, &mut events, Duration::from_secs(5))
            .await;
        assert!(!app.texts_out());
        let cleared: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::SaveDraft { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(cleared, [String::new()]);
    }

    /// At quit: the answer to a message sent a moment ago is waited for, so that
    /// the draft it emptied is removed once the send queue holds it (it would come back
    /// at the next start); with no answer, quitting goes on after the wait, and the
    /// draft stays stored.
    #[tokio::test]
    async fn quitting_waits_briefly_for_the_answer_to_a_message_just_sent() {
        use std::collections::VecDeque;
        use std::time::Duration;

        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        use crate::action::{Action, Pane};
        use crate::app::App;
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
        use crate::model::{Room, RoomKind};
        use crate::probes::TestProbes;
        use crate::theme::ColorScheme;

        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(TestProbes::default()),
            Some(handle),
            ColorScheme::Dark,
        );
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.perform(Action::Focus(Pane::Composer));
        let mut pending = VecDeque::new();
        let mut send_text = |app: &mut App, text: &str| {
            app.composer.insert(text);
            super::apply_input_batch(
                vec![Event::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                ))],
                &mut pending,
                app,
            );
        };
        let drafts_saved = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            let mut sent = None;
            let mut saved = Vec::new();
            while let Ok(command) = commands.try_recv() {
                match command {
                    MatrixCmd::Send { send, .. } => sent = Some(send),
                    MatrixCmd::SaveDraft { text, .. } => saved.push(text),
                    _ => {}
                }
            }
            (sent, saved)
        };

        // Stored before it goes (it was typed a moment ago).
        send_text(&mut app, "hello");
        let (sent, saved) = drafts_saved(&mut commands);
        assert_eq!(saved, ["hello"]);
        assert!(app.texts_out());
        let (worker, mut events) = crate::matrix::matrix_event_channel();
        worker
            .send(MatrixEvent::TextQueued(sent.expect("the message")))
            .unwrap();
        let mut held = super::external_editor::HeldEvents::default();
        super::wait_for_text_answers(&mut app, &mut held, &mut events, Duration::from_secs(5))
            .await;
        assert!(!app.texts_out());
        assert_eq!(drafts_saved(&mut commands).1, [String::new()]);

        // No answer: the wait ends, and nothing is cleared.
        send_text(&mut app, "again");
        let (again, _) = drafts_saved(&mut commands);
        super::wait_for_text_answers(&mut app, &mut held, &mut events, Duration::from_millis(50))
            .await;
        assert!(app.texts_out());
        assert!(drafts_saved(&mut commands).1.is_empty());

        // The answer was held already (it came while the external editor had the
        // terminal): taken from there at once. Before, it was waited for in vain.
        held.push(MatrixEvent::TextQueued(again.expect("the message")));
        super::wait_for_text_answers(&mut app, &mut held, &mut events, Duration::from_secs(1))
            .await;
        assert!(!app.texts_out());
        // Taken from the held events, and the draft emptied.
        assert!(held.is_empty());
        assert_eq!(drafts_saved(&mut commands).1, [String::new()]);
    }

    /// A logout held when the app closes (it came while the external editor had the
    /// terminal) is still carried out, after which what the worker says is read on.
    /// Before, only the channel was read, and the held logout was lost.
    #[tokio::test]
    async fn a_held_logout_is_carried_out_at_close() {
        use crate::app::App;
        use crate::matrix::MatrixEvent;

        let mut app = App::demo();
        // A selection in the composer is one of the things a logout lets go of.
        app.composer.insert("words");
        app.composer.set_selection(Some((0, 5)));
        let mut held = super::external_editor::HeldEvents::default();
        held.push(MatrixEvent::LoggedOut);
        let (worker, mut events) = crate::matrix::matrix_event_channel();
        drop(worker);
        super::drain_at_close(&mut app, &mut held, &mut events).await;
        assert_eq!(app.composer.selection(), None);
        assert!(held.is_empty());
    }

    #[test]
    fn drain_matrix_events_coalesces_snapshots_respects_held_order_and_caps_budget() {
        use std::time::Duration;

        use crate::app::App;
        use crate::matrix::{MatrixEvent, SyncStatus};
        use crate::model::{ItemRef, Message};

        let mut app = App::demo();
        let room_id = app.rooms[0].id.clone();
        let msg = |id: &str, body: &str| Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "ann".to_owned(),
            body: body.to_owned(),
            ..Message::default()
        };
        let timeline = |id: &str, body: &str| MatrixEvent::Timeline {
            room_id: room_id.clone(),
            generation: 0,
            messages: vec![msg(id, body)],
            reached_start: true,
            detached: None,
        };

        // 1. With no older held events, `first` is coalesced with a newer snapshot of the
        //    same generation already waiting in the channel before `on_matrix` runs.
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let mut held = super::external_editor::HeldEvents::default();
        let rev_before = app.timeline_rev;
        tx.send(timeline("2", "fresh")).unwrap();
        tx.send(MatrixEvent::Typing {
            generation: 0,
            names: vec!["ann".into()],
        })
        .unwrap();
        super::drain_matrix_events_with(
            timeline("1", "stale"),
            &mut held,
            Some(&mut rx),
            &mut app,
            8,
            Duration::from_secs(1),
        );
        assert_eq!(app.rooms[0].messages.len(), 1);
        assert_eq!(app.rooms[0].messages[0].body, "fresh");
        assert_eq!(app.timeline_rev, rev_before + 1);
        assert_eq!(app.rooms[0].typing.as_deref(), Some("ann"));
        assert!(held.is_empty());

        // 2. With older held events present, held events apply first, a newer channel
        //    snapshot replaces the queued held one, and a 1-event cap leaves the rest
        //    safely held for the next turn without losing any.
        held.push(MatrixEvent::Sync(SyncStatus::Offline));
        held.push(timeline("3", "old-held"));
        held.push(MatrixEvent::Typing {
            generation: 0,
            names: vec!["bob".into()],
        });
        tx.send(timeline("4", "newer-chan")).unwrap();

        let rev_mid = app.timeline_rev;
        let first = held.pop().unwrap();
        super::drain_matrix_events_with(
            first,
            &mut held,
            Some(&mut rx),
            &mut app,
            1,
            Duration::from_secs(1),
        );
        assert_eq!(app.sync, Some(SyncStatus::Offline));
        assert_eq!(app.rooms[0].messages[0].body, "fresh");
        assert_eq!(app.timeline_rev, rev_mid);
        assert!(!held.is_empty());

        let second = held.pop().unwrap();
        super::drain_matrix_events_with(
            second,
            &mut held,
            Some(&mut rx),
            &mut app,
            8,
            Duration::from_secs(1),
        );
        assert_eq!(app.rooms[0].messages[0].body, "newer-chan");
        assert_eq!(app.timeline_rev, rev_mid + 1);
        assert_eq!(app.rooms[0].typing.as_deref(), Some("bob"));
        assert!(held.is_empty());
    }

    /// A4-6: A panic inside any shell child runner (`players`, `recorders`, `note_programs`,
    /// `summaries`, `conversions`) delivers its fallback failure update instead of silently
    /// leaving `App` guards (like `conversion_refuses_send`) wedged forever.
    #[tokio::test]
    async fn shell_child_join_set_panics_deliver_failure_updates() {
        let mut set = crate::rt::JoinSet::new();

        let (player_tx, mut player_rx) = tokio::sync::mpsc::unbounded_channel();
        set.spawn(super::spawn_guarded_shell_child(
            "shell::player",
            async { panic!("synthetic player panic") },
            player_tx,
            || crate::audio::PlayerUpdate {
                id: 1,
                event: crate::audio::PlayerEvent::Ended(crate::audio::End::Failed),
            },
        ));

        let (record_tx, mut record_rx) = tokio::sync::mpsc::unbounded_channel();
        set.spawn(super::spawn_guarded_shell_child(
            "shell::recorder",
            async { panic!("synthetic recorder panic") },
            record_tx,
            || crate::audio::record::RecordUpdate {
                id: 2,
                event: crate::audio::record::RecordEvent::Failed(
                    crate::audio::record::Failure::Capture,
                ),
            },
        ));

        let (note_tx, mut note_rx) = tokio::sync::mpsc::unbounded_channel();
        set.spawn(super::spawn_guarded_shell_child(
            "shell::note",
            async { panic!("synthetic note panic") },
            note_tx,
            || crate::textcmd::Done {
                id: 3,
                result: Err(crate::textcmd::Failure::Exit(None)),
            },
        ));

        let (summary_tx, mut summary_rx) = tokio::sync::mpsc::unbounded_channel();
        set.spawn(super::spawn_guarded_shell_child(
            "shell::summary",
            async { panic!("synthetic summary panic") },
            summary_tx,
            || crate::catchup::Done {
                id: 4,
                outcome: crate::catchup::Outcome::Failed(crate::catchup::Failure::Exit),
            },
        ));

        let (video_tx, mut video_rx) = tokio::sync::mpsc::unbounded_channel();
        set.spawn(super::spawn_guarded_shell_child(
            "shell::transcode",
            async { panic!("synthetic transcode panic") },
            video_tx,
            || crate::transcode::Update {
                id: 5,
                event: crate::transcode::Event::Failed,
            },
        ));

        while set.join_next().await.is_some() {}

        assert!(matches!(
            player_rx.try_recv().unwrap(),
            crate::audio::PlayerUpdate {
                id: 1,
                event: crate::audio::PlayerEvent::Ended(crate::audio::End::Failed)
            }
        ));
        assert!(matches!(
            record_rx.try_recv().unwrap(),
            crate::audio::record::RecordUpdate {
                id: 2,
                event: crate::audio::record::RecordEvent::Failed(_)
            }
        ));
        assert!(matches!(
            note_rx.try_recv().unwrap(),
            crate::textcmd::Done {
                id: 3,
                result: Err(_)
            }
        ));
        assert!(matches!(
            summary_rx.try_recv().unwrap(),
            crate::catchup::Done {
                id: 4,
                outcome: crate::catchup::Outcome::Failed(_)
            }
        ));
        assert!(matches!(
            video_rx.try_recv().unwrap(),
            crate::transcode::Update {
                id: 5,
                event: crate::transcode::Event::Failed
            }
        ));
    }

    #[test]
    fn worker_restart_budget_enforces_three_per_five_minutes_backoff_and_reset() {
        use super::{Duration, Instant};
        let mut budget = super::WorkerRestartBudget::default();
        let t0 = Instant::now();
        assert_eq!(budget.record_crash(t0), Some(Duration::from_secs(2)));
        assert_eq!(
            budget.record_crash(t0 + Duration::from_secs(10)),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            budget.record_crash(t0 + Duration::from_secs(20)),
            Some(Duration::from_secs(15))
        );
        // 4th crash inside 5 minutes exhausts the budget.
        assert_eq!(budget.record_crash(t0 + Duration::from_secs(30)), None);
        // Still exhausted at 299s from t0.
        assert_eq!(budget.record_crash(t0 + Duration::from_secs(299)), None);
        // At 300s from t0, the t0 entry ages out so one restart slot reopens (3rd-level 15s backoff).
        assert_eq!(
            budget.record_crash(t0 + Duration::from_secs(300)),
            Some(Duration::from_secs(15))
        );
        // Once all entries age past 5 minutes, backoff resets back to 2s.
        assert_eq!(
            budget.record_crash(t0 + Duration::from_secs(601)),
            Some(Duration::from_secs(2))
        );
        // Explicit manual reset clears the window immediately.
        budget.reset();
        assert_eq!(
            budget.record_crash(t0 + Duration::from_secs(602)),
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn drain_matrix_events_stops_and_reports_worker_crashed() {
        use super::{App, Config, MatrixEvent};
        let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        let mut held = super::external_editor::HeldEvents::default();
        let (tx, mut rx) = crate::matrix::matrix_event_channel();

        // Direct WorkerCrashed returns Crashed immediately.
        assert_eq!(
            super::drain_matrix_events(
                MatrixEvent::WorkerCrashed,
                &mut held,
                Some(&mut rx),
                &mut app,
            ),
            super::WorkerDrainStop::Crashed
        );

        // Direct WorkerNeedsRestart returns NeedsRestart immediately.
        assert_eq!(
            super::drain_matrix_events(
                MatrixEvent::WorkerNeedsRestart,
                &mut held,
                Some(&mut rx),
                &mut app,
            ),
            super::WorkerDrainStop::NeedsRestart
        );

        // Queued WorkerCrashed behind another event applies earlier events then returns Crashed.
        tx.send(MatrixEvent::WorkerCrashed).unwrap();
        assert_eq!(
            super::drain_matrix_events(
                MatrixEvent::Sync(crate::matrix::SyncStatus::Offline),
                &mut held,
                Some(&mut rx),
                &mut app,
            ),
            super::WorkerDrainStop::Crashed
        );
        assert_eq!(app.sync, Some(crate::matrix::SyncStatus::Offline));
    }

    /// `WorkerLoopState::on_crash` / `try_respawn_with` enforces
    /// the `dying_client` drop fence (refusing respawn while the old `Client` stays alive
    /// and transitioning to `Stopped` once the fence expires, then respawning cleanly once
    /// the old `Client` actually drops), and enforces the 3-in-5-min restart budget.
    #[tokio::test]
    async fn worker_loop_state_fences_respawn_on_live_client_and_enforces_budget() {
        use super::{App, Config, Duration, Instant, Paths, WORKER_CLIENT_DROP_FENCE};

        let nowhere = std::env::temp_dir().join("matrix-rat-worker-loop-fence");
        let paths = Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-worker-loop-fence".into(),
        };
        let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
        let client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        handle.client_slot().set_for_test(&client);
        let (_tx, rx) = crate::matrix::matrix_event_channel();

        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle.clone()),
            crate::theme::ColorScheme::Dark,
        );
        let mut worker = super::WorkerLoopState {
            matrix: Some(handle),
            events: Some(rx),
            alive: true,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };

        let t0 = Instant::now();
        worker.on_crash(&paths, &mut app, t0);
        assert!(!worker.alive);
        assert!(app.worker_restarting());
        assert_eq!(worker.restart_at, Some(t0 + Duration::from_secs(2)));

        // While the previous Client is still strongly referenced, respawn MUST NOT run!
        let mut spawns = 0usize;
        let t_backoff = t0 + Duration::from_secs(2);
        let spawned = worker.try_respawn_with(&paths, &mut app, t_backoff, || {
            spawns += 1;
            let (h, _c) = crate::matrix::MatrixHandle::for_test();
            let (_tx, r) = crate::matrix::matrix_event_channel();
            (h, r)
        });
        assert!(!spawned, "must not respawn while old Client is still alive");
        assert_eq!(spawns, 0);
        assert!(
            worker.restart_at.is_some(),
            "should schedule brief fence poll"
        );
        assert!(app.worker_restarting());

        // Past the 4 s fence deadline with Client still alive -> refuse auto-respawn and
        // transition directly to Stopped with a truthful manual-restart message.
        let t_expired = t_backoff + WORKER_CLIENT_DROP_FENCE;
        let spawned = worker.try_respawn_with(&paths, &mut app, t_expired, || {
            spawns += 1;
            let (h, _c) = crate::matrix::MatrixHandle::for_test();
            let (_tx, r) = crate::matrix::matrix_event_channel();
            (h, r)
        });
        assert!(!spawned);
        assert_eq!(spawns, 0);
        assert!(app.worker_stopped());
        assert!(worker.restart_at.is_none());

        // Once the old Client finally drops, a manual restart succeeds immediately.
        drop(client);
        let spawned =
            worker.try_respawn_with(&paths, &mut app, t_expired + Duration::from_secs(1), || {
                spawns += 1;
                let (h, _c) = crate::matrix::MatrixHandle::for_test();
                let (_tx, r) = crate::matrix::matrix_event_channel();
                (h, r)
            });
        assert!(spawned, "respawn must succeed once previous Client drops");
        assert_eq!(spawns, 1);
        assert!(worker.alive);
        // Finding B: worker counts as Restarting (not live) until LoggedIn arrives!
        assert!(app.worker_restarting());
        assert!(!app.worker_live());
        app.on_matrix(crate::matrix::MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        assert!(app.worker_live());

        // Crash 3 more times inside 5 minutes (4 total) -> budget exhausts into Stopped.
        worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(10));
        assert!(app.worker_restarting());
        worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(20));
        assert!(app.worker_restarting());
        worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(30));
        assert!(app.worker_stopped());
        assert!(worker.restart_at.is_none());
    }

    /// Production `spawn_wav_temp_file` (called by `terminal::run`) executes
    /// `TempAudio::create` off the async UI thread (different `ThreadId` on a
    /// `current_thread` runtime) and delivers the created file on the reply channel.
    #[tokio::test(flavor = "current_thread")]
    async fn spawn_wav_temp_file_runs_off_async_ui_thread() {
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-wav-prod-offload-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        *crate::locks::lock_or_recover(&super::LAST_WAV_THREAD) = None;
        let ui_thread = std::thread::current().id();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut tasks = crate::rt::JoinSet::new();

        super::spawn_wav_temp_file(
            crate::app::WavRequest {
                id: 55,
                dir: dir.clone(),
            },
            tx,
            &mut tasks,
        );
        let (req, created) = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("spawn_wav_temp_file must reply")
            .expect("channel open");
        assert_eq!(req.id, 55);
        let temp = created.expect("TempAudio::create succeeds");
        assert!(temp.path().exists());

        let worker_thread = crate::locks::lock_or_recover(&super::LAST_WAV_THREAD)
            .take()
            .expect("create_wav_temp_file_sync must record its worker thread");
        assert_ne!(
            worker_thread, ui_thread,
            "production spawn_wav_temp_file must run off the async UI thread"
        );
        drop(temp);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn manual_restart_during_restarting_window_never_spawns_second_worker() {
        use super::{App, Config, Duration, Instant, Paths};
        use crate::action::Action;

        let nowhere = std::env::temp_dir().join("matrix-rat-single-respawn-fence");
        let paths = Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-single-respawn-fence".into(),
        };
        let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
        let (_tx, rx) = crate::matrix::matrix_event_channel();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle.clone()),
            crate::theme::ColorScheme::Dark,
        );
        let mut worker = super::WorkerLoopState {
            matrix: Some(handle),
            events: Some(rx),
            alive: true,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };

        let t0 = Instant::now();
        worker.on_crash(&paths, &mut app, t0);
        assert!(app.worker_restarting());
        assert!(
            !app.worker_can_restart(),
            "manual restart must not be offered during automatic restart backoff"
        );

        let mut spawns = 0usize;
        let spawned =
            worker.try_respawn_with(&paths, &mut app, t0 + Duration::from_secs(2), || {
                spawns += 1;
                let (h, _c) = crate::matrix::MatrixHandle::for_test();
                let (_tx, r) = crate::matrix::matrix_event_channel();
                (h, r)
            });
        assert!(spawned);
        assert_eq!(spawns, 1);
        assert!(worker.alive);
        assert!(app.worker_restarting());

        // While the respawned worker is still starting (before LoggedIn), requesting a
        // restart via Action OR calling try_respawn_with directly must spawn NO second worker.
        assert!(
            !app.worker_can_restart(),
            "manual restart must stay disabled while respawned worker awaits LoggedIn"
        );
        app.perform(Action::RestartWorker);
        assert!(!app.take_worker_restart_request());
        let second = worker.try_respawn_with(&paths, &mut app, t0 + Duration::from_secs(3), || {
            spawns += 1;
            let (h, _c) = crate::matrix::MatrixHandle::for_test();
            let (_tx, r) = crate::matrix::matrix_event_channel();
            (h, r)
        });
        assert!(
            !second,
            "try_respawn_with must refuse while worker is alive"
        );
        assert_eq!(spawns, 1, "exactly one worker must have been spawned");
    }

    /// What the loop does with `pending-drafts.json` after a `LoggedIn`, to its end: the
    /// load started, its answer taken, the removal that follows waited for.
    async fn reconcile_pending_drafts_on_login(app: &mut super::App, path: &std::path::Path) {
        let mut io = super::PendingDraftsIo::new(path.to_path_buf());
        io.start_requested(app);
        if io.in_flight {
            let loaded = io.loaded.recv().await.expect("the load answers");
            io.on_loaded(app, loaded);
        }
        while io.tasks.join_next().await.is_some() {}
        while io.changed().await.is_some() {}
    }

    /// A quit while the worker is down, after a `LoggedIn` whose load of
    /// `pending-drafts.json` never started (a crash came in the same batch): the quit
    /// reads the file first and writes back what it held with this run's edit.
    #[tokio::test]
    async fn quitting_while_down_keeps_an_unread_drafts_file_with_this_runs_edits() {
        use super::{App, Config};
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-unread-quit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        let room = |id: &str, name: &str| RoomSummary {
            id: id.to_owned(),
            name: name.to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        };
        let app = |rooms: Vec<RoomSummary>| {
            let (handle, _commands) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(handle),
                crate::theme::ColorScheme::Dark,
            );
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@alice:x".to_owned(),
            });
            app.on_matrix(MatrixEvent::Rooms(rooms));
            app
        };

        // Run 1 quits while down with a draft for B.
        let mut run1 = app(vec![room("!b:x", "Room B")]);
        run1.on_worker_crashed(false);
        run1.composer.set_text("text for B");
        super::persist_pending_drafts_on_quit(&mut run1, &file).await;
        assert!(file.exists());

        // Run 2: the crash comes with the `LoggedIn`, so no load starts; an edit in A,
        // then a quit while still down.
        let mut run2 = app(vec![room("!a:x", "Room A"), room("!b:x", "Room B")]);
        run2.on_worker_crashed(false);
        let mut io = super::PendingDraftsIo::new(file.clone());
        io.start_requested(&mut run2);
        assert!(!io.in_flight, "no load while the worker is down");
        run2.composer.set_text("text for A");
        io.finish_at_quit(&mut run2).await;
        super::persist_pending_drafts_on_quit(&mut run2, &file).await;

        let loaded = crate::app::load_pending_drafts_for_user(&file, "@alice:x");
        let crate::app::PendingDraftsLoad::Ready(mut drafts) = loaded else {
            panic!("the file must still be Alice's and readable");
        };
        drafts.sort_by(|a, b| a.room_id.cmp(&b.room_id));
        let texts: Vec<(&str, &str)> = drafts
            .iter()
            .map(|d| (d.room_id.as_str(), d.text.as_str()))
            .collect();
        assert_eq!(texts, vec![("!a:x", "text for A"), ("!b:x", "text for B")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A load of `pending-drafts.json` that has not come back when the quit is due (a
    /// slow disk) does not keep this run's drafts from the file: the quit reads it again,
    /// bounded, and writes it back with this run's edit.
    #[tokio::test]
    async fn a_quit_while_the_drafts_file_is_still_loading_reads_it_again() {
        use super::{App, Config};
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-slow-load-quit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        let room = |id: &str, name: &str| RoomSummary {
            id: id.to_owned(),
            name: name.to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        };
        let app = |rooms: Vec<RoomSummary>| {
            let (handle, _commands) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(handle),
                crate::theme::ColorScheme::Dark,
            );
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@alice:x".to_owned(),
            });
            app.on_matrix(MatrixEvent::Rooms(rooms));
            app
        };

        // Run 1 quits while down with a draft for B.
        let mut run1 = app(vec![room("!b:x", "Room B")]);
        run1.on_worker_crashed(false);
        run1.composer.set_text("text for B");
        super::persist_pending_drafts_on_quit(&mut run1, &file).await;
        assert!(file.exists());

        // Run 2 starts its load, which does not come back; it crashes, A is edited, and
        // the quit comes.
        let mut run2 = app(vec![room("!a:x", "Room A"), room("!b:x", "Room B")]);
        let mut io = super::PendingDraftsIo::new(file.clone());
        assert_eq!(
            run2.take_pending_drafts_load_user().as_deref(),
            Some("@alice:x")
        );
        io.in_flight = true;
        run2.on_worker_crashed(false);
        run2.composer.set_text("text for A");
        io.finish_at_quit(&mut run2).await;
        super::persist_pending_drafts_on_quit(&mut run2, &file).await;

        let crate::app::PendingDraftsLoad::Ready(mut drafts) =
            crate::app::load_pending_drafts_for_user(&file, "@alice:x")
        else {
            panic!("the file must still be Alice's and readable");
        };
        drafts.sort_by(|a, b| a.room_id.cmp(&b.room_id));
        let texts: Vec<(&str, &str)> = drafts
            .iter()
            .map(|d| (d.room_id.as_str(), d.text.as_str()))
            .collect();
        assert_eq!(texts, vec![("!a:x", "text for A"), ("!b:x", "text for B")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Messages out when the worker crashes come back as the crash's rescue gives them,
    /// not one by one as the stopped work answers: the oldest on top, with one toast that
    /// says they were kept. The answers come between the worker's word that it crashes
    /// and `WorkerCrashed`, and go through the loop's drain like any.
    #[tokio::test]
    async fn messages_out_at_a_crash_come_back_oldest_on_top_with_one_toast() {
        use super::{App, Config, Duration, Instant, Paths};
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let nowhere = std::env::temp_dir().join("matrix-rat-crash-answers-oldest-first");
        let paths = Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-crash-answers".into(),
        };
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle.clone()),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        let mut sent = Vec::new();
        for message in ["first", "second"] {
            app.composer.set_text(message);
            app.perform(crate::action::Action::Send);
            while let Ok(command) = commands.try_recv() {
                if let MatrixCmd::Send { send, .. } = command {
                    sent.push(send);
                }
            }
        }
        assert_eq!(sent.len(), 2);
        assert!(app.composer.is_empty());

        // The stopped work answers oldest first, as the timelines' queued work is dropped.
        let (events_tx, events) = crate::matrix::matrix_event_channel();
        for event in [
            MatrixEvent::WorkerCrashing,
            MatrixEvent::TextNotSent {
                send: sent[0],
                reason: "The connection stopped before it was sent".to_owned(),
            },
            MatrixEvent::TextNotSent {
                send: sent[1],
                reason: "The connection stopped before it was sent".to_owned(),
            },
            MatrixEvent::WorkerCrashed,
        ] {
            events_tx.send(event).unwrap();
        }
        let mut worker = super::WorkerLoopState {
            matrix: Some(handle),
            events: Some(events),
            alive: true,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        let first = worker
            .events
            .as_mut()
            .unwrap()
            .try_recv()
            .expect("the first event");
        let stop = super::drain_matrix_events_with(
            first,
            &mut worker.held,
            worker.events.as_mut(),
            &mut app,
            super::DRAIN_MAX_MATRIX,
            Duration::from_secs(5),
        );
        assert!(matches!(stop, super::WorkerDrainStop::Crashed));
        worker.on_crash(&paths, &mut app, Instant::now());

        assert_eq!(app.composer.text(), "first\n\nsecond");
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("Connection stopped unexpectedly; restarting (unsent message kept)")
        );
    }

    /// A quit after a crash whose `WorkerCrashed` has not come yet (it waits until the
    /// stores' files close, up to seconds) writes the open draft to
    /// `pending-drafts.json`: the worker's command channel is closed, so the save the
    /// quit would send there is lost. The messages the worker said the send queue holds,
    /// held or still in the channel, are not written with it.
    #[tokio::test]
    async fn a_quit_before_a_crash_is_told_keeps_the_open_draft() {
        use super::{App, Config};
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-untold-crash-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle.clone()),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        // Two messages went before the crash, as the worker said: one answer held, one
        // still in the channel.
        let mut commands = commands;
        let mut sent = Vec::new();
        for message in ["see you at eight", "bring the keys"] {
            app.composer.set_text(message);
            app.perform(crate::action::Action::Send);
            while let Ok(command) = commands.try_recv() {
                if let crate::matrix::MatrixCmd::Send { send, .. } = command {
                    sent.push(send);
                }
            }
        }
        assert_eq!(sent.len(), 2);
        app.composer.set_text("half-written reply");
        // The worker crashed: its command receiver went with the unwind, and the event
        // that tells it has not come.
        drop(commands);
        let (events_tx, events) = crate::matrix::matrix_event_channel();
        let mut held = super::external_editor::HeldEvents::default();
        held.push(MatrixEvent::TextQueued(sent[0]));
        let _ = events_tx.send(MatrixEvent::TextQueued(sent[1]));
        drop(events_tx);
        let worker = super::WorkerLoopState {
            matrix: Some(handle),
            events: Some(events),
            alive: true,
            held,
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        let io = super::PendingDraftsIo::new(file.clone());
        super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false).await;

        let crate::app::PendingDraftsLoad::Ready(drafts) =
            crate::app::load_pending_drafts_for_user(&file, "@alice:x")
        else {
            panic!("the open draft must be written at quit");
        };
        let texts: Vec<(&str, &str)> = drafts
            .iter()
            .map(|d| (d.room_id.as_str(), d.text.as_str()))
            .collect();
        assert_eq!(texts, vec![("!a:x", "half-written reply")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A login that is being saved when the app closes is finished by the worker
    /// (`matrix::saving`), within a limit of its own that is longer than the three seconds
    /// a worker with nothing to do gets here.
    #[tokio::test(start_paused = true)]
    async fn quitting_waits_longer_for_the_worker_while_the_login_screen_is_up() {
        use std::time::Duration;

        use super::{App, Config};
        use crate::matrix::{MatrixEvent, MatrixHandle};

        for (login, waited) in [(true, 6), (false, 3)] {
            let (handle, _commands) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(handle.clone()),
                crate::theme::ColorScheme::Dark,
            );
            if login {
                app.on_matrix(MatrixEvent::NeedLogin { reason: None });
            }
            let (events_tx, events) = crate::matrix::matrix_event_channel();
            // The worker is done after six seconds.
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(6)).await;
                drop(events_tx);
            });
            let worker = super::WorkerLoopState {
                matrix: Some(handle),
                events: Some(events),
                alive: true,
                held: super::external_editor::HeldEvents::default(),
                budget: super::WorkerRestartBudget::default(),
                restart_at: None,
                dying_client: None,
                fence_deadline: None,
            };
            let nowhere = std::path::PathBuf::new();
            let io = super::PendingDraftsIo::new(nowhere.clone());
            let started = tokio::time::Instant::now();
            super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &nowhere, true).await;
            assert_eq!(started.elapsed().as_secs(), waited, "{login}");
        }
    }

    #[tokio::test]
    async fn pending_drafts_shell_lifecycle_survives_blocked_reauth_early_quit_and_flushes_on_login()
     {
        use super::{App, Config};
        use crate::matrix::{
            Hold, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary,
        };

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-shell-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");

        let make_rooms = || {
            vec![RoomSummary {
                id: "!a:x".to_owned(),
                name: "Room A".to_owned(),
                category: RoomCategory::Room,
                notifications: 0,
                preview: None,
                server_notifications: 0,
                mention: false,
                mentions: 0,
                unread: false,
                marked_unread: false,
                avatar: None,
                alias: None,
                direct: false,
                muted: false,
                encrypted: true,
                call_participants: 0,
                lineage: Default::default(),
            }]
        };

        // Run 1: crash, type offline draft, quit -> persisted with @alice:x owner.
        let (h1, _c1) = MatrixHandle::for_test();
        let mut app1 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        app1.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app1.on_matrix(MatrixEvent::Rooms(make_rooms()));
        app1.on_worker_crashed(false);
        app1.composer.set_text("unsent draft text");
        super::persist_pending_drafts_on_quit(&mut app1, &file).await;
        let saved_bytes = std::fs::read(&file).expect("file written at quit");

        // Run 2a: Blocked { Newer } + quit -> file untouched byte-for-byte.
        let (h2, _c2) = MatrixHandle::for_test();
        let mut app2 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h2),
            crate::theme::ColorScheme::Dark,
        );
        app2.on_matrix(MatrixEvent::Blocked {
            hold: Hold::Newer,
            reason: "newer version".to_owned(),
        });
        reconcile_pending_drafts_on_login(&mut app2, &file).await;
        super::persist_pending_drafts_on_quit(&mut app2, &file).await;
        assert_eq!(
            std::fs::read(&file).unwrap(),
            saved_bytes,
            "Blocked{{Newer}} must leave pending-drafts.json untouched"
        );

        // Run 2b: Quit before LoggedIn -> file untouched.
        let (h3, _c3) = MatrixHandle::for_test();
        let mut app3 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h3),
            crate::theme::ColorScheme::Dark,
        );
        reconcile_pending_drafts_on_login(&mut app3, &file).await;
        super::persist_pending_drafts_on_quit(&mut app3, &file).await;
        assert_eq!(
            std::fs::read(&file).unwrap(),
            saved_bytes,
            "quitting before LoggedIn must leave pending-drafts.json untouched"
        );

        // Run 2c: Different account (@bob:x) logs in -> does NOT flush Alice's drafts and
        // does NOT delete Alice's file.
        let (h4, mut c4) = MatrixHandle::for_test();
        let mut app4 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h4),
            crate::theme::ColorScheme::Dark,
        );
        app4.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@bob:x".to_owned(),
        });
        reconcile_pending_drafts_on_login(&mut app4, &file).await;
        let mut bob_drafts = Vec::new();
        while let Ok(cmd) = c4.try_recv() {
            if let MatrixCmd::SaveDraft { text, .. } = cmd {
                bob_drafts.push(text);
            }
        }
        assert!(
            bob_drafts.is_empty(),
            "different account must never receive Alice's drafts: {bob_drafts:?}"
        );
        assert!(file.exists(), "Alice's file must stay on disk for @alice:x");

        // Run 2d: @alice:x logs in -> flushed to live worker, applied to composer, then deleted
        // once the store has said that it holds the draft.
        let (h5, mut c5) = MatrixHandle::for_test();
        let mut app5 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h5),
            crate::theme::ColorScheme::Dark,
        );
        app5.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app5.on_matrix(MatrixEvent::Rooms(make_rooms()));
        reconcile_pending_drafts_on_login(&mut app5, &file).await;
        assert_eq!(
            std::fs::read(&file).unwrap(),
            saved_bytes,
            "pending-drafts.json must stay until the store holds what is in it"
        );
        let mut alice_drafts = Vec::new();
        while let Ok(cmd) = c5.try_recv() {
            if let MatrixCmd::SaveDraft {
                room_id,
                text,
                tell,
                ..
            } = cmd
            {
                assert!(tell, "the worker is to say so");
                app5.on_matrix(MatrixEvent::DraftSaved {
                    room_id: room_id.clone(),
                    thread: None,
                });
                alice_drafts.push((room_id, text));
            }
        }
        reconcile_pending_drafts_on_login(&mut app5, &file).await;
        assert!(
            !file.exists(),
            "pending-drafts.json must be removed once stored for @alice:x"
        );
        assert_eq!(
            alice_drafts,
            vec![("!a:x".to_owned(), "unsent draft text".to_owned())]
        );
        assert_eq!(app5.composer.text(), "unsent draft text");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A quit right after the start: the drafts file goes only if the store has said that it
    /// holds its drafts, be it as the app closes. Else it stays, with what they are now.
    #[tokio::test]
    async fn a_quit_leaves_the_drafts_file_until_the_store_holds_its_drafts() {
        use super::{App, Config};
        use crate::app::PendingDraftsLoad::{Missing, Ready};
        use crate::matrix::{MatrixEvent, MatrixHandle, matrix_event_channel};

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-stored-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        for stored in [false, true] {
            std::fs::write(
                &file,
                br#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"kept"}]}"#,
            )
            .unwrap();
            let (matrix, _commands) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(matrix.clone()),
                crate::theme::ColorScheme::Dark,
            );
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@alice:x".to_owned(),
            });
            let mut io = super::PendingDraftsIo::new(file.clone());
            io.start_requested(&mut app);
            let loaded = io.loaded.recv().await.expect("the load answers");
            io.on_loaded(&mut app, loaded);

            let (events, received) = matrix_event_channel();
            if stored {
                let _ = events.send(MatrixEvent::DraftSaved {
                    room_id: "!a:x".to_owned(),
                    thread: None,
                });
            }
            drop(events);
            let worker = super::WorkerLoopState {
                matrix: Some(matrix),
                events: Some(received),
                alive: true,
                held: super::external_editor::HeldEvents::default(),
                budget: super::WorkerRestartBudget::default(),
                restart_at: None,
                dying_client: None,
                fence_deadline: None,
            };
            super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false).await;
            match crate::app::load_pending_drafts_for_user(&file, "@alice:x") {
                Ready(drafts) => {
                    assert!(!stored);
                    assert_eq!(drafts.len(), 1);
                    assert_eq!(drafts[0].text, "kept");
                }
                Missing => assert!(stored),
                _ => panic!("the file is gone, or readable"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The next start with the account tells of drafts that did not fit into the drafts file, once.
    /// A run in between that only reads the file as it closes says nothing, and leaves that to
    /// the next. Of a file that cannot be read the user is told as well.
    #[tokio::test]
    async fn a_start_tells_of_drafts_that_are_not_back() {
        use super::{App, Config, PendingDraftsIo};
        use crate::matrix::{MatrixEvent, MatrixHandle};
        use crate::modal::Modal;

        let dir = crate::notify::tests::TempDir::new("pending-drafts-not-back");
        let file = dir.0.join("pending-drafts.json");
        let app = || {
            let (matrix, _commands) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(matrix),
                crate::theme::ColorScheme::Dark,
            );
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@alice:x".to_owned(),
            });
            app
        };
        // What a start says once it has read the file.
        let starts = async || {
            let (mut app, mut io) = (app(), PendingDraftsIo::new(file.clone()));
            io.start_requested(&mut app);
            let loaded = io.loaded.recv().await.expect("the load answers");
            io.on_loaded(&mut app, loaded);
            match app.modal.take() {
                Some(Modal::Toast(note)) => note.text.clone(),
                _ => String::new(),
            }
        };
        // As 1.9.4 wrote it, which knew no limit.
        let draft = |n| format!(r#"{{"room_id":"!{n}:x","thread":null,"text":"draft {n}"}}"#);
        let drafts: Vec<String> = (0..501).map(draft).collect();
        let drafts = drafts.join(",");
        let written = format!(r#"{{"version":1,"owner":"@alice:x","drafts":[{drafts}]}}"#);
        std::fs::write(&file, written).unwrap();

        // Without a worker the file is read at the quit alone.
        let mut down = app();
        down.on_worker_crashed(false);
        let mut io = PendingDraftsIo::new(file.clone());
        io.start_requested(&mut down);
        assert!(!io.in_flight);
        io.finish_at_quit(&mut down).await;
        super::persist_pending_drafts_on_quit(&mut down, &file).await;
        let there = |end: &str| dir.0.join(format!("pending-drafts.json{end}")).exists();
        assert!(there("") && there(".left-out") && !there(".kept"));

        let said = starts().await;
        assert!(said.contains("pending-drafts.json.kept"), "{said}");
        assert!(there(".kept") && !there(".left-out"));
        assert_eq!(starts().await, "", "it was told already");

        std::fs::write(&file, "{").unwrap();
        let said = starts().await;
        assert!(said.contains("pending-drafts.json.damaged"), "{said}");
        assert_eq!(starts().await, "");

        // The folder takes its time, and the session is over before it has answered: neither the
        // login form nor the next account hears of these files.
        for another in [false, true] {
            std::fs::write(&file, "{").unwrap();
            std::fs::write(dir.0.join("pending-drafts.json.left-out"), "texts").unwrap();
            let (mut app, mut io) = (app(), PendingDraftsIo::new(file.clone()));
            io.start_requested(&mut app);
            let loaded = io.loaded.recv().await.expect("the load answers");
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
            let bob_comes = |app: &mut App| {
                app.on_matrix(MatrixEvent::LoggedIn {
                    user_id: "@bob:x".to_owned(),
                });
            };
            if another {
                bob_comes(&mut app);
            }
            io.on_loaded(&mut app, loaded);
            if !another {
                assert!(matches!(app.modal, Some(Modal::Login(_))));
                bob_comes(&mut app);
            }
            app.on_tick();
            assert!(app.modal.is_none(), "{another}");
        }
    }

    /// The session of one account ends, another one logs in, and both quit with a draft that could
    /// not be stored. Each has their own back, as often as they come, and only that.
    #[tokio::test]
    async fn the_drafts_of_two_accounts_come_back_to_each() {
        use super::{App, Config};
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let dir = crate::notify::tests::TempDir::new("pending-drafts-two-accounts");
        let file = dir.0.join("pending-drafts.json");
        let room = RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        };
        // What is put back for `user`, who then quits without a worker.
        let runs = async |user: &str, writes: Option<&str>| {
            let (matrix, mut commands) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(matrix),
                crate::theme::ColorScheme::Dark,
            );
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: user.to_owned(),
            });
            app.on_matrix(MatrixEvent::Rooms(vec![room.clone()]));
            reconcile_pending_drafts_on_login(&mut app, &file).await;
            let mut back = Vec::new();
            while let Ok(command) = commands.try_recv() {
                if let MatrixCmd::SaveDraft { text, .. } = command {
                    back.push(text);
                }
            }
            app.on_worker_crashed(false);
            if let Some(text) = writes {
                app.composer.set_text(text);
            }
            super::persist_pending_drafts_on_quit(&mut app, &file).await;
            back
        };
        let nothing: [&str; 0] = [];
        assert_eq!(runs("@alice:x", Some("of alice")).await, nothing);
        assert_eq!(runs("@bob:x", Some("of bob")).await, nothing);
        for _ in 0..2 {
            assert_eq!(runs("@alice:x", None).await, ["of alice"]);
            assert_eq!(runs("@bob:x", None).await, ["of bob"]);
        }
    }

    /// The store has the drafts of one account, and by then the file of another has taken the
    /// place of theirs: theirs goes, and that one is still there. So it is if they have none.
    #[tokio::test]
    async fn only_the_file_of_the_account_itself_goes_once_its_drafts_are_stored() {
        let of = |owner: &str| {
            format!(
                r#"{{"version":1,"owner":"{owner}","drafts":[{{"room_id":"!a:x","thread":null,"text":"text"}}]}}"#
            )
        };
        for has_one in [true, false] {
            let dir = crate::notify::tests::TempDir::new("pending-drafts-whose");
            let file = dir.0.join("pending-drafts.json");
            std::fs::write(&file, of("@bob:x")).unwrap();
            if has_one {
                let beside = dir.0.join("pending-drafts.json.other-account");
                std::fs::write(beside, of("@alice:x")).unwrap();
            }
            let mut left: crate::app::PendingDraftsFile =
                serde_json::from_str(&of("@alice:x")).unwrap();
            left.drafts.clear();
            super::leave_pending_drafts_bounded(file, left).await;
            let there = std::fs::read_dir(&dir.0).unwrap();
            let there = there.map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap());
            assert_eq!(there.collect::<Vec<_>>(), [of("@bob:x")]);
        }
    }

    /// A read may put another file in the place of `pending-drafts.json`, and a change is made
    /// for the one that was there: never both at once.
    #[tokio::test]
    async fn the_drafts_file_is_never_read_and_changed_at_once() {
        use super::{App, Config, PendingDraftsIo};
        use crate::matrix::{MatrixEvent, MatrixHandle};

        let dir = crate::notify::tests::TempDir::new("pending-drafts-in-turn");
        let (matrix, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut io = PendingDraftsIo::new(dir.0.join("pending-drafts.json"));
        let (ends, ended) = tokio::sync::oneshot::channel::<()>();
        io.change.spawn(async move {
            let _ = ended.await;
        });
        io.start_requested(&mut app);
        assert!(!io.in_flight, "the change comes first");
        drop(ends);
        io.changed().await;
        io.start_requested(&mut app);
        assert!(io.in_flight);

        // The file is to go as the read is under way.
        app.on_matrix(MatrixEvent::LoggedOut);
        io.start_requested(&mut app);
        assert!(io.change.is_empty(), "the read comes first");
        let loaded = io.loaded.recv().await.expect("the load answers");
        io.on_loaded(&mut app, loaded);
        io.start_requested(&mut app);
        assert!(!io.change.is_empty());
    }

    /// The session has ended, and the app is closed at the login screen before the worker has
    /// said what the store has. It says so as the app closes: then no text is left in a file that
    /// anybody can read. If it does not, the file has it.
    #[tokio::test]
    async fn a_quit_at_the_login_screen_leaves_only_drafts_the_store_does_not_have() {
        use super::{App, Config};
        use crate::app::PendingDraftsLoad::{Missing, Ready};
        use crate::matrix::{
            MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, matrix_event_channel,
        };

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-login-quit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        for kept in [false, true] {
            let (matrix, mut commands) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(matrix.clone()),
                crate::theme::ColorScheme::Dark,
            );
            let me = "@alice:x".to_owned();
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: me.clone(),
            });
            app.no_pending_drafts_file(&me);
            app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
                id: "!a:x".to_owned(),
                name: "Ann".to_owned(),
                category: RoomCategory::Room,
                notifications: 0,
                preview: None,
                server_notifications: 0,
                mention: false,
                mentions: 0,
                unread: false,
                marked_unread: false,
                avatar: None,
                alias: None,
                direct: false,
                muted: false,
                encrypted: true,
                call_participants: 0,
                lineage: Default::default(),
            }]));
            app.perform(crate::action::Action::OpenRoom(0));
            app.perform(crate::action::Action::Focus(crate::action::Pane::Composer));
            app.on_event(crate::input::InputEvent::Paste("begun".to_owned()));
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
            let (events, received) = matrix_event_channel();
            while let Ok(command) = commands.try_recv() {
                if let MatrixCmd::KeepDrafts { user_id, drafts } = command {
                    assert_eq!(drafts.len(), 1);
                    let places = drafts.into_iter().map(|it| (it.room_id, it.thread));
                    let places = places.collect();
                    if kept {
                        let _ = events.send(MatrixEvent::DraftsKept { user_id, places });
                    }
                }
            }
            drop(events);
            let worker = super::WorkerLoopState {
                matrix: Some(matrix),
                events: Some(received),
                alive: true,
                held: super::external_editor::HeldEvents::default(),
                budget: super::WorkerRestartBudget::default(),
                restart_at: None,
                dying_client: None,
                fence_deadline: None,
            };
            let io = super::PendingDraftsIo::new(file.clone());
            super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false).await;
            match crate::app::load_pending_drafts_for_user(&file, &me) {
                Ready(drafts) => {
                    assert!(!kept);
                    assert_eq!((drafts.len(), &*drafts[0].text), (1, "begun"));
                }
                Missing => assert!(kept),
                _ => panic!("the file can be read"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The app is quit while the worker is down. The store holds this run's newer draft, so
    /// there is nothing to write: the older drafts file, which was read for that, goes, or the
    /// next start would put its text over the newer one. A file of another account, or of a
    /// newer version, stays as it is.
    #[tokio::test]
    async fn a_quit_with_nothing_to_write_removes_the_drafts_file_it_has_read_and_no_other() {
        use super::{App, Config};
        use crate::action::Action;
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-read-quit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        let room = |id: &str| RoomSummary {
            id: id.to_owned(),
            name: id.to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        };
        let one_of = |version: u32, owner: &str| {
            format!(
                r#"{{"version":{version},"owner":"{owner}","drafts":[{{"room_id":"!a:x","thread":null,"text":"old"}}]}}"#
            )
        };
        for (written, goes) in [
            (one_of(1, "@alice:x"), true),
            (one_of(1, "@bob:x"), false),
            (one_of(999, "@alice:x"), false),
        ] {
            std::fs::write(&file, &written).unwrap();
            let (handle, _commands) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(handle),
                crate::theme::ColorScheme::Dark,
            );
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@alice:x".to_owned(),
            });
            app.on_matrix(MatrixEvent::Rooms(vec![room("!a:x"), room("!b:x")]));
            app.on_matrix(MatrixEvent::Draft {
                room_id: "!a:x".to_owned(),
                thread: None,
                text: "old".to_owned(),
            });
            app.composer.set_text("a newer one");
            app.perform(Action::OpenRoom(1));
            app.age_sent_draft_for_test("!a:x", Duration::from_secs(60));
            app.on_worker_crashed(false);

            let mut io = super::PendingDraftsIo::new(file.clone());
            io.start_requested(&mut app);
            assert!(!io.in_flight, "no load while the worker is down");
            let worker = super::WorkerLoopState {
                matrix: None,
                events: None,
                alive: false,
                held: super::external_editor::HeldEvents::default(),
                budget: super::WorkerRestartBudget::default(),
                restart_at: None,
                dying_client: None,
                fence_deadline: None,
            };
            super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false).await;
            let left = std::fs::read_to_string(&file).ok();
            assert_eq!(left, (!goes).then_some(written));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The drafts file is being changed as the app is quit, on a slow disk: that ends before
    /// the quit writes the file, or it could go over that. If nothing is under way the quit
    /// does not wait.
    #[tokio::test(start_paused = true)]
    async fn a_quit_waits_for_a_slow_change_of_the_drafts_file() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        use std::time::Duration;

        use super::{App, Config};

        for slow in [Some(Duration::from_millis(1500)), None] {
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                None,
                crate::theme::ColorScheme::Dark,
            );
            let mut io = super::PendingDraftsIo::new("nowhere/pending-drafts.json".into());
            let changed = Arc::new(AtomicBool::new(false));
            if let Some(slow) = slow {
                let changed = changed.clone();
                io.change.spawn(async move {
                    tokio::time::sleep(slow).await;
                    changed.store(true, Relaxed);
                });
            }
            let begun = tokio::time::Instant::now();
            io.finish_at_quit(&mut app).await;
            assert_eq!(changed.load(Relaxed), slow.is_some());
            assert_eq!(begun.elapsed(), slow.unwrap_or_default());
        }
    }

    #[tokio::test]
    async fn finish_worker_shutdown_waits_for_alive_dying_client_slot_within_bound() {
        use super::{App, Config, Duration, Instant};

        let dir =
            std::env::temp_dir().join(format!("matrix-rat-quit-slot-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let drafts_path = dir.join("pending-drafts.json");

        // 1. Dying client drops after 60 ms -> shutdown waits until it actually drops.
        let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
        let client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let slot = handle.client_slot();
        slot.set_for_test(&client);
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            None,
            crate::theme::ColorScheme::Dark,
        );
        let worker = super::WorkerLoopState {
            matrix: None,
            events: None,
            alive: false,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: Some(slot.clone()),
            fence_deadline: None,
        };
        let dropper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            drop(client);
        });
        let started = Instant::now();
        super::finish_worker_shutdown(&mut app, worker, &drafts_path, true, Duration::from_secs(2))
            .await;
        dropper.await.unwrap();
        assert!(
            !slot.is_alive(),
            "quit tail must wait until the dying Client drops"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(50),
            "quit tail returned before dying Client dropped"
        );

        // 2. Stuck client never drops -> shutdown finishes within the bound.
        let (handle2, _cmds2) = crate::matrix::MatrixHandle::for_test();
        let stuck_client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let slot2 = handle2.client_slot();
        slot2.set_for_test(&stuck_client);
        let worker2 = super::WorkerLoopState {
            matrix: None,
            events: None,
            alive: false,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: Some(slot2.clone()),
            fence_deadline: None,
        };
        let bounded_start = Instant::now();
        super::finish_worker_shutdown(
            &mut app,
            worker2,
            &drafts_path,
            true,
            Duration::from_millis(120),
        )
        .await;
        assert!(slot2.is_alive());
        assert!(
            bounded_start.elapsed() < Duration::from_secs(1),
            "quit wait on stuck dying Client must remain bounded"
        );
        drop(stuck_client);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The quit write sweeps cut-off write halves itself, once it has written (and also
    /// when it has nothing to write): a sweep after a timed-out write could take the half
    /// of a write still running.
    #[tokio::test]
    async fn the_quit_write_sweeps_cut_off_halves_after_writing() {
        use super::{App, Config};
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-quit-halves-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        let half = dir.join("pending-drafts.json.99999-0.new");

        // Nothing to write: the half still goes.
        std::fs::write(&half, b"half-written-secret").unwrap();
        let mut idle = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            None,
            crate::theme::ColorScheme::Dark,
        );
        super::persist_pending_drafts_on_quit(&mut idle, &file).await;
        assert!(!half.exists());
        assert!(!file.exists());

        // A draft to write: written, and the half gone.
        std::fs::write(&half, b"half-written-secret").unwrap();
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        app.on_worker_crashed(false);
        app.composer.set_text("offline text");
        super::persist_pending_drafts_on_quit(&mut app, &file).await;
        assert!(!half.exists());
        assert!(matches!(
            crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
            crate::app::PendingDraftsLoad::Ready(drafts) if drafts.len() == 1
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An applied drafts file in a folder that takes no new names (so it can be neither
    /// removed nor set aside) is emptied where it is: the next run applies nothing again.
    #[test]
    fn an_applied_drafts_file_that_cannot_be_removed_or_set_aside_is_emptied_in_place() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-read-only-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        std::fs::write(
            &file,
            br#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"already in the store"}]}"#,
        )
        .unwrap();
        assert!(matches!(
            crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
            crate::app::PendingDraftsLoad::Ready(drafts) if drafts.len() == 1
        ));
        let mode = |mode: u32| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o500);
        // A user the folder's mode does not stop (root) can remove the file: nothing to
        // test then.
        if std::fs::write(dir.join("probe"), b"").is_ok() {
            mode(0o700);
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        super::remove_or_set_aside_pending_drafts_sync(&file, "@alice:x");
        mode(0o700);
        match crate::app::load_pending_drafts_for_user(&file, "@alice:x") {
            crate::app::PendingDraftsLoad::Ready(drafts) => assert!(drafts.is_empty()),
            _ => panic!("the file must stay Alice's, holding no draft"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_drafts_timeout_locks_file_and_startup_sweeps_written_halves() {
        use super::{App, Config};
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-drafts-timeout-halves-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");
        let half = dir.join("pending-drafts.json.99999-0.new");
        std::fs::write(&file, b"existing-unread").unwrap();
        std::fs::write(&half, b"half-written-secret").unwrap();

        // Startup sweep removes cut-off `.new` halves while leaving `pending-drafts.json` alone.
        crate::storage::remove_written_halves(&file);
        assert!(
            !half.exists(),
            "cut-off write half must be swept at startup"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"existing-unread",
            "startup sweep must leave pending-drafts.json untouched"
        );

        // Timed-out load marks the file locked so quit will NOT overwrite unread drafts.
        let (h, _c) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        super::apply_loaded_pending_drafts(&mut app, "@alice:x", Err(()));
        app.on_worker_crashed(false);
        app.composer.set_text("new offline text");
        assert!(
            app.take_unsaved_drafts_for_quit().is_none(),
            "timed-out read must lock file so quit never overwrites unread drafts"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
