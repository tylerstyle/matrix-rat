//! Reading the user's own files on threads of their own, so that a disk that does not answer holds
//! up nothing else.
//!
//! A path that the user names (`/upload`, a picture for the profile, a key file, a pasted path) may
//! lie on a network share that is gone (NFS, SSHFS, another FUSE mount). The kernel then keeps the
//! thread that asks, for as long as it likes. On Tokio's threads for blocking work this would also
//! hold up what the SQLite stores write, `$EDITOR` and the end of the app. So such a path is
//! touched only on a thread started for it. There are never more than a few of these, and what
//! hangs is remembered by its mount, so that no second thread goes there.
//!
//! Three places do this together. In which order to read them:
//!
//! 1. `app/fs_query.rs`: what the app wants to know of the disk while the user types and clicks (is
//!    this a file, how does this path go on). The app writes the question down and goes on; what
//!    becomes of an answer, or of none, stands there too.
//! 2. `shell/terminal/fs_runner.rs`: the terminal's shell answers these questions. They are short,
//!    and of one kind only the newest counts.
//! 3. This module: the Matrix worker reads whole files to send them. Such a read may take minutes:
//!    it tells how far it is, may wait for its turn, and can be given up. How both runners find the
//!    mount of a path and follow its links is here too. That is all they share: each has threads of
//!    its own, and remembers by itself what hangs.
//!
//! They are three because the app never waits and also runs in a browser, which has no paths (there
//! the other two do not exist), and because a short question and a long read need different bounds.
//!
//! Here are the two functions that the worker calls: [`run_user_path_read_progress`] for a picture
//! of a profile (`matrix/people/own_profile.rs`), and [`run_user_path_read_in_turn`] for the files
//! of a message (`matrix/upload/batch.rs`). The first is refused where every slot is taken, the
//! second waits for one.
//!
//! | File | Holds |
//! |---|---|
//! | `user_fs/runner.rs` | one read, from its start to its answer; read it next |
//! | `user_fs/slots.rs` | who has a slot, who waits for one, and what hangs |
//! | `user_fs/limits.rs` | how long a read may take, and why one gave nothing |
//! | `user_fs/mounts.rs` | the mount or folder that a path belongs to |
//! | `user_fs/links.rs` | symbolic links, followed one by one, and remembered |

mod limits;
mod links;
mod mounts;
mod runner;
mod slots;

use std::path::PathBuf;
use std::sync::OnceLock;

use runner::WorkerFsRunner;
use slots::WhenFull;

pub(crate) use limits::{READ_CHUNK_BYTES, ReadBounds, UserPathError};
pub(crate) use links::{LinkAliases, resolve_symlinks_keyed};
pub(crate) use mounts::{
    MountEntry, normalize_lexical, read_mount_points, resolve_mount_key, resolve_mount_keys,
};
pub(crate) use runner::ReadProgress;

/// Maximum concurrent detached OS threads reserved for worker user-path reads.
pub(crate) const MAX_WORKER_USER_FS: usize = 4;

/// The most reads that wait for a slot ([`run_user_path_read_in_turn`]). The app hands the
/// worker no more sends than this at a time, and each reads one file at a time.
pub(crate) const MAX_IN_LINE: usize = 4 * MAX_WORKER_USER_FS;

fn shared_worker_runner() -> &'static WorkerFsRunner {
    static RUNNER: OnceLock<WorkerFsRunner> = OnceLock::new();
    RUNNER.get_or_init(|| WorkerFsRunner::new(MAX_WORKER_USER_FS))
}

/// Runs a blocking worker read of a user-supplied disk path on a bounded detached thread
/// (off Tokio's blocking pool) with separate open/metadata hang detection and
/// progress-based read/decode bounds.
pub(crate) async fn run_user_path_read_progress<T: Send + 'static>(
    path: PathBuf,
    bounds: ReadBounds,
    work: impl FnOnce(ReadProgress) -> T + Send + 'static,
) -> Result<T, UserPathError> {
    shared_worker_runner()
        .run_with_progress(path, bounds, work)
        .await
}

/// [`run_user_path_read_progress`] for a file of a message: where every slot is taken it waits
/// for its turn, the first in the line first. The files of several messages may wait here, one of
/// each room. `begins` is asked once its turn has come: if it says no, nothing is read (and what
/// this gives then means nothing).
pub(crate) async fn run_user_path_read_in_turn<T: Send + 'static>(
    path: PathBuf,
    bounds: ReadBounds,
    begins: impl FnOnce() -> bool,
    work: impl FnOnce(ReadProgress) -> T + Send + 'static,
) -> Result<T, UserPathError> {
    let runner = shared_worker_runner();
    #[cfg(test)]
    let runner = tests::OwnSlots::of(&path).unwrap_or(runner);
    runner.run(path, bounds, WhenFull::Wait, begins, work).await
}

#[cfg(test)]
pub(crate) mod tests;
