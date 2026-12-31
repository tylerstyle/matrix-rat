//! Archiving a room as Markdown and catching up on what is unread (or on the last
//! messages, `/catchup N`), on `App`: the popup of each, what is asked of the worker,
//! the summary command that is started, and what comes back.
//!
//! Both are about the room that room-level commands are about (the open one, or in
//! the room list the one under the cursor). The worker collects the messages
//! (`crate::matrix::collect`); for an archive it also writes the file, for a summary
//! the text comes here and is handed to the user's command (`crate::catchup`).

use std::path::PathBuf;

use tokio::sync::oneshot;

use super::{App, OsRequest};
#[cfg(any(not(target_family = "wasm"), test))]
use crate::catchup::Outcome;
use crate::catchup::{self, NoCommand};
use crate::collect::{Cut, SUMMARY_MESSAGES, Span};
use crate::files::{self, SaveTo, Saved};
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{ARCHIVE_EVENTS, Archived, CollectCmd, CollectEvent, MatrixCmd, UnreadText};
use crate::modal::Modal;
use crate::model::MsgKind;
use crate::probes::Probes;

/// What a click in the popup is on (see `HitId::Collect`): a row of the "how far
/// back" list by its place, or one of these.
pub const CLICK_GO: u8 = 10;
pub const CLICK_CLOSE: u8 = 11;
pub const CLICK_COPY: u8 = 12;

/// How many of the newest messages are offered for a summary where it is not known
/// what is unread, and the room does not count any as unread either.
const NEWEST: usize = 50;

/// What the app keeps for both features between events.
pub struct CollectState {
    /// Counts what is asked of the worker and of the summary command.
    requests: u64,
    /// The `summary_command` setting as written.
    summary_setting: String,
    /// What that setting comes to here. Looked up when it is set and when a summary
    /// is asked for, not on every draw: it means looking through `PATH`.
    pub(super) command: Result<catchup::Command, NoCommand>,
    /// A summary command to start, for the event loop to take.
    pub(super) start: Option<catchup::Request>,
    /// The way to stop the summary command that runs, and its number.
    running: Option<(u64, oneshot::Sender<()>)>,
    /// The archive the worker is at, by its request: also when its popup is gone.
    archive: Option<u64>,
    /// The gallery's walk the worker is at, by its request (see `app::gallery`).
    pub(super) gallery: Option<u64>,
}

impl Default for CollectState {
    fn default() -> Self {
        Self {
            requests: 0,
            summary_setting: String::new(),
            command: Err(NoCommand::NotSet),
            start: None,
            running: None,
            archive: None,
            gallery: None,
        }
    }
}

/// Hand-written: the setting is a command line of the user's.
impl std::fmt::Debug for CollectState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollectState")
            .field("requests", &self.requests)
            .field("summary_set", &!self.summary_setting.is_empty())
            .field("command", &self.command.is_ok())
            .field("start", &self.start.is_some())
            .field("running", &self.running.is_some())
            .field("archive", &self.archive.is_some())
            .field("gallery", &self.gallery.is_some())
            .finish()
    }
}

impl CollectState {
    /// The setting as written, for the settings to edit.
    pub(super) fn summary_setting(&self) -> &str {
        &self.summary_setting
    }

    /// Takes the setting and looks its program up.
    pub(super) fn set_summary_setting(&mut self, setting: &str, probes: &dyn Probes) {
        self.summary_setting = setting.trim().to_owned();
        self.look_up(probes);
    }

    fn look_up(&mut self, probes: &dyn Probes) {
        self.command = probes.summary(&self.summary_setting);
    }

    #[cfg(test)]
    pub(super) fn has_archive(&self) -> bool {
        self.archive.is_some()
    }
}

/// Where a finished archive ended up, for the popup to name (the bytes of a browser
/// download are handed straight to [`OsRequest::Download`] and not kept here).
#[derive(Clone, PartialEq, Eq)]
pub enum ArchivePlace {
    Path(PathBuf),
    Download(String),
}

/// How far an archive is.
#[derive(Clone, PartialEq, Eq)]
pub enum ArchiveStage {
    /// The question: how far back, with the warning and where the file goes.
    Asking,
    /// The worker loads and writes; so many events are loaded.
    Running {
        request: u64,
        loaded: usize,
    },
    Done {
        place: ArchivePlace,
        messages: usize,
        cut: Option<Cut>,
    },
    Failed(String),
}

/// The popup of an archive.
#[derive(Clone)]
pub struct ArchivePopup {
    pub room_id: String,
    pub room_name: String,
    /// How many messages the app holds of the room, if it is the open one: only
    /// then is "what is loaded now" something the user sees, and offered.
    pub held: Option<usize>,
    /// The chosen row of [`ArchivePopup::spans`].
    pub selected: usize,
    /// Where the file goes.
    pub dir: PathBuf,
    /// The name it gets there if that is free.
    pub file_name: String,
    pub stage: ArchiveStage,
}

impl ArchivePopup {
    /// The rows of "how far back".
    pub fn spans(&self) -> &'static [Span] {
        match self.held {
            Some(_) => &Span::ALL,
            None => &Span::ALL[1..],
        }
    }

    pub fn span(&self) -> Span {
        let spans = self.spans();
        spans[self.selected.min(spans.len() - 1)]
    }
}

/// What the messages given to the summary command are, for the popup to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Of {
    /// Unread ones.
    Unread,
    /// The newest, read or not: where the user stopped reading was not found.
    Newest,
    /// The last ones, read or not, as many as were `asked` for (`/catchup N`) or, if
    /// fewer, as there were: `stopped` says whether the room has no more
    /// (`None`) or loading ended before.
    Last { asked: usize, stopped: Option<Cut> },
}

/// How far catching up is.
#[derive(Clone, PartialEq, Eq)]
pub enum CatchUpStage {
    /// The worker collects what is unread, or the last messages.
    Collecting {
        request: u64,
        loaded: usize,
    },
    /// Where the user stopped reading was not found: nothing is given to the
    /// command unless the user says so here. Holds the newest messages as text.
    Asking {
        text: String,
        messages: usize,
    },
    /// The user's command has the text. `cut`: there were more than a summary
    /// holds, and these are the newest.
    Summarising {
        run: u64,
        messages: usize,
        cut: bool,
        of: Of,
    },
    /// The summary, for the user alone.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "made from what the summary command answers, and only the terminal runs it"
        )
    )]
    Done {
        summary: String,
        messages: usize,
        cut: bool,
        of: Of,
    },
    /// Nothing is unread (or, of the last messages, none was found, back to the
    /// room's first message).
    Nothing,
    /// Of the last messages, none was found in the newest
    /// [`LAST_EVENTS`](crate::matrix::LAST_EVENTS) events: loading ended there,
    /// before it saw the room's first message.
    NothingInNewest,
    Failed(String),
}

/// The popup of a summary.
#[derive(Clone)]
pub struct CatchUpPopup {
    pub room_name: String,
    /// The name of the program that summarises, for the user to see where the text
    /// goes.
    pub program: String,
    /// How many of the last messages were asked for (`/catchup N`); without it,
    /// what is unread.
    pub last: Option<usize>,
    pub stage: CatchUpStage,
    /// The summary's.
    pub lines: crate::scroll::Text,
}

/// The popup of either feature.
#[derive(Clone)]
pub enum Popup {
    Archive(ArchivePopup),
    CatchUp(CatchUpPopup),
}

impl Popup {
    /// Whether it asks something that Enter answers.
    pub fn asks(&self) -> bool {
        match self {
            Self::Archive(popup) => popup.stage == ArchiveStage::Asking,
            Self::CatchUp(popup) => matches!(popup.stage, CatchUpStage::Asking { .. }),
        }
    }
}

/// Hand-written: the popups hold a room's name, a folder, what was said in the room
/// and a summary of it. Only what they are at is shown.
impl std::fmt::Debug for Popup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, stage) = match self {
            Popup::Archive(popup) => (
                "Archive",
                match popup.stage {
                    ArchiveStage::Asking => "Asking",
                    ArchiveStage::Running { .. } => "Running",
                    ArchiveStage::Done { .. } => "Done",
                    ArchiveStage::Failed(_) => "Failed",
                },
            ),
            Popup::CatchUp(popup) => (
                "CatchUp",
                match popup.stage {
                    CatchUpStage::Collecting { .. } => "Collecting",
                    CatchUpStage::Asking { .. } => "Asking",
                    CatchUpStage::Summarising { .. } => "Summarising",
                    CatchUpStage::Done { .. } => "Done",
                    CatchUpStage::Nothing => "Nothing",
                    CatchUpStage::NothingInNewest => "NothingInNewest",
                    CatchUpStage::Failed(_) => "Failed",
                },
            ),
        };
        write!(f, "{name}({stage})")
    }
}

/// "1 message", "3 messages", "5,000 messages"; with `what` between ("3 unread
/// messages").
pub fn count(messages: usize, what: &str) -> String {
    let number = thousands(messages);
    let gap = if what.is_empty() { "" } else { " " };
    if messages == 1 {
        format!("1{gap}{what} message")
    } else {
        format!("{number}{gap}{what} messages")
    }
}

/// 5000 as "5,000".
pub fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// What to say about an archive that is not complete.
pub fn cut_note(cut: Option<Cut>) -> Option<String> {
    match cut? {
        Cut::Limit => Some(format!(
            "Not complete: the room has more. One archive takes the newest {}.",
            count(ARCHIVE_EVENTS, "")
        )),
        Cut::LoadFailed => Some("Not complete: older messages could not be loaded.".to_owned()),
        Cut::Size => Some(format!(
            "Not complete: an archive in the browser holds at most {}; these are the newest.",
            crate::images::human_size(files::LARGE_FILE)
        )),
    }
}

impl App {
    /// The number of a new collection. The worker does one at a time: a gallery's walk
    /// that runs stops for it.
    pub(super) fn next_collect_request(&mut self) -> u64 {
        if self.collect.gallery.take().is_some() {
            self.gallery_walk_stopped();
        }
        self.collect.requests = self.collect.requests.wrapping_add(1);
        self.collect.requests
    }

    /// The room both features would act on now, if it is one whose messages can be
    /// read: its place, or what to say instead.
    fn collect_target(&self) -> Result<usize, String> {
        let index = self.target_room().ok_or("No room is open")?;
        let room = &self.rooms[index];
        if room.is_pending() {
            return Err(room.kind.pending_hint().to_owned());
        }
        if self.is_demo() {
            return Err("Not connected to an account".to_owned());
        }
        if !self.worker_live() {
            return Err("Not connected; try again once reconnected".to_owned());
        }
        // The worker does one collection at a time, and an archive that runs (its
        // popup may have made way) must not be ended by the next one.
        if self.collect.archive.is_some() {
            return Err("An archive is still being written: wait for it to end".to_owned());
        }
        Ok(index)
    }

    /// Whether the worker writes an archive, which nothing else may end.
    pub(super) fn archive_runs(&self) -> bool {
        self.collect.archive.is_some()
    }

    /// Whether `index` is the room whose messages are on screen (not one of its
    /// threads).
    fn shows_room(&self, index: usize) -> bool {
        self.open_index() == Some(index) && !self.thread_open()
    }

    /// The session ends: nothing of it is waited for any more.
    pub(super) fn forget_collections(&mut self) {
        self.stop_summary();
        let CollectState {
            archive,
            gallery,
            // Ended with the summary, just now.
            start: _,
            running: _,
            // Counts on.
            requests: _,
            // The setting, and what it comes to here.
            summary_setting: _,
            command: _,
        } = &mut self.collect;
        *archive = None;
        *gallery = None;
    }

    // ----- the archive -------------------------------------------------------------

    /// Opens the question for an archive of the room: how far back, with the warning
    /// that it holds only text, and where the file goes. Nothing is loaded or
    /// written before the user says so there.
    pub(super) fn open_archive(&mut self) {
        let index = match self.collect_target() {
            Ok(index) => index,
            Err(why) => return self.show_toast(why),
        };
        let held = self.shows_room(index).then(|| {
            self.messages()
                .iter()
                .filter(|message| message.kind != MsgKind::ReadMarker)
                .count()
        });
        let room = &self.rooms[index];
        let now = crate::time::Zone::Local.now();
        let file_name = if self.platform.is_browser() {
            crate::archive::file_name_with_time(&room.name, now.datetime())
        } else {
            crate::archive::file_name(&room.name, now.date())
        };
        let popup = ArchivePopup {
            room_id: room.id.clone(),
            room_name: room.name.clone(),
            held,
            selected: 0,
            dir: self.download_dir(),
            file_name,
            stage: ArchiveStage::Asking,
        };
        self.open_modal(Modal::Collect(Popup::Archive(popup)));
    }

    /// Enter on the question: the worker starts.
    fn start_archive(&mut self) {
        if !matches!(
            &self.modal,
            Some(Modal::Collect(Popup::Archive(ArchivePopup {
                stage: ArchiveStage::Asking,
                ..
            })))
        ) {
            return;
        }
        if !self.is_demo() && !self.worker_live() {
            self.show_toast(self.offline_or_demo_reason());
            return;
        }
        let request = self.next_collect_request();
        let browser = self.platform.is_browser();
        let Some(Modal::Collect(Popup::Archive(popup))) = &mut self.modal else {
            return;
        };
        popup.stage = ArchiveStage::Running { request, loaded: 0 };
        let to = if browser {
            SaveTo::Download
        } else {
            SaveTo::Dir(popup.dir.clone())
        };
        let command = CollectCmd::Archive {
            request,
            room_id: popup.room_id.clone(),
            span: popup.span(),
            to,
            room_name: popup.room_name.clone(),
            file_name: popup.file_name.clone(),
        };
        self.collect.archive = Some(request);
        self.send_matrix(MatrixCmd::Collect(command));
    }

    fn on_archived(&mut self, request: u64, result: Result<Archived, String>) {
        // Not ours: one that was given up, whose answer was on its way already.
        let ours = self.collect.archive == Some(request);
        if ours {
            self.collect.archive = None;
        }
        let popup_waiting = ours
            && matches!(
                &self.modal,
                Some(Modal::Collect(Popup::Archive(popup)))
                    if matches!(popup.stage, ArchiveStage::Running { request: asked, .. } if asked == request)
            );
        match result {
            Ok(archived) => {
                let place = match archived.saved {
                    Saved::Path(path) | Saved::Empty(path) => ArchivePlace::Path(path),
                    Saved::Bytes { name, mime, data } => {
                        // An in-memory archive that was given up or belongs to an ended
                        // session leaves no file on disk: drop it rather than triggering
                        // an unasked download.
                        if !ours {
                            return;
                        }
                        let name = files::safe_name(&name);
                        self.os_requests.push(OsRequest::Download {
                            name: name.clone(),
                            mime,
                            content: data,
                        });
                        ArchivePlace::Download(name)
                    }
                };
                if popup_waiting
                    && let Some(Modal::Collect(Popup::Archive(popup))) = &mut self.modal
                {
                    popup.stage = ArchiveStage::Done {
                        place,
                        messages: archived.messages,
                        cut: archived.cut,
                    };
                    return;
                }
                // Its popup is gone. A file that was written is there, given up or not,
                // and the user is told where; a wanted browser download was started
                // above and is named.
                let note = match place {
                    ArchivePlace::Path(path) => format!(
                        "Archived {} to {}",
                        count(archived.messages, ""),
                        files::display(&path)
                    ),
                    ArchivePlace::Download(name) => format!(
                        "Archived {} — downloading {name}",
                        count(archived.messages, ""),
                    ),
                };
                self.show_toast(note);
            }
            Err(why) => {
                if popup_waiting
                    && let Some(Modal::Collect(Popup::Archive(popup))) = &mut self.modal
                {
                    popup.stage = ArchiveStage::Failed(why);
                    return;
                }
                if ours {
                    self.show_toast(format!("Could not archive the room: {why}"));
                }
            }
        }
    }

    // ----- catching up -------------------------------------------------------------

    /// The `summary_command` setting as a command, or why there is none: as it was
    /// found when last looked up.
    pub(super) fn summary_command(&self) -> Result<catchup::Command, NoCommand> {
        self.collect.command.clone()
    }

    /// What the settings show for the summary command.
    pub(super) fn summary_setting_text(&self) -> String {
        let setting = self.collect.summary_setting();
        match &self.collect.command {
            Err(NoCommand::NotSet) => "not set".to_owned(),
            Ok(_) => setting.to_owned(),
            Err(_) => format!("{setting} (not found)"),
        }
    }

    /// Enter on the summary command row: the setting is kept, and looked up at once.
    pub(super) fn set_summary_command(&mut self, text: &str) {
        self.collect.set_summary_setting(text, self.probes.as_ref());
        self.save_setting("summary_command", self.collect.summary_setting().to_owned());
        let said = match self.summary_command() {
            Ok(command) => format!(
                "Catching up gives the unread text, or the last N (/catchup N), to {}",
                command.name()
            ),
            Err(NoCommand::NotSet) => "Catching up is off: no summary command".to_owned(),
            Err(why) => why.message().to_owned(),
        };
        self.show_toast(said);
    }

    /// Collects what is unread in the room and has the user's command summarise it,
    /// in a popup. Not without a command; nothing is asked for where nothing is
    /// unread.
    pub(super) fn open_catch_up(&mut self) {
        let Some((command, index)) = self.catch_up_target() else {
            return;
        };
        // The open room counts as read once it is looked at; its "new" line still
        // says from where it was unread.
        let from = self
            .shows_room(index)
            .then(|| self.first_unread_event().map(str::to_owned))
            .flatten();
        let room = &self.rooms[index];
        if from.is_none() && !room.shows_unread() {
            return self.show_toast(format!("Nothing is unread in {}", room.name));
        }
        let room_id = room.id.clone();
        // Should where reading stopped not be found: as many as the room counts as
        // unread, or a handful.
        let newest = match usize::try_from(room.unread).unwrap_or(0) {
            0 => NEWEST,
            unread => unread.min(SUMMARY_MESSAGES),
        };
        let request = self.next_collect_request();
        self.show_collecting(&command, index, None, request);
        self.send_matrix(MatrixCmd::Collect(CollectCmd::Unread {
            request,
            room_id,
            from,
            newest,
        }));
    }

    /// `/catchup N`: has the user's command summarise the last `count` messages of
    /// the room, read or not, in a popup; also where nothing is unread. Not without
    /// a command.
    pub(super) fn open_catch_up_last(&mut self, count: usize) {
        let Some((command, index)) = self.catch_up_target() else {
            return;
        };
        let room_id = self.rooms[index].id.clone();
        let request = self.next_collect_request();
        self.show_collecting(&command, index, Some(count), request);
        self.send_matrix(MatrixCmd::Collect(CollectCmd::Last {
            request,
            room_id,
            count,
        }));
    }

    /// The summary command and the room to catch up on; `None` once the user has
    /// been told why there is none.
    fn catch_up_target(&mut self) -> Option<(catchup::Command, usize)> {
        // The program may have come or gone since the setting was made.
        self.collect.look_up(self.probes.as_ref());
        let command = match self.summary_command() {
            Ok(command) => command,
            Err(why) => {
                self.show_toast(why.message());
                return None;
            }
        };
        match self.collect_target() {
            Ok(index) => Some((command, index)),
            Err(why) => {
                self.show_toast(why);
                None
            }
        }
    }

    /// The popup of catching up on the room at `index`, while the worker collects
    /// for `request`; `last` as in [`CatchUpPopup::last`].
    fn show_collecting(
        &mut self,
        command: &catchup::Command,
        index: usize,
        last: Option<usize>,
        request: u64,
    ) {
        self.stop_summary();
        let room_name = self.rooms[index].name.clone();
        self.open_modal(Modal::Collect(Popup::CatchUp(CatchUpPopup {
            room_name,
            program: command.name(),
            last,
            stage: CatchUpStage::Collecting { request, loaded: 0 },
            lines: crate::scroll::Text::default(),
        })));
    }

    fn on_unread_text(&mut self, request: u64, result: Result<UnreadText, String>) {
        let Some(Modal::Collect(Popup::CatchUp(popup))) = &mut self.modal else {
            return;
        };
        if !matches!(popup.stage, CatchUpStage::Collecting { request: asked, .. } if asked == request)
        {
            return;
        }
        match result {
            Err(why) => {
                popup.stage = CatchUpStage::Failed(format!("Could not load the messages: {why}"));
            }
            Ok(text) if text.messages == 0 => {
                popup.stage = match (popup.last, text.stopped) {
                    // Of the last messages, none is no answer where loading ended
                    // before the room's first message.
                    (Some(_), Some(Cut::LoadFailed)) => {
                        CatchUpStage::Failed("Could not load the messages.".to_owned())
                    }
                    (Some(_), Some(Cut::Limit)) => CatchUpStage::NothingInNewest,
                    // Only an archive is cut by its size.
                    (Some(_), None | Some(Cut::Size)) | (None, _) => CatchUpStage::Nothing,
                }
            }
            Ok(text) => match popup.last {
                // The last messages, read or not, are what was asked for.
                Some(asked) => {
                    let of = Of::Last {
                        asked,
                        stopped: text.stopped,
                    };
                    self.start_summary(text.text, text.messages, text.cut, of);
                }
                // Not known what is unread: the text stays here until the user has
                // said that the newest messages may go to the command.
                None if !text.known => {
                    popup.stage = CatchUpStage::Asking {
                        text: text.text,
                        messages: text.messages,
                    };
                }
                None => self.start_summary(text.text, text.messages, text.cut, Of::Unread),
            },
        }
    }

    /// Enter on the question whether the newest messages are to be summarised.
    fn confirm_catch_up(&mut self) {
        let Some(Modal::Collect(Popup::CatchUp(popup))) = &mut self.modal else {
            return;
        };
        let CatchUpStage::Asking { text, messages } = &mut popup.stage else {
            return;
        };
        let (text, messages) = (std::mem::take(text), *messages);
        self.start_summary(text, messages, false, Of::Newest);
    }

    /// Hands `text` to the summary command, for the popup that is open.
    fn start_summary(&mut self, text: String, messages: usize, cut: bool, of: Of) {
        let command = self.summary_command();
        let Some(Modal::Collect(Popup::CatchUp(popup))) = &mut self.modal else {
            return;
        };
        let command = match command {
            Ok(command) => command,
            Err(why) => {
                popup.stage = CatchUpStage::Failed(why.message().to_owned());
                return;
            }
        };
        // Counted only now that a command really starts.
        self.collect.requests = self.collect.requests.wrapping_add(1);
        let run = self.collect.requests;
        popup.stage = CatchUpStage::Summarising {
            run,
            messages,
            cut,
            of,
        };
        let (stop, stopped) = oneshot::channel();
        self.collect.running = Some((run, stop));
        self.collect.start = Some(catchup::Request {
            id: run,
            command,
            input: text,
            stop: stopped,
        });
    }

    /// A summary command to start, once. Also the place where a command whose popup
    /// is gone (closed, or another one took its place) is stopped: the event loop
    /// asks here on every turn.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn take_summary_start(&mut self) -> Option<catchup::Request> {
        let wanted = match (&self.modal, &self.collect.running) {
            (Some(Modal::Collect(Popup::CatchUp(popup))), Some((running, _))) => {
                matches!(popup.stage, CatchUpStage::Summarising { run, .. } if run == *running)
            }
            (_, None) => true,
            _ => false,
        };
        if !wanted {
            self.stop_summary();
        }
        self.collect.start.take()
    }

    /// Stops the summary command, if one runs or is about to.
    pub(super) fn stop_summary(&mut self) {
        self.collect.start = None;
        // Dropped: the task sees its end of it close, and kills the command.
        self.collect.running = None;
    }

    /// The summary command has ended.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn on_summary(&mut self, done: catchup::Done) {
        self.dirty = true;
        if !matches!(&self.collect.running, Some((running, _)) if *running == done.id) {
            return;
        }
        self.collect.running = None;
        let Some(Modal::Collect(Popup::CatchUp(popup))) = &mut self.modal else {
            return;
        };
        let CatchUpStage::Summarising {
            run,
            messages,
            cut,
            of,
        } = popup.stage
        else {
            return;
        };
        if run != done.id {
            return;
        }
        popup.stage = match done.outcome {
            Outcome::Summary(summary) => CatchUpStage::Done {
                summary,
                messages,
                cut,
                of,
            },
            Outcome::Failed(failure) => CatchUpStage::Failed(failure.message().to_owned()),
            Outcome::Stopped => CatchUpStage::Failed("Stopped".to_owned()),
        };
    }

    // ----- both ---------------------------------------------------------------------

    pub(super) fn on_collect(&mut self, event: CollectEvent) {
        match event {
            CollectEvent::Progress { request, loaded } => match &mut self.modal {
                Some(Modal::Collect(Popup::Archive(ArchivePopup {
                    stage:
                        ArchiveStage::Running {
                            request: asked,
                            loaded: shown,
                        },
                    ..
                })))
                | Some(Modal::Collect(Popup::CatchUp(CatchUpPopup {
                    stage:
                        CatchUpStage::Collecting {
                            request: asked,
                            loaded: shown,
                        },
                    ..
                }))) if *asked == request => *shown = loaded,
                _ => {}
            },
            CollectEvent::Archived { request, result } => self.on_archived(request, result),
            CollectEvent::Unread { request, result } => self.on_unread_text(request, result),
            CollectEvent::Gallery {
                request,
                found,
                gone,
                looked: _,
            } => self.on_gallery_found(request, found, &gone),
            CollectEvent::GalleryDone {
                request,
                end,
                memory,
            } => self.on_gallery_done(request, end, memory),
        }
    }

    /// Esc, or a click on Cancel or Close: what runs for the popup is given up, and
    /// the popup goes.
    pub(super) fn close_collect(&mut self) {
        let Some(Modal::Collect(popup)) = self.modal.take() else {
            return;
        };
        match popup {
            Popup::Archive(ArchivePopup {
                stage: ArchiveStage::Running { .. },
                ..
            }) => {
                self.send_matrix(MatrixCmd::Collect(CollectCmd::Cancel));
                // Its answer, should it be on its way already, is of no archive
                // that is waited for (a file that was written is still told).
                self.collect.archive = None;
                self.show_toast("The archive was given up");
            }
            Popup::CatchUp(CatchUpPopup {
                stage: CatchUpStage::Collecting { .. },
                ..
            }) => self.send_matrix(MatrixCmd::Collect(CollectCmd::Cancel)),
            Popup::CatchUp(CatchUpPopup {
                stage: CatchUpStage::Summarising { .. },
                ..
            }) => self.stop_summary(),
            Popup::Archive(_) | Popup::CatchUp(_) => {}
        }
    }

    pub(super) fn on_collect_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::Collect(popup)) = &mut self.modal else {
            return;
        };
        match popup {
            Popup::Archive(popup) => match (&popup.stage, code) {
                (ArchiveStage::Asking, KeyCode::Enter) => self.start_archive(),
                (ArchiveStage::Done { .. } | ArchiveStage::Failed(_), KeyCode::Enter) => {
                    self.close_collect();
                }
                _ => {}
            },
            Popup::CatchUp(popup) => {
                if popup.lines.key(code, mods) {
                    return;
                }
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Enter =>
                    {
                        #[warn(clippy::wildcard_enum_match_arm)]
                        match popup.stage {
                            CatchUpStage::Asking { .. } => self.confirm_catch_up(),
                            CatchUpStage::Collecting { .. } | CatchUpStage::Summarising { .. } => {}
                            CatchUpStage::Done { .. }
                            | CatchUpStage::Nothing
                            | CatchUpStage::NothingInNewest
                            | CatchUpStage::Failed(_) => self.close_collect(),
                        }
                    }
                    KeyCode::Char('c') if plain => self.copy_summary(),
                    _ => {}
                }
            }
        }
    }

    /// A click in the popup: on a row of the "how far back" list, or on a button.
    pub(super) fn collect_click(&mut self, what: u8) {
        let Some(Modal::Collect(popup)) = &mut self.modal else {
            return;
        };
        match (popup, what) {
            (_, CLICK_CLOSE) => self.close_collect(),
            (Popup::Archive(popup), CLICK_GO) => match popup.stage {
                ArchiveStage::Asking => self.start_archive(),
                ArchiveStage::Running { .. }
                | ArchiveStage::Done { .. }
                | ArchiveStage::Failed(_) => self.close_collect(),
            },
            (Popup::Archive(popup), row)
                if popup.stage == ArchiveStage::Asking
                    && usize::from(row) < popup.spans().len() =>
            {
                popup.selected = usize::from(row);
            }
            (Popup::CatchUp(_), CLICK_GO) => self.confirm_catch_up(),
            (Popup::CatchUp(_), CLICK_COPY) => self.copy_summary(),
            _ => {}
        }
    }

    /// The summary to the clipboard, the way every copy goes (through the terminal).
    fn copy_summary(&mut self) {
        let Some(Modal::Collect(Popup::CatchUp(popup))) = &self.modal else {
            return;
        };
        let CatchUpStage::Done { summary, .. } = &popup.stage else {
            return;
        };
        self.pending_copy = Some(summary.clone().into());
        self.show_toast("Copied the summary");
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(CollectState {
    requests,
    summary_setting,
    command,
    start,
    running,
    archive,
    gallery,
});

#[cfg(test)]
mod tests;
