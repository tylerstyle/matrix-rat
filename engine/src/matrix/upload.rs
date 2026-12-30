//! Sending files: read (from a path) or taken as they are (bytes the browser holds) and
//! prepared off the worker's loop, then handed to the SDK's send queue, which shows them
//! in the timeline at once, uploads (encrypting in encrypted rooms), reports progress
//! and keeps what failed for another try.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::attachment::{
    AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo, Thumbnail,
};
use matrix_sdk::ruma::UInt;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::message::TextMessageEventContent;
use matrix_sdk::{Client, QueueWedgeError, SendOutsideWasm};
use matrix_sdk_ui::timeline::{AttachmentConfig, AttachmentSource, Timeline};
use tokio::sync::watch;

use super::MatrixEvent;
use super::big_upload::SentNotes;
use super::lanes::{Answer, Limits, Rest, Step, Turn, Why};
use super::rooms::to_send::relation;
use crate::files::Source;
use crate::format::Outgoing;
use crate::images::BlurHash;
use crate::logsafe;
use crate::model::ItemRef;
use crate::picture_metadata::Metadata;
use crate::rt::{self, JoinSet};
use crate::text::{sanitize_line, truncate};
use crate::upload::{self, NotReady, Prepared};
#[cfg(not(target_family = "wasm"))]
use crate::user_fs::UserPathError;

#[cfg(not(target_family = "wasm"))]
mod places;
mod take_out;

/// How long sending waits to learn the server's size limit before going without.
const LIMIT_WAIT: Duration = Duration::from_secs(5);
const LIMIT_RETRY: Duration = Duration::from_secs(60);
/// How long quitting waits for files already handed to `Uploads::send` to reach the
/// SDK's send queue before giving up on them.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);
/// What the room sees as the name of a voice message: the same for every one, so
/// that nothing of where or when it was recorded goes along.
const VOICE_NAME: &str = "voice-message.ogg";
/// A voice message is Ogg/Opus, whatever the name of its file suggests.
const VOICE_MIME: &str = "audio/ogg";
/// What a voice message is called where the user reads about it: the file is one of
/// this app's own, and its name would mean nothing.
const VOICE_TOLD: &str = "The voice message";
const VOICE_TOLD_WITHIN: &str = "the voice message";
/// How many values stand in for a waveform that was not given.
const FLAT_WAVEFORM: usize = 16;
/// Why a file's upload failed when the SDK found no file to upload ([`file_gone`]), and
/// what works: trying again cannot help, and the message holds up what is sent after it
/// in the room until it is discarded (Discard in its menu, Del). The browser holds a
/// large file in memory only (`matrix::media_store`), and a reload loses it.
#[cfg(target_family = "wasm")]
const FILE_GONE: &str = "the file was lost when the page reloaded. Discard this message, then \
                         attach the file again. Until you discard it, what you send after it waits.";
/// Natively the SDK's store keeps it until it is uploaded: gone only if that was emptied.
#[cfg(not(target_family = "wasm"))]
const FILE_GONE: &str = "the file to send is gone. Discard this message, then attach the file \
                         again. Until you discard it, what you send after it waits.";

/// What makes a file a voice message (MSC3245): how long the recording is and how
/// loud it is along the way.
#[derive(Clone, PartialEq, Eq)]
pub struct VoiceMeta {
    pub duration: Duration,
    /// Loudness along the sound, each value from 0 to 1024. Louder values are cut to
    /// that, and of more than [`crate::audio::MAX_WAVEFORM`] the loudest of each
    /// stretch is sent.
    pub waveform: Vec<u16>,
}

/// Hand-written: only the shape, as for a received one (`AudioMeta`).
impl std::fmt::Debug for VoiceMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceMeta")
            .field("duration", &self.duration)
            .field("waveform", &self.waveform.len())
            .finish()
    }
}

impl VoiceMeta {
    /// The waveform as the SDK takes it: values from 0 to 1, bounded in number, and
    /// never empty. The SDK leaves the whole block about the sound out of the event
    /// when there is no waveform, and other clients then show no voice message.
    fn levels(&self) -> Vec<f32> {
        let values: Vec<u64> = self.waveform.iter().copied().map(u64::from).collect();
        let bounded = crate::audio::bounded_waveform(&values);
        if bounded.is_empty() {
            return vec![0.0; FLAT_WAVEFORM];
        }
        bounded
            .into_iter()
            .map(|value| f32::from(value) / f32::from(crate::audio::MAX_AMPLITUDE))
            .collect()
    }
}

/// A file to send, with what makes it a voice message if it is one. One thing, so
/// that the details of a recording can never end up with another file.
#[derive(Clone)]
pub struct OutgoingFile {
    /// A path (the terminal), or bytes in memory (the browser).
    pub source: Source,
    pub voice: Option<VoiceMeta>,
}

/// Hand-written: a path or a name can say a lot about the user; bytes as a length only.
impl std::fmt::Debug for OutgoingFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let voice = self.voice.is_some();
        match &self.source {
            Source::Path(_) if voice => f.write_str("OutgoingFile(voice)"),
            Source::Path(_) => f.write_str("OutgoingFile"),
            Source::Bytes { data, .. } if voice => {
                write!(f, "OutgoingFile({} bytes, voice)", data.len())
            }
            Source::Bytes { data, .. } => write!(f, "OutgoingFile({} bytes)", data.len()),
            Source::Picked(file) => write!(f, "OutgoingFile({} bytes)", file.size()),
        }
    }
}

impl From<Source> for OutgoingFile {
    fn from(source: Source) -> Self {
        Self {
            source,
            voice: None,
        }
    }
}

impl From<PathBuf> for OutgoingFile {
    fn from(path: PathBuf) -> Self {
        Source::Path(path).into()
    }
}

/// For tests that only ask which files were sent.
#[cfg(test)]
impl PartialEq<PathBuf> for OutgoingFile {
    fn eq(&self, path: &PathBuf) -> bool {
        self.source.path() == Some(path.as_path())
    }
}

/// A file made ready for the send queue: how it is named to the user, and what the SDK
/// takes.
type Ready = (String, AttachmentSource, mime::Mime, AttachmentConfig);

/// What makes a file ready ([`prepare`]); a test puts in one that waits. A file read
/// from this machine's disk gets how its read goes (`Progress`), by which a read from a
/// folder that hangs is bounded.
pub(super) type Prepare = Arc<
    dyn Fn(OutgoingFile, Metadata, Option<u64>, Option<Progress>) -> Result<Ready, NotReady>
        + Send
        + Sync,
>;

/// How a read from this machine's disk goes ([`crate::user_fs::ReadProgress`]).
#[cfg(not(target_family = "wasm"))]
pub(super) type Progress = crate::user_fs::ReadProgress;
/// The browser reads nothing from a disk.
#[cfg(target_family = "wasm")]
pub(super) type Progress = ();

/// Makes a file ready, its read bounded by `progress` if it comes from the disk.
pub(super) fn prepare(
    file: OutgoingFile,
    metadata: Metadata,
    limit: Option<u64>,
    progress: Option<Progress>,
) -> Result<Ready, NotReady> {
    #[cfg(not(target_family = "wasm"))]
    if let Some(progress) = progress {
        return ready_with_progress(file, metadata, limit, &progress);
    }
    #[cfg(target_family = "wasm")]
    let _ = progress;
    ready(file, metadata, limit)
}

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

/// What a `MatrixCmd::SendFiles` holds.
pub(super) struct Sent {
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
/// ([`super::lanes`]), which runs it ([`Self::run`]) and owes its answer ([`Self::answer`]).
pub(super) struct Batch {
    sent: Sent,
    client: Client,
    events: crate::matrix::MatrixEventTx,
    prepare: Prepare,
    /// Which of its files the user has taken out.
    on_way: take_out::Files,
    #[cfg(not(target_family = "wasm"))]
    places: places::Places,
    /// How many messages it is until its end.
    pub(super) rest: Rest,
    /// Its first file that the app was not told of yet. While that is 0, nothing was sent.
    next: usize,
    _under_way: UnderWay,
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

    /// What sends the files of `sent`, in the lane of their room.
    pub(super) fn batch(&mut self, sent: Sent) -> Batch {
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
            Why::Stopped => super::STOPPED.to_owned(),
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
    pub(super) fn answer(&self) -> Answer {
        Answer::new(self.events.clone(), not_sent(self.sent.send, 0))
    }

    /// Sends the files in order. The caption and the reply belong to the first: if that
    /// one cannot be sent, none is ([`MatrixEvent::FilesNotSent`]). A later file that
    /// cannot be read is told of ([`MatrixEvent::FileOfSend`], as each one that is in the
    /// send queue) and the rest still goes, and then [`MatrixEvent::FilesSent`] says that the
    /// files are not needed any more. A file on the disk waits until fewer than
    /// [`crate::user_fs::MAX_WORKER_USER_FS`] others are being read, and holds up its room
    /// meanwhile; there is no limit to that. One that stands still is given up
    /// ([`super::lanes::Limits`]). Stopped
    /// after the first is in the send queue, the files not reached yet are answered as
    /// not sent ([`MatrixEvent::FilesPartlySent`]). The note of a file that waited its
    /// turn (`noted`, [`SentNotes`]) goes as the file reaches the send queue or is
    /// refused, and those left go with the answer. With [`Metadata::Remove`] none is sent
    /// if any of them is a picture whose metadata cannot be removed. A file that the user takes
    /// out before it is written there ([`Uploads::take_out`]) is as if it had never been among
    /// them.
    pub(super) async fn run(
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
                return Some(Some(Err(cannot(format!("{err:#}")))));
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
                Err(cannot(err.to_string()))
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
            // Never among them: sent in slices (`super::big_upload`).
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

/// The name of `file` for the user. A recording's file has one of this app's making, and is
/// called `voice`.
fn told_of(file: &OutgoingFile, voice: &str) -> String {
    match file.voice {
        Some(_) => voice.to_owned(),
        None => upload::told_name_of(&file.source),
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

/// A caption as the SDK takes it with a file, and its mentions.
pub(super) fn caption_content(
    caption: Outgoing,
) -> (
    Option<TextMessageEventContent>,
    Option<matrix_sdk::ruma::events::Mentions>,
) {
    match caption {
        Outgoing::Text {
            plain,
            html: None,
            mentions,
        } => (Some(TextMessageEventContent::plain(plain)), mentions),
        Outgoing::Text {
            plain,
            html: Some(html),
            mentions,
        } => (Some(TextMessageEventContent::html(plain, html)), mentions),
        // The UI does not offer these as captions.
        Outgoing::Emote { .. } | Outgoing::Notice { .. } | Outgoing::Rejected(_) => (None, None),
    }
}

/// A file read (or taken from memory) and ready for the SDK, under the name the user
/// is told about it; or why it cannot be sent, as a sentence for the user. Reads the
/// file, decodes a picture: not for the worker's loop.
#[cfg(not(target_family = "wasm"))]
fn ready_with_progress(
    file: OutgoingFile,
    metadata: Metadata,
    limit: Option<u64>,
    progress: &crate::user_fs::ReadProgress,
) -> Result<Ready, NotReady> {
    let prepared = match file.voice {
        // The file of a recording has a name of this app's making.
        Some(_) => upload::prepare_source_as_with_progress(
            &file.source,
            VOICE_TOLD.to_owned(),
            metadata,
            limit,
            || progress.opened(),
            |n| progress.bytes(n),
            || progress.decoding(),
        )?,
        None => upload::prepare_source_with_progress(
            &file.source,
            metadata,
            limit,
            || progress.opened(),
            |n| progress.bytes(n),
            || progress.decoding(),
        )?,
    };
    let told = match file.voice {
        Some(_) => VOICE_TOLD_WITHIN.to_owned(),
        None => prepared.name.clone(),
    };
    let (source, mime, config) = attachment(prepared, file.voice)?;
    Ok((told, source, mime, config))
}

pub(super) fn ready(
    file: OutgoingFile,
    metadata: Metadata,
    limit: Option<u64>,
) -> Result<Ready, NotReady> {
    let prepared = match file.voice {
        // The file of a recording has a name of this app's making.
        Some(_) => upload::prepare_source_as(&file.source, VOICE_TOLD.to_owned(), metadata, limit)?,
        None => upload::prepare_source(&file.source, metadata, limit)?,
    };
    let told = match file.voice {
        Some(_) => VOICE_TOLD_WITHIN.to_owned(),
        None => prepared.name.clone(),
    };
    let (source, mime, config) = attachment(prepared, file.voice)?;
    Ok((told, source, mime, config))
}

/// [`ready`] for bytes whose type is known (`mime`), whatever their `name` says.
#[cfg(not(target_family = "wasm"))]
pub(super) fn ready_known(
    name: String,
    mime: &str,
    bytes: Vec<u8>,
    metadata: Metadata,
    limit: Option<u64>,
) -> Result<Ready, NotReady> {
    let prepared = upload::prepare_known(name, mime, bytes, metadata, limit)?;
    let told = prepared.name.clone();
    let (source, mime, config) = attachment(prepared, None)?;
    Ok((told, source, mime, config))
}

/// What the SDK needs to send a prepared file, or why it cannot be sent (its type
/// cannot be expressed, which is never the case for the types this app assigns; or it
/// is no voice message that can be believed). With `voice` it is a voice message,
/// whatever the file is called.
fn attachment(
    prepared: Prepared,
    voice: Option<VoiceMeta>,
) -> Result<(AttachmentSource, mime::Mime, AttachmentConfig), String> {
    let size = UInt::new(prepared.bytes.len() as u64);
    if let Some(voice) = voice {
        // It goes out as Ogg, so it has to be Ogg: other clients would show a voice
        // message that does not play.
        if !prepared.bytes.starts_with(b"OggS") {
            return Err(format!(
                "{VOICE_TOLD} is not an Ogg recording and was not sent"
            ));
        }
        // Nobody would believe the length, this app included.
        if crate::audio::bounded_duration(voice.duration).is_none() {
            return Err(format!("{VOICE_TOLD} is too long and was not sent"));
        }
        // The SDK writes the block about the sound only for an audio type, and only
        // with both a length and a waveform.
        let info = AttachmentInfo::Voice(BaseAudioInfo {
            duration: Some(voice.duration),
            size,
            waveform: Some(voice.levels()),
        });
        let config = AttachmentConfig {
            info: Some(info),
            ..Default::default()
        };
        let source = AttachmentSource::Data {
            bytes: prepared.bytes,
            filename: VOICE_NAME.to_owned(),
        };
        let mime = VOICE_MIME.parse().map_err(|_| cannot(VOICE_TOLD_WITHIN))?;
        return Ok((source, mime, config));
    }
    let mime: mime::Mime = prepared.mime.parse().map_err(|_| cannot(&prepared.name))?;
    // The kind of message follows the type, and so must the details given with it.
    let info = match mime.type_() {
        mime::IMAGE => AttachmentInfo::Image(BaseImageInfo {
            width: prepared.picture.as_ref().map(|p| p.width.into()),
            height: prepared.picture.as_ref().map(|p| p.height.into()),
            size,
            // In the event, which an encrypted room encrypts, and nowhere else: the
            // upload itself says a file's name and type only.
            blurhash: prepared
                .picture
                .as_ref()
                .and_then(|p| blurhash_text(&p.blurhash)),
            ..Default::default()
        }),
        mime::VIDEO => AttachmentInfo::Video(BaseVideoInfo {
            width: prepared.video.as_ref().map(|v| v.width.into()),
            height: prepared.video.as_ref().map(|v| v.height.into()),
            duration: prepared.video.as_ref().and_then(|v| v.duration),
            size,
            blurhash: prepared
                .video
                .as_ref()
                .and_then(|v| blurhash_text(&v.blurhash)),
        }),
        mime::AUDIO => AttachmentInfo::Audio(BaseAudioInfo {
            size,
            ..Default::default()
        }),
        _ => AttachmentInfo::File(BaseFileInfo { size }),
    };
    let small = match mime.type_() {
        mime::IMAGE => prepared.picture.and_then(|picture| picture.thumbnail),
        mime::VIDEO => prepared.video.and_then(|video| video.thumbnail),
        _ => None,
    };
    let thumbnail = small.and_then(|small| {
        Some(Thumbnail {
            size: UInt::new(small.bytes.len() as u64)?,
            data: small.bytes,
            content_type: small.mime.parse().ok()?,
            width: small.width.into(),
            height: small.height.into(),
        })
    });
    let config = AttachmentConfig {
        info: Some(info),
        thumbnail,
        ..Default::default()
    };
    let source = AttachmentSource::Data {
        bytes: prepared.bytes,
        filename: prepared.name,
    };
    Ok((source, mime, config))
}

/// A blurred preview as an event says it.
pub(super) fn blurhash_text(blurhash: &Option<BlurHash>) -> Option<String> {
    blurhash.as_ref().map(|hash| hash.as_str().to_owned())
}

fn cannot(name: &str) -> String {
    format!("Could not send {name}")
}

/// Whether a send failed because the SDK found no file to upload: lost for good, so
/// trying again cannot help (`Message::send_lost`).
pub fn file_gone(error: &matrix_sdk::Error) -> bool {
    matches!(error, matrix_sdk::Error::SendQueueWedgeError(wedge)
        if matches!(**wedge, QueueWedgeError::MissingMediaContent))
}

/// Why a message of ours could not be sent, in a few words for the user.
pub fn failure_reason(error: &matrix_sdk::Error) -> String {
    if file_gone(error) {
        return FILE_GONE.to_owned();
    }
    let matrix_sdk::Error::Http(http) = error else {
        return short(&error.to_string());
    };
    if matches!(http.client_api_error_kind(), Some(ErrorKind::TooLarge)) {
        return "too large for the server".to_owned();
    }
    match http.as_client_api_error() {
        Some(api) if api.status_code.as_u16() == 413 => "too large for the server".to_owned(),
        Some(api) if api.status_code.as_u16() == 403 => "not allowed in this room".to_owned(),
        Some(api) if api.status_code.as_u16() == 429 => "the server asks to slow down".to_owned(),
        Some(api) => short(&format!("the server said: {api}")),
        None => "the server could not be reached".to_owned(),
    }
}

/// One line of bounded length without control characters: the text may come from the
/// server.
fn short(text: &str) -> String {
    truncate(sanitize_line(text).trim(), 120)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::{MatrixCmd, spawn};
    use super::*;
    use crate::model::{ImageSource, SendState};
    use crate::paths::Paths;

    /// The note of a file that waited its turn, whose forget was cut short as it reached
    /// the send queue (the session ended while the browser's store read before writing;
    /// here, as the fence holds it back), is written whole when the send is stopped: the
    /// file is not told as not sent at the next start. Before, the forget the stop said
    /// again found nothing left to change, and wrote nothing.
    #[tokio::test]
    async fn a_waiting_files_note_whose_write_a_stop_cut_short_is_written_whole() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use super::super::big_upload::{BigUploads, WaitingFile, take_interrupted};

        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let mut big = BigUploads::new(client.clone(), events.clone());
        let fence = Arc::new(AtomicBool::new(false));
        big.set_write_fence(Arc::clone(&fence));
        let waiting = WaitingFile {
            upload: 101,
            name: "one.txt".into(),
            size: 3,
        };
        big.note_waiting("!room:localhost", vec![waiting]).await;
        let noted = big.sent_notes(vec![101]);
        // Its file is in the send queue; the forget is gone from memory, not the store.
        fence.store(true, Ordering::SeqCst);
        big.forget_waiting(&[101]).await;
        fence.store(false, Ordering::SeqCst);
        let mut uploads = Uploads::new(client.clone(), events);
        uploads.noted.push(noted);
        uploads.stop().await;
        let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect();
        assert_eq!(told, Vec::<String>::new());
    }

    /// `len` bytes that begin as an Ogg file does. Not a real sound: nothing plays it.
    fn ogg(len: usize) -> Vec<u8> {
        b"OggS"
            .iter()
            .copied()
            .chain(std::iter::repeat(7))
            .take(len)
            .collect()
    }

    #[test]
    fn a_file_gone_before_its_upload_says_so() {
        let gone =
            matrix_sdk::Error::SendQueueWedgeError(Box::new(QueueWedgeError::MissingMediaContent));
        assert_eq!(failure_reason(&gone), FILE_GONE);
        assert!(file_gone(&gone));
        // What works is said, and what waits for it: discard it, then attach again.
        let works = "Discard this message, then attach the file again. \
                     Until you discard it, what you send after it waits.";
        assert!(FILE_GONE.ends_with(works), "{FILE_GONE}");
        let other =
            matrix_sdk::Error::SendQueueWedgeError(Box::new(QueueWedgeError::InvalidMimeType {
                mime_type: "x".to_owned(),
            }));
        assert_ne!(failure_reason(&other), FILE_GONE);
        assert!(!file_gone(&other));
    }

    #[test]
    fn the_kind_of_message_follows_the_type() {
        let prepared = |name: &str, mime: &str, picture| Prepared {
            name: name.to_owned(),
            bytes: vec![1, 2, 3],
            mime: mime.to_owned(),
            picture,
            video: None,
        };
        let (source, mime, config) = attachment(
            prepared(
                "cat.png",
                "image/png",
                Some(upload::Picture {
                    width: 1600,
                    height: 900,
                    thumbnail: Some(upload::Thumbnail {
                        bytes: vec![9; 10],
                        mime: "image/jpeg",
                        width: 800,
                        height: 450,
                    }),
                    blurhash: BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
                }),
            ),
            None,
        )
        .unwrap();
        assert_eq!(mime, mime::IMAGE_PNG);
        assert!(matches!(
            source,
            AttachmentSource::Data { ref filename, ref bytes } if filename == "cat.png" && bytes.len() == 3
        ));
        let Some(AttachmentInfo::Image(info)) = config.info else {
            panic!("not a picture");
        };
        assert_eq!(
            (info.width, info.height, info.size),
            (UInt::new(1600), UInt::new(900), UInt::new(3))
        );
        assert_eq!(
            info.blurhash.as_deref(),
            Some("LEHV6nWB2yk8pyo0adR*.7kCMdnj")
        );
        let thumbnail = config.thumbnail.unwrap();
        assert_eq!(thumbnail.content_type, mime::IMAGE_JPEG);
        assert_eq!(u64::from(thumbnail.size), 10);

        // A picture this app cannot read still goes out as one, without a size in pixels.
        let (_, _, config) =
            attachment(prepared("drawing.svg", "image/svg+xml", None), None).unwrap();
        assert!(matches!(
            config.info,
            Some(AttachmentInfo::Image(BaseImageInfo {
                width: None,
                size: Some(_),
                ..
            }))
        ));
        for (mime, check) in [
            (
                "video/mp4",
                (|info| matches!(info, AttachmentInfo::Video(_))) as fn(&AttachmentInfo) -> bool,
            ),
            // A sound that was only attached is no voice message, and says nothing
            // about its length.
            ("audio/ogg", |info| {
                matches!(
                    info,
                    AttachmentInfo::Audio(BaseAudioInfo {
                        duration: None,
                        waveform: None,
                        size: Some(_),
                    })
                )
            }),
            ("application/pdf", |info| {
                matches!(info, AttachmentInfo::File(BaseFileInfo { size: Some(_) }))
            }),
            ("text/plain", |info| matches!(info, AttachmentInfo::File(_))),
        ] {
            let (_, _, config) = attachment(prepared("x", mime, None), None).unwrap();
            assert!(check(config.info.as_ref().unwrap()), "{mime}");
        }
    }

    /// The blurred preview is content, as the picture is. In an encrypted room it goes out
    /// inside the encrypted event: no request says it where the server could read it, not
    /// the uploads and not the event. In a room without encryption the event says it, and
    /// the uploads still do not.
    #[tokio::test]
    async fn a_blurred_preview_is_sent_in_the_event_and_nowhere_else() {
        use matrix_sdk::ruma::RoomId;
        use matrix_sdk::ruma::events::room::message::MessageType;
        use matrix_sdk_ui::timeline::RoomExt as _;
        use serde_json::{Value, json};

        use crate::matrix::spaces::fake;

        const ROOM: &str = "!pictures:localhost";
        // Letters and digits alone, which are written the same in JSON and an address.
        const HASH: &str = "LABCDEFGHIJKLMNOPQRSTUVWXYZ0";

        for encrypted in [false, true] {
            let encryption = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
            let state = encrypted
                .then(|| fake::state("m.room.encryption", "", encryption.clone()))
                .into_iter()
                .collect();
            let server = fake::Server::answering(
                json!({ "join": { ROOM: fake::joined(false, state) } }),
                Box::new(move |request| {
                    let path = request.path.as_str();
                    let answer = if request.method == "POST" && path.contains("/media/") {
                        json!({ "content_uri": "mxc://localhost/uploaded" })
                    } else if path.ends_with("/media/config") {
                        json!({ "m.upload.size": 1_000_000 })
                    } else if request.method == "PUT" && path.contains("/send/") {
                        json!({ "event_id": "$sent" })
                    } else if path.ends_with("/members") {
                        json!({ "chunk": [] })
                    } else if path.contains("/state/m.room.encryption") {
                        if !encrypted {
                            let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                            return Some(fake::Reply::Status(404, none.to_string()));
                        }
                        encryption.clone()
                    } else {
                        return None;
                    };
                    Some(fake::Reply::Json(answer.to_string()))
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
            let timeline = crate::matrix::direct::Door::default()
                .open_timeline(|| room.timeline_builder())
                .await
                .unwrap();
            let photo = Prepared {
                name: "photo.png".to_owned(),
                bytes: vec![1, 2, 3],
                mime: "image/png".to_owned(),
                picture: Some(upload::Picture {
                    width: 1600,
                    height: 1200,
                    thumbnail: Some(upload::Thumbnail {
                        bytes: vec![9; 10],
                        mime: "image/jpeg",
                        width: 800,
                        height: 600,
                    }),
                    blurhash: Some(BlurHash::parse(HASH).unwrap()),
                }),
                video: None,
            };
            let (source, mime, config) = attachment(photo, None).unwrap();
            timeline
                .send_attachment(source, mime, config)
                .use_send_queue()
                .await
                .unwrap();
            let is_event = |request: &fake::Request| {
                request.method == "PUT" && request.path.contains("/send/")
            };
            let sent = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(sent) = server.requests().into_iter().find(is_event) {
                        return sent;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the picture's event goes out within 30 s");

            // The picture and its small version went up before.
            let requests = server.requests();
            let uploads = requests
                .iter()
                .filter(|request| request.method == "POST" && request.path.contains("/media/"))
                .count();
            assert_eq!(uploads, 2);
            let says_it = |request: &fake::Request| {
                [&request.path, &request.query, &request.body]
                    .iter()
                    .any(|part| part.contains(HASH))
            };
            let saying: Vec<&str> = requests
                .iter()
                .filter(|request| says_it(request))
                .map(|request| request.path.as_str())
                .collect();
            let content: Value = serde_json::from_str(&sent.body).unwrap();
            if encrypted {
                assert!(sent.path.contains("/m.room.encrypted/"), "{}", sent.path);
                assert!(content["ciphertext"].is_string());
                assert_eq!(saying, Vec::<&str>::new());
            } else {
                assert!(sent.path.contains("/m.room.message/"), "{}", sent.path);
                assert_eq!(content["info"]["xyz.amorgan.blurhash"], HASH);
                assert_eq!(saying, [sent.path.as_str()]);
            }
            // It is in the event either way, as we see it ourselves.
            let ours = timeline.items().await;
            let ours = ours
                .iter()
                .rev()
                .find_map(|item| item.as_event()?.content().as_message())
                .expect("our message");
            let MessageType::Image(ours) = ours.msgtype() else {
                panic!("not a picture");
            };
            let info = ours.info.as_ref().unwrap();
            assert_eq!(info.blurhash.as_deref(), Some(HASH));
        }
    }

    #[test]
    fn video_source_populates_base_video_info_and_thumbnail_and_fails_open() {
        use crate::files::{BrowserThumbnail, VideoMeta};

        let poster_bytes: Arc<[u8]> = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46].into();
        let with_poster: OutgoingFile = Source::Bytes {
            name: "videos/../clip.webm".to_owned(),
            mime: "video/webm".to_owned(),
            data: b"\x1a\x45\xdf\xa3fake-webm".as_slice().into(),
            video: Some(VideoMeta {
                width: 1280,
                height: 720,
                duration: Some(Duration::from_millis(3_500)),
                thumbnail: Some(BrowserThumbnail {
                    width: 800,
                    height: 450,
                    mime: "image/jpeg",
                    bytes: poster_bytes.clone(),
                    blurhash: None,
                }),
            }),
            small: None,
        }
        .into();
        let (told, source, mime, config) = ready(with_poster, Metadata::Keep, None).unwrap();
        assert_eq!(told, "clip.webm");
        assert_eq!(mime, "video/webm");
        assert!(matches!(
            source,
            AttachmentSource::Data { ref filename, ref bytes }
                if filename == "clip.webm" && bytes.len() == 13
        ));
        let Some(AttachmentInfo::Video(info)) = config.info else {
            panic!("expected AttachmentInfo::Video");
        };
        assert_eq!(info.width, UInt::new(1280));
        assert_eq!(info.height, UInt::new(720));
        assert_eq!(info.duration, Some(Duration::from_millis(3_500)));
        assert_eq!(info.size, UInt::new(13));
        let thumb = config.thumbnail.expect("video poster thumbnail");
        assert_eq!(thumb.content_type, mime::IMAGE_JPEG);
        assert_eq!(u64::from(thumb.width), 800);
        assert_eq!(u64::from(thumb.height), 450);
        assert_eq!(u64::from(thumb.size), poster_bytes.len() as u64);
        assert_eq!(thumb.data, &*poster_bytes);

        // Fail-open: without extracted VideoMeta (e.g. unsupported codec / timeout),
        // the video still uploads cleanly with size only and no thumbnail.
        let fail_open: OutgoingFile = Source::Bytes {
            name: "corrupt.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            data: b"not-a-valid-mp4".as_slice().into(),
            video: None,
            small: None,
        }
        .into();
        let (told, _, mime, config) = ready(fail_open, Metadata::Keep, None).unwrap();
        assert_eq!(told, "corrupt.mp4");
        assert_eq!(mime, "video/mp4");
        let Some(AttachmentInfo::Video(info)) = config.info else {
            panic!("expected AttachmentInfo::Video");
        };
        assert_eq!(info.width, None);
        assert_eq!(info.height, None);
        assert_eq!(info.duration, None);
        assert_eq!(info.size, UInt::new(15));
        assert!(config.thumbnail.is_none());
    }

    #[test]
    fn a_file_with_voice_details_goes_out_as_a_voice_message() {
        // As the recorder leaves it: a name of its own, and a type guessed from that.
        let recorded = |mime: &str| Prepared {
            name: "voice-0123456789abcdef.bin".to_owned(),
            bytes: ogg(40),
            mime: mime.to_owned(),
            picture: None,
            video: None,
        };
        let voice = VoiceMeta {
            duration: Duration::from_millis(12_340),
            waveform: vec![0, 256, 512, 1024],
        };
        for guessed in ["audio/ogg", "application/octet-stream", "video/ogg", "?"] {
            let (source, mime, config) =
                attachment(recorded(guessed), Some(voice.clone())).unwrap();
            // An audio type, or the SDK sends a file or a video without the details.
            assert_eq!(mime.essence_str(), "audio/ogg", "{guessed}");
            assert!(matches!(
                source,
                AttachmentSource::Data { ref filename, ref bytes }
                    if filename == "voice-message.ogg" && bytes.len() == 40
            ));
            let Some(AttachmentInfo::Voice(info)) = config.info else {
                panic!("not a voice message: {guessed}");
            };
            assert_eq!(info.duration, Some(Duration::from_millis(12_340)));
            assert_eq!(info.size, UInt::new(40));
            assert_eq!(info.waveform, Some(vec![0.0, 0.25, 0.5, 1.0]));
            assert!(config.thumbnail.is_none());
        }
    }

    #[test]
    fn the_waveform_of_a_voice_message_is_bounded_and_never_missing() {
        let levels = |waveform: Vec<u16>| {
            let voice = VoiceMeta {
                duration: Duration::from_secs(3),
                waveform,
            };
            let prepared = Prepared {
                name: "x.ogg".to_owned(),
                bytes: ogg(4),
                mime: "audio/ogg".to_owned(),
                picture: None,
                video: None,
            };
            let (_, _, config) = attachment(prepared, Some(voice)).unwrap();
            let Some(AttachmentInfo::Voice(info)) = config.info else {
                panic!("not a voice message");
            };
            assert_eq!(info.duration, Some(Duration::from_secs(3)));
            info.waveform
                .expect("without one the SDK leaves the details out")
        };
        // Too loud is cut to the loudest.
        assert_eq!(levels(vec![1024, 1025, u16::MAX]), [1.0, 1.0, 1.0]);
        // Too many: the loudest of each stretch, so every kept value is the loud one.
        let long: Vec<u16> = (0..10_000)
            .map(|n| if n % 10 == 0 { 768 } else { 3 })
            .collect();
        let kept = levels(long);
        assert_eq!(kept.len(), crate::audio::MAX_WAVEFORM);
        assert!(kept.iter().all(|level| *level == 0.75));
        // None at all: a short flat one stands in.
        let flat = levels(Vec::new());
        assert_eq!(flat.len(), 16);
        assert!(flat.iter().all(|level| *level == 0.0));
        // What the SDK makes of the values is what was given (it multiplies by 1024).
        let odd = vec![1, 333, 1023];
        let back: Vec<u16> = levels(odd.clone())
            .into_iter()
            .map(|level| (level.clamp(0.0, 1.0) * 1024.0) as u16)
            .collect();
        assert_eq!(back, odd);
    }

    #[test]
    fn what_is_no_believable_voice_message_is_refused_in_plain_words() {
        let recorded = |bytes: Vec<u8>| Prepared {
            name: "voice-0123456789abcdef.ogg".to_owned(),
            bytes,
            mime: "audio/ogg".to_owned(),
            picture: None,
            video: None,
        };
        let voice = |duration| {
            Some(VoiceMeta {
                duration,
                waveform: vec![1, 2, 3],
            })
        };
        let refused = |prepared, voice| match attachment(prepared, voice) {
            Ok(_) => panic!("it would have been sent"),
            Err(reason) => reason,
        };
        // Not Ogg: empty, something else, or only nearly.
        for bytes in [
            Vec::new(),
            b"RIFF....WAVE".to_vec(),
            b"Ogg".to_vec(),
            b" OggS".to_vec(),
        ] {
            let reason = refused(recorded(bytes), voice(Duration::from_secs(3)));
            assert_eq!(
                reason,
                "The voice message is not an Ogg recording and was not sent"
            );
        }
        // The same bytes go out as a plain sound: the rule is about voice messages.
        assert!(attachment(recorded(b"RIFF....WAVE".to_vec()), None).is_ok());
        // A length nobody would believe; the longest believable one is taken.
        let reason = refused(
            recorded(ogg(40)),
            voice(crate::audio::MAX_DURATION + Duration::from_millis(1)),
        );
        assert_eq!(reason, "The voice message is too long and was not sent");
        assert!(attachment(recorded(ogg(40)), voice(crate::audio::MAX_DURATION)).is_ok());
    }

    #[test]
    fn each_file_of_a_send_is_what_it_was_given_as() {
        let root =
            std::env::temp_dir().join(format!("matrix-rat-voice-order-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let plain = root.join("song.ogg");
        let recording = root.join("voice-0123456789abcdef.ogg");
        std::fs::write(&plain, ogg(30)).unwrap();
        std::fs::write(&recording, ogg(50)).unwrap();
        let voice = VoiceMeta {
            duration: Duration::from_secs(4),
            waveform: vec![512; 8],
        };
        // The voice message second, after a plain file of the same type.
        let files = vec![
            OutgoingFile::from(plain.clone()),
            OutgoingFile {
                source: Source::Path(recording.clone()),
                voice: Some(voice.clone()),
            },
        ];
        let ready: Vec<_> = files
            .into_iter()
            .map(|file| ready(file, Metadata::Keep, None).unwrap())
            .collect();
        let [
            (first_told, first_source, _, first),
            (told, source, mime, second),
        ] = <[_; 2]>::try_from(ready).ok().unwrap();
        assert_eq!(first_told, "song.ogg");
        assert!(matches!(
            first_source,
            AttachmentSource::Data { ref filename, ref bytes }
                if filename == "song.ogg" && bytes.len() == 30
        ));
        assert!(matches!(
            first.info,
            Some(AttachmentInfo::Audio(BaseAudioInfo {
                duration: None,
                waveform: None,
                ..
            }))
        ));
        assert_eq!(told, "the voice message");
        assert_eq!(mime.essence_str(), "audio/ogg");
        assert!(matches!(
            source,
            AttachmentSource::Data { ref filename, ref bytes }
                if filename == "voice-message.ogg" && bytes.len() == 50
        ));
        let Some(AttachmentInfo::Voice(info)) = second.info else {
            panic!("the second file is not a voice message");
        };
        assert_eq!(info.duration, Some(Duration::from_secs(4)));
        assert_eq!(info.waveform, Some(vec![0.5; 8]));

        // A recording that cannot be read or sent is not called by its file's name.
        let failed = |path: &std::path::Path, limit| {
            let file = OutgoingFile {
                source: Source::Path(path.to_owned()),
                voice: Some(voice.clone()),
            };
            match super::ready(file, Metadata::Keep, limit) {
                Ok(_) => panic!("it would have been sent"),
                Err(reason) => reason.told(),
            }
        };
        std::fs::remove_file(&recording).unwrap();
        assert_eq!(failed(&recording, None), "The voice message does not exist");
        let large = failed(&plain, Some(10));
        assert!(
            large.starts_with("The voice message is too large"),
            "{large}"
        );
        assert!(!large.contains("song"), "{large}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Bytes in memory (the browser's) go out as a file read from disk does: under the
    /// name they are shown with, their type, a picture with its size and small version;
    /// with voice details as a voice message under the fixed name.
    #[test]
    fn files_from_bytes_go_out_as_files_from_disk_do() {
        let bytes = |name: &str, mime: &str, data: Vec<u8>| -> OutgoingFile {
            Source::Bytes {
                name: name.to_owned(),
                mime: mime.to_owned(),
                data: data.into(),
                video: None,
                small: None,
            }
            .into()
        };
        let png = crate::upload::tests::png(1200, 700);
        let (told, source, mime, config) = ready(
            bytes("photos/../cat.png", "image/png", png.clone()),
            Metadata::Keep,
            None,
        )
        .unwrap();
        assert_eq!(told, "cat.png");
        assert_eq!(mime, mime::IMAGE_PNG);
        assert!(matches!(
            source,
            AttachmentSource::Data { ref filename, ref bytes } if filename == "cat.png" && *bytes == png
        ));
        let Some(AttachmentInfo::Image(info)) = config.info else {
            panic!("not a picture");
        };
        assert_eq!((info.width, info.height), (UInt::new(1200), UInt::new(700)));
        assert!(config.thumbnail.is_some());

        let (told, _, mime, config) = ready(
            bytes("notes.txt", "", b"some notes".to_vec()),
            Metadata::Keep,
            None,
        )
        .unwrap();
        assert_eq!(
            (told.as_str(), mime.essence_str()),
            ("notes.txt", "text/plain")
        );
        assert!(matches!(config.info, Some(AttachmentInfo::File(_))));
        // The server's limit.
        let refused = ready(
            bytes("notes.txt", "", b"some notes".to_vec()),
            Metadata::Keep,
            Some(4),
        );
        assert!(refused.is_err_and(|why| why.told().starts_with("notes.txt is too large")));

        // With voice details: a voice message, never called by the name it came with.
        let mut voice = bytes("my-secret-recording.ogg", "audio/ogg", ogg(40));
        voice.voice = Some(VoiceMeta {
            duration: Duration::from_secs(2),
            waveform: vec![512; 4],
        });
        assert_eq!(format!("{voice:?}"), "OutgoingFile(40 bytes, voice)");
        let (told, source, _, config) = ready(voice, Metadata::Keep, None).unwrap();
        assert_eq!(told, "the voice message");
        assert!(matches!(
            source,
            AttachmentSource::Data { ref filename, .. } if filename == "voice-message.ogg"
        ));
        assert!(matches!(config.info, Some(AttachmentInfo::Voice(_))));
        // A length only, never the name or the content.
        let plain = bytes("secret-plan.pdf", "application/pdf", b"%PDF".to_vec());
        assert_eq!(format!("{plain:?}"), "OutgoingFile(4 bytes)");
    }

    #[test]
    fn voice_details_print_only_their_shape() {
        let voice = VoiceMeta {
            duration: Duration::from_secs(12),
            waveform: vec![4, 4, 4],
        };
        assert_eq!(
            format!("{voice:?}"),
            "VoiceMeta { duration: 12s, waveform: 3 }"
        );
    }

    #[test]
    fn captions_keep_their_formatting() {
        let caption = caption_content(crate::format::parse("look at **this**"))
            .0
            .unwrap();
        assert_eq!(caption.body, "look at **this**");
        assert_eq!(
            caption.formatted.unwrap().body,
            "look at <strong>this</strong>"
        );
        let plain = caption_content(crate::format::parse("just words"))
            .0
            .unwrap();
        assert!(plain.formatted.is_none());
        assert!(
            caption_content(crate::format::parse("/me waves"))
                .0
                .is_none()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shutting_down_waits_for_files_on_their_way_but_not_for_long() {
        use crate::matrix::rooms::tests::fake_client_with_cache;
        use crate::matrix::spaces::fake;

        let server = fake::Server::start(serde_json::json!({})).await;
        let client = fake_client_with_cache(&server.url).await;
        let (events, _told) = crate::matrix::matrix_event_channel();
        let mut uploads = Uploads::new(client, events);
        let quick = UnderWay::new(&uploads.under_way);
        let goes = Duration::from_millis(50);
        tokio::spawn(async move {
            tokio::time::sleep(goes).await;
            drop(quick);
        });
        let started = std::time::Instant::now();
        uploads.finish(Duration::from_secs(10)).await;
        assert!((goes..Duration::from_secs(5)).contains(&started.elapsed()));

        // One that is stuck is waited for no longer than this.
        let _stuck = UnderWay::new(&uploads.under_way);
        let started = std::time::Instant::now();
        uploads.finish(Duration::from_millis(40)).await;
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// Sends a text file and a picture through the worker and waits until the server
    /// has them: as a file and a picture message with the right name, size, caption
    /// and pixel size, and with content that can be fetched back. How a file looks
    /// while it is on its way (being sent, and how much has gone) is not asked here:
    /// a small file can be up and its message sent between two looks at the room, and
    /// the interface is only shown the room as it is at each look. A stand-in server
    /// that never finishes the upload asks it
    /// (`rooms::tests::a_file_on_its_way_shows_as_being_sent_with_how_much_has_gone`).
    /// Setup as for the other end-to-end tests:
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn files_are_sent_and_arrive() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root = std::env::temp_dir().join(format!("matrix-rat-upload-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();

        let text_name = format!("notes-{}.txt", std::process::id());
        let text_content = format!("some notes\nfrom test run {}\n", std::process::id());
        let picture_name = format!("palette-{}.png", std::process::id());
        let mut png = Vec::new();
        crate::images::demo_picture(1200, 700)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let text_path = root.join(&text_name);
        let picture_path = root.join(&picture_name);
        std::fs::write(&text_path, &text_content).unwrap();
        std::fs::write(&picture_path, &png).unwrap();
        let caption = format!("the caption {}", std::process::id());

        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });

        let wait = async {
            let mut room_id = None;
            let mut limit = None;
            let mut refused = None;
            let mut fetched = false;
            let mut whole = None;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::FileOfSend {
                        result: Err(err), ..
                    }
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::UploadLimit(bytes) => limit = Some(bytes),
                    MatrixEvent::FilesNotSent { reason, .. } => refused = Some(reason),
                    MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                        let joined = rooms.iter().find(|r| !r.is_pending());
                        if let Some(room) = joined {
                            room_id = Some(room.id.clone());
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room.id.clone(),
                                generation: 1,
                            });
                            // First a batch whose first file is gone: the caption was
                            // meant for that one, so the second file must not go either.
                            handle.send(MatrixCmd::SendFiles {
                                metadata: Metadata::Keep,
                                send: 0,
                                room_id: room.id.clone(),
                                files: vec![root.join("gone.txt").into(), text_path.clone().into()],
                                caption: Some(crate::format::parse("for the file that is gone")),
                                reply_to: None,
                                noted: Vec::new(),
                            });
                            let command = MatrixCmd::SendFiles {
                                metadata: Metadata::Keep,
                                send: 0,
                                room_id: room.id.clone(),
                                files: vec![text_path.clone().into(), picture_path.clone().into()],
                                caption: Some(crate::format::parse(&format!("**{caption}**"))),
                                reply_to: None,
                                noted: Vec::new(),
                            };
                            // Neither the paths nor the caption may reach a log.
                            let debug = format!("{command:?}");
                            assert!(!debug.contains("notes-") && !debug.contains(&caption));
                            handle.send(command);
                        }
                    }
                    MatrixEvent::Timeline {
                        generation: 1,
                        messages,
                        ..
                    } => {
                        let file = messages
                            .iter()
                            .find(|m| m.file.as_ref().is_some_and(|f| f.name == text_name));
                        let picture = messages
                            .iter()
                            .find(|m| m.image.as_ref().is_some_and(|i| i.name == picture_name));
                        let (Some(file), Some(picture)) = (file, picture) else {
                            continue;
                        };
                        let sent = |m: &crate::model::Message| {
                            m.state == SendState::Sent
                                && m.own
                                && matches!(m.item, Some(ItemRef::Event(_)))
                        };
                        if !sent(file) || !sent(picture) || fetched {
                            continue;
                        }
                        // Once only: the batch that could not start sent nothing. For a
                        // moment the SDK can show the local copy beside the one the server
                        // sent back (two of its tasks bring them); it drops the local one
                        // once the send is confirmed. So the copies are counted when none
                        // is still a local one: a second send would still be two.
                        let copies: Vec<_> = messages
                            .iter()
                            .filter(|m| m.file.as_ref().is_some_and(|f| f.name == text_name))
                            .collect();
                        if copies.iter().any(|m| !sent(m)) {
                            continue;
                        }
                        assert_eq!(copies.len(), 1);
                        // The file: name, size, and the caption went with it (the first).
                        let attached = file.file.as_ref().unwrap();
                        assert_eq!(attached.size, Some(text_content.len() as u64));
                        assert!(attached.key.starts_with("mxc://"));
                        assert!(file.body.contains(&text_name), "{}", file.body);
                        assert!(file.body.contains(&caption), "{}", file.body);
                        // The picture: size in bytes and pixels, a small version, no caption.
                        let image = picture.image.as_ref().unwrap();
                        assert_eq!(image.size, Some(png.len() as u64));
                        assert_eq!(image.dimensions, Some((1200, 700)));
                        assert_eq!(image.caption, None);
                        let ImageSource::Matrix(media) = &image.source else {
                            panic!("not a Matrix source");
                        };
                        assert!(media.thumbnail.is_some(), "no small version was sent");
                        assert!(image.blurhash.is_some(), "no blurred preview was sent");
                        // In the order they were attached.
                        let position = |wanted: &crate::model::Message| {
                            messages.iter().position(|m| m.id == wanted.id).unwrap()
                        };
                        assert!(position(file) < position(picture));
                        fetched = true;
                        handle.send(MatrixCmd::FetchImage {
                            key: image.key.clone(),
                            media: media.clone(),
                            size: image.size,
                            full: true,
                            max_pixels: None,
                        });
                    }
                    MatrixEvent::Image {
                        full: true, result, ..
                    } => {
                        let decoded = result.expect("the sent picture could not be loaded");
                        whole = Some(decoded.original);
                    }
                    _ => {}
                }
                if whole.is_some() && limit.is_some() {
                    return (whole, limit, refused);
                }
            }
        };
        let (whole, limit, refused) = tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the sent files");
        assert_eq!(refused.as_deref(), Some("gone.txt does not exist"));
        assert_eq!(whole, Some((1200, 700)));
        assert!(limit.is_some_and(|bytes| bytes > 0));
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// Files the browser holds in memory (`Source::Bytes`, web phase 2 step 8) go out
    /// as files read from disk do: a text file and a picture, under the names they
    /// are shown with (the folder a browser may put before them is dropped), with
    /// their size, the picture's pixel size and a small version, and content that can
    /// be fetched back. Setup as for [`files_are_sent_and_arrive`].
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn files_from_bytes_are_sent_and_arrive() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root =
            std::env::temp_dir().join(format!("matrix-rat-upload-bytes-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();

        // Nothing of these is on disk: they are bytes, as the browser hands them over.
        let text_name = format!("memo-{}.txt", std::process::id());
        let text_content = format!(
            "a memo held in memory\nby test run {}\n",
            std::process::id()
        );
        let picture_name = format!("sketch-{}.png", std::process::id());
        let png = crate::upload::tests::png(1200, 700);
        let bytes = |name: String, mime: &str, data: &[u8]| -> OutgoingFile {
            Source::Bytes {
                name,
                mime: mime.to_owned(),
                data: data.into(),
                video: None,
                small: None,
            }
            .into()
        };
        let files = vec![
            bytes(
                format!("Documents/{text_name}"),
                "text/plain",
                text_content.as_bytes(),
            ),
            // No type from the browser: the content tells.
            bytes(picture_name.clone(), "", &png),
        ];
        let caption = format!("the bytes caption {}", std::process::id());

        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });

        let wait = async {
            let mut room_id = None;
            let mut files = Some(files);
            let mut fetched = false;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::FileOfSend {
                        result: Err(err), ..
                    }
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::FilesNotSent { reason, .. } => panic!("not sent: {reason}"),
                    MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                        let joined = rooms.iter().find(|r| !r.is_pending());
                        if let Some(room) = joined {
                            room_id = Some(room.id.clone());
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room.id.clone(),
                                generation: 1,
                            });
                            let files = files.take().unwrap();
                            let listed = format!("{files:?}");
                            let command = MatrixCmd::SendFiles {
                                metadata: Metadata::Keep,
                                send: 0,
                                room_id: room.id.clone(),
                                files,
                                caption: Some(crate::format::parse(&caption)),
                                reply_to: None,
                                noted: Vec::new(),
                            };
                            // Neither the names, the content nor the caption may reach
                            // a log.
                            let debug = format!("{command:?} {listed}");
                            assert!(!debug.contains("memo-") && !debug.contains("sketch-"));
                            assert!(!debug.contains("held in memory") && !debug.contains(&caption));
                            handle.send(command);
                        }
                    }
                    MatrixEvent::Timeline {
                        generation: 1,
                        messages,
                        ..
                    } => {
                        let file = messages
                            .iter()
                            .find(|m| m.file.as_ref().is_some_and(|f| f.name == text_name));
                        let picture = messages
                            .iter()
                            .find(|m| m.image.as_ref().is_some_and(|i| i.name == picture_name));
                        let (Some(file), Some(picture)) = (file, picture) else {
                            continue;
                        };
                        let sent = |m: &crate::model::Message| {
                            m.state == SendState::Sent
                                && m.own
                                && matches!(m.item, Some(ItemRef::Event(_)))
                        };
                        if !sent(file) || !sent(picture) || fetched {
                            continue;
                        }
                        let attached = file.file.as_ref().unwrap();
                        assert_eq!(attached.size, Some(text_content.len() as u64));
                        assert!(attached.key.starts_with("mxc://"));
                        assert!(file.body.contains(&caption), "{}", file.body);
                        let image = picture.image.as_ref().unwrap();
                        assert_eq!(image.size, Some(png.len() as u64));
                        assert_eq!(image.dimensions, Some((1200, 700)));
                        let ImageSource::Matrix(media) = &image.source else {
                            panic!("not a Matrix source");
                        };
                        assert!(media.thumbnail.is_some(), "no small version was sent");
                        fetched = true;
                        handle.send(MatrixCmd::FetchImage {
                            key: image.key.clone(),
                            media: media.clone(),
                            size: image.size,
                            full: true,
                            max_pixels: None,
                        });
                    }
                    MatrixEvent::Image {
                        full: true, result, ..
                    } => {
                        let decoded = result.expect("the sent picture could not be loaded");
                        return decoded.original;
                    }
                    _ => {}
                }
            }
        };
        let whole = tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the files sent from bytes");
        assert_eq!(whole, (1200, 700));
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// Sends a small file as a voice message through the worker and waits until the
    /// server has it: the event says it is a voice message, how long it is and how
    /// loud along the way, under the fixed name; and this app reads it back as one.
    /// Setup as for [`files_are_sent_and_arrive`].
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_voice_message_is_sent_and_read_back_as_one() {
        use crate::model::{AudioMeta, MediaKind};

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root = std::env::temp_dir().join(format!("matrix-rat-voice-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();

        // Not a real sound: nothing plays it here. Named as a recording would be.
        let recorded_name = format!("voice-{:016x}.ogg", std::process::id());
        let sound: Vec<u8> = b"OggS"
            .iter()
            .copied()
            .chain((0..3000u32).map(|n| (n % 251) as u8))
            .collect();
        let path = root.join(&recorded_name);
        std::fs::write(&path, &sound).unwrap();
        // Earlier runs may have left voice messages in the room: this one is known by
        // its caption.
        let caption = format!("the voice caption {}", std::process::id());
        let duration = Duration::from_millis(2_500);
        let waveform: Vec<u16> = vec![0, 128, 512, 1000, 1024, 300];

        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });

        let wait = async {
            let mut room_id: Option<String> = None;
            let mut arrived: Option<crate::model::Message> = None;
            let mut asked = 0u64;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::FileOfSend {
                        result: Err(err), ..
                    }
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::FilesNotSent { reason, .. } => panic!("{reason}"),
                    MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                        let joined = rooms.iter().find(|r| !r.is_pending());
                        if let Some(room) = joined {
                            room_id = Some(room.id.clone());
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room.id.clone(),
                                generation: 1,
                            });
                            let command = MatrixCmd::SendFiles {
                                metadata: Metadata::Keep,
                                send: 1,
                                room_id: room.id.clone(),
                                files: vec![OutgoingFile {
                                    source: Source::Path(path.clone()),
                                    voice: Some(VoiceMeta {
                                        duration,
                                        waveform: waveform.clone(),
                                    }),
                                }],
                                caption: Some(crate::format::parse(&caption)),
                                reply_to: None,
                                noted: Vec::new(),
                            };
                            assert_eq!(format!("{command:?}"), "SendFiles(1 files, 1 voice)");
                            handle.send(command);
                        }
                    }
                    MatrixEvent::Timeline {
                        generation: 1,
                        messages,
                        ..
                    } if arrived.is_none() => {
                        let found = messages.iter().find(|m| {
                            m.body.contains(&caption)
                                && m.state == SendState::Sent
                                && m.own
                                && matches!(m.item, Some(ItemRef::Event(_)))
                        });
                        if let (Some(message), Some(room_id)) = (found, &room_id) {
                            arrived = Some(message.clone());
                            asked += 1;
                            handle.send(MatrixCmd::FetchSource {
                                request: asked,
                                room_id: room_id.clone(),
                                item: message.item.clone().unwrap(),
                            });
                        }
                    }
                    MatrixEvent::Source { request, result } if request == asked => match result {
                        Ok(source) => return (arrived.unwrap(), *source),
                        // Sent, but the event itself has not come back from the
                        // server yet: asked again shortly.
                        Err(_) => {
                            let (Some(message), Some(room_id)) = (&arrived, &room_id) else {
                                panic!("a source nobody asked for");
                            };
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            asked += 1;
                            handle.send(MatrixCmd::FetchSource {
                                request: asked,
                                room_id: room_id.clone(),
                                item: message.item.clone().unwrap(),
                            });
                        }
                    },
                    _ => {}
                }
            }
        };
        let (message, source) = tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the voice message");

        // The event as the server has it (in an encrypted room: as it was decrypted).
        assert_ne!(source.kind, crate::matrix::SourceKind::Encrypted);
        assert!(!source.cut);
        assert!(
            !source.json.contains(&recorded_name),
            "the name of the recording went along"
        );
        let event: serde_json::Value = serde_json::from_str(&source.json).unwrap();
        let content = &event["content"];
        assert_eq!(content["msgtype"], "m.audio");
        assert!(
            content["org.matrix.msc3245.voice"].is_object(),
            "not marked as a voice message"
        );
        let details = &content["org.matrix.msc1767.audio"];
        assert_eq!(details["duration"], 2_500);
        assert_eq!(
            details["waveform"],
            serde_json::json!([0, 128, 512, 1000, 1024, 300])
        );
        assert_eq!(content["info"]["duration"], 2_500);
        assert_eq!(content["info"]["mimetype"], "audio/ogg");
        assert_eq!(content["info"]["size"], sound.len());
        assert_eq!(content["filename"], "voice-message.ogg");
        assert_eq!(content["body"], caption.as_str());

        // And as this app shows it.
        let attached = message.file.as_ref().expect("no attachment");
        assert_eq!(attached.kind, MediaKind::Voice);
        assert_eq!(attached.name, "voice-message.ogg");
        assert_eq!(attached.size, Some(sound.len() as u64));
        // That the file is on the server is not asked here: the event is only sent
        // once the upload is done, and fetching the file back would be answered from
        // this device's own copy, which the send queue keeps.
        assert_eq!(
            attached.audio.as_deref(),
            Some(&AudioMeta {
                duration: Some(duration),
                waveform: waveform.clone(),
                mime: Some("audio/ogg".to_owned()),
            })
        );
        assert!(message.is_playable());
        assert!(message.body.contains("🎤"), "{}", message.body);

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// With the metadata of pictures removed, what another user gets in an encrypted room
    /// is the cleaned file to the byte, and the message tells of that file: its type, its
    /// size, its pixels as they are seen. Of a text file and a picture that cannot be
    /// cleaned (an iPhone's HEIC) neither arrives: a file sent after them is the next thing
    /// in the room. On two accounts of its own (so the server has to let them register):
    /// `cargo test another_user_gets_a_picture -- --ignored` against
    /// `scripts/dev-homeserver.sh`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn another_user_gets_a_picture_without_its_metadata_and_nothing_of_a_refused_send() {
        use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
        use matrix_sdk::room::MessagesOptions;
        use matrix_sdk::ruma::UserId;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::MediaSource;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use serde_json::{Value, json};

        use crate::matrix::verify::tests::{
            accept_invitations, first_device, new_account, plain_login, wait_for,
        };
        use crate::picture_metadata::tests::{full, heic, tells};

        let (name, password) = new_account("ratcleaner").await;
        let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
        let (account, mut events) = first_device(&root, &name, &password).await;
        let (reader_name, reader_password) = new_account("ratcleanreader").await;
        let (reader, reader_sync) = plain_login(&reader_name, &reader_password).await;
        let server_name = reader.user_id().unwrap().server_name();
        let account_id = UserId::parse(format!("@{name}:{server_name}")).unwrap();

        let mut create = CreateRoom::new();
        create.name = Some("picture metadata test".to_owned());
        create.invite = vec![account_id];
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room = reader.create_room(create).await.expect("room");
        let room_id = room.room_id().to_string();
        accept_invitations(&account, &mut events, &[room_id.clone()].into()).await;
        account.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });

        // A photo taken with the camera on its side, with the place and all else in it.
        let photo = full(image::ImageFormat::Jpeg, 6);
        let clean = crate::picture_metadata::clean("photo.jpg", None, photo.clone()).unwrap();
        assert!(tells(&photo) && !tells(&clean) && clean.len() < photo.len());
        let on_disk = |name: &str, bytes: &[u8]| -> OutgoingFile {
            let path = root.join(name);
            std::fs::write(&path, bytes).unwrap();
            path.into()
        };
        let send = |send, files| {
            account.send(MatrixCmd::SendFiles {
                metadata: Metadata::Remove,
                send,
                room_id: room_id.clone(),
                files,
                caption: None,
                reply_to: None,
                noted: Vec::new(),
            });
        };
        send(1, vec![on_disk("photo.jpg", &photo)]);
        wait_for(&mut events, "the photo taken for sending", |event| {
            if let MatrixEvent::FilesNotSent { reason, .. } = event {
                panic!("{reason}");
            }
            matches!(event, MatrixEvent::FilesSent(1))
        })
        .await;
        send(
            2,
            vec![
                on_disk("before.txt", b"goes with the picture or not at all"),
                on_disk("IMG_1.heic", &heic()),
            ],
        );
        let mut refused = None;
        wait_for(&mut events, "the refusal", |event| {
            assert!(!matches!(event, MatrixEvent::FilesSent(_)), "it was sent");
            if let MatrixEvent::FilesNotSent { send: 2, reason } = event {
                refused = Some(reason.clone());
            }
            refused.is_some()
        })
        .await;
        assert_eq!(
            refused.unwrap(),
            upload::picture_not_sent("IMG_1.heic", upload::METADATA_STAYS)
        );
        send(3, vec![on_disk("after.txt", b"the next one")]);

        // The messages of the room as the reader has them, the oldest first, once the last
        // one is there and all of them can be read.
        let reading = async {
            loop {
                let mut options = MessagesOptions::backward();
                options.limit = UInt::from(100u32);
                let found = room.messages(options).await.unwrap().chunk;
                let messages: Vec<Value> = found
                    .iter()
                    .rev()
                    .map(|event| serde_json::from_str(event.raw().json().get()).unwrap())
                    .filter(|event: &Value| {
                        let kind = event["type"].as_str().unwrap_or_default();
                        ["m.room.message", "m.room.encrypted"].contains(&kind)
                    })
                    .collect();
                let readable = messages.iter().all(|m| m["type"] == "m.room.message");
                let last = messages.last().map(|m| &m["content"]["body"]);
                if readable && last == Some(&json!("after.txt")) {
                    return messages;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        let messages = tokio::time::timeout(Duration::from_secs(60), reading)
            .await
            .expect("the reader has the last file");
        let names: Vec<&Value> = messages.iter().map(|m| &m["content"]["body"]).collect();
        assert_eq!(names, ["photo.jpg", "after.txt"]);

        let content = &messages[0]["content"];
        assert_eq!(content["msgtype"], "m.image");
        assert!(content.get("url").is_none(), "not encrypted: {content}");
        let info = &content["info"];
        assert_eq!(info["mimetype"], "image/jpeg");
        assert_eq!(info["size"], clean.len());
        // 40 x 24 as it is stored.
        assert_eq!((&info["w"], &info["h"]), (&json!(24), &json!(40)));
        let downloaded = async |file: &Value| -> Vec<u8> {
            let file = serde_json::from_value(file.clone()).expect("an encrypted file");
            let request = MediaRequestParameters {
                source: MediaSource::Encrypted(Box::new(file)),
                format: MediaFormat::File,
            };
            let media = reader.media();
            media.get_media_content(&request, false).await.unwrap()
        };
        let arrived = downloaded(&content["file"]).await;
        assert!(arrived == clean, "another file than the cleaned one");
        if info["thumbnail_file"].is_object() {
            assert!(!tells(&downloaded(&info["thumbnail_file"]).await));
        }

        account.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        reader_sync.abort();
        let _ = room.leave().await;
        let _ = reader.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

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
