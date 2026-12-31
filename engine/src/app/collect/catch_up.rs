//! Catching up: the worker collects the unread messages of a room, or its last ones (`/catchup N`),
//! and the program of the `summary_command` setting makes a summary of them, which only the user
//! sees. If the place where the user stopped reading was not found, the popup asks before anything is
//! given to the program ([`CatchUpStage::Asking`]).
//!
//! The program is started by the terminal's event loop, which takes the request for it with
//! [`App::take_summary_start`]; the browser starts none.

use tokio::sync::oneshot;

use super::Popup;
use crate::app::App;
#[cfg(any(not(target_family = "wasm"), test))]
use crate::catchup::Outcome;
use crate::catchup::{self, NoCommand};
use crate::collect::{Cut, SUMMARY_MESSAGES};
use crate::matrix::{CollectCmd, MatrixCmd, UnreadText};
use crate::modal::Modal;

/// How many of the newest messages are offered for a summary where it is not known
/// what is unread, and the room does not count any as unread either.
const NEWEST: usize = 50;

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
    Collecting { request: u64, loaded: usize },
    /// Where the user stopped reading was not found: nothing is given to the
    /// command unless the user says so here. Holds the newest messages as text.
    Asking { text: String, messages: usize },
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
    /// Why nothing came of it, and what could not be done, if the reason does not say so.
    Failed {
        what: Option<&'static str>,
        why: String,
    },
}

impl CatchUpStage {
    /// Nothing came of it, and the reason says all there is to say.
    pub(crate) fn failed(why: &str) -> Self {
        let why = why.to_owned();
        Self::Failed { what: None, why }
    }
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

impl App {
    /// The `summary_command` setting as a command, or why there is none: as it was
    /// found when last looked up.
    pub(in crate::app) fn summary_command(&self) -> Result<catchup::Command, NoCommand> {
        self.collect.command.clone()
    }

    /// What the settings show for the summary command.
    pub(in crate::app) fn summary_setting_text(&self) -> String {
        let setting = self.collect.summary_setting();
        match &self.collect.command {
            Err(NoCommand::NotSet) => "not set".to_owned(),
            Ok(_) => setting.to_owned(),
            Err(_) => format!("{setting} (not found)"),
        }
    }

    /// Enter on the summary command row: the setting is kept, and looked up at once.
    pub(in crate::app) fn set_summary_command(&mut self, text: &str) {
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
    pub(in crate::app) fn open_catch_up(&mut self) {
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
    pub(in crate::app) fn open_catch_up_last(&mut self, count: usize) {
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

    pub(super) fn on_unread_text(&mut self, request: u64, result: Result<UnreadText, String>) {
        let Some(Modal::Collect(Popup::CatchUp(popup))) = &mut self.modal else {
            return;
        };
        if !matches!(popup.stage, CatchUpStage::Collecting { request: asked, .. } if asked == request)
        {
            return;
        }
        match result {
            Err(why) => {
                let what = Some("Could not load the messages");
                popup.stage = CatchUpStage::Failed { what, why };
            }
            Ok(text) if text.messages == 0 => {
                popup.stage = match (popup.last, text.stopped) {
                    // Of the last messages, none is no answer where loading ended
                    // before the room's first message.
                    (Some(_), Some(Cut::LoadFailed)) => {
                        CatchUpStage::failed("Could not load the messages.")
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
    pub(super) fn confirm_catch_up(&mut self) {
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
                popup.stage = CatchUpStage::failed(why.message());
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
            Outcome::Failed(failure) => CatchUpStage::failed(failure.message()),
            Outcome::Stopped => CatchUpStage::failed("Stopped"),
        };
    }

    /// The summary to the clipboard, the way every copy goes (through the terminal).
    pub(super) fn copy_summary(&mut self) {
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

#[cfg(test)]
mod tests;
