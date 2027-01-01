//! The Matrix side of the program, called the worker. The client of the Matrix library
//! (`matrix-sdk`), which talks to the server and reads the stores, is used in this folder and
//! nowhere else in the program. The worker draws nothing: the app sends it a [`MatrixCmd`] and
//! hears of it by a [`MatrixEvent`], and so does `matrix-rat serve` (`crate::agent`), which has no
//! screen.
//!
//! [`Worker::run`] goes from one session to the next. It opens the stored session, or waits for a
//! login (`login_screen.rs`); it works until the session ends (`session_loop.rs`); then it does
//! what that end asks for (`session_end.rs`).
//!
//! Two rules for whatever is added here:
//!
//! - One loop hears everything in a session, one thing after the other: news from the server, the
//!   app's commands, that the program closes. While it waits for one, all others wait too. So what
//!   takes time, above all an answer of the server, is not waited for in it: it is started beside
//!   it, and what it finds is sent to the app or comes back to the loop.
//! - The app waits for the answer to what it asked for. So work that owes one gives it whatever
//!   happens: `answer.rs` sees to it if the work panics, `owed.rs` if a message or a file is
//!   stopped on its way.
//!
//! The files, by what they are about:
//!
//! - **The worker itself:** `handle.rs` starts one; `login_screen.rs`, `session_loop.rs`,
//!   `session_end.rs`, `between_sessions.rs`; what differs in the browser in
//!   `terminal_or_browser.rs`.
//! - **Between the app and the worker:** `protocol.rs` has the commands and events, `home.rs` says
//!   who handles a command, `channel.rs` carries the events; `answer.rs`, `owed.rs`.
//! - **The login, and what is kept of it:** `session.rs`, `auth.rs`, `saving.rs`, `qr_login.rs`,
//!   `keep_tokens.rs`, `keyring.rs`, `stores.rs`, `cache.rs`, `media_store.rs`, `crypto_handle.rs`;
//!   the write fence in `fence.rs`; what is left of a session that ended in `ended.rs` and
//!   `waited.rs`.
//! - **The connection:** `sync_start_stop.rs`, `sync_retry.rs`, `sync_state.rs`, `requests.rs`,
//!   `sdk_error.rs`; `reason.rs` says to the user why something failed, whatever it was.
//! - **The list of rooms:** `room_list.rs`, `room_list_previews.rs`, `room_queue.rs`, `names.rs`,
//!   `latest.rs`, `first_room.rs`, `left.rs`, `still_joined.rs`, `invited.rs`, `spaces.rs`.
//! - **What is in a room:** `rooms.rs` keeps the timelines and does what is done in them,
//!   `convert.rs` makes our messages out of the library's; `threads.rs`, `paging.rs`,
//!   `receipts.rs`, `source.rs`, `asked.rs`, `media.rs`, `previews.rs`, `emotes.rs`, `calls.rs`,
//!   `moderation.rs`, `saved.rs`, `notify.rs`.
//! - **Searching and collecting:** `search.rs`, `search_history.rs`, `collect.rs`.
//! - **Sending:** `outbox/` says when a room may send, `lanes.rs` in which order; `direct.rs`,
//!   `upload.rs`, `big_upload.rs`, `drafts.rs`, `held_up.rs`, `refused_token.rs`; who gets the key
//!   of a message in `late_members.rs` and `late_devices.rs`; `unwedge.rs` mends a broken
//!   encryption with a single device, which lets keys arrive again.
//! - **Managing rooms:** `manage.rs`, `access.rs`, `levels.rs`, `creators.rs`, `invite.rs`,
//!   `directory.rs`, `bridge.rs`, `on_server.rs`.
//! - **The account and other people:** `people.rs`, `safety.rs`, `own_lists.rs`, `keywords.rs`,
//!   `push.rs`, `verify.rs`, `recovery.rs`, `own_keys.rs`, `devices.rs`, `grant.rs`, `identity.rs`,
//!   `dehydrated.rs`.
//! - **What agents ask for:** `agent.rs`.
//! - **For tests and fuzzers:** `tests.rs`, `testing.rs`, `relogin.rs`, `chaos.rs`,
//!   `many_rooms.rs`, `dehydrated_sdk.rs`, `fuzzing.rs`.

mod access;
#[cfg(not(target_family = "wasm"))]
mod agent;
mod answer;
mod asked;
mod auth;
mod between_sessions;
mod big_upload;
mod bridge;
mod cache;
mod calls;
mod channel;
// The fault proxy of the server-backed tests of network trouble.
#[cfg(all(test, not(target_family = "wasm")))]
mod chaos;
mod collect;
pub use channel::{MatrixEventRx, MatrixEventTx, matrix_event_channel};
mod convert;
mod creators;
pub(crate) mod crypto_handle;
mod dehydrated;
#[cfg(all(test, not(target_family = "wasm")))]
mod dehydrated_sdk;
mod devices;
mod direct;
mod directory;
mod drafts;
mod emotes;
mod ended;
mod fence;
mod first_room;
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) mod fuzzing;
mod grant;
mod handle;
mod held_up;
mod home;
mod identity;
mod invite;
mod invited;
mod keep_tokens;
#[cfg(not(target_family = "wasm"))]
mod keyring;
mod keywords;
mod lanes;
mod late_devices;
mod late_members;
mod latest;
mod left;
mod levels;
mod login_screen;
mod manage;
#[cfg(all(test, not(target_family = "wasm")))]
mod many_rooms;
mod media;
pub(crate) use media::BUSY_DOWNLOAD;
pub(crate) use media::Checked;
// The browser's media store; built natively for its tests.
#[cfg(any(target_family = "wasm", test))]
mod media_store;
mod moderation;
mod names;
mod notify;
mod on_server;
mod outbox;
mod owed;
mod own_keys;
mod own_lists;
mod paging;
mod people;
mod previews;
mod protocol;
mod push;
mod qr_login;
mod reach;
mod reason;
mod receipts;
mod recovery;
mod refused_token;
#[cfg(all(test, not(target_family = "wasm")))]
mod relogin;
mod requests;
mod room_list;
mod room_list_previews;
mod room_queue;
mod rooms;
mod safety;
mod saved;
mod saving;
mod sdk_error;
pub(crate) mod search;
mod search_history;
#[cfg(not(target_family = "wasm"))]
mod session;
mod session_end;
mod session_loop;
#[cfg(target_family = "wasm")]
use auth::browser as session;
#[cfg(test)]
pub(crate) use rooms::measure::sample_messages;
#[cfg(test)]
pub(crate) use session::sqlite_store_config;
mod source;
mod spaces;
mod still_joined;
mod stores;
mod sync_retry;
mod sync_start_stop;
mod sync_state;
mod terminal_or_browser;
#[cfg(test)]
mod testing;
mod threads;
mod unwedge;
mod upload;
mod verify;
pub(crate) mod waited;

#[cfg(test)]
pub use access::AllowedSpace;
#[cfg(any(test, feature = "fuzzing"))]
pub use access::KnownRules;
pub use access::{AllowLock, RoomAllow, RoomGuestAccess};
#[cfg(not(target_family = "wasm"))]
pub use agent::{
    AgentCmd, AgentEvent, FileToSend, Found, HeldFile, MAX_WATCHED as AGENT_MAX_WATCHED,
};
// For the tests of the agent channel: how much of a batch a watch is told.
#[cfg(all(test, not(target_family = "wasm")))]
pub use agent::WATCH_TAIL as AGENT_WATCH_TAIL;
pub use auth::{Hold, SecretStoreMode};
// For the login screen, which says what a server on plain http means.
pub(crate) use auth::https_or_loopback;
// For the app's tests: the longest note the login screen gets after a logout.
#[cfg(test)]
pub(crate) use auth::LOGGED_OUT_EXPIRED;
// For the browser's shell: the answer of a login by the browser, whether one is
// offered on this page, and the browser session write/panic fences.
#[cfg(target_family = "wasm")]
pub use auth::browser::{
    abandon_browser_on_panic, browser_login_offered, hand_over_oauth_answer,
    is_browser_write_fenced, is_oauth_answer, set_browser_write_fenced,
};
pub use calls::{RingingCall, checked_matrix_to_url};
pub use collect::{
    ARCHIVE_EVENTS, Archived, CollectCmd, CollectEvent, GalleryEnd, LAST_EVENTS, UnreadText,
    WalkMemory,
};
pub use dehydrated::{CatchCmd, CatchOutcome, Catching, Fetching};
pub use devices::{
    BackupUpload, DevicesCmd, DevicesEvent, ServerBackup, Session, SessionList, SessionTrust,
    SignOutOutcome,
};
pub use direct::{Attempt, DirectSend};
#[cfg(any(test, feature = "fuzzing"))]
pub use directory::PreviewJoinRule;
pub use directory::{DirectoryPage, NoPreview, PreviewMembership, PublicRoom, RoomPreview};
pub use drafts::last::LastDraft;
#[cfg(test)]
pub(crate) use drafts::without_written;
pub(crate) use drafts::{below_stored, holds};
#[cfg(any(test, feature = "fuzzing"))]
pub use emotes::EmotePack;
pub(crate) use emotes::clean_shortcode;
pub use emotes::{CustomEmoji, EmoteCatalog, MAX_SHORTCODE_LEN, StickerItem, is_valid_mxc};
use ended::Ended;
#[cfg(any(test, feature = "fuzzing"))]
pub use grant::CodeData;
pub use grant::{GrantEnd, GrantStep, GrantSupport};
pub use held_up::{HeldUp, NotSent};
pub use identity::{IdentityCmd, IdentityEvent, OWN_REPLACED, Watch as IdentityWatch};
#[cfg(test)]
pub use invite::IdentityKey;
pub use invite::{Doubt, InviteFailed, LOOK as PAST_LOOK, PastMessages, PastShared};
pub use recovery::{Recovered, RecoveryKey, RecoveryOutcome};
// For `crate::logsafe`, which turns it into a word for the log.
#[cfg(not(target_family = "wasm"))]
pub(crate) use keyring::KeyringError;
pub use keywords::{KeywordsCmd, KeywordsEvent, MAX_KEYWORDS, shown_keywords};
pub use lanes::{Step as LaneStep, Waiting};
#[cfg(any(test, feature = "fuzzing"))]
pub use manage::RoomSettingsPower;
pub use manage::{
    Change, ManageCmd, ManageEvent, MemberRole, NotifyLevel, PermissionsEdit, RoomDetails,
    RoomHistory, RoomImagePackInfo, RoomJoinRule, RoomKnockRequest, RoomMember, RoomPermissions,
    RoomRetention,
};
pub(crate) use names::UNNAMED_ROOM;
pub use notify::{FRESH as NOTICE_FRESH, Notice};
pub use push::{PushCmd, PushEvent};
pub use qr_login::{Left, QrLoginEnd, QrLoginStep};
// For `crate::logsafe` too.
pub(crate) use big_upload::noted_name;
pub use big_upload::{BigUploadCmd, BigUploadState, BigUploadUpdate, Interrupted, WaitingFile};
pub use own_keys::OwnKeys;
pub(crate) use paging::PageError;
pub use people::{
    Membership, OwnProfile, OwnProfileAction, UserProfile, UserSharedRoom, UserVerifyStatus,
    fallback_localpart,
};
pub use rooms::noted::NotedEdit;
pub use saved::{MAX_FETCH as SAVED_MAX_FETCH, SavedCmd, SavedEvent};
#[cfg(target_family = "wasm")]
pub(crate) use sdk_error::CopiedError;
pub use search::SearchHit;
pub use search_history::HistoryRun;
// For the log's word for it (`crate::logsafe`).
#[cfg(not(target_family = "wasm"))]
pub(crate) use session::PlainHttp;
pub use session::{ReauthKind, ReauthTarget};
#[cfg(any(test, feature = "fuzzing"))]
pub use source::EditVersion;
pub use source::{
    EDIT_HISTORY_BUDGET, EditHistory, EditHistoryStop, EventSource, MAX_EDIT_PAGES,
    MAX_EDIT_VERSIONS, ReactionSenders, SOURCE_MAX, SourceKind,
};
pub use spaces::{SpaceChild, SpaceDetails, SpaceEdit, SpaceSummary};
pub use threads::ThreadPage;
pub use upload::OutgoingFile;
// For the app, which does not record yet: so far only tests make one.
pub use upload::VoiceMeta;
pub use verify::{
    Answer, BackupStatus, DeviceTrust, Identity, SET_UP_ELSEWHERE, SasEmoji, Security,
    SetUpOutcome, THIS_DEVICE_FIRST, VerifyCmd, VerifyStage, VerifyUpdate,
};
pub use waited::{Queued, Unsent, Waited};

#[cfg(test)]
pub(crate) use between_sessions::{RESTARTING, RESTARTS, refuse_command_during_restart};
#[cfg(not(target_family = "wasm"))]
pub use handle::ActiveClientSlot;
use handle::LIST_PATIENCE;
#[cfg(target_family = "wasm")]
pub use handle::has_active_worker;
#[cfg(test)]
pub(crate) use handle::spawn;
#[cfg(test)]
pub(crate) use handle::spawn_app;
pub use handle::{MatrixHandle, WorkerOptions, spawn_with};
#[cfg(test)]
use handle::{SUPERVISOR_CLOSE_MOST, until_answers_given};
#[cfg(test)]
pub(crate) use home::tests::every_command;
use login_screen::LoginNext;
use owed::{Owed, STOPPED};
pub use protocol::{
    DateJumpError, DetachedTimeline, MatrixCmd, MatrixEvent, RecoveryStatus, Retried, RoomCategory,
    RoomSummary, Secret, SyncStatus, SyncTrouble, UserMatch,
};
use sdk_error::SdkResult;
pub use sync_start_stop::SYNC_STALL;
use terminal_or_browser::{
    browser_login_back, is_browser_panic_abandoned_any, is_browser_write_fenced_any,
    wait_panic_abandon,
};

use tokio::sync::mpsc::UnboundedReceiver;

use crate::paths::Paths;

/// The path of a folder for a test, with `name` in it: another one with each call. A store
/// that was let go of closes its files a moment later, and one that is opened in the same
/// folder meanwhile reads what the other is just writing (a round of a loop after another).
#[cfg(test)]
pub(crate) fn test_folder(name: &str) -> std::path::PathBuf {
    static NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let number = NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("matrix-rat-{name}-{}-{number}", std::process::id());
    std::env::temp_dir().join(name)
}

/// Unique prefix for a newly built SDK timeline so item ids never repeat across timelines.
pub(super) fn next_timeline_prefix() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("t{n}-")
}

enum PendingAuth {
    Fresh {
        reason: Option<String>,
    },
    /// The saved session could not be opened: the login screen offers to try again.
    Blocked(auth::Blocked),
    Reauth {
        target: ReauthTarget,
        passphrase: String,
        in_keyring: bool,
        /// See [`session::RestoreOutcome::NeedReauth`].
        keyring_profile: Option<String>,
        reason: String,
        /// The client of the session that just ended softly: closed, not for good, and
        /// the SDK's own tasks may hold it a while longer. A logout from the form closes
        /// its search index through that hold before the folders go.
        held: Option<matrix_sdk::WeakClient>,
    },
}

struct Worker {
    paths: Paths,
    /// `search_history` follows [`MatrixCmd::SearchHistory`], in a session and out.
    options: WorkerOptions,
    commands: UnboundedReceiver<MatrixCmd>,
    events: crate::matrix::MatrixEventTx,
    fenced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fence_notify: std::sync::Arc<tokio::sync::Notify>,
    /// Whether the fence is up, for everyone who waits for it with an [`fence::Unfenced`].
    fence_is_up: tokio::sync::watch::Sender<bool>,
    /// The session that the server ended last.
    ended: Ended,
    #[cfg(not(target_family = "wasm"))]
    client_slot: ActiveClientSlot,
}

impl Worker {
    fn is_fenced(&self) -> bool {
        self.fenced.load(std::sync::atomic::Ordering::SeqCst) || is_browser_write_fenced_any()
    }

    /// The worker is abandoned: nothing of it may write any more, nor send.
    fn put_fence_up(&self) {
        fence::put_up(&self.fenced, &self.fence_is_up);
    }

    fn emit(&self, event: MatrixEvent) {
        let _ = self.events.send(event);
    }

    async fn run(mut self) {
        let mut pending: Option<PendingAuth> = None;
        loop {
            if is_browser_panic_abandoned_any() {
                return;
            }
            let auth = match pending.take() {
                Some(step) => Some(step),
                None => {
                    // The restore registers its `Client` in the slot as soon as it is
                    // built, so the drop fence sees it even if what follows fails.
                    #[cfg(not(target_family = "wasm"))]
                    let restoring = session::restore_tracked(
                        &self.paths,
                        &self.options,
                        Some(&self.client_slot),
                    );
                    #[cfg(target_family = "wasm")]
                    let restoring = session::restore(&self.paths, &self.options);
                    let restored = tokio::select! {
                        biased;
                        () = wait_panic_abandon() => return,
                        outcome = restoring => outcome,
                    };
                    match restored {
                        session::RestoreOutcome::Restored(active) => {
                            let res = self.run_active_session(active, None, &mut pending).await;
                            if !res {
                                return;
                            }
                            continue;
                        }
                        // A login by the browser that came back.
                        #[cfg(target_family = "wasm")]
                        session::RestoreOutcome::LoggedIn { session, notice } => {
                            self.emit(MatrixEvent::NewLogin);
                            if !self.run_active_session(session, notice, &mut pending).await {
                                return;
                            }
                            continue;
                        }
                        // A session restored with something to say.
                        session::RestoreOutcome::Running { session, notice } => {
                            if !self.run_active_session(session, notice, &mut pending).await {
                                return;
                            }
                            continue;
                        }
                        session::RestoreOutcome::NoSession => {
                            Some(PendingAuth::Fresh { reason: None })
                        }
                        session::RestoreOutcome::NeedReauth {
                            target,
                            passphrase,
                            in_keyring,
                            keyring_profile,
                            reason,
                        } => Some(PendingAuth::Reauth {
                            target,
                            passphrase,
                            in_keyring,
                            keyring_profile,
                            reason: reason.unwrap_or_else(|| {
                                "Your previous session expired. Log in again to keep this device and its verification.".to_owned()
                            }),
                            held: None,
                        }),
                        session::RestoreOutcome::Blocked(blocked) => {
                            Some(PendingAuth::Blocked(blocked))
                        }
                        #[cfg(target_family = "wasm")]
                        session::RestoreOutcome::Note(note) => {
                            Some(PendingAuth::Fresh { reason: Some(note) })
                        }
                    }
                }
            };

            let (active, post_notice) = match auth {
                Some(PendingAuth::Fresh { reason }) => {
                    self.emit(MatrixEvent::NeedLogin { reason });
                    let first = browser_login_back(&self.events, false);
                    match self.wait_for_login(None, None, None, first).await {
                        None => return,
                        Some(LoginNext::Session(active, notice)) => (*active, notice),
                        Some(LoginNext::Retry) => continue,
                    }
                }
                Some(PendingAuth::Blocked(blocked)) => {
                    let hold = blocked.hold;
                    self.emit(MatrixEvent::Blocked {
                        hold,
                        reason: blocked.reason,
                    });
                    // No login on a newer matrix-rat's profile: what a login by the
                    // browser left for the login screen stays for the build that opens it.
                    let first = if hold == Hold::Newer {
                        None
                    } else {
                        browser_login_back(&self.events, false)
                    };
                    match self.wait_for_login(None, None, Some(hold), first).await {
                        None => return,
                        Some(LoginNext::Session(active, notice)) => (*active, notice),
                        // The restore again, from the start.
                        Some(LoginNext::Retry) => continue,
                    }
                }
                Some(PendingAuth::Reauth {
                    target,
                    passphrase,
                    in_keyring,
                    keyring_profile,
                    reason,
                    held,
                }) => {
                    self.emit(MatrixEvent::NeedReauth {
                        target: target.clone(),
                        reason,
                    });
                    // After it (the screen starts its session anew): the form's "Log out"
                    // deletes these too, and says so.
                    let earlier = session::own_earlier_stores(&self.paths, &target.user_id).await;
                    self.emit(MatrixEvent::EarlierStores(earlier));
                    // And what waits to be sent. (A daemon has no form.)
                    if self.options.take_waited {
                        let (paths, events) = (&self.paths, &self.events);
                        Queued::tell_of_ended(paths, &passphrase, &self.fenced, events).await;
                    }
                    let first = browser_login_back(&self.events, true);
                    match self
                        .wait_for_login(
                            Some((target, passphrase, in_keyring, keyring_profile)),
                            held,
                            None,
                            first,
                        )
                        .await
                    {
                        None => return,
                        Some(LoginNext::Session(active, notice)) => (*active, notice),
                        Some(LoginNext::Retry) => continue,
                    }
                }
                None => unreachable!(),
            };
            // Every way to here is a login.
            self.emit(MatrixEvent::NewLogin);
            if !self
                .run_active_session(active, post_notice, &mut pending)
                .await
            {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests;
