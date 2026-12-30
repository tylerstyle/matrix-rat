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
mod tests;
