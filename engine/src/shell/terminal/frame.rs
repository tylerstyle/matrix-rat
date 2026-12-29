//! Writing a frame to the terminal: the changed cells, the pictures that go or come, and the
//! title, in one piece that the terminal shows at once. Nothing more is written after the
//! terminal was handed back, not even by a panic in the middle of a frame.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::queue;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate, SetTitle};
use ratatui::Terminal;

use super::modes::{TITLE, TITLE_PUSHED};
use crate::app::App;
use crate::shell::terminal::backend::TermBackend;
use crate::ui;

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
/// calls [`restore`](super::restore) before stack unwinding; ratatui's `Terminal::drop` then calls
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
    pub(super) fn with_static_gate(cap: usize, inner: W, active: &'static AtomicBool) -> Self {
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
pub(super) const STDOUT_BUF_BYTES: usize = 64 * 1024;

/// Tells the terminal to free every picture, before it is handed to somebody else: nothing
/// plays on there. Written between frames, never during a draw.
pub(super) fn flush_images<W: Write>(app: &mut App, backend: &mut TermBackend<W>) {
    let sequence = app.image_cleanup(true);
    let _ = backend
        .finish_frame()
        .and_then(|()| backend.send_graphics(&sequence))
        .and_then(|()| Write::flush(backend));
    backend.remember([]);
}

/// Draws the app, and writes what goes with the frame.
pub(super) fn draw_frame<W: Write>(
    terminal: &mut Terminal<TermBackend<W>>,
    app: &mut App,
) -> io::Result<()> {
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
pub(super) fn write_frame_tail<W: Write>(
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

#[cfg(test)]
mod tests;
