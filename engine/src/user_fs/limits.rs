//! How long a read may take ([`ReadBounds`]), and why one gave nothing ([`UserPathError`]).
//!
//! There is one bound for each step of a read. Until its file is open the bound is short: this is
//! the only step that tells of a mount that hangs. After that a read may be slow, as long as
//! something keeps arriving, so that a large file on a slow but healthy share gets through.

use std::time::Duration;

/// Size of one chunk a worker read asks for (`upload::prepare_as_with_progress`). One
/// `read()` of a file on a network mount returns once the whole chunk has arrived (or the
/// file ends), so the idle bound below is in effect "one 64 KiB chunk within that time".
pub(crate) const READ_CHUNK_BYTES: usize = 64 * 1024;

/// Progress (4 KiB) that resets the chunk-read idle timer. Reads ask for
/// [`READ_CHUNK_BYTES`] at a time, so in practice every chunk that arrives resets it, and
/// a read that returns less than this (the file's end) is followed by its end at once.
pub(crate) const MIN_READ_PROGRESS_BYTES: usize = 4 * 1024;

/// Phase-aware timeout bounds for [`run_user_path_read_progress`].
///
/// [`run_user_path_read_progress`]: super::run_user_path_read_progress
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadBounds {
    /// Short timeout for `open` + `metadata`: detects a dead mount and marks it hung.
    pub(crate) open_timeout: Duration,
    /// Idle timeout during chunked reading, reset whenever `min_progress_bytes` arrive.
    pub(crate) idle_timeout: Duration,
    /// Minimum bytes required to reset `idle_timeout`.
    pub(crate) min_progress_bytes: usize,
    /// Generous overall safety ceiling for the entire read + decode.
    pub(crate) max_total: Duration,
    /// Timeout for post-read decoding (e.g. image thumbnail / avatar decode).
    pub(crate) decode_timeout: Duration,
}

impl ReadBounds {
    /// Bounds for uploading a user file from disk (`matrix/upload/batch.rs`): 5 s open/stat
    /// hang check; then one 64 KiB chunk every `idle_timeout` at least, and the whole file
    /// within 30 min (about 55 KB/s for a 100 MB file); `decode_timeout` to decode.
    pub(crate) const fn for_upload(idle_timeout: Duration, decode_timeout: Duration) -> Self {
        Self {
            open_timeout: Duration::from_secs(5),
            idle_timeout,
            min_progress_bytes: MIN_READ_PROGRESS_BYTES,
            max_total: Duration::from_secs(30 * 60),
            decode_timeout,
        }
    }

    /// Bounds for reading and decoding an avatar image from disk
    /// (`matrix/people/own_profile.rs`):
    /// 5 s open/stat hang check; then one 64 KiB chunk every 30 s at least, and the whole
    /// file within 10 min; 15 s to decode the picture.
    pub(crate) const fn for_avatar() -> Self {
        Self {
            open_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(30),
            min_progress_bytes: MIN_READ_PROGRESS_BYTES,
            max_total: Duration::from_secs(10 * 60),
            decode_timeout: Duration::from_secs(15),
        }
    }
}

/// Failure returned when a worker user-path read cannot complete on its detached runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UserPathError {
    /// Another read targeting the same mount/folder is already hung past its open timeout.
    Hung,
    /// Open/metadata timed out (its mount/folder is now marked hung until the thread exits).
    TimedOut,
    /// Bytes arrived after open, then reading stalled past its progress bound.
    SlowRead,
    /// The file was read, and working on it (decoding a picture, rewriting a video) ran
    /// past its bound.
    SlowDecode,
    /// The same file's earlier read, given up on, still runs (it stalled, its work ran
    /// long, or a restart dropped its waiter): a second one is not started beside it.
    StillReading,
    /// All detached worker user-path slots are busy with other slow reads; one parked on
    /// a mount that never answers holds its slot until the app ends. Of the reads that wait
    /// for one ([`run_user_path_read_in_turn`]) only those hear this that would wait for
    /// nothing, or that are too many.
    ///
    /// [`run_user_path_read_in_turn`]: super::run_user_path_read_in_turn
    Busy,
    /// The detached thread panicked or could not be spawned.
    Failed,
}

impl UserPathError {
    /// Why the file `name` of a message was not sent, as a sentence without its full stop
    /// (as all of [`crate::upload::NotReady`]).
    pub(crate) fn of_file(self, name: &str) -> String {
        match self {
            Self::Hung | Self::TimedOut => {
                format!("{name}: its disk did not answer (a network mount?)")
            }
            Self::SlowRead => format!("{name}: reading it is too slow"),
            Self::SlowDecode => format!("{name} took too long to process"),
            Self::StillReading => {
                format!("{name} is still being read; try again later or restart")
            }
            Self::Busy => format!("{name}: too many slow file reads are waiting"),
            Self::Failed => format!("{name} could not be read"),
        }
    }

    /// What to tell the user of a file read as a picture (an avatar's), where it is seen
    /// which one is meant.
    pub(crate) const fn picture_message(self) -> &'static str {
        match self {
            Self::Hung | Self::TimedOut => {
                "The disk with that file did not answer (a network mount?)."
            }
            Self::SlowRead => "Reading that file is too slow.",
            Self::SlowDecode => "That picture took too long to decode.",
            Self::StillReading => "That file is still being read; try again later or restart.",
            Self::Busy => "Too many slow file reads are waiting; try again or restart.",
            Self::Failed => "Could not read that file.",
        }
    }
}
