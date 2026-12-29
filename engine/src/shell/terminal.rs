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
use crate::shell::event_batch::{BatchLimits, EventBatch, WorkerStop};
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
/// How much of the worker's news the app gets per loop turn before drawing, so that bursts
/// still paint frames.
const MATRIX_BATCH: BatchLimits = BatchLimits {
    taken: 64,
    given: 64,
    time: Duration::from_millis(4),
    // What the terminal is to let go of when a session ends the app asks of it, after it has
    // heard of the end.
    sessions_alone: false,
};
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

/// Gives the app the worker's news in one go, as much as `limits` allow: `first`, what waits
/// in `held`, and what is ready in the channel. If the worker has stopped, how: the shell then
/// runs its bounded restart, or says that matrix-rat must be started again.
fn drain_matrix_events(
    first: MatrixEvent,
    held: &mut external_editor::HeldEvents,
    events: Option<&mut crate::matrix::MatrixEventRx>,
    app: &mut App,
    limits: BatchLimits,
) -> Option<WorkerStop> {
    // Made here, so that what the channel takes counts too.
    let mut batch = EventBatch::begin(limits, |event| {
        app.on_matrix(event);
        app.should_quit()
    });
    if held.is_empty() {
        // `first` came straight from the channel: a newer snapshot that is ready there takes
        // its place before the app sees it.
        held.push(first);
    } else {
        // `first` was the oldest of those that waited (the last go left them, or `$EDITOR` had
        // the terminal): the app gets it before newer ones are put behind the rest.
        batch.give(first);
    }
    if let Some(events) = events {
        held.take_from(events, limits.taken);
    }
    batch.give_held(held);
    batch.end()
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
                // Every other program (converting a video, transcribing, a summary) is not
                // given up: it stops with us and goes on when we are back.
                crate::child::hold_programs(true);
                let suspended = suspend(&mut terminal);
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
                // Messages and keys are handled meanwhile: the tool may take its time (up to
                // its limit). The picture goes into the profile's private folder, swept at
                // start and at the end.
                let dir = paths.compose_dir();
                let back = pasted.clone();
                rt::spawn(async move {
                    let id = request.id;
                    let result = crate::clipboard::paste(request, dir).await;
                    // Nobody to take it only once the app has ended: then the picture's
                    // file is removed as the answer is dropped.
                    let _ = back.send(crate::clipboard::Done { id, result });
                });
            }
            if let Some(mut request) = app.take_audio_start() {
                name_socket(&mut request, &paths.audio_dir());
                // A task on the async threads, which live as long as the app: the player is
                // started from there (see `child::group`).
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
                        MATRIX_BATCH,
                    ) {
                        None => {}
                        Some(WorkerStop::Crashed) => {
                            worker.on_crash(paths, &mut app, Instant::now());
                        }
                        Some(WorkerStop::NeedsRestart) => {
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
                _ = rt::until(app.search_deadline()) => app.tick_searches(),
                _ = tick.tick() => app.on_tick(),
                _ = tokio::signal::ctrl_c() => app.quit(),
                _ = sigterm.recv() => app.quit(),
                _ = sighup.recv() => app.quit(),
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;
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
mod tests;
