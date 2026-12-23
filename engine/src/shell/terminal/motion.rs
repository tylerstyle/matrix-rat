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
use std::sync::atomic::{AtomicU32, Ordering};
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
    /// wanted. `writable`: whether the terminal takes something without a wait.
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
            if !backend.frame_open() {
                let Some(frame) = images.next_frame_of_motion() else {
                    break;
                };
                backend.open_frame(frame);
            }
            if !writable() {
                busy = true;
                break;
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

/// The pictures the terminal has frames of, for the panic hook: it cannot ask the app.
static IDS: [AtomicU32; ANIMATIONS_MOST] = [const { AtomicU32::new(0) }; ANIMATIONS_MOST];

/// Keeps the ids of the pictures the terminal has frames of.
pub fn remember(ids: impl IntoIterator<Item = u32>) {
    remember_in(&IDS, ids);
}

/// What takes the pictures down that play, for the panic hook. Once: they are gone then.
pub fn take_down() -> String {
    take_down_from(&IDS)
}

fn remember_in(slots: &[AtomicU32], ids: impl IntoIterator<Item = u32>) {
    let mut ids = ids.into_iter();
    for slot in slots {
        slot.store(ids.next().unwrap_or(0), Ordering::SeqCst);
    }
}

fn take_down_from(slots: &[AtomicU32]) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for slot in slots {
        let id = slot.swap(0, Ordering::SeqCst);
        if id != 0 {
            let _ = write!(out, "\x1b_Ga=d,d=I,q=2,i={id}\x1b\\");
        }
    }
    if !out.is_empty() {
        // The crash may have come in the middle of a frame, and no other command may come
        // before the end of that. Without one this says nothing to the terminal.
        out.insert_str(0, "\x1b_Ga=f,q=2,m=0;\x1b\\");
    }
    out
}

#[cfg(test)]
mod tests;
