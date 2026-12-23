//! Sends the frames of the pictures that play ([`crate::images::animation`]) between the
//! draws, in pieces so small that a key typed meanwhile is not kept waiting, and takes the
//! pictures down if the app crashes.
//!
//! What waits in front of a key is what the terminal, or the network before it, has not
//! read yet. So nothing is written while the terminal has not taken what came before, and
//! after each turn there is a pause at least as long as the writing took. Over SSH that is
//! not enough: the server's end takes a few megabytes at once and holds them for the
//! network, so there the frames go out at a steady rate that a usual line has room for.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use super::backend::TermBackend;
use crate::images::{ANIMATIONS_MOST, ImageStore};
use crate::time::Instant;

/// The most one turn writes. The loop looks for keys between the turns.
const TURN_BYTES: usize = 64 * 1024;
const TURN_TIME: Duration = Duration::from_millis(2);
/// The least pause between two turns.
const PAUSE: Duration = Duration::from_millis(1);
/// After a terminal that did not take anything.
const BUSY_PAUSE: Duration = Duration::from_millis(10);
/// The longest pause, after a terminal that took long.
const LONGEST_PAUSE: Duration = Duration::from_millis(250);
/// Over SSH.
const SSH_TURN_BYTES: usize = 8 * 1024;
const SSH_BYTES_PER_SECOND: u32 = 512 * 1024;

/// When the next piece of a frame goes out.
pub struct Pace {
    ssh: bool,
    next: Option<Instant>,
}

impl Pace {
    pub fn new(ssh: bool) -> Self {
        Self { ssh, next: None }
    }

    /// When the next turn is due, if there is something to send.
    pub fn due<W: Write>(&self, backend: &TermBackend<W>, images: &ImageStore) -> Option<Instant> {
        (backend.frame_open() || images.has_frame_of_motion())
            .then(|| self.next.unwrap_or_else(Instant::now))
    }

    /// Writes the next pieces: of the frame that is under way, then of the next one that is
    /// wanted. `writable`: whether the terminal takes something without a wait. While it does
    /// not, no frame is begun: the picture may be out of sight before it does.
    pub fn turn<W: Write>(
        &mut self,
        backend: &mut TermBackend<W>,
        images: &mut ImageStore,
        writable: impl Fn() -> bool,
    ) -> io::Result<()> {
        let begun = Instant::now();
        let most = if self.ssh { SSH_TURN_BYTES } else { TURN_BYTES };
        let mut sent = 0;
        let mut busy = false;
        // One piece at least, however busy the machine is: each turn gets on.
        while sent == 0 || sent < most && begun.elapsed() < TURN_TIME {
            if !writable() {
                busy = true;
                break;
            }
            if !backend.frame_open() {
                let Some(frame) = images.next_frame_of_motion() else {
                    break;
                };
                backend.open_frame(frame);
            }
            sent += backend.send_piece()?;
        }
        let pause = self.pause(sent, begun.elapsed(), busy);
        self.next = Some(Instant::now() + pause);
        Ok(())
    }

    /// The pause after a turn that wrote `sent` bytes in `took`.
    fn pause(&self, sent: usize, took: Duration, busy: bool) -> Duration {
        let rate = if self.ssh {
            Duration::from_secs(1) * u32::try_from(sent).unwrap_or(u32::MAX) / SSH_BYTES_PER_SECOND
        } else {
            Duration::ZERO
        };
        let least = if busy { BUSY_PAUSE } else { PAUSE };
        rate.max(took).clamp(least, LONGEST_PAUSE)
    }
}

/// Whether the terminal takes something now. A write to one that does not would wait.
pub fn writable() -> bool {
    let mut fd = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one valid pollfd is passed with a count of one, and the call does not wait.
    let ready = unsafe { libc::poll(&mut fd, 1, 0) };
    // A terminal that is gone says so when it is written to.
    ready > 0
}

/// What the panic hook has to know about the pictures that play: it cannot ask the app.
pub static FOR_CRASH: ForCrash = ForCrash::new();

/// The pictures that play, and those the terminal is still to be told to delete.
const REMEMBERED: usize = 2 * ANIMATIONS_MOST;

/// See [`FOR_CRASH`]. [`TermBackend`] keeps it up to date.
pub struct ForCrash {
    /// The pictures the terminal has frames of.
    ids: [AtomicU32; REMEMBERED],
    /// The terminal may be in the middle of a frame.
    frame_open: AtomicBool,
}

impl ForCrash {
    pub const fn new() -> Self {
        Self {
            ids: [const { AtomicU32::new(0) }; REMEMBERED],
            frame_open: AtomicBool::new(false),
        }
    }

    /// Said before the first piece of a frame is written, and after the last one is out.
    pub fn frame_open(&self, open: bool) {
        self.frame_open.store(open, Ordering::SeqCst);
    }

    /// Keeps the ids of the pictures the terminal has frames of. Of those that were kept so
    /// far, the ones in `waiting` stay too: the terminal was not told yet to delete them.
    pub fn remember(&self, ids: impl IntoIterator<Item = u32>, waiting: &[u32]) {
        let kept = self.ids.iter().map(|slot| slot.load(Ordering::SeqCst));
        let kept: Vec<u32> = kept.filter(|id| waiting.contains(id)).collect();
        let mut ids = ids.into_iter().chain(kept);
        for slot in &self.ids {
            slot.store(ids.next().unwrap_or(0), Ordering::SeqCst);
        }
    }

    /// What takes the pictures down, for the panic hook. Once: they are gone then.
    pub fn take_down(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        if self.frame_open.swap(false, Ordering::SeqCst) {
            // No other command may come before the end of a frame. Where none is open after
            // all, this says nothing to the terminal.
            out.push_str("\x1b_Ga=f,q=2,m=0;\x1b\\");
        }
        for slot in &self.ids {
            let id = slot.swap(0, Ordering::SeqCst);
            if id != 0 {
                let _ = write!(out, "\x1b_Ga=d,d=I,q=2,i={id}\x1b\\");
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
