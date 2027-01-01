//! What the worker does while it has no session to work in. After one that failed it waits a while
//! before the next try, and until the client of the old one has let go of its stores. What the app
//! asks for meanwhile (or before a login) is answered with a reason, so that no message, file or
//! click is lost without a word.
//!
//! `Worker::run` in `matrix/mod.rs` goes from one session to the next.

use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use super::terminal_or_browser::wait_panic_abandon;
#[cfg(not(target_family = "wasm"))]
use crate::matrix::{AgentCmd, AgentEvent};
use crate::matrix::{
    BigUploadCmd, BigUploadState, BigUploadUpdate, CollectCmd, CollectEvent, DateJumpError,
    GalleryEnd, MatrixCmd, MatrixEvent, OwnProfileAction,
};
use crate::rt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ErrorRetryAction {
    Retry,
    Shutdown,
    /// The browser's page gave the worker up (a panic, a trap, a takeover): nothing more
    /// is written.
    Abandon,
    Logout,
}

/// Answers a command that reached the worker during the session-error backoff or the
/// `Client` drop fence so no user-intent command or in-flight request is dropped silently.
/// Idempotent/background commands that `LoggedIn` re-issues anyway
/// are skipped quietly without spamming toasts.
///
/// Who hears each answer, and which of them the app drops, is asked by a test in
/// `app/worker_restart/refusals.rs`. A subject whose commands are told apart here has all of them
/// in `every_command` in `matrix/home.rs`.
pub(crate) fn refuse_command_during_restart(
    command: MatrixCmd,
    events: &crate::matrix::MatrixEventTx,
) {
    match command {
        MatrixCmd::InThread { command, .. } => refuse_command_during_restart(*command, events),
        MatrixCmd::SendFiles { send, .. } => {
            let _ = events.send(MatrixEvent::FilesNotSent {
                send,
                reason: RESTARTING.to_owned(),
            });
        }
        MatrixCmd::BigUpload(BigUploadCmd::Start {
            upload, attempt, ..
        }) => {
            let _ = events.send(MatrixEvent::BigUpload(BigUploadUpdate {
                upload,
                attempt,
                state: BigUploadState::Failed(RESTARTING.to_owned()),
            }));
        }
        MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload }) => {
            let _ = events.send(MatrixEvent::BigUpload(BigUploadUpdate {
                upload,
                attempt: 0,
                state: BigUploadState::Cancelled { sent: false },
            }));
        }
        // What the app notes of big uploads and the files waiting behind them is let go:
        // a restart comes only before a login, and only the browser has big uploads.
        // The page says its notes again in full when it resumes
        // (`App::renote_big_uploads`), and a start begins with none; until then a
        // refused Cancel or SendFiles leaves the worker's notes as they were.
        MatrixCmd::BigUpload(
            BigUploadCmd::Waiting { .. }
            | BigUploadCmd::Forget { .. }
            | BigUploadCmd::Told
            | BigUploadCmd::Keep { .. },
        ) => {}
        // The whole message came back when the worker before went.
        MatrixCmd::TakeFileOut { .. } => {}
        MatrixCmd::SaveFile { file, open, .. } => {
            let _ = events.send(MatrixEvent::FileSaved {
                key: file.key,
                open,
                result: Err(RESTARTS.to_owned()),
            });
        }
        MatrixCmd::Recover { .. } => {
            let _ = events.send(MatrixEvent::RecoverResult(Err(
                RESTARTING.to_owned()
            )));
        }
        MatrixCmd::RetryDecryption { room_id, event_id } => {
            let _ = events.send(MatrixEvent::DecryptionRetried {
                room_id,
                event_id,
                result: Err(RESTARTS.to_owned()),
            });
        }
        MatrixCmd::EventByTimestamp {
            request, room_id, ..
        } => {
            let _ = events.send(MatrixEvent::DateEvent {
                request,
                room_id,
                result: Err(DateJumpError::Failed),
            });
        }
        MatrixCmd::FetchSource { request, .. } => {
            let _ = events.send(MatrixEvent::Source {
                request,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchEditHistory { request, .. } => {
            let _ = events.send(MatrixEvent::EditHistory {
                request,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchUserProfile { request, .. } => {
            let _ = events.send(MatrixEvent::UserProfile {
                request,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::ListThreads {
            room_id,
            generation,
            ..
        } => {
            let _ = events.send(MatrixEvent::ThreadsFailed {
                room_id,
                generation,
                why: RESTARTS.to_owned(),
            });
        }
        MatrixCmd::Paginate { generation, .. } => {
            let _ = events.send(MatrixEvent::PaginateFailed {
                generation,
                newer: false,
            });
        }
        // A failed page of newer messages, as any other: not the end of the slice.
        MatrixCmd::PaginateForwards { generation, .. } => {
            let _ = events.send(MatrixEvent::PaginateFailed {
                generation,
                newer: true,
            });
        }
        MatrixCmd::OpenEvent { generation, .. } => {
            let _ = events.send(MatrixEvent::JumpFailed {
                generation,
                reason: RESTARTING.to_owned(),
            });
        }
        MatrixCmd::SearchMessages { generation, .. } => {
            let _ = events.send(MatrixEvent::SearchResults {
                generation,
                hits: Vec::new(),
                done: true,
                note: Some(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::SearchUsers { generation, .. } => {
            let _ = events.send(MatrixEvent::UserSearchResults {
                generation,
                results: Vec::new(),
                more: false,
            });
        }
        MatrixCmd::SearchDirectory { generation, .. }
        | MatrixCmd::DirectoryNextPage { generation } => {
            let _ = events.send(MatrixEvent::DirectoryError {
                generation,
                message: RESTARTING.to_owned(),
            });
        }
        MatrixCmd::MeasureStores { generation } => {
            let _ = events.send(MatrixEvent::DoctorStoreSizes {
                generation,
                sizes: None,
            });
            let _ = events.send(MatrixEvent::DoctorMediaMetrics {
                generation,
                metrics: None,
            });
        }
        MatrixCmd::SetImagePackEnabledGlobally {
            room_id,
            state_key,
            enabled,
        } => {
            let _ = events.send(MatrixEvent::ImagePackGlobalResult {
                room_id,
                state_key,
                enabled,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::SetOwnDisplayName { .. } => {
            let _ = events.send(MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::DisplayName,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::SetOwnAvatar { .. } => {
            let _ = events.send(MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::Avatar,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::RemoveOwnAvatar => {
            let _ = events.send(MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::RemoveAvatar,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::ReportContent { .. } => {
            let _ = events.send(MatrixEvent::ReportResult(Err(
                RESTARTS.to_owned()
            )));
        }
        MatrixCmd::IgnoreUser { request, user_id } => {
            let _ = events.send(MatrixEvent::IgnoreResult {
                request,
                user_id,
                ignored: true,
                result: Err(RESTARTS.to_owned()),
            });
        }
        MatrixCmd::UnignoreUser { request, user_id } => {
            let _ = events.send(MatrixEvent::IgnoreResult {
                request,
                user_id,
                ignored: false,
                result: Err(RESTARTS.to_owned()),
            });
        }
        MatrixCmd::Forward { to_room_id, .. } => {
            let _ = events.send(MatrixEvent::ForwardResult {
                to_room_id,
                to_room_name: String::new(),
                result: Err("Could not forward that message: the connection restarts".to_owned()),
            });
        }
        MatrixCmd::EndPoll { .. } => {
            let why = "Could not end poll: the connection restarts";
            let _ = events.send(MatrixEvent::ActionFailed(why.to_owned()));
        }
        MatrixCmd::DeclineCall { room_id, event_id } => {
            let _ = events.send(MatrixEvent::CallDeclineResult {
                room_id,
                event_id,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::OpenCallLink { room_id } => {
            let _ = events.send(MatrixEvent::CallLink {
                room_id,
                result: Err(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchPinned { room_id } => {
            let _ = events.send(MatrixEvent::PinnedList {
                room_id,
                items: Vec::new(),
                error: Some(RESTARTING.to_owned()),
            });
        }
        MatrixCmd::FetchAudio { id, .. } => {
            let _ = events.send(MatrixEvent::AudioFetched {
                id,
                result: Err(RESTARTS.to_owned()),
            });
        }
        MatrixCmd::FetchVideo { id, .. } => {
            let _ = events.send(MatrixEvent::VideoFetched {
                id,
                result: Err(crate::video::FetchError::Failed),
            });
        }
        MatrixCmd::FetchSpeech { id, .. } => {
            let _ = events.send(MatrixEvent::SpeechFetched {
                id,
                result: Err(RESTARTING.to_owned()),
            });
        }
        #[cfg(not(target_family = "wasm"))]
        MatrixCmd::Agent(agent_cmd) => match agent_cmd {
            AgentCmd::Send { request, .. }
            | AgentCmd::Reply { request, .. }
            | AgentCmd::Edit { request, .. }
            | AgentCmd::Upload { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Sent {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Read { request, .. } | AgentCmd::Page { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Read {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Watch { room_id } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::WatchEnded {
                    room_id,
                    reason: "reconnecting to the server".to_owned(),
                }));
            }
            AgentCmd::React { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Reacted {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Find { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Found {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Fetch { request, .. } => {
                let _ = events.send(MatrixEvent::Agent(AgentEvent::Fetched {
                    request,
                    result: Err("reconnecting to the server".to_owned()),
                }));
            }
            AgentCmd::Unwatch { .. } | AgentCmd::GiveUp { .. } => {}
        },
        // A message goes back to its conversation (`App::draft_not_sent`).
        MatrixCmd::Send { send, .. } => {
            let _ = events.send(MatrixEvent::TextNotSent {
                send,
                reason: RESTARTING.to_owned(),
            });
        }
        // And a change to its message (`App::on_edit_not_sent`).
        MatrixCmd::Edit { send, .. } => {
            let _ = events.send(MatrixEvent::EditNotSent {
                send,
                reason: RESTARTING.to_owned(),
            });
        }
        MatrixCmd::Collect(cmd) => match cmd {
            CollectCmd::Archive { request, .. } => {
                let _ = events.send(MatrixEvent::Collect(CollectEvent::Archived {
                    request,
                    result: Err(RESTARTS.to_owned()),
                }));
            }
            CollectCmd::Unread { request, .. } | CollectCmd::Last { request, .. } => {
                let _ = events.send(MatrixEvent::Collect(CollectEvent::Unread {
                    request,
                    result: Err(RESTARTING.to_owned()),
                }));
            }
            CollectCmd::Gallery { request, from, .. } => {
                let _ = events.send(MatrixEvent::Collect(CollectEvent::GalleryDone {
                    request,
                    end: GalleryEnd {
                        cut: Some(crate::collect::Cut::LoadFailed),
                        from,
                    },
                    memory: None,
                }));
            }
            CollectCmd::Cancel => {}
        },
        MatrixCmd::Redact { item, .. } => {
            let _ = events.send(MatrixEvent::NotDeleted(item));
            let _ = events.send(MatrixEvent::ActionFailed(RESTARTING.to_owned()));
        }
        MatrixCmd::ToggleReaction { .. }
        | MatrixCmd::Retry { .. }
        | MatrixCmd::Discard { .. }
        | MatrixCmd::Pin { .. }
        | MatrixCmd::SendSticker { .. }
        | MatrixCmd::SendPoll { .. }
        | MatrixCmd::EditPoll { .. }
        | MatrixCmd::VotePoll { .. }
        | MatrixCmd::Join { .. }
        | MatrixCmd::MarkRead { .. }
        | MatrixCmd::SetUnread { .. }
        | MatrixCmd::MarkRoomsRead { .. }
        | MatrixCmd::Devices(_)
        | MatrixCmd::Manage(_)
        | MatrixCmd::Verification(_)
        | MatrixCmd::Keywords(_)
        | MatrixCmd::Identity(_)
        | MatrixCmd::Push(_)
        | MatrixCmd::Saved(_) => {
            let _ = events.send(MatrixEvent::ActionFailed(RESTARTING.to_owned()));
        }
        // Idempotent / background / lifecycle commands re-issued automatically on `LoggedIn`
        // (or already handled by callers).
        MatrixCmd::LoginPassword { .. }
        | MatrixCmd::LoginBrowser { .. }
        | MatrixCmd::LoginQr { .. }
        | MatrixCmd::LoginQrDigits { .. }
        | MatrixCmd::ReauthPassword { .. }
        | MatrixCmd::ReauthBrowser
        | MatrixCmd::CancelLogin
        | MatrixCmd::RetryRestore
        | MatrixCmd::Logout
        | MatrixCmd::Shutdown
        | MatrixCmd::SearchHistory { .. }
        | MatrixCmd::OpenRoom { .. }
        | MatrixCmd::OpenThread { .. }
        | MatrixCmd::CloseRoom
        | MatrixCmd::CancelOpenEvent { .. }
        | MatrixCmd::Typing { .. }
        | MatrixCmd::Previews(_)
        | MatrixCmd::WatchEdits(_)
        | MatrixCmd::NudgeSync
        | MatrixCmd::NudgeSyncAfterFocus
        | MatrixCmd::NetworkGone
        | MatrixCmd::FetchImage { .. }
        | MatrixCmd::FetchAvatar { .. }
        | MatrixCmd::FetchEmotePicture { .. }
        | MatrixCmd::FetchAnimation { .. }
        | MatrixCmd::FetchBrowserAnim { .. }
        | MatrixCmd::LinkPreview { .. }
        | MatrixCmd::EnsureEmotePacks { .. }
        | MatrixCmd::FetchMembers { .. }
        | MatrixCmd::SaveDraft { .. }
        | MatrixCmd::KeepDrafts { .. }
        | MatrixCmd::ForgetDrafts { .. }
        | MatrixCmd::CancelSearch
        | MatrixCmd::WaitedTold
        | MatrixCmd::AskQueued { .. }
        | MatrixCmd::CancelUserSearch
        | MatrixCmd::CancelDirectorySearch
        | MatrixCmd::CancelAudio
        | MatrixCmd::CancelVideo
        | MatrixCmd::CancelSpeech { .. }
        // The browser's freeze and its end: no session runs to pause, and the write fence
        // the page arms holds for the next one (`Worker::is_fenced`).
        | MatrixCmd::PauseSync
        | MatrixCmd::ResumeSync
        | MatrixCmd::Abandon => {}
    }
}

/// Waits `delay` before retrying a failed session while still honoring `Shutdown`,
/// `Logout`, and `SearchHistory` updates immediately and refusing any other queued
/// user-intent command visibly instead of dropping it silently.
pub(super) async fn wait_session_error_retry(
    commands: &mut UnboundedReceiver<MatrixCmd>,
    search_history: &mut bool,
    events: &crate::matrix::MatrixEventTx,
    delay: Duration,
) -> ErrorRetryAction {
    let retry = rt::sleep(delay);
    tokio::pin!(retry);
    loop {
        tokio::select! {
            biased;
            () = wait_panic_abandon() => return ErrorRetryAction::Abandon,
            _ = &mut retry => return ErrorRetryAction::Retry,
            command = commands.recv() => match command {
                Some(MatrixCmd::Abandon) => return ErrorRetryAction::Abandon,
                Some(MatrixCmd::Shutdown) | None => return ErrorRetryAction::Shutdown,
                Some(MatrixCmd::Logout) => return ErrorRetryAction::Logout,
                Some(MatrixCmd::SearchHistory { enabled }) => {
                    *search_history = enabled;
                }
                Some(other) => refuse_command_during_restart(other, events),
            },
        }
    }
}

/// Waits up to `timeout` until `is_alive` says no strong `Client` is left: whether none
/// is. For a logout during the drop fence, which takes no more commands.
pub(super) async fn wait_weak_client_dropped(
    is_alive: impl Fn() -> bool,
    timeout: Duration,
) -> bool {
    let deadline = crate::time::Instant::now() + timeout;
    loop {
        if !is_alive() {
            return true;
        }
        let now = crate::time::Instant::now();
        if now >= deadline {
            return false;
        }
        rt::sleep(Duration::from_millis(25).min(deadline.saturating_duration_since(now))).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FenceOutcome {
    Dropped,
    TimedOut,
    Shutdown,
    Logout,
}

/// Waits up to `timeout` for the previous `Client` (`is_alive`) to drop while continuing
/// to honor `Shutdown`, `Logout`, and `SearchHistory` immediately and refusing queued
/// user-intent commands cleanly.
pub(super) async fn wait_client_drop_fence(
    is_alive: impl Fn() -> bool,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    search_history: &mut bool,
    events: &crate::matrix::MatrixEventTx,
    timeout: Duration,
) -> FenceOutcome {
    let deadline = crate::time::Instant::now() + timeout;
    loop {
        if !is_alive() {
            return FenceOutcome::Dropped;
        }
        let now = crate::time::Instant::now();
        if now >= deadline {
            return FenceOutcome::TimedOut;
        }
        let step = Duration::from_millis(25).min(deadline.saturating_duration_since(now));
        tokio::select! {
            biased;
            // The browser's page gave the worker up: it stops, writing nothing, as at a
            // shutdown here.
            () = wait_panic_abandon() => return FenceOutcome::Shutdown,
            _ = rt::sleep(step) => {}
            command = commands.recv() => match command {
                Some(MatrixCmd::Shutdown | MatrixCmd::Abandon) | None => {
                    return FenceOutcome::Shutdown;
                }
                Some(MatrixCmd::Logout) => return FenceOutcome::Logout,
                Some(MatrixCmd::SearchHistory { enabled }) => {
                    *search_history = enabled;
                }
                Some(other) => refuse_command_during_restart(other, events),
            },
        }
    }
}

/// A message or files handed over while there is no session to send them in (before a
/// login, while one is under way, or while a failed session waits to start again) are
/// answered at once, so that they go back to their conversation (see
/// [`MatrixEvent::TextNotSent`], [`MatrixEvent::EditNotSent`], [`MatrixEvent::FilesNotSent`];
/// a big upload fails, to be tried again). Other commands are left alone: whether `command` was answered.
pub(super) fn refuse_send(
    events: &crate::matrix::MatrixEventTx,
    command: &MatrixCmd,
    reason: &str,
) -> bool {
    let inner = if let MatrixCmd::InThread { command, .. } = command {
        command.as_ref()
    } else {
        command
    };
    // Only what sends is answered; the rest waits for nothing.
    let answer = if let MatrixCmd::Send { send, .. } = inner {
        MatrixEvent::TextNotSent {
            send: *send,
            reason: reason.to_owned(),
        }
    } else if let MatrixCmd::Edit { send, .. } = inner {
        MatrixEvent::EditNotSent {
            send: *send,
            reason: reason.to_owned(),
        }
    } else if let MatrixCmd::SendFiles { send, .. } = inner {
        MatrixEvent::FilesNotSent {
            send: *send,
            reason: reason.to_owned(),
        }
    } else if let MatrixCmd::BigUpload(BigUploadCmd::Start {
        upload, attempt, ..
    }) = inner
    {
        MatrixEvent::BigUpload(BigUploadUpdate {
            upload: *upload,
            attempt: *attempt,
            state: BigUploadState::Failed(reason.to_owned()),
        })
    } else {
        return false;
    };
    let _ = events.send(answer);
    true
}

/// A draft for which there is no room among what waits for a paused tab: the app hears that it is
/// not stored, and tries again. Without an answer it would wait for one, and give the store no
/// later one of that conversation. Whether `command` was one.
pub(super) fn refuse_draft(events: &crate::matrix::MatrixEventTx, command: &MatrixCmd) -> bool {
    let (thread, inner) = if let MatrixCmd::InThread { root, command } = command {
        (Some(root.clone()), command.as_ref())
    } else {
        (None, command)
    };
    let MatrixCmd::SaveDraft { room_id, save, .. } = inner else {
        return false;
    };
    let _ = events.send(MatrixEvent::DraftNotSaved {
        room_id: room_id.clone(),
        thread,
        save: *save,
    });
    true
}

/// Why a message or files are answered as not sent when there is no session.
pub(super) const NOT_CONNECTED: &str = "Could not send: not connected";

/// Why any command is refused while a session that failed starts again: one wording for
/// all, whatever the toast it ends in.
pub(crate) const RESTARTING: &str = "Connection is restarting";

/// The same where it is the reason after a colon: "Could not save: the connection restarts".
pub(crate) const RESTARTS: &str = "the connection restarts";

/// Why a message or files are answered as not sent when they come while this tab is
/// paused (frozen) and too much waits already.
pub(super) const PAUSED_FULL: &str = "Could not send: this tab is paused";

#[cfg(test)]
mod tests;
