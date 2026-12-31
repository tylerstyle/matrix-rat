//! The archive of a room as a file of Markdown. The popup asks first how far back it is to go and
//! says that it holds only text ([`App::open_archive`]). The worker then collects and writes, and
//! tells how far it is; in the browser the file goes to its downloads instead ([`ArchivePlace`]).

use std::path::PathBuf;

use super::{Popup, count};
use crate::app::{App, OsRequest};
use crate::collect::{Cut, Span};
use crate::files::{self, SaveTo, Saved};
use crate::matrix::{Archived, CollectCmd, MatrixCmd};
use crate::modal::Modal;
use crate::model::MsgKind;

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

impl App {
    /// Opens the question for an archive of the room: how far back, with the warning
    /// that it holds only text, and where the file goes. Nothing is loaded or
    /// written before the user says so there.
    pub(in crate::app) fn open_archive(&mut self) {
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
    pub(super) fn start_archive(&mut self) {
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

    pub(super) fn on_archived(&mut self, request: u64, result: Result<Archived, String>) {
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
}

#[cfg(test)]
mod tests;
