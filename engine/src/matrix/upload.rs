//! Sending files: read (from a path) or taken as they are (bytes the browser holds) and
//! prepared off the worker's loop, then handed to the SDK's send queue, which shows them
//! in the timeline at once, uploads (encrypting in encrypted rooms), reports progress
//! and keeps what failed for another try.
//!
//! Here is [`Uploads`], which a session has once: what is on its way, and what becomes of it when
//! the session ends. (A large file of the browser's goes another way: `matrix/big_upload.rs`.)
//!
//! | File | Holds |
//! |---|---|
//! | `upload/batch.rs` | one send, file by file, until each is in the send queue or refused; read it next |
//! | `upload/outgoing.rs` | a file as the app hands it over, and what makes a voice message of it |
//! | `upload/ready.rs` | reading a file, and making of it what the SDK takes |
//! | `upload/places.rs` | how many files that are in memory are worked on at the same time |
//! | `upload/take_out.rs` | the user takes a file out of a send that is on its way |
//! | `upload/failures.rs` | why a message was not sent, in words for the user |

mod batch;
mod failures;
mod outgoing;
#[cfg(not(target_family = "wasm"))]
mod places;
mod ready;
mod take_out;

use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::{Client, SendOutsideWasm};
use ready::Prepare;
use tokio::sync::watch;

use super::MatrixEvent;
use super::big_upload::SentNotes;
use crate::logsafe;
use crate::rt::{self, JoinSet};

pub(super) use batch::Sent;
pub use failures::{failure_reason, file_gone};
pub use outgoing::{OutgoingFile, VoiceMeta};
#[cfg(not(target_family = "wasm"))]
pub(super) use ready::ready_known;
pub(super) use ready::{blurhash_text, caption_content, prepare};

/// How long sending waits to learn the server's size limit before going without.
const LIMIT_WAIT: Duration = Duration::from_secs(5);
const LIMIT_RETRY: Duration = Duration::from_secs(60);
/// How long quitting waits for files already handed to [`Uploads::batch`] to reach the
/// SDK's send queue before giving up on them.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

pub struct Uploads {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    prepare: Prepare,
    /// The background loop that learns the server's size limit; stopped immediately on
    /// exit so an offline retry sleep never delays shutdown.
    limit_task: JoinSet<()>,
    /// How many sends of files are on their way into the send queue, in the lanes of their
    /// rooms. On shutdown we wait briefly for these to finish so voice notes sent right
    /// before quitting reach the store.
    under_way: watch::Sender<usize>,
    /// Those sends.
    on_way: Vec<take_out::OnWay>,
    /// Where their files that are in memory are made ready.
    #[cfg(not(target_family = "wasm"))]
    places: places::Places,
    /// The notes of files of sends under way that waited their turn behind a big upload:
    /// what is left of them goes when a send is stopped.
    noted: Vec<SentNotes>,
    /// What waits for a note to go before the app is told ([`Self::once_forgotten`]).
    forgetting: JoinSet<()>,
}

/// One of [`Uploads::under_way`], for as long as this is kept.
struct UnderWay(watch::Sender<usize>);

impl UnderWay {
    fn new(all: &watch::Sender<usize>) -> Self {
        all.send_modify(|sends| *sends += 1);
        Self(all.clone())
    }
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.0.send_modify(|sends| *sends -= 1);
    }
}

impl Uploads {
    pub fn new(client: Client, events: crate::matrix::MatrixEventTx) -> Self {
        // The browser's fetch tells nothing of an upload's progress: the SDK would read
        // each file back from its store only to learn its size (twice for a video with a
        // poster), for a figure that moves when a part is done. "uploading…" instead
        // (`convert::event_message`).
        client
            .send_queue()
            .enable_upload_progress(cfg!(not(target_family = "wasm")));
        let mut limit_task = JoinSet::new();
        // The UI refuses files that are too large before they are attached; for that
        // it has to know the limit. Asked again until the server answers.
        let (asker, tell) = (client.clone(), events.clone());
        limit_task.spawn(async move {
            loop {
                match asker.load_or_fetch_max_upload_size().await {
                    Ok(limit) => {
                        let _ = tell.send(MatrixEvent::UploadLimit(limit.into()));
                        return;
                    }
                    Err(err) => {
                        tracing::debug!(why = %logsafe::kind(&err), "could not ask for the upload limit")
                    }
                }
                rt::sleep(LIMIT_RETRY).await;
            }
        });
        Self {
            client,
            events,
            prepare: Arc::new(prepare),
            limit_task,
            under_way: watch::Sender::new(0),
            on_way: Vec::new(),
            #[cfg(not(target_family = "wasm"))]
            places: places::Places::new(),
            noted: Vec::new(),
            forgetting: JoinSet::new(),
        }
    }

    /// Files are made ready by `prepare` from now on.
    #[cfg(test)]
    pub(super) fn prepare_with(&mut self, prepare: Prepare) {
        self.prepare = prepare;
    }

    /// Waits up to `wait` for files that are on their way into the send queue to reach it,
    /// stopping the limit-fetch loop immediately.
    pub async fn finish(&mut self, wait: Duration) {
        self.limit_task.abort_all();
        let mut under_way = self.under_way.subscribe();
        let _ = rt::timeout(wait, under_way.wait_for(|sends| *sends == 0)).await;
    }

    /// Does `forgets`, which waits for the store, and then lets go of `tells`: that tells the app of
    /// what the notes were for as it is dropped, also if the session stops meanwhile. In a task of
    /// its own, for a store may hang, and the worker has more to do.
    pub(super) fn once_forgotten(
        &mut self,
        forgets: impl Future<Output = ()> + SendOutsideWasm + 'static,
        tells: impl SendOutsideWasm + 'static,
    ) {
        while self.forgetting.try_join_next().is_some() {}
        self.forgetting.spawn(async move {
            forgets.await;
            drop(tells);
        });
    }

    /// Before a session ends: nothing waits for the store any more ([`Self::once_forgotten`]), and
    /// the app is told. So it hears that a file is out before it hears that the others of its send
    /// are not sent, and does not get that one back with them.
    pub(super) async fn forgets_no_more(&mut self) {
        self.forgetting.shutdown().await;
    }

    /// At the end of a session, with its lanes: the notes left of files that waited their
    /// turn go. The app tells of those not sent.
    pub async fn stop(&mut self) {
        self.limit_task.abort_all();
        self.forgets_no_more().await;
        let noted = std::mem::take(&mut self.noted);
        let all = noted.iter().map(SentNotes::forget_all_at_the_end);
        futures::future::join_all(all).await;
    }
}

/// The largest file the server takes, if it says so in time.
pub(super) async fn server_limit(client: &Client) -> Option<u64> {
    rt::timeout(LIMIT_WAIT, client.load_or_fetch_max_upload_size())
        .await
        .ok()
        .and_then(Result::ok)
        .map(u64::from)
}

#[cfg(test)]
mod tests;
