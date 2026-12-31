//! One send of files, from what the app hands over ([`Sent`]) to the last of them in the send
//! queue.
//!
//! A [`Batch`] waits in the lane of its room until what was sent there before is in the queue. Then
//! it takes its files in their order ([`Batch::run`]): each is read and made ready (`ready.rs`) and
//! put into the queue, and the app is told. However a send ends, the app hears which of its files
//! did not go, or that this is not certain ([`not_sent`]): so none is lost without a word.

use std::sync::Arc;

use matrix_sdk::Client;
use matrix_sdk_ui::timeline::{AttachmentSource, Timeline};

use super::failures::short;
#[cfg(not(target_family = "wasm"))]
use super::outgoing::VOICE_TOLD;
use super::outgoing::{OutgoingFile, VOICE_TOLD_WITHIN, told_of};
#[cfg(not(target_family = "wasm"))]
use super::places;
use super::ready::{Prepare, Ready, caption_content};
use super::{UnderWay, Uploads, server_limit, take_out};
use crate::files::Source;
use crate::format::Outgoing;
use crate::logsafe;
use crate::matrix::MatrixEvent;
use crate::matrix::big_upload::SentNotes;
use crate::matrix::lanes::{Answer, Limits, Rest, Step, Turn, Why};
use crate::matrix::reason::{explain, explain_any};
use crate::matrix::rooms::to_send::relation;
use crate::model::ItemRef;
use crate::picture_metadata::Metadata;
use crate::upload::{self, NotReady};
#[cfg(not(target_family = "wasm"))]
use crate::user_fs::UserPathError;

/// What a `MatrixCmd::SendFiles` holds.
pub(in crate::matrix) struct Sent {
    pub send: u64,
    pub files: Vec<OutgoingFile>,
    pub metadata: Metadata,
    pub caption: Option<Outgoing>,
    /// The thread it goes to, if it is not the room itself.
    pub thread: Option<String>,
    pub reply_to: Option<String>,
    pub noted: Option<SentNotes>,
}

/// A send of files on its way into the send queue: a piece of its room's lane
/// ([`crate::matrix::lanes`]), which runs it ([`Self::run`]) and owes its answer
/// ([`Self::answer`]).
pub(in crate::matrix) struct Batch {
    sent: Sent,
    client: Client,
    events: crate::matrix::MatrixEventTx,
    prepare: Prepare,
    /// Which of its files the user has taken out.
    on_way: take_out::Files,
    #[cfg(not(target_family = "wasm"))]
    places: places::Places,
    /// How many messages it is until its end.
    pub(in crate::matrix) rest: Rest,
    /// Its first file that the app was not told of yet. While that is 0, nothing was sent.
    next: usize,
    _under_way: UnderWay,
}

impl Uploads {
    /// What sends the files of `sent`, in the lane of their room.
    pub(in crate::matrix) fn batch(&mut self, sent: Sent) -> Batch {
        self.noted.retain(|noted| !noted.is_done());
        if let Some(noted) = &sent.noted {
            self.noted.push(noted.clone());
        }
        self.on_way.retain(|on_way| !on_way.files.is_over());
        let count = sent.files.len();
        let (on_way, rest) = (take_out::Files::of(count), Rest::of(count));
        self.on_way.push(take_out::OnWay {
            send: sent.send,
            files: on_way.clone(),
            rest: rest.clone(),
            noted: sent.noted.clone(),
        });
        Batch {
            sent,
            client: self.client.clone(),
            events: self.events.clone(),
            prepare: Arc::clone(&self.prepare),
            on_way,
            #[cfg(not(target_family = "wasm"))]
            places: self.places.clone(),
            rest,
            next: 0,
            _under_way: UnderWay::new(&self.under_way),
        }
    }
}

/// Why the files of `send` from `from` on were not sent, when those before went.
fn not_sent(send: u64, from: usize) -> impl Fn(Why) -> MatrixEvent {
    move |why| {
        let reason = match why {
            Why::Stopped => crate::matrix::STOPPED.to_owned(),
            Why::Unsure => return MatrixEvent::FilesUnsure { send, from },
            Why::Because(why) => format!("Could not send: {why}"),
        };
        if from == 0 {
            MatrixEvent::FilesNotSent { send, reason }
        } else {
            MatrixEvent::FilesPartlySent { send, from, reason }
        }
    }
}

impl Batch {
    /// Stopped before the first file is in the send queue (the session ends), none was sent,
    /// and they and their caption go back to the composer.
    pub(in crate::matrix) fn answer(&self) -> Answer {
        Answer::new(self.events.clone(), not_sent(self.sent.send, 0))
    }

    /// Sends the files in order. The caption and the reply belong to the first: if that
    /// one cannot be sent, none is ([`MatrixEvent::FilesNotSent`]). A later file that
    /// cannot be read is told of ([`MatrixEvent::FileOfSend`], as each one that is in the
    /// send queue) and the rest still goes, and then [`MatrixEvent::FilesSent`] says that the
    /// files are not needed any more. A file on the disk waits until fewer than
    /// [`crate::user_fs::MAX_WORKER_USER_FS`] others are being read, and holds up its room
    /// meanwhile; there is no limit to that. One that stands still is given up
    /// ([`Limits`]). Stopped
    /// after the first is in the send queue, the files not reached yet are answered as
    /// not sent ([`MatrixEvent::FilesPartlySent`]). The note of a file that waited its
    /// turn (`noted`, [`SentNotes`]) goes as the file reaches the send queue or is
    /// refused, and those left go with the answer. With [`Metadata::Remove`] none is sent
    /// if any of them is a picture whose metadata cannot be removed. A file that the user takes
    /// out before it is written there ([`Uploads::take_out`]) is as if it had never been among
    /// them.
    pub(in crate::matrix) async fn run(
        mut self,
        mut turn: Turn,
        timeline: Result<Arc<Timeline>, String>,
        mut answer: Answer,
    ) {
        let _ = self.goes(&mut turn, timeline, &mut answer).await;
        let some_are_left = self.on_way.close(self.next);
        let notes_go = async {
            self.on_way.all_told().await;
            if let Some(noted) = &self.sent.noted
                && !noted.is_done()
            {
                // Not sent, and the answer says why, or the user has taken one out whose note could
                // not go then. Of files that the app was told of it does not expect a note at the
                // next start, which would tell of them as lost. (If this does not work either, or
                // after a stop, [`Uploads::stop`] sees to that.)
                noted.forget_all().await;
            }
        };
        let _ = turn.unless_stopped(notes_go).await;
        if some_are_left {
            drop(answer);
        } else if self.next == 0 {
            // The user has taken out all of them, and the app knows it.
            answer.done();
        } else {
            answer.give(MatrixEvent::FilesSent(self.sent.send));
        }
    }

    /// `None` if it ends early, as `answer` says then.
    async fn goes(
        &mut self,
        turn: &mut Turn,
        timeline: Result<Arc<Timeline>, String>,
        answer: &mut Answer,
    ) -> Option<()> {
        let send = self.sent.send;
        let none_sent = |answer: &mut Answer, reason| {
            answer.owe(MatrixEvent::FilesNotSent { send, reason });
            None
        };
        let timeline = match timeline {
            Ok(timeline) => timeline,
            Err(why) => return none_sent(answer, format!("Could not send: {why}")),
        };
        turn.at(Step::Limit);
        let limit = turn.ready(server_limit(&self.client)).await?;
        let files = std::mem::take(&mut self.sent.files);
        let count = files.len();
        if self.sent.metadata == Metadata::Remove && count > 1 {
            let limits = turn.limits();
            turn.at(Step::Metadata);
            let looked = turn.ready(async {
                for (n, file) in files.iter().enumerate() {
                    let looks = self.refused_for_metadata(n, file, limit, limits);
                    if let Some(reason) = self.on_way.against(n, looks).await {
                        return Some(reason);
                    }
                }
                None
            });
            if let Some(reason) = looked.await? {
                tracing::warn!("a picture's metadata could not be removed; nothing was sent");
                return none_sent(answer, reason);
            }
        }
        for (n, file) in files.into_iter().enumerate() {
            turn.ready(self.on_way.all_told()).await?;
            let one = self.one(n, file, limit, turn, &timeline, answer);
            let Some(result) = one.await? else {
                // The user has taken it out, right before it was written maybe.
                answer.nothing_written();
                continue;
            };
            let result = match result {
                Err(reason) if self.next == 0 => return none_sent(answer, reason),
                result => result,
            };
            // What was sent is not sent again, and what comes next was not sent yet.
            let after_it = |answer: &mut Answer| {
                if n + 1 < count {
                    answer.next(not_sent(send, n + 1));
                } else {
                    answer.owe(MatrixEvent::FilesSent(send));
                }
            };
            // It no longer waits, so its note goes, and a stop may come meanwhile. A
            // file in the send queue is dealt with by then. A refused one is not: the
            // app has not been told of it, and gets it back with those after it.
            let queued = result.is_ok();
            if queued {
                after_it(answer);
            } else {
                answer.nothing_written();
            }
            if let Some(noted) = &self.sent.noted {
                turn.ready(noted.forget(n)).await?;
            }
            // Told only now, and with no wait before the next is owed: of a file that
            // the app was told of it does not expect a note at the next start, which
            // would tell of it as lost.
            let told = MatrixEvent::FileOfSend {
                send,
                at: n,
                result,
            };
            let _ = self.events.send(told);
            self.next = n + 1;
            if !queued {
                after_it(answer);
            }
            turn.one_done();
        }
        Some(())
    }

    /// Makes the file at `n` ready and puts it into the send queue, or says why that cannot be.
    /// `Some(None)` if the user takes it out before it is written there; `None` as in
    /// [`Self::goes`].
    async fn one(
        &mut self,
        n: usize,
        file: OutgoingFile,
        limit: Option<u64>,
        turn: &mut Turn,
        timeline: &Timeline,
        answer: &mut Answer,
    ) -> Option<Option<Result<ItemRef, String>>> {
        let on_way = self.on_way.clone();
        turn.at(Step::Reading(told_of(&file, VOICE_TOLD_WITHIN)));
        let ready = self.make_ready(n, file, limit, turn.limits());
        let result = match turn.ready(on_way.unless_out(n, ready)).await? {
            Some(Ok(ready)) => {
                let filed = self.file(n, turn, timeline, answer, ready);
                match on_way.unless_out(n, filed).await {
                    Some(filed) => filed?,
                    None => None,
                }
            }
            Some(Err(reason)) => Some(Err(reason)),
            None => None,
        };
        // One that cannot be sent may be taken out in the same moment: it is either told of or out.
        Some(result.filter(|result| result.is_ok() || on_way.begin(n)))
    }

    /// Puts the file at `n` into the send queue, with what belongs to the first that goes, if it is
    /// that: or says why it cannot be sent. What it is in the timeline then, until the server has
    /// it. `Some(None)` if the user has taken it out by the time it is to be written; `None` if the
    /// session stops, or the room was left.
    async fn file(
        &mut self,
        n: usize,
        turn: &mut Turn,
        timeline: &Timeline,
        answer: &mut Answer,
        (told, source, mime, config): Ready,
    ) -> Option<Option<Result<ItemRef, String>>> {
        // (The first is not sent before it is in the queue: until then it may be taken out, and
        // they go with the next. If it cannot be sent, none is.)
        let (caption, mentions) = self.sent.caption.clone().map(caption_content).unzip();
        let reply_to = self.sent.reply_to.as_deref();
        let thread = self.sent.thread.as_deref();
        let cannot = |why: String| {
            let told = upload::told_name(&told);
            short(&format!("Could not send {told}: {why}"))
        };
        let relation = relation(timeline, thread, mentions.flatten(), reply_to);
        let (extra_content, mentions) = match turn.load("the message you answer", relation).await? {
            Ok(said) => said,
            Err(err) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "a file's place could not be made out");
                return Some(Some(Err(cannot(explain_any(&err)))));
            }
        };
        let AttachmentSource::Data { bytes, filename } = source else {
            return Some(Some(Err(cannot("it was not read".to_owned()))));
        };
        let config = matrix_sdk::attachment::AttachmentConfig {
            info: config.info,
            thumbnail: config.thumbnail,
            caption: caption.flatten(),
            mentions,
            extra_content,
            ..Default::default()
        };
        let queue = timeline.room().send_queue();
        let on_way = &self.on_way;
        let queued = async {
            // The last moment in which the user can take it out. From here on it is written.
            if !on_way.begin(n) {
                return None;
            }
            Some(queue.send_attachment(filename, mime, bytes, config).await)
        };
        let Some(queued) = turn.write(timeline.room(), answer, queued).await? else {
            return Some(None);
        };
        Some(Some(match queued {
            Ok(message) => {
                self.sent.caption = None;
                self.sent.reply_to = None;
                Ok(ItemRef::Transaction(message.transaction_id().to_string()))
            }
            Err(err) => {
                tracing::warn!(why = %logsafe::kind(&err), "could not queue a file for sending");
                Err(cannot(explain(&err)))
            }
        }))
    }

    /// Why `file`, the one at `n`, cannot go with its metadata removed, if it is a picture.
    /// Each is looked at before the first of several is sent, as all of them are to stay in the
    /// composer then, and not only those from that one on. So they do where the look takes too
    /// long, as making it ready would. Each is looked at again when its turn comes; what else may
    /// be wrong with one is found then.
    async fn refused_for_metadata(
        &self,
        n: usize,
        file: &OutgoingFile,
        limit: Option<u64>,
        limits: Limits,
    ) -> Option<String> {
        // The browser has no files on a disk, and reads none past the limit.
        #[cfg(target_family = "wasm")]
        let _ = (n, limit, limits);
        #[cfg(not(target_family = "wasm"))]
        let too_long = || Err(UserPathError::SlowDecode.of_file(&told_of(file, VOICE_TOLD)));
        let looked = match &file.source {
            #[cfg(not(target_family = "wasm"))]
            Source::Path(path) => {
                let file = path.clone();
                let looks = crate::user_fs::run_user_path_read_in_turn(
                    path.clone(),
                    crate::user_fs::ReadBounds::for_upload(limits.reading, limits.decoding),
                    || !self.on_way.is_out(n),
                    move |progress| {
                        upload::can_be_cleaned(
                            &file,
                            limit,
                            || progress.opened(),
                            |n| progress.bytes(n),
                            || progress.decoding(),
                        )
                    },
                );
                match looks.await {
                    Ok(looked) => looked.map_err(|why| why.told()),
                    Err(UserPathError::SlowDecode) => too_long(),
                    Err(_) => Ok(()),
                }
            }
            #[cfg(not(target_family = "wasm"))]
            Source::Bytes { .. } => {
                let source = file.source.clone();
                let looks = move || upload::bytes_can_be_cleaned(&source);
                match self.places.work(limits.decoding, looks).await {
                    Ok(Ok(looked)) => looked.map_err(|why| why.told()),
                    Ok(Err(_)) => Ok(()),
                    Err(_) => too_long(),
                }
            }
            // The browser has the page's thread only: the work is done in place.
            #[cfg(target_family = "wasm")]
            Source::Path(_) => Ok(()),
            #[cfg(target_family = "wasm")]
            Source::Bytes { .. } => {
                upload::bytes_can_be_cleaned(&file.source).map_err(|why| why.told())
            }
            // Never among them: sent in slices (`crate::matrix::big_upload`).
            Source::Picked(_) => Ok(()),
        };
        looked.err()
    }

    /// Reads the file at `n` and makes it ready, off the worker's loop; or why it cannot be sent.
    /// The user can take it out all the while: this is given up then ([`take_out`]), and what is
    /// begun runs to its end without anybody.
    async fn make_ready(
        &self,
        n: usize,
        file: OutgoingFile,
        limit: Option<u64>,
        limits: Limits,
    ) -> Result<Ready, String> {
        let metadata = self.sent.metadata;
        let prepare = Arc::clone(&self.prepare);
        #[cfg(not(target_family = "wasm"))]
        let ready = {
            let name = told_of(&file, VOICE_TOLD);
            match &file.source {
                Source::Path(path) => crate::user_fs::run_user_path_read_in_turn(
                    path.clone(),
                    crate::user_fs::ReadBounds::for_upload(limits.reading, limits.decoding),
                    || !self.on_way.is_out(n),
                    move |progress| prepare(file, metadata, limit, Some(progress)),
                )
                .await
                .map_err(|err| err.of_file(&name))?,
                Source::Bytes { .. } | Source::Picked(_) => {
                    let ready = move || prepare(file, metadata, limit, None);
                    // (Nobody waits any more for what comes of it later.)
                    self.places
                        .work(limits.decoding, ready)
                        .await
                        .map_err(|_| UserPathError::SlowDecode.of_file(&name))?
                        .map_err(|err| {
                            tracing::warn!(why = %logsafe::kind(&err), "preparing a file for sending failed");
                            format!("{name} could not be sent")
                        })?
                }
            }
        };
        // The browser has the page's thread only: the work is done in place.
        #[cfg(target_family = "wasm")]
        let ready = {
            let _ = (n, limits);
            prepare(file, metadata, limit, None)
        };
        ready.map_err(|why| match why {
            // The reason names the file; the path stays out of the log.
            NotReady::Reason(reason) => {
                tracing::warn!("a file could not be prepared for sending");
                short(&reason)
            }
            // Its words are ours, and what to do about it comes last in them:
            // bounded already, and not to be cut.
            NotReady::Metadata(_) => {
                tracing::warn!("a picture's metadata could not be removed; it was not sent");
                why.told()
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A panic in a `SendFiles` batch before the first file is in the send queue answers
    /// `FilesNotSent`, so the files go back to the composer; after it, the answer owed from
    /// there on (the files after the last one queued), so that what was sent is not sent
    /// twice. The session goes on, and is not said to have stopped.
    #[tokio::test]
    async fn a_panic_in_a_send_of_files_answers_for_those_that_did_not_go() {
        let after = |queued: usize| async move {
            let (tx, mut rx) = crate::matrix::matrix_event_channel();
            let mut answer = Answer::new(tx, not_sent(41, 0));
            crate::reply_guard::run_or_reply_on_panic(
                "a test",
                async move {
                    if queued > 0 {
                        answer.next(not_sent(41, queued));
                    }
                    panic!("synthetic panic after {queued} files");
                },
                || {},
            )
            .await;
            let told = rx.try_recv().unwrap();
            assert!(rx.try_recv().is_err());
            told
        };
        match after(0).await {
            MatrixEvent::FilesNotSent { send: 41, reason } => {
                assert_eq!(reason, "Could not send: unexpected error");
            }
            other => panic!("{other:?}"),
        }
        match after(1).await {
            MatrixEvent::FilesPartlySent {
                send: 41,
                from: 1,
                reason,
            } => assert_eq!(reason, "Could not send: unexpected error"),
            other => panic!("{other:?}"),
        }
    }
}
