//! The Matrix side of the app. Everything that talks to the SDK lives in this module and
//! runs on its own task; the UI only sees [`MatrixCmd`] and [`MatrixEvent`].

mod access;
#[cfg(not(target_family = "wasm"))]
mod agent;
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
mod own_keys;
mod own_lists;
mod paging;
mod people;
mod previews;
mod protocol;
mod push;
mod qr_login;
mod receipts;
mod recovery;
mod refused_token;
#[cfg(all(test, not(target_family = "wasm")))]
mod relogin;
mod requests;
mod room_list;
mod room_list_previews;
mod rooms;
mod safety;
mod saved;
mod saving;
mod sdk_error;
pub(crate) mod search;
mod search_history;
#[cfg(not(target_family = "wasm"))]
mod session;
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
mod threads;
mod unwedge;
mod upload;
mod verify;
pub(crate) mod waited;
use stores::measure_stores;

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
pub use directory::{DirectoryPage, PreviewMembership, PublicRoom, RoomPreview};
pub use drafts::last::LastDraft;
pub(crate) use drafts::{below_stored, holds};
#[cfg(any(test, feature = "fuzzing"))]
pub use emotes::EmotePack;
pub(crate) use emotes::clean_shortcode;
pub use emotes::{CustomEmoji, EmoteCatalog, MAX_SHORTCODE_LEN, StickerItem, is_valid_mxc};
use ended::Ended;
use fence::Unfenced;
#[cfg(any(test, feature = "fuzzing"))]
pub use grant::CodeData;
pub use grant::{GrantEnd, GrantStep, GrantSupport};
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
pub use saved::{MAX_FETCH as SAVED_MAX_FETCH, SavedCmd, SavedEvent};
#[cfg(target_family = "wasm")]
pub(crate) use sdk_error::CopiedError;
use sdk_error::SdkResult;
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

use between_sessions::{
    ErrorRetryAction, FenceOutcome, NOT_CONNECTED, PAUSED_FULL, refuse_send,
    wait_client_drop_fence, wait_session_error_retry,
};
#[cfg(not(target_family = "wasm"))]
pub use handle::ActiveClientSlot;
use handle::LIST_PATIENCE;
#[cfg(target_family = "wasm")]
pub use handle::has_active_worker;
#[cfg(test)]
pub use handle::spawn;
#[cfg(test)]
pub(crate) use handle::spawn_app;
pub use handle::{MatrixHandle, WorkerOptions, spawn_with};
#[cfg(test)]
use handle::{SUPERVISOR_CLOSE_MOST, until_answers_given};
use keep_tokens::{
    TOKENS_RETRY, TokenSave, TokenWrites, keep_tokens_saved_with_initial, save_unless_fenced,
};
pub use protocol::{
    DateJumpError, DetachedTimeline, MatrixCmd, MatrixEvent, RecoveryStatus, Retried, RoomCategory,
    RoomSummary, Secret, SyncStatus, SyncTrouble, UserMatch,
};
use room_list::{
    Came, RoomsDue, SpacesSummarizer, read_for_the_list, room_list_entries, summarize,
};
use room_list_previews::Previews;
pub use sync_start_stop::SYNC_STALL;
use sync_start_stop::{
    SYNC_FOCUS_STALE, SYNC_NUDGE_STALE, SYNC_REPAIR_TIMEOUT, SYNC_START_TIMEOUT, SYNC_STOP_TIMEOUT,
    SyncOpRunner, SyncStarted, SyncStopGuard, restart_stalled, restarts_stalled, run_nudge_restart,
    should_restart_running_sync, start_sync, stop_for_pause, stop_sync, wait_sync_not_running,
};
use sync_state::{
    caught_up_in, event_cache_failed, list_states, recovery_status, sync_states, sync_status,
    sync_why, token_rejected,
};
use terminal_or_browser::{
    before_logout, browser_login_back, close_held_index_for_good, end_session,
    end_session_for_good, is_browser_panic_abandoned_any, is_browser_write_fenced_any,
    keep_note_over_reload, wait_panic_abandon,
};

use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::{StreamExt, pin_mut};
use matrix_sdk::{Client, SessionChange};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;
use matrix_sdk_ui::sync_service::{State, SyncService};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use self::home::Home;
use crate::paths::Paths;
use crate::rt;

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

/// What came of waiting on the login screen.
enum LoginNext {
    /// A login: its session, and a note for the user if there is one.
    Session(Box<session::ActiveSession>, Option<String>),
    /// "Try again" after a start that could not open the saved session.
    Retry,
}

/// Said when a login is asked for on a start blocked by a newer matrix-rat's session.
const NEWER_NO_LOGIN: &str = "This profile was last used by a newer matrix-rat: use that \
     version (or a newer one). This one changes nothing here.";

enum SessionEnd {
    Shutdown,
    /// Session ownership was lost (takeover after freeze or fatal JS trap): exit without
    /// writing drafts, uploads, tokens, or search-dir pruning (`H1` / `M1`).
    Abandoned,
    /// The server no longer accepts our token.
    Expired,
    /// The server rejected the token with `soft_logout = true`; keep device & store.
    SoftLogout,
    /// The user asked to log out.
    LoggedOut,
}

/// What a change of the session means for it: `Some` ends it. Once the client has
/// dropped its end of the changes, they are not listened to any more (`open` turns
/// false): a closed channel answers at once, every time, and the session's loop would
/// spin.
fn on_session_change(
    change: Result<SessionChange, tokio::sync::broadcast::error::RecvError>,
    open: &mut bool,
) -> Option<SessionEnd> {
    use tokio::sync::broadcast::error::RecvError;
    match change {
        Ok(SessionChange::UnknownToken(info)) => {
            tracing::warn!(
                soft_logout = info.soft_logout,
                "the server no longer accepts this session"
            );
            Some(if info.soft_logout {
                SessionEnd::SoftLogout
            } else {
                SessionEnd::Expired
            })
        }
        // Saving is the token saver's job.
        Ok(SessionChange::TokensRefreshed) | Err(RecvError::Lagged(_)) => None,
        Err(RecvError::Closed) => {
            *open = false;
            None
        }
    }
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
    /// Whether the fence is up, for everyone who waits for it with an [`Unfenced`].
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

    /// Runs one authenticated session to completion. Returns `false` if the worker should stop.
    async fn run_active_session(
        &mut self,
        active: session::ActiveSession,
        post_notice: Option<String>,
        pending: &mut Option<PendingAuth>,
    ) -> bool {
        self.run_active_session_with_delays(
            active,
            post_notice,
            pending,
            Duration::from_secs(5),
            Duration::from_secs(3),
        )
        .await
    }

    async fn run_active_session_with_delays(
        &mut self,
        active: session::ActiveSession,
        post_notice: Option<String>,
        pending: &mut Option<PendingAuth>,
        retry_delay: Duration,
        fence_timeout: Duration,
    ) -> bool {
        #[cfg(not(target_family = "wasm"))]
        self.client_slot.set(&active.client);
        self.ended = Ended::default();
        // Rooms left in this session, which a late sync answer must not bring back.
        let left = left::LeftRooms::default();
        let token_writes = TokenWrites::default();
        let outcome = self
            .run_session(&active, post_notice, &left, &token_writes)
            .await;
        // Before the session file is marked, forgotten, deleted or read again below.
        token_writes.end().await;
        match outcome {
            Ok(SessionEnd::Shutdown) => {
                let joined = search::joined_room_ids(&active.client, &left);
                drop(active);
                search::prune_search_dir_off_loop(&self.paths.search_dir(), joined).await;
                return false;
            }
            Ok(SessionEnd::Abandoned) => {
                drop(active);
                return false;
            }
            Ok(SessionEnd::SoftLogout) => {
                self.ended.note(&active);
                let (auth, marked) = self.end_soft_logout(active, &left).await;
                self.ended.gives_drafts = marked;
                *pending = Some(auth);
            }
            Ok(SessionEnd::Expired) => {
                self.ended.note(&active);
                let target = active.target.clone();
                end_session_for_good(&self.paths, active).await;
                self.ended.gives_drafts = session::forget(&self.paths, Some(&target)).await;
                *pending = Some(PendingAuth::Fresh {
                    reason: Some("Your session has expired. Please log in again.".to_owned()),
                });
            }
            Ok(SessionEnd::LoggedOut) => return self.log_out(active, pending).await,
            Err(err) => {
                let target = active.target.clone();
                // Track a weak handle to the outgoing `Client` on BOTH native and wasm32
                // so the A4-4 retry path never opens a second `Client` over the same
                // SQLite/IndexedDB stores while a stuck `SyncService` task still holds a
                // strong clone.
                let weak_client = active.client.downgrade();
                tracing::error!(why = %crate::logsafe::kind_any(&err), "session failed");
                self.emit(MatrixEvent::SessionRestarting);
                self.emit(MatrixEvent::Error(format!("{err:#}")));
                // Keep the session on disk: this may be a temporary problem.
                // Try again shortly, unless told to stop or log out first (`A4-4`). The
                // session is closed once that is known, and always before its stores are
                // touched again: for good before a logout deletes them, as at any logout.
                if is_browser_panic_abandoned_any() {
                    drop(active);
                    return false;
                }
                match wait_session_error_retry(
                    &mut self.commands,
                    &mut self.options.search_history,
                    &self.events,
                    retry_delay,
                )
                .await
                {
                    ErrorRetryAction::Retry => {
                        end_session(&self.paths, active).await;
                        // Never open a second `Client` on the same SingleProcess SQLite /
                        // IndexedDB stores if an old background task still holds a strong
                        // clone. Keep polling commands during the fence so `Shutdown`/`Logout`
                        // take effect immediately.
                        match wait_client_drop_fence(
                            || weak_client.get().is_some(),
                            &mut self.commands,
                            &mut self.options.search_history,
                            &self.events,
                            fence_timeout,
                        )
                        .await
                        {
                            FenceOutcome::Dropped => {}
                            FenceOutcome::Shutdown => return false,
                            FenceOutcome::Logout => {
                                // Closed already, but not for good.
                                close_held_index_for_good(
                                    &self.paths,
                                    &weak_client,
                                    Duration::from_secs(3),
                                )
                                .await;
                                session::clear(&self.paths, Some(&target)).await;
                                keep_note_over_reload(auth::LOGGED_OUT_UNTOLD);
                                self.emit(MatrixEvent::LoggedOut);
                                *pending = Some(PendingAuth::Fresh {
                                    reason: Some(auth::LOGGED_OUT_UNTOLD.to_owned()),
                                });
                            }
                            FenceOutcome::TimedOut => {
                                tracing::error!(
                                    "previous Client still alive after session error; refusing to open a second Client on the same stores"
                                );
                                self.emit(MatrixEvent::WorkerNeedsRestart);
                                return false;
                            }
                        }
                    }
                    ErrorRetryAction::Shutdown => {
                        end_session(&self.paths, active).await;
                        return false;
                    }
                    ErrorRetryAction::Abandon => {
                        drop(active);
                        return false;
                    }
                    ErrorRetryAction::Logout => {
                        end_session_for_good(&self.paths, active).await;
                        session::clear(&self.paths, Some(&target)).await;
                        keep_note_over_reload(auth::LOGGED_OUT_UNTOLD);
                        self.emit(MatrixEvent::LoggedOut);
                        *pending = Some(PendingAuth::Fresh {
                            reason: Some(auth::LOGGED_OUT_UNTOLD.to_owned()),
                        });
                    }
                }
            }
        }
        true
    }

    /// Whether the session is this page's, asked right before what cannot be taken back. While
    /// the write fence is up (the page is frozen) nobody knows, and this waits for what the
    /// page says once it runs again: that the fence is down, or that another tab has the
    /// session. A page that ends before that leaves the session alone.
    async fn session_is_ours(&mut self) -> bool {
        while self.is_fenced() {
            let next = tokio::select! {
                () = wait_panic_abandon() => return false,
                next = self.commands.recv() => next,
            };
            if matches!(next, Some(MatrixCmd::Abandon | MatrixCmd::Shutdown) | None) {
                return false;
            }
        }
        true
    }

    /// The user's logout, once the session's work has stopped: at the server, then here, and
    /// neither for a session that another tab has taken over. Returns `false` if the worker
    /// should stop, as [`Self::run_active_session`].
    async fn log_out(
        &mut self,
        active: session::ActiveSession,
        pending: &mut Option<PendingAuth>,
    ) -> bool {
        if !self.session_is_ours().await {
            drop(active);
            return false;
        }
        let target = active.target.clone();
        let mut reason = None;
        before_logout(&self.paths, &target).await;
        // Tell the server, but log out here even if it cannot be reached.
        match rt::timeout(Duration::from_secs(10), active.client.logout()).await {
            Ok(Ok(())) => {}
            outcome => {
                let why = match &outcome {
                    Ok(Err(err)) => crate::logsafe::kind(err),
                    _ => crate::logsafe::TIMED_OUT,
                };
                tracing::warn!(%why, "could not log out on the server");
                reason = Some(auth::LOGGED_OUT_UNTOLD.to_owned());
            }
        }
        // Closed before they are deleted: what still used them would make a
        // database again in the folder being deleted, or a room's index.
        end_session_for_good(&self.paths, active).await;
        session::clear(&self.paths, Some(&target)).await;
        if let Some(note) = &reason {
            keep_note_over_reload(note);
        }
        self.emit(MatrixEvent::LoggedOut);
        *pending = Some(PendingAuth::Fresh { reason });
        true
    }

    /// A session the server ended softly (its device may log in again): recorded as
    /// such, closed (not for good: a login again opens its stores again), and the
    /// folders of the rooms it left pruned from the search index; then what the
    /// re-authenticate form waits with, and whether it could be recorded.
    async fn end_soft_logout(
        &self,
        active: session::ActiveSession,
        left: &left::LeftRooms,
    ) -> (PendingAuth, bool) {
        let target = active.target.clone();
        let passphrase = active.passphrase.clone();
        let in_keyring = active.in_keyring;
        let keyring_profile = active.keyring_profile.clone().filter(|_| in_keyring);
        let marked = session::mark_soft_logout(&self.paths, &active).await;
        if let Err(err) = &marked {
            tracing::warn!(why = %crate::logsafe::kind_any(err), "could not record soft logout state");
        }
        // (A page that may not write any more records nothing, and that is no error.)
        let marked = marked.is_ok() && !self.is_fenced();
        let joined = search::joined_room_ids(&active.client, left);
        let held = active.client.downgrade();
        end_session(&self.paths, active).await;
        search::prune_search_dir_off_loop(&self.paths.search_dir(), joined).await;
        let auth = PendingAuth::Reauth {
            target,
            passphrase,
            in_keyring,
            keyring_profile,
            reason: "Your session expired (soft logout). Log in again to keep this device and its verification.".to_owned(),
            held: Some(held),
        };
        (auth, marked)
    }

    /// Handles login (and soft-logout re-authentication) commands until one succeeds,
    /// starting with `first` if given (the browser's login started again by itself).
    /// Returns the active session and any non-fatal warning notice, or (after a start
    /// that was `blocked`) the user's "Try again"; `None` means shut down. A start
    /// blocked by a newer matrix-rat's session takes no login: it would set that aside.
    /// It waits on the login screen (or the re-authenticate form, with `reauth`, and the
    /// client of the session that ended softly, `held`) for a login, or what else ends
    /// the wait.
    async fn wait_for_login(
        &mut self,
        mut reauth: Option<(ReauthTarget, String, bool, Option<String>)>,
        held: Option<matrix_sdk::WeakClient>,
        blocked: Option<Hold>,
        mut first: Option<MatrixCmd>,
    ) -> Option<LoginNext> {
        let Worker {
            paths,
            options,
            commands,
            events,
            fenced,
            ended,
            #[cfg(not(target_family = "wasm"))]
            client_slot,
            ..
        } = self;
        loop {
            if is_browser_panic_abandoned_any() {
                return None;
            }
            let next = match first.take() {
                Some(request) => request,
                None => tokio::select! {
                    biased;
                    () = wait_panic_abandon() => return None,
                    cmd = commands.recv() => cmd?,
                },
            };
            let request = match next {
                MatrixCmd::Shutdown | MatrixCmd::Abandon => return None,
                // The setting holds for the next session.
                MatrixCmd::SearchHistory { enabled } => {
                    options.search_history = enabled;
                    continue;
                }
                MatrixCmd::RetryRestore if blocked.is_some() => return Some(LoginNext::Retry),
                MatrixCmd::LoginPassword { .. }
                | MatrixCmd::LoginBrowser { .. }
                | MatrixCmd::LoginQr { .. }
                | MatrixCmd::ReauthPassword { .. }
                | MatrixCmd::ReauthBrowser
                    if blocked == Some(Hold::Newer) =>
                {
                    let _ = events.send(MatrixEvent::LoginFailed(NEWER_NO_LOGIN.to_owned()));
                    continue;
                }
                // It is not dropped when it is stopped, as the others are: it may have a
                // device to log out and a folder to delete.
                #[cfg(not(target_family = "wasm"))]
                MatrixCmd::LoginQr {
                    request,
                    homeserver,
                } if reauth.is_none() => {
                    match log_in_by_code(
                        paths,
                        options,
                        commands,
                        events,
                        client_slot,
                        request,
                        &homeserver,
                    )
                    .await
                    {
                        ByCode::LoggedIn(active) => {
                            client_slot.set(&active.client);
                            return Some(LoginNext::Session(active, None));
                        }
                        ByCode::Ended => continue,
                        ByCode::Closing => return None,
                    }
                }
                // Not in the browser app, and not to renew a session: it makes a new
                // device.
                MatrixCmd::LoginQr { request, .. } => {
                    let step = QrLoginStep::Ended {
                        end: QrLoginEnd::NotOffered,
                        left: Left::Nothing,
                    };
                    let _ = events.send(MatrixEvent::LoginQr { request, step });
                    continue;
                }
                request @ (MatrixCmd::LoginPassword { .. }
                | MatrixCmd::LoginBrowser { .. }
                | MatrixCmd::ReauthPassword { .. }
                | MatrixCmd::ReauthBrowser) => request,
                // "Log out" on the re-authenticate form: the session that waits for a
                // login again goes, here only (its token no longer works, so the server
                // cannot be told); then the login screen, as after any logout.
                MatrixCmd::Logout => {
                    if let Some((target, ..)) = reauth.take() {
                        // It was closed, but not for good: its search index is closed
                        // before the folders go, through what may still hold its client.
                        if let Some(held) = &held {
                            close_held_index_for_good(paths, held, Duration::from_secs(3)).await;
                        }
                        session::clear(paths, Some(&target)).await;
                        *ended = Ended::default();
                        keep_note_over_reload(auth::LOGGED_OUT_EXPIRED);
                        let _ = events.send(MatrixEvent::LoggedOut);
                        let _ = events.send(MatrixEvent::NeedLogin {
                            reason: Some(auth::LOGGED_OUT_EXPIRED.to_owned()),
                        });
                    }
                    continue;
                }
                // A message or files: there is no session to send them in, and they
                // go back to their conversation.
                command @ (MatrixCmd::Send { .. }
                | MatrixCmd::Edit { .. }
                | MatrixCmd::SendFiles { .. }
                | MatrixCmd::BigUpload(BigUploadCmd::Start { .. })
                | MatrixCmd::InThread { .. }) => {
                    refuse_send(events, &command, NOT_CONNECTED);
                    continue;
                }
                MatrixCmd::KeepDrafts { user_id, drafts } => {
                    let places = ended.keep(paths, &user_id, drafts, fenced).await;
                    if places.is_empty() {
                        continue;
                    }
                    let _ = events.send(MatrixEvent::DraftsKept { user_id, places });
                    // What the form's "Log out" loses was counted before the store had these.
                    if let Some((_, passphrase, ..)) =
                        reauth.as_ref().filter(|_| options.take_waited)
                    {
                        Queued::tell_of_ended(paths, passphrase, fenced, events).await;
                    }
                    continue;
                }
                // No login is under way that they could be for, and nothing to try again.
                MatrixCmd::CancelLogin
                | MatrixCmd::LoginQrDigits { .. }
                | MatrixCmd::RetryRestore => continue,
                // Anything else was meant for a session that has ended.
                command => {
                    if command.home() == Home::Login {
                        command.has_no_arm();
                    }
                    continue;
                }
            };
            // A copy: the setting may change while the login goes on.
            let login_options = *options;
            // Thin adapter for `session::login_browser` / `reauth_browser` (keeps
            // `session.rs` and `auth/browser.rs` untouched while forwarding the single
            // `BrowserLoginUrl` event onto the coalescing `MatrixEventTx`).
            let (oauth_tx, oauth_rx) = unbounded_channel::<MatrixEvent>();
            let saving = saving::Saving::default();
            let login = async {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "filtered to login and reauth commands immediately above"
                )]
                match &request {
                    MatrixCmd::LoginPassword {
                        homeserver,
                        username,
                        password,
                    } => {
                        #[cfg(not(target_family = "wasm"))]
                        let s = session::login_password_tracked(
                            paths,
                            homeserver,
                            username,
                            password,
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let s = session::login_password(
                            paths,
                            homeserver,
                            username,
                            password,
                            &login_options,
                            &saving,
                        )
                        .await?;
                        Ok((s, None))
                    }
                    MatrixCmd::LoginBrowser { homeserver } => {
                        #[cfg(not(target_family = "wasm"))]
                        let s = session::login_browser_tracked(
                            paths,
                            homeserver,
                            &oauth_tx,
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let s =
                            session::login_browser(paths, homeserver, &oauth_tx, &login_options)
                                .await?;
                        Ok((s, None))
                    }
                    MatrixCmd::ReauthPassword { password } => {
                        let Some((target, passphrase, in_keyring, keyring_profile)) =
                            reauth.as_ref()
                        else {
                            anyhow::bail!(
                                "session is not awaiting re-authentication; please log in again"
                            );
                        };
                        #[cfg(not(target_family = "wasm"))]
                        let outcome = session::reauth_password_tracked(
                            paths,
                            target,
                            password,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let outcome = session::reauth_password(
                            paths,
                            target,
                            password,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            &saving,
                        )
                        .await?;
                        let notice = (!outcome.kept_device).then(|| {
                            "Server issued a new device ID; started a fresh local store.".to_owned()
                        });
                        Ok((outcome.session, notice))
                    }
                    MatrixCmd::ReauthBrowser => {
                        let Some((target, passphrase, in_keyring, keyring_profile)) =
                            reauth.as_ref()
                        else {
                            anyhow::bail!(
                                "session is not awaiting re-authentication; please log in again"
                            );
                        };
                        #[cfg(not(target_family = "wasm"))]
                        let outcome = session::reauth_browser_tracked(
                            paths,
                            target,
                            &oauth_tx,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                            Some(client_slot),
                            &saving,
                        )
                        .await?;
                        #[cfg(target_family = "wasm")]
                        let outcome = session::reauth_browser(
                            paths,
                            target,
                            &oauth_tx,
                            passphrase,
                            *in_keyring,
                            keyring_profile.as_deref(),
                            &login_options,
                        )
                        .await?;
                        let notice = (!outcome.kept_device).then(|| {
                            "Server issued a new device ID; started a fresh local store.".to_owned()
                        });
                        Ok((outcome.session, notice))
                    }
                    _ => unreachable!("filtered above"),
                }
            };
            let through = saving::see_through(
                login,
                &saving,
                saving::CLOSING_MOST,
                oauth_rx,
                commands,
                events,
                options,
            );
            match through.await {
                saving::Through::Ended(Ok((active, notice))) => {
                    #[cfg(not(target_family = "wasm"))]
                    client_slot.set(&active.client);
                    return Some(LoginNext::Session(Box::new(active), notice));
                }
                saving::Through::Ended(Err(err)) => {
                    tracing::warn!(why = %crate::logsafe::kind_any(&err), "login failed");
                    let _ = events.send(MatrixEvent::LoginFailed(saving.words(&err)));
                }
                // By the user: nothing to report.
                saving::Through::Stopped => {}
                saving::Through::Closing(saved) => {
                    // It is there at the next start.
                    if let Some((active, _)) = saved {
                        end_session(paths, active).await;
                    }
                    return None;
                }
            }
        }
    }

    async fn run_session(
        &mut self,
        active: &session::ActiveSession,
        post_notice: Option<String>,
        left: &left::LeftRooms,
        token_writes: &TokenWrites,
    ) -> Result<SessionEnd> {
        let client = &active.client;
        let passphrase = active.passphrase.as_str();
        let in_keyring = active.in_keyring;
        let keyring_profile = active.keyring_profile.as_deref();
        let user_id = client
            .user_id()
            .ok_or_else(|| anyhow!("logged in without a user id"))?
            .to_string();

        // Refreshed tokens replace the old ones on the server at once, so they must
        // reach the disk at once too: a session file with a used-up refresh token logs
        // the user out at the next start. Listening begins before the first request
        // (the very first sync usually refreshes), in a task of its own so that no slow
        // step of the main loop can delay a save.
        let mut session_changes = client.subscribe_to_session_changes();
        let mut session_open = true;
        // Supervised in a set that aborts on drop: it holds the client, and a session
        // that fails to start (an early return below) must not leave it running. If it
        // panics, `run_session`'s loop observes it and respawns with bounded backoff,
        // saving once immediately on recovery so no rotated token is lost (`A4-5`), while
        // preserving H1's async off-thread save, retry timer, and `SessionSaved` notice.
        // The write fence, once down, asks it for the save that was put off
        // (`MatrixHandle::disarm_write_fence`): tokens refreshed while the page was frozen
        // were not written.
        let mut token_saver = {
            let client = client.clone();
            let saving = TokenSave {
                paths: self.paths.clone(),
                client: client.clone(),
                passphrase: zeroize::Zeroizing::new(passphrase.to_owned()),
                in_keyring,
                keyring_profile: keyring_profile.map(str::to_owned),
                writes: token_writes.clone(),
            };
            let fenced = std::sync::Arc::clone(&self.fenced);
            let events = self.events.clone();
            let again = Unfenced::of(&self.fence_is_up);
            crate::reply_guard::SupervisedTask::new("session::token_saver", move |set, save_now| {
                let changes = client.subscribe_to_session_changes();
                let saving = saving.clone();
                let events = events.clone();
                let fenced = std::sync::Arc::clone(&fenced);
                set.spawn(keep_tokens_saved_with_initial(
                    changes,
                    save_now,
                    again.clone(),
                    move || {
                        let saving = saving.clone();
                        let fenced = std::sync::Arc::clone(&fenced);
                        save_unless_fenced(
                            move || {
                                fenced.load(std::sync::atomic::Ordering::SeqCst)
                                    || is_browser_write_fenced_any()
                            },
                            saving.save(),
                        )
                    },
                    move |saved| {
                        let _ = events.send(MatrixEvent::SessionSaved(saved));
                    },
                    TOKENS_RETRY,
                ));
            })
        };

        // Without the SDK's offline mode: that starts the sync again the moment the server
        // answers `/versions`, as often as it fails (`sync_retry`; on the iPhone it failed in
        // the event cache each time, see `event_cache_failed`). The sync ends with an
        // error instead, and the loop below starts it again when `sync_retry` says.
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; SyncService holds JS handles that are not Send, while natively the Arc is shared with the cancellable sync-op task"
            )
        )]
        let sync = std::sync::Arc::new(
            SyncService::builder(client.clone())
                .with_room_list_timeline_limit(20)
                .build()
                .await
                .sdk_context("could not set up sync")?,
        );
        // Works out which rooms may send, and turns their send queues on and off. Nobody else
        // does. Everything that has to do with sending is told to it: see `outbox`. From here on
        // nothing goes out, not even what waited from before, until it begins below.
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let (patience, pauses) = (self.options.list_patience, self.options.send_retry_pauses);
        let manner = outbox::Manner::new(patience, pauses);
        #[cfg(all(test, not(target_family = "wasm")))]
        let manner = manner.that_takes(self.options.owner_takes);
        let fence_is_up = self.fence_is_up.subscribe();
        let keeper = outbox::Keeper::new(client.clone(), fence_is_up, self.events.clone(), manner);
        let mut keeper = Box::new(Box::pin(keeper).await);
        // When the sync was last started: a stop waits a moment after it (`stop_sync`).
        let sync_started = SyncStarted::telling(keeper.outbox());
        let mut sync_seen = outbox::SyncSeen::new(keeper.outbox(), sync_started.clone());
        // Ensures `sync.stop()` still runs if `run_session` exits early (`?`) or unwinds
        // on panic, so `SyncService`'s background tasks drop their strong `Client` clones
        // instead of becoming zombies over the SingleProcess SQLite stores.
        let mut sync_guard = SyncStopGuard::new(sync.clone(), sync_started.clone());
        let mut sync_ops = SyncOpRunner::default();
        // When the sync is started again after it failed, what the bar says meanwhile, and
        // whether it says that no answer comes, while it runs.
        let mut retry = sync_retry::Retry::new(self.options.sync_patience);
        // Its last failure, as the app was told.
        let mut trouble: Option<SyncTrouble> = None;
        // The rooms the store has as joined before the sync brings any, to be checked
        // against the server's list once the first sync is in (a room left in an earlier
        // session can look joined, see `left`).
        let mut start_check = left::StartCheck::new(client);
        // Before the start: a subscriber only reports what changes after it was made, and
        // the service can end at once (a token the server no longer takes, see
        // `token_rejected`). Made here, the loop below sees whatever state it reached.
        let mut sync_state = sync_states(&sync);
        // Before the start as well, so that the member events of the first responses are
        // not missed; they wait in the channel until `people::follow_members` reads them.
        let room_updates = client.subscribe_to_all_room_updates();
        let bridge_updates = client.subscribe_to_all_room_updates();
        // Before the start too: a late answer of the first ones can make a room the account
        // is in look invited (`still_joined`).
        let still_joined_updates = client.subscribe_to_all_room_updates();
        // And who came to a room or went from it is in the first ones above all.
        let late_member_updates = client.subscribe_to_all_room_updates();
        let late_members = late_members::LateMembers::new(
            std::sync::Arc::clone(&self.fenced),
            sync.room_list_service(),
        )
        .telling(keeper.outbox(), client);
        let late_devices =
            late_devices::LateDevices::new(active.crypto.clone(), self.fenced.clone());
        // What does not go through the send queue asks here before it goes out.
        let door = direct::Door::new(
            keeper.outbox(),
            late_members.clone(),
            late_devices.clone(),
            left.clone(),
        );
        let people_to_ask = outbox::People {
            client: client.clone(),
            devices: late_devices,
            door: door.clone(),
        };
        // Before `sync.start()` so to-device decryption failures in the very first sync
        // response are observed and can repair a wedged 1-to-1 Olm session.
        let unwedge = unwedge::Unwedge::start(client.clone()).await;
        // An answer of the server taken in. One listener for the whole session, made anew
        // only once it has heard one: a new one each time round the loop would miss an answer
        // that comes while another branch is at work (and the first answer after a start comes
        // with the room list's changes it brought), which `sync_retry` waits for. It listens
        // from its first poll on, so from before the start: the first answer can be in before
        // the loop is reached, and the next may take as long as a long poll.
        let mut beat = std::pin::pin!(client.wait_for_sync());
        let _ = crate::wakers::now(beat.as_mut()).await;

        let room_list = match sync.room_list_service().all_rooms().await {
            Ok(list) => list,
            Err(err) => {
                // (The sync was not started yet: there is nothing to stop.)
                unwedge.stop();
                sync_guard.disarm();
                token_saver.shutdown().await;
                return Err(err).sdk_context("could not open the room list");
            }
        };
        let mut entries = room_list_entries(&room_list);

        // What still waited when an earlier session ended comes back as drafts, before the app
        // or the first answer has anything to do with the store.
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let mut waited = None;
        let fenced = || waited::fenced(&self.fenced);
        if self.options.take_waited {
            let taken = Box::pin(waited::take(client, &self.paths, &user_id, &fenced)).await;
            if taken
                .came_back
                .as_ref()
                .is_none_or(|places| !places.is_empty())
            {
                self.emit(MatrixEvent::DraftsCameBack {
                    places: taken.came_back,
                    note: taken.note,
                });
            }
            waited = taken.untold;
        }

        // Before the app opens a room, and before the owner of the send queues begins.
        Box::pin(refused_token::take_marks_off(client, &fenced)).await;

        // Emit `LoggedIn` only after `SyncService::build()` and `all_rooms()` both
        // succeeded so an early setup failure never falsely tells `App` it logged in
        // (`A4-4`).
        emit_session_started(&self.events, user_id.clone(), post_notice);

        // Who announces what is in place before the start: the first answers can bring news,
        // and what nobody hears of is not told again. After `LoggedIn`, though: the app shows
        // no notice while it is logged out.
        let ignore_tracker = safety::IgnoreTracker::start(
            client.clone(),
            self.events.clone(),
            self.options.ignore_grace,
        )
        .await;
        let mut ignored = ignore_tracker.subscribe();
        let notices =
            notify::watch(client, self.events.clone(), ignored.clone(), left.clone()).await;
        let read_here = notify::ReadHere::default();
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let mut own_members = Box::new(notify::OwnMembers::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            read_here.clone(),
            notices.told(),
            door.clone(),
        ));

        // Before the start: with the first sync of a new login they go up.
        let keys_went_up = own_keys::went_up_before(client, &active.crypto).await;
        // Not before what waited is taken back above: it would go out and come back as a draft, too.
        let list = sync.room_list_service();
        let lists = move || outbox::is_up_to_date(&list);
        keeper.begin(client.clone(), people_to_ask, lists);
        start_sync(&sync, &sync_started).await;
        #[cfg(test)]
        rt::sleep(self.options.start_takes).await;
        let mut last_sync_response = crate::time::Instant::now();
        let mut sync_paused = false;

        // What a logout would delete besides this session, for its confirmation.
        let earlier = session::own_earlier_stores(&self.paths, &user_id).await;
        self.emit(MatrixEvent::EarlierStores(earlier));
        let mut searcher = search::Searcher::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
        );
        let mut user_searcher =
            safety::UserSearcher::new(client.clone(), self.events.clone(), ignored.clone());
        let mut dir_searcher =
            directory::DirectorySearcher::new(client.clone(), self.events.clone(), left.clone());
        // Three months of history for search; it starts once the room list is in.
        let mut history = search_history::SearchHistory::new(
            client.clone(),
            self.events.clone(),
            self.options.search_history,
            Some(self.paths.search_dir()),
        );

        // The service may already be running. `get` leaves the state unseen, so the loop
        // still checks it. One that failed at once is the loop's to tell (as offline, if it
        // goes on failing); the bar says connecting until then.
        // (Any subscriber's `get` reads the one state.)
        let state = sync.state().get();
        if !matches!(state, State::Error(_)) {
            self.emit(MatrixEvent::Sync(sync_status(&state, retry.has_answered())));
        }
        // The room list leaves its first state when the first answer of the server
        // has been worked in.
        let mut list_state = list_states(&sync);
        let mut caught_up = false;
        let caught_up_at_start = caught_up_in(&sync.room_list_service().state().get());
        if caught_up_at_start {
            caught_up = true;
            start_check.caught_up(client, left);
            history.caught_up();
            self.emit(MatrixEvent::CaughtUp);
        }
        // As the status line has it: not a stale "needs the key" of the SDK's
        // (`verify::recovery_to_ask`).
        let mut recovery_states = verify::recovery_states(&client.encryption());
        self.emit(MatrixEvent::Recovery(verify::recovery_to_ask(client).await));

        let mut rooms: Vector<RoomListItem> = Vector::new();
        let own_refresh = std::sync::Arc::new(tokio::sync::watch::Sender::new(0u64));
        let own_room_names = people::OwnRoomNames::default();
        let bridges = bridge::BridgeStates::default();
        let (bridge_fetcher, mut bridge_tasks) = bridges.start_supervised_tasks(
            client.clone(),
            left.clone(),
            self.events.clone(),
            own_refresh.clone(),
            bridge_updates,
        );
        // Big uploads a closed or killed page cut off: told once, before an upload of
        // this session's own begins, and before the first rooms (from the loop below): with
        // them the app takes it that all of it was told (`App::tell_interrupted_uploads`).
        let (uploads, more) = big_upload::take_interrupted(client, &self.fenced).await;
        if !uploads.is_empty() || more > 0 {
            self.emit(MatrixEvent::BigUploadsInterrupted { uploads, more });
        }
        let direct_chats = own_lists::DirectChats::default();
        let timelines = rooms::Timelines::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            own_refresh.subscribe(),
            own_room_names.clone(),
            left.clone(),
        )
        .with_direct_chats(direct_chats.clone())
        .with_write_fence(std::sync::Arc::clone(&self.fenced))
        .with_bridges(bridges.clone(), bridge_fetcher.clone())
        .with_late_members(late_members.clone())
        .with_door(door.clone())
        .with_read_here(read_here)
        .with_outbox(keeper.outbox());
        // On the heap: whatever this loop holds itself is on the stack below every command it
        // handles.
        let mut timelines = Box::new(timelines);
        let mut people_mgr = people::People::start(
            client.clone(),
            self.events.clone(),
            own_refresh.clone(),
            own_room_names.clone(),
            left.clone(),
            door.clone(),
        );
        let mut previews = Previews::default();
        // (On the heap, for the size of this loop's future.)
        let mut names = Box::new(names::Names::default());
        let mut verifier = verify::Verifier::start(client, &active.crypto, self.events.clone())
            .with_direct_chats(direct_chats.clone())
            .with_door(door.clone());
        if caught_up_at_start {
            verifier.caught_up();
        }
        // Kept alive for the session: it follows the space hierarchy by itself.
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; SpaceService holds JS handles that are not Send, while natively the Arc is shared between tasks"
            )
        )]
        let space_service =
            std::sync::Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
        let (mut space_filters, space_changes) = space_service.subscribe_to_space_filters().await;
        pin_mut!(space_changes);
        let mut spaces_summarizer = SpacesSummarizer::default();
        spaces_summarizer.request(client, &space_filters, left);
        // New rights in a space, or a change of its rooms that leaves the SDK's
        // filters as they were, is not reported by the SDK: the handlers below ask
        // for the spaces to be told again.
        let spaces_poke = std::sync::Arc::new(tokio::sync::Notify::new());

        // One instance for the whole session: it hears of changes to the push rules
        // only while it lives (dropping it removes its listener, and `notify_changes`
        // would close at once).
        let notification_settings = client.notification_settings().await;
        let mut notify_changes = notification_settings.subscribe_to_changes();
        let mut notify_open = true;
        let mut keywords = keywords::Keywords::new(
            client.clone(),
            notification_settings.clone(),
            self.events.clone(),
        );
        let mut pusher = push::Push::new(client.clone(), self.events.clone());
        // Room management asks for the room list to be made again (a room muted here).
        let relist = std::sync::Arc::new(tokio::sync::Notify::new());
        let mut manager = manage::Manager::new(
            client.clone(),
            self.events.clone(),
            own_room_names.clone(),
            people_mgr.sync_poke(),
            own_refresh.clone(),
            left.clone(),
            notification_settings.clone(),
            relist.clone(),
            space_service.clone(),
        )
        .with_crypto(active.crypto.clone())
        .with_bridges(bridges.clone())
        .with_direct_chats(direct_chats)
        .with_door(door.clone());
        let mut devices = devices::Devices::new(client.clone(), self.events.clone());
        let mut identities =
            identity::Identities::new(client.clone(), self.events.clone()).with_door(door.clone());
        devices.offer_recovery_hint(&self.options);
        devices.catch_messages(&active.crypto, &self.options);
        #[cfg(not(target_family = "wasm"))]
        let mut agent = agent::Agent::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            self.options.metadata,
        )
        .with_door(door.clone());
        let mut collector = collect::Collector::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
        );
        let mut emote_mgr = emotes::EmoteManager::new(
            client.clone(),
            self.events.clone(),
            left.clone(),
            space_service.clone(),
            manager.refresh_signal(),
        );
        let emote_handlers = emote_mgr.register_handlers(client);
        let mut calls = calls::Calls::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            caught_up_at_start,
            notification_settings.clone(),
        )
        .with_door(door.clone());
        let rtc_notify_handler = calls.register_handler();
        let call_relist = relist.clone();
        let call_member_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |ev: matrix_sdk::ruma::serde::Raw<matrix_sdk::ruma::events::AnySyncStateEvent>| {
                let relist = call_relist.clone();
                async move {
                    let Ok(Some(ev_type)) = ev.get_field::<String>("type") else {
                        return;
                    };
                    if ev_type == "m.call.member" || ev_type == "org.matrix.msc3401.call.member" {
                        relist.notify_one();
                    }
                }
            },
        ));
        let power_events = self.events.clone();
        let manage_refresh = manager.refresh_signal();
        let power_spaces_poke = spaces_poke.clone();
        let power_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |_ev: matrix_sdk::ruma::events::room::power_levels::SyncRoomPowerLevelsEvent,
                  room: matrix_sdk::Room| {
                let events = power_events.clone();
                let refresh = manage_refresh.clone();
                let spaces_poke = power_spaces_poke.clone();
                async move {
                    manage::emit_room_power(&events, &room).await;
                    manage::bump_refresh(&refresh, room.room_id().as_str());
                    if room.is_space() {
                        spaces_poke.notify_one();
                    }
                }
            },
        ));
        let child_refresh = manager.refresh_signal();
        let child_spaces_poke = spaces_poke.clone();
        // Raw: a room taken out of a space leaves an event with empty content, which
        // the typed event cannot read, and the handler would not be called for it.
        let space_child_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |_ev: matrix_sdk::ruma::serde::Raw<
                matrix_sdk::ruma::events::space::child::SyncSpaceChildEvent,
            >,
                  room: matrix_sdk::Room| {
                let refresh = child_refresh.clone();
                let spaces_poke = child_spaces_poke.clone();
                async move {
                    manage::bump_refresh(&refresh, room.room_id().as_str());
                    spaces_poke.notify_one();
                }
            },
        ));
        // Member events, read from each sync response as a whole (`people::follow_members`
        // says why). Supervised so a panic logs and respawns with bounded backoff (`A4-5`).
        let mut member_follower = {
            let mut initial = Some(room_updates);
            let client = client.clone();
            let user_id = client.user_id().map(ToOwned::to_owned);
            let shared_checks = people_mgr.shared_checks();
            let refresh = manager.refresh_signal();
            let own_refresh = own_refresh.clone();
            let sync_poke = people_mgr.sync_poke();
            crate::reply_guard::SupervisedTask::new("people::follow_members", move |set, _| {
                let updates = initial
                    .take()
                    .unwrap_or_else(|| client.subscribe_to_all_room_updates());
                set.spawn(people::follow_members(
                    updates,
                    user_id.clone(),
                    own_room_names.clone(),
                    shared_checks.clone(),
                    refresh.clone(),
                    own_refresh.clone(),
                    sync_poke.clone(),
                ));
            })
        };
        // Whom the next message in a room is encrypted for (see `late_members`).
        let mut late_follower = {
            let mut initial = Some(late_member_updates);
            let client = client.clone();
            let late_members = late_members.clone();
            crate::reply_guard::SupervisedTask::new("late_members::follow", move |set, _| {
                let updates = initial.take().unwrap_or_else(|| {
                    let updates = client.subscribe_to_all_room_updates();
                    late_members.missed_some(&client);
                    updates
                });
                set.spawn(late_members.clone().follow(client.clone(), updates));
            })
        };
        // Rooms the account is in that a late sync answer makes look invited or knocked:
        // asked about, and handed to this loop to be marked joined again (`still_joined`),
        // which it holds while paused or fenced. Supervised as the member follower is.
        let (mut invitations, follower) = still_joined::hold();
        let mut invitation_check = {
            let mut initial = Some(still_joined_updates);
            let client = client.clone();
            crate::reply_guard::SupervisedTask::new("still_joined::follow", move |set, _| {
                let updates = initial
                    .take()
                    .unwrap_or_else(|| client.subscribe_to_all_room_updates());
                set.spawn(still_joined::follow(
                    client.clone(),
                    updates,
                    follower.clone(),
                ));
            })
        };
        let room_state_handlers = [
            watch_room_state::<matrix_sdk::ruma::events::room::join_rules::SyncRoomJoinRulesEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<
                matrix_sdk::ruma::events::room::history_visibility::SyncRoomHistoryVisibilityEvent,
            >(client, &manager.refresh_signal()),
            watch_room_state::<matrix_sdk::ruma::events::room::encryption::SyncRoomEncryptionEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::avatar::SyncRoomAvatarEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<
                matrix_sdk::ruma::events::room::canonical_alias::SyncRoomCanonicalAliasEvent,
            >(client, &manager.refresh_signal()),
            watch_room_state::<matrix_sdk::ruma::events::room::name::SyncRoomNameEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::topic::SyncRoomTopicEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::retention::SyncRoomRetentionEvent>(
                client,
                &manager.refresh_signal(),
            ),
        ];
        // What a command started and left running here (a recovery, a report): it
        // holds the client, so it ends with the session.
        let mut session_tasks = rt::JoinSet::new();
        if caught_up_at_start {
            session_tasks.spawn(latest::make_up(client.clone()));
            if let Some(untold) = waited.take() {
                let events = self.events.clone();
                session_tasks.spawn(waited::tell(client.clone(), untold, events));
            }
        }
        // Once a session: whether the server has this device's keys, and they are signed
        // ([`own_keys::after_start`]), and in the browser the old logins (`auth::old_logins`).
        let mut looked_at_keys = false;
        // The doctor's measuring of the stores, which a newer request replaces.
        let mut measuring: Option<rt::AbortHandle> = None;
        // When the room list's summary is due.
        let mut rooms_due = RoomsDue::default();
        // Whether the reads for it wait for the room that the app opens with: whatever starts one
        // asks here first.
        let mut first_room = first_room::FirstRoom::default();
        // Commands arriving during a plain freeze (before `ResumeSync` or `Abandon`) are
        // buffered up to this cap so a plain resume does not lose UI work, while `Abandon`
        // discards the entire buffer without writing to shared stores.
        const MAX_PAUSED_COMMANDS: usize = 32;
        let mut paused_commands: std::collections::VecDeque<MatrixCmd> =
            std::collections::VecDeque::new();
        let end = loop {
            if is_browser_panic_abandoned_any() {
                self.put_fence_up();
                paused_commands.clear();
                break SessionEnd::Abandoned;
            }
            // If the write fence was armed synchronously (freeze / trap / abandon),
            // pause sync and hold what is to be sent before polling anything else.
            if self.is_fenced() && !sync_paused {
                sync_paused = true;
                invitations.pause();
                keeper.pause();
                retry.silence.over();
                // A start still on its way would write after the fence.
                sync_ops.end().await;
                stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
            }
            let pending_cmd = if !self.is_fenced() && !sync_paused {
                paused_commands.pop_front()
            } else {
                None
            };
            let incoming_cmd: Option<Option<MatrixCmd>> = if let Some(cmd) = pending_cmd {
                Some(Some(cmd))
            } else {
                let mut recv_cmd: Option<Option<MatrixCmd>> = None;
                // A room's timeline left unused for long goes (see `rooms::IDLE_TIMELINE`).
                let timelines_idle = timelines.idle_due();
                let (retry_at, silence_at) = (retry.next_due(), retry.silence.next_due());
                let stall_at = Some(last_sync_response + self.options.sync_stall);
                let retry_due = rt::until(retry_at);
                let silence_due = rt::until(silence_at);
                let rooms_now = rt::until(rooms_due.at);
                let first_room_looks = rt::until(first_room.next_look());
                let stall_due = rt::until(stall_at);
                // (While the sync fails nobody waits for the second.)
                let silence_at = silence_at.filter(|_| !retry.down());
                let wakes_at = [retry_at, silence_at, stall_at].into_iter().flatten().min();
                keeper.wakes_at(wakes_at.filter(|_| !sync_paused && !self.is_fenced()));
                tokio::select! {
                        () = wait_panic_abandon() => {
                            self.put_fence_up();
                            paused_commands.clear();
                            break SessionEnd::Abandoned;
                        }
                        () = self.fence_notify.notified(), if !sync_paused => {
                            if self.is_fenced() {
                                sync_paused = true;
                                invitations.pause();
                                keeper.pause();
                                retry.silence.over();
                                sync_ops.end().await;
                                stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
                            }
                        }
                    () = first_room_looks, if !sync_paused && !self.is_fenced() => {
                        let now = crate::time::Instant::now();
                        if first_room.is_over(timelines.view(), now)
                            && read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names)
                        {
                            rooms_due.soon(now);
                        }
                    }
                    () = rooms_now => {
                        // What the look changes at once is in the list that is made next.
                        if rooms_due.made(crate::time::Instant::now()) && !first_room.holds() {
                            let _ = read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names);
                        }
                        self.emit(MatrixEvent::Rooms(
                            summarize(&rooms, &previews, &names, &ignored, left, &notification_settings, &own_members).await,
                        ));
                    }
                    () = timelines_idle => timelines.drop_idle(crate::time::Instant::now()),
                    Some(diffs) = space_changes.next() => {
                        for diff in diffs {
                            diff.apply(&mut space_filters);
                        }
                        spaces_summarizer.request(client, &space_filters, left);
                        manage::bump_watched(&manager.refresh_signal());
                        emote_mgr.space_changed();
                    }
                    () = spaces_poke.notified() => {
                        spaces_summarizer.request(client, &space_filters, left);
                    }
                    spaces_out = spaces_summarizer.finished() => {
                        if let Some(summary) = spaces_out {
                            self.emit(MatrixEvent::Spaces(summary));
                        }
                        spaces_summarizer.finish_and_reschedule(client, &space_filters, left);
                    }
                    change = notify_changes.recv(), if notify_open => {
                        match change {
                            Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                rooms_due.soon(crate::time::Instant::now());
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                notify_open = false;
                            }
                        }
                    }
                    // A room kept out of the list is one the account is in after all, an
                    // invitation or a knock for one came (making the list showed it), or it
                    // is time to ask the server about one. (A space can be such a room, and
                    // the spaces leave out the rooms that were left: they are told again too.)
                    () = left.due() => {
                        // One that is back has its latest message followed and hydrated from now on.
                        if !first_room.holds() {
                            let _ = read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names);
                        }
                        rooms_due.soon(crate::time::Instant::now());
                        spaces_summarizer.request(client, &space_filters, left);
                    }
                    () = relist.notified() => rooms_due.soon(crate::time::Instant::now()),
                    incoming = verifier.next_incoming() => verifier.on_incoming(incoming).await,
                    // Keys came in from a file: what is on screen may be readable now.
                    () = devices.next_imported() => timelines.retry_decryption().await,
                    Some(diffs) = entries.next() => {
                        let now = crate::time::Instant::now();
                        rooms_due.apply(now, diffs, &mut rooms, |room| own_members.changed(room, left));
                        // Batches that came meanwhile are taken in with it: the members and
                        // the previews are seen to once for them all.
                        // Asked with the task's own waker (`wakers::next_now` says why).
                        while let Some(Some(diffs)) =
                            crate::wakers::next_now(std::pin::Pin::new(&mut entries)).await
                        {
                            rooms_due.apply(now, diffs, &mut rooms, |room| own_members.changed(room, left));
                        }
                        // Emit the first room list right away from in-memory metadata so
                        // startup never blocks on per-room store reads (`OwnMembers` or
                        // `Previews` profile loads).
                        let came = rooms_due.rooms_came(now);
                        if came == Came::First {
                            // (The look follows below.)
                            let _ = rooms_due.made(now);
                            self.emit(MatrixEvent::Rooms(
                                summarize(&rooms, &previews, &names, &ignored, left, &notification_settings, &own_members).await,
                            ));
                            first_room.listed(crate::time::Instant::now());
                        }
                        // While many rooms come in this waits for the list (`RoomsDue`).
                        if came != Came::Later && !first_room.holds() && read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names) {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                        notices.arm();
                    }
                    // The timelines stay: the SDK clears every room's event cache in place
                    // when the list changes (each timeline, shown or kept, starts over from
                    // the same empty cache a new one would), and their forwarders, and any
                    // opened later, leave out who is ignored now.
                    Ok(()) = ignored.changed() => {
                        previews.invalidate();
                        if !first_room.holds() {
                            let _ = previews.hydrate(&rooms, left, &ignored);
                        }
                        rooms_due.soon(crate::time::Instant::now());
                    }
                    recount = own_members.finished(), if !first_room.holds() => {
                        let more = own_members.go_on(left);
                        // With our membership came everybody's: a room may be called after them.
                        let came = own_members.whose_members_came().into_iter().collect();
                        names.told(late_members::Saved { rooms: came, others: false });
                        names.go_on(client, left);
                        // Our membership in a room with unread messages came: what came
                        // before it is counted now (see `OwnMembers::compute_late_counts`).
                        if recount || more {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    // Who came in a timeline is in the store now: the SDK's name is older.
                    // (On the heap as the names are.)
                    told = Box::pin(late_members.saved()) => {
                        names.told(told);
                        if !first_room.holds() {
                            names.go_on(client, left);
                        }
                    }
                    named = names.finished() => {
                        names.go_on(client, left);
                        if named {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    done = previews.finished() => {
                        let changed = previews.took(done, &rooms, left);
                        let more = previews.hydrate(&rooms, left, &ignored);
                        if changed || more {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    outcome = token_saver.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Could not save refreshed session tokens; log out and back in if this persists."
                                    .to_owned(),
                            ));
                        }
                    }
                    outcome = bridge_tasks.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Bridge verification stopped unexpectedly.".to_owned(),
                            ));
                        }
                    }
                    outcome = member_follower.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Live member updates stopped unexpectedly.".to_owned(),
                            ));
                        }
                    }
                    // Their end is logged; nothing for the user to do about it.
                    _ = invitation_check.step() => {}
                    _ = late_follower.step() => {}
                    bg = timelines.next_background() => timelines.on_background(bg).await,
                    () = &mut beat => {
                        beat.set(client.wait_for_sync());
                        let now = crate::time::Instant::now();
                        last_sync_response = now;
                        let first = !retry.has_answered();
                        retry.answered(now);
                        let running = matches!(sync.state().get(), State::Running);
                        let came = running && retry.silence.answered(now);
                        if retry.has_answered() {
                            sync_seen.has_answered(running);
                        }
                        if (came || first) && running && !retry.down() {
                            self.emit(MatrixEvent::Sync(SyncStatus::Synced));
                        }
                        if came || (first && retry.has_answered()) {
                            ignore_tracker.sync_is_back();
                        }
                        // The server has this device's own keys by now, or is just getting
                        // them.
                        if !looked_at_keys && !sync_paused && !self.is_fenced() {
                            looked_at_keys = true;
                            session_tasks.spawn(own_keys::after_start(
                                client.clone(),
                                active.crypto.clone(),
                                keys_went_up,
                                std::sync::Arc::clone(&self.fenced),
                                verifier.own_keys(),
                                own_keys::Waits::new(self.options.sign_pauses),
                            ));
                            // The session works, and the clock is right enough for a server's
                            // certificate: old logins kept beside it may go.
                            #[cfg(target_family = "wasm")]
                            session_tasks.spawn(auth::old_logins::drop_old_of_page(
                                active.target.clone(),
                                self.events.clone(),
                            ));
                        }
                    }
                    // Running, and no answer for longer than a long poll takes. The sync is
                    // left alone, as the answer may still come (the next branch takes it for
                    // lost later). While it fails, the bar says what `retry` says.
                    () = silence_due,
                        if !sync_paused && !self.is_fenced() && !retry.down() =>
                    {
                        keeper.timer_comes(silence_at);
                        if retry.silence.noticed(crate::time::Instant::now()) {
                            keeper.outbox().tell(outbox::Input::NoAnswer);
                            tracing::info!("the sync gets no answer");
                            self.emit(MatrixEvent::Sync(SyncStatus::NoAnswer));
                        }
                    }
                    // Running, and no answer for long: the request hangs (a black-holed
                    // network, a hung server, a 429 with a long wait). Counted and told as a
                    // failure (`retry` says when the bar goes offline), and started again at
                    // once: the watchdog's own wait is longer than any of `retry`'s pauses.
                    // Looked at again a stall from now on, whatever the state.
                    // Not while paused or fenced: nothing may start the sync then.
                    () = stall_due => {
                        let now = crate::time::Instant::now();
                        last_sync_response = now;
                        let running = matches!(sync.state().get(), State::Running);
                        if !sync_paused && !self.is_fenced() {
                            keeper.timer_comes(stall_at);
                        }
                        if restarts_stalled(running, sync_paused, self.is_fenced()) {
                            keeper.outbox().tell(outbox::Input::Restarts);
                            let failed = retry.stalled(now);
                            tracing::warn!(in_a_row = failed.in_a_row, "the sync stalled");
                            if failed.went_down {
                                history.offline();
                            }
                            if failed.went_offline {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            let told = SyncTrouble {
                                why: crate::logsafe::TIMED_OUT.to_string(),
                                at: crate::time::Zone::Local.now().strftime("%H:%M").to_string(),
                                in_a_row: failed.in_a_row,
                                reload: failed.reload,
                            };
                            self.emit(MatrixEvent::SyncTrouble(told.clone()));
                            trouble = Some(told);
                            retry.started();
                            sync_ops.enqueue(restart_stalled(sync.clone(), sync_started.clone()));
                        }
                    }
                    // Rooms that look invited but that the server lists as joined: marked so
                    // on the queue of sync operations, as it writes to the store. Not while
                    // paused or fenced: a pause cancels what was queued, and a resume drops
                    // what waits here, as its answer is old (`still_joined::Hold`).
                    Some(rooms) = invitations.due(), if !sync_paused && !self.is_fenced() => {
                        let joins = invitations.join_again(client.clone(), rooms);
                        let (client, late_members) = (client.clone(), late_members.clone());
                        sync_ops.enqueue(async move {
                            joins.await;
                            late_members.tell_where_the_user_is_again(&client);
                        });
                    }
                    () = retry_due, if !sync_paused && !self.is_fenced() => {
                        keeper.timer_comes(retry_at);
                        let due = retry.due(crate::time::Instant::now());
                        if due.start {
                            // A sync that runs is left as it is, and what it answered since
                            // its start still counts.
                            if !matches!(sync.state().get(), State::Running) {
                                retry.started();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out");
                                    }
                                });
                                last_sync_response = crate::time::Instant::now();
                            }
                        }
                        if due.went_offline {
                            self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                        }
                        if due.came_back {
                            tracing::info!("the sync is through again");
                            // The search history catches up on what the outage left
                            // short.
                            history.online();
                            // A failure that came with this timer is the next branch's to
                            // tell (through `retry`), never as "sync error".
                            let state = sync.state().get();
                            if !matches!(state, State::Error(_)) {
                                self.emit(MatrixEvent::Sync(sync_status(
                                    &state,
                                    retry.has_answered(),
                                )));
                            }
                            if let Some(trouble) = trouble.as_mut().filter(|trouble| trouble.reload) {
                                trouble.reload = false;
                                self.emit(MatrixEvent::SyncTrouble(trouble.clone()));
                            }
                        }
                    }
                    Some(state) = sync_state.next() => {
                        if sync_paused || self.is_fenced() {
                            // Expected transition (or 401 after another tab refreshed tokens)
                            // while frozen/fenced: never spin retry timers, emit churn, or
                            // mutate shared `mr.session` with soft/hard logout (`H1`).
                        } else if let State::Error(err) = &state
                            && let Some(soft_logout) = token_rejected(err)
                        {
                            // A token the server no longer takes ends the service with an
                            // error, as every failure does. The session change below says the
                            // same and comes first; this ends the session the same way should
                            // that one be missed, so that it never just stops with "sync error".
                            tracing::warn!(
                                soft_logout,
                                "the server no longer accepts this session"
                            );
                            if soft_logout {
                                break SessionEnd::SoftLogout;
                            }
                            break SessionEnd::Expired;
                        } else if let State::Error(err) = &state {
                            sync_seen.has_ended();
                            let why = sync_why(err);
                            let failed = retry.failed(why, crate::time::Instant::now());
                            tracing::warn!(
                                %why,
                                in_a_row = failed.in_a_row,
                                pause_s = failed.pause.as_secs(),
                                "the sync failed"
                            );
                            if failed.went_down {
                                history.offline();
                            }
                            if failed.went_offline {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            let now = SyncTrouble {
                                why: why.to_string(),
                                at: crate::time::Zone::Local.now().strftime("%H:%M").to_string(),
                                in_a_row: failed.in_a_row,
                                reload: failed.reload,
                            };
                            self.emit(MatrixEvent::SyncTrouble(now.clone()));
                            trouble = Some(now);
                            let clear_cache = failed.repair && event_cache_failed(err);
                            let expire = failed.repair && !clear_cache;
                            let start_now = failed.pause.is_zero();
                            if start_now {
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                            }
                            if clear_cache || expire || start_now {
                                let sync = sync.clone();
                                let client = client.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if clear_cache {
                                        match rt::timeout(
                                            SYNC_REPAIR_TIMEOUT,
                                            paging::clear_caches(client),
                                        )
                                        .await
                                        {
                                            Ok(cleared) => {
                                                tracing::info!(cleared, "starting the event cache anew");
                                            }
                                            Err(_) => {
                                                tracing::warn!("clearing the event cache timed out");
                                            }
                                        }
                                    } else if expire {
                                        tracing::info!("starting the sync sessions anew");
                                        // `expire_sessions` stops the sync first, with a plain
                                        // stop; a start queued before this may have just come.
                                        let expiring = async {
                                            stop_sync(&sync, &started).await;
                                            sync.expire_sessions().await;
                                        };
                                        if rt::timeout(SYNC_REPAIR_TIMEOUT, expiring).await.is_err() {
                                            tracing::warn!("sync.expire_sessions timed out");
                                        }
                                    }
                                    if start_now
                                        && rt::timeout(
                                            SYNC_START_TIMEOUT,
                                            start_sync(&sync, &started),
                                        )
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out");
                                    }
                                });
                            }
                        } else {
                            match state {
                                State::Running => {
                                    retry.observed_running();
                                    retry.silence.waits(crate::time::Instant::now());
                                    sync_seen.runs();
                                }
                                // Unexpected Idle / Terminated (e.g. a timed-out nudge or
                                // pause stop finished late, after a `start()` that was a
                                // no-op): schedule a restart through `retry` so sync never
                                // stays parked (`L1`).
                                State::Idle | State::Terminated => {
                                    sync_seen.has_ended();
                                    retry.silence.over();
                                    retry.schedule_start(
                                        crate::time::Instant::now(),
                                        Duration::from_secs(1),
                                    );
                                }
                                State::Offline | State::Error(_) => {}
                            }
                            if !retry.down() {
                                // While it fails, the bar says what `retry` says: the state says
                                // running on each start.
                                self.emit(MatrixEvent::Sync(sync_status(
                                    &state,
                                    retry.has_answered(),
                                )));
                            }
                        }
                    }
                    Some(state) = list_state.next(), if !caught_up => {
                        if caught_up_in(&state) {
                            caught_up = true;
                            start_check.caught_up(client, left);
                            verifier.caught_up();
                            history.caught_up();
                            calls.set_caught_up();
                            session_tasks.spawn(latest::make_up(client.clone()));
                            self.emit(MatrixEvent::CaughtUp);
                            if let Some(untold) = waited.take() {
                                let events = self.events.clone();
                                session_tasks.spawn(waited::tell(client.clone(), untold, events));
                            }
                        }
                    }
                    report = history.next() => history.on_report(report),
                    Some(_) = recovery_states.next() => {
                        self.emit(MatrixEvent::Recovery(verify::recovery_to_ask(client).await));
                    }
                    change = session_changes.recv(), if session_open => {
                        if let Some(end) = on_session_change(change, &mut session_open)
                            && !sync_paused
                            && !self.is_fenced()
                        {
                            break end;
                        }
                    }
                    command = self.commands.recv() => {
                        recv_cmd = Some(command);
                    }
                }
                recv_cmd
            };
            if let Some(command) = incoming_cmd {
                match command {
                    Some(MatrixCmd::Abandon) => {
                        self.put_fence_up();
                        paused_commands.clear();
                        break SessionEnd::Abandoned;
                    }
                    Some(MatrixCmd::Shutdown) | None => {
                        if self.is_fenced() {
                            paused_commands.clear();
                            break SessionEnd::Abandoned;
                        }
                        break SessionEnd::Shutdown;
                    }
                    Some(MatrixCmd::PauseSync) => {
                        if !sync_paused {
                            sync_paused = true;
                            invitations.pause();
                            keeper.pause();
                            retry.silence.over();
                            // A start still on its way would undo the pause.
                            sync_ops.end().await;
                            stop_for_pause(stop_sync(&sync, &sync_started), "pause").await;
                        }
                    }
                    Some(MatrixCmd::ResumeSync) => {
                        if !self.is_fenced() {
                            let was_paused = std::mem::replace(&mut sync_paused, false);
                            if was_paused {
                                invitations.resume();
                            }
                            let current = sync.state().get();
                            // Off the loop like a nudge (`A4-8`): a stalled start must not
                            // hold up `Shutdown` or the commands buffered while paused. A
                            // fence that comes meanwhile cancels it before it stops the sync.
                            let runs = matches!(current, State::Running);
                            let start = was_paused || retry.nudged() || !runs;
                            if start {
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                            }
                            if was_paused {
                                keeper.resume();
                            } else if !runs {
                                // (Not `Restarts`: a start from before this may have begun, and
                                // then the one below does not.)
                                keeper.outbox().tell(outbox::Input::NetworkGone);
                            }
                            // Who comes back expects what failed to be tried now. (As for a nudge,
                            // told last.)
                            keeper.outbox().try_all();
                            if start {
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out on resume");
                                    }
                                });
                            }
                        }
                    }
                    // While fenced or paused during a freeze, buffer commands (bounded) so a
                    // plain resume delivers them in order while `Abandon` drops them untouched.
                    // Once the cap is reached, keep the first 32 commands in order and refuse
                    // the excess command instead of dropping an earlier one silently.
                    Some(command) if self.is_fenced() || sync_paused => {
                        if paused_commands.len() >= MAX_PAUSED_COMMANDS {
                            tracing::warn!("paused worker command buffer full: refusing command");
                            // A message or files go back to their conversation, as not
                            // sent; what the app says of big uploads waiting or gone it
                            // says again in full on resume (`App::resume_sync`), nothing
                            // the user did; anything else is refused with a word.
                            if !refuse_send(&self.events, &command, PAUSED_FULL)
                                && !matches!(
                                    command,
                                    MatrixCmd::BigUpload(
                                        BigUploadCmd::Waiting { .. }
                                            | BigUploadCmd::Forget { .. }
                                            | BigUploadCmd::Cancel { .. }
                                            | BigUploadCmd::Told
                                            | BigUploadCmd::Keep { .. }
                                    )
                                )
                            {
                                self.emit(MatrixEvent::ActionFailed(
                                    "The Matrix side is paused; try again once this tab resumes."
                                        .to_owned(),
                                ));
                            }
                            drop(command);
                        } else {
                            paused_commands.push_back(command);
                        }
                    }
                    Some(MatrixCmd::Recover { key }) => {
                        // Can take a while (downloads keys); must not block the loop.
                        let client = client.clone();
                        let events = self.events.clone();
                        let key = RecoveryKey::typed(&key);
                        let then = devices.after_recovery(key.clone());
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(async move {
                            let recovered = run_guarded_recover(events.clone(), async move {
                                recovery::unlock(&client, &key).await
                            })
                            .await;
                            if recovered {
                                run_guarded_fetching(events, then).await;
                            }
                        });
                    }
                    Some(MatrixCmd::Logout) => {
                        // While the session can still say so: this device's pusher goes
                        // (bounded to `LOGOUT_TIME`). What ends or freezes the session is
                        // heard meanwhile, as in the loop around this; every other command
                        // goes with the session. On the heap: this loop's future is large.
                        sync_ops.cancel();
                        let logging_out = Box::pin(async {
                            let logout_push = pusher.before_logout();
                            tokio::pin!(logout_push);
                            let mut pusher_gone = false;
                            loop {
                                if is_browser_panic_abandoned_any() {
                                    self.put_fence_up();
                                    break SessionEnd::Abandoned;
                                }
                                if self.is_fenced() && !sync_paused {
                                    sync_paused = true;
                                    invitations.pause();
                                    keeper.pause();
                                    retry.silence.over();
                                    sync_ops.end().await;
                                    stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
                                }
                                // While the page is frozen nobody knows whose session it is.
                                if pusher_gone && !self.is_fenced() {
                                    break SessionEnd::LoggedOut;
                                }
                                tokio::select! {
                                    () = &mut logout_push, if !pusher_gone => pusher_gone = true,
                                    () = wait_panic_abandon() => {}
                                    () = self.fence_notify.notified(), if !sync_paused => {}
                                    next = self.commands.recv() => match next {
                                        Some(MatrixCmd::Abandon) => {
                                            self.put_fence_up();
                                            break SessionEnd::Abandoned;
                                        }
                                        Some(MatrixCmd::Shutdown) | None => {
                                            break if self.is_fenced() {
                                                SessionEnd::Abandoned
                                            } else {
                                                SessionEnd::Shutdown
                                            };
                                        }
                                        Some(_) => {}
                                    },
                                }
                            }
                        });
                        break logging_out.await;
                    }
                    Some(command @ (MatrixCmd::NudgeSync | MatrixCmd::NudgeSyncAfterFocus)) => {
                        let stale = if matches!(command, MatrixCmd::NudgeSync) {
                            SYNC_NUDGE_STALE
                        } else {
                            SYNC_FOCUS_STALE
                        };
                        // Browser refocus / nudge: flush any held timeline snapshot at
                        // once instead of waiting on a clamped background timer.
                        timelines.flush_open_timeline();
                        if !sync_paused {
                            let current = sync.state().get();
                            let network_back = retry.network_back();
                            // A start that waits for its pause comes now; what failed
                            // before still counts (see `Retry::nudged`). Run off the session
                            // loop in a single-slot cancellable task with per-step timeouts so
                            // a stalled `sync.stop()`/`start()` never blocks `Shutdown` or
                            // user commands (`A4-8`).
                            let runs = matches!(current, State::Running);
                            if retry.nudged() || !runs {
                                if !runs {
                                    // (Not `Restarts`, as in `ResumeSync`.)
                                    keeper.outbox().tell(outbox::Input::NetworkGone);
                                }
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out during nudge");
                                    }
                                });
                            } else if network_back
                                || should_restart_running_sync(last_sync_response.elapsed(), stale)
                            {
                                keeper.outbox().tell(outbox::Input::Restarts);
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    let wait_idle = wait_sync_not_running(&sync);
                                    run_nudge_restart(
                                        stop_sync(&sync, &started),
                                        wait_idle,
                                        start_sync(&sync, &started),
                                        SYNC_STOP_TIMEOUT,
                                        SYNC_START_TIMEOUT,
                                    )
                                    .await;
                                });
                            }
                            // Who comes back expects what failed to be tried now. (Told last: it is not
                            // to go before what is said above is known.)
                            keeper.outbox().try_all();
                        }
                    }
                    // The network goes before the requests on their way fail, and in the
                    // browser one of them can hang for long. Nothing while paused: the
                    // resume starts the sync, and that fails at once without a network.
                    Some(MatrixCmd::NetworkGone) => {
                        if !sync_paused && !self.is_fenced() {
                            keeper.outbox().tell(outbox::Input::NetworkGone);
                            let went_down = !retry.down();
                            if retry.network_gone(crate::time::Instant::now()) {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            if went_down {
                                history.offline();
                            }
                        }
                    }
                    Some(MatrixCmd::Previews(wanted)) => {
                        // (Turned on while the list still waits: it is seen to with the rest.)
                        if previews.set_enabled(wanted) && !(wanted && first_room.holds()) {
                            previews.listen(client, &rooms, left);
                            let _ = previews.hydrate(&rooms, left, &ignored);
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    Some(MatrixCmd::Verification(command)) => verifier.handle(command).await,
                    Some(MatrixCmd::Manage(command)) => {
                        if let manage::ManageCmd::Info { room_id } = &command {
                            bridge_fetcher.request(room_id);
                        }
                        manager.handle(command);
                    }
                    Some(MatrixCmd::Devices(command)) => devices.handle(command),
                    Some(MatrixCmd::Keywords(command)) => keywords.handle(command),
                    Some(MatrixCmd::Push(command)) => pusher.handle(command),
                    Some(MatrixCmd::Identity(command)) => identities.handle(command),
                    #[cfg(not(target_family = "wasm"))]
                    Some(MatrixCmd::Agent(command)) => agent.handle(command),
                    Some(MatrixCmd::Collect(command)) => collector.handle(command),
                    Some(MatrixCmd::SearchMessages { generation, query }) => {
                        searcher.start(generation, query);
                    }
                    Some(MatrixCmd::WaitedTold) => waited::told(client, &self.fenced).await,
                    Some(MatrixCmd::AskQueued { request }) => {
                        let (client, events) = (client.clone(), self.events.clone());
                        let listed = timelines.listed_drafts();
                        // (Asked before the send queue is: what goes over from one to the other
                        // meanwhile is found in both, not in none.)
                        let before = timelines.alone_waits();
                        // (It comes each second while the question stands.)
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(async move {
                            let look = Queued::of_session(&client, &listed);
                            let (queued, drafts) = look.await;
                            let _ = events.send(MatrixEvent::Queued {
                                request: Some(request),
                                queued: queued.or_before(before),
                                drafts,
                            });
                        });
                    }
                    Some(MatrixCmd::CancelSearch) => searcher.cancel(),
                    Some(MatrixCmd::SearchHistory { enabled }) => {
                        // Kept for the next session too.
                        self.options.search_history = enabled;
                        history.set_enabled(enabled);
                    }
                    Some(MatrixCmd::IgnoreUser { request, user_id }) => {
                        ignore_tracker.set(request, user_id, true);
                    }
                    Some(MatrixCmd::UnignoreUser { request, user_id }) => {
                        ignore_tracker.set(request, user_id, false);
                    }
                    Some(MatrixCmd::ReportContent {
                        room_id,
                        event_id,
                        reason,
                    }) => {
                        let client = client.clone();
                        let events = self.events.clone();
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(run_guarded_report_content(
                            events.clone(),
                            async move {
                                safety::report_content(client, events, room_id, event_id, reason)
                                    .await;
                            },
                        ));
                    }
                    Some(MatrixCmd::SearchUsers { generation, query }) => {
                        user_searcher.start(generation, query);
                    }
                    Some(MatrixCmd::CancelUserSearch) => user_searcher.cancel(),
                    Some(MatrixCmd::FetchUserProfile {
                        request,
                        user_id,
                        room_id,
                    }) => people_mgr.fetch_user_profile(request, user_id, room_id),
                    Some(MatrixCmd::SetOwnDisplayName { name }) => {
                        people_mgr.set_display_name(name);
                    }
                    Some(MatrixCmd::SetOwnAvatar { source, metadata }) => {
                        people_mgr.set_avatar(source, metadata);
                    }
                    Some(MatrixCmd::RemoveOwnAvatar) => {
                        people_mgr.remove_avatar();
                    }
                    Some(MatrixCmd::SearchDirectory {
                        generation,
                        query,
                        server,
                    }) => dir_searcher.start(generation, query, server),
                    Some(MatrixCmd::DirectoryNextPage { generation }) => {
                        dir_searcher.next_page(generation);
                    }
                    Some(MatrixCmd::CancelDirectorySearch) => dir_searcher.cancel(),
                    Some(MatrixCmd::EnsureEmotePacks { room_id }) => emote_mgr.ensure(room_id),
                    Some(MatrixCmd::SetImagePackEnabledGlobally {
                        room_id,
                        state_key,
                        enabled,
                    }) => emote_mgr.set_enabled_globally(room_id, state_key, enabled),
                    Some(MatrixCmd::MeasureStores { generation }) => {
                        if let Some(old) = measuring.take() {
                            old.abort();
                        }
                        let client = client.clone();
                        let events = self.events.clone();
                        while session_tasks.try_join_next().is_some() {}
                        measuring = Some(session_tasks.spawn(async move {
                            measure_stores(client, events, generation).await;
                        }));
                    }
                    Some(MatrixCmd::DeclineCall { room_id, event_id }) => {
                        calls.decline_call(room_id, event_id);
                    }
                    Some(MatrixCmd::OpenCallLink { room_id }) => {
                        calls.open_call_link(room_id);
                    }
                    Some(command) => match command.home() {
                        Home::Timelines => timelines.handle_in_session(command).await,
                        // For a login that has ended.
                        Home::Login => drop(command),
                        Home::Session => command.has_no_arm(),
                    },
                }
            }
        };
        if !matches!(end, SessionEnd::Shutdown) {
            // Nothing goes out any more, through the queues or past them.
            Box::pin(keeper.end()).await;
        }
        sync_ops.end().await;
        spaces_summarizer.cancel();
        // On `Abandoned` (lost `mr.worker` on freeze takeover, JS trap, or panic), stop the
        // token saver and active sync FIRST before tearing down local state (the send queues are
        // off already).
        if matches!(end, SessionEnd::Abandoned) {
            token_saver.shutdown().await;
            let _ = rt::timeout(Duration::from_secs(2), stop_sync(&sync, &sync_started)).await;
        }
        drop(power_handler);
        drop(space_child_handler);
        drop(rtc_notify_handler);
        drop(call_member_handler);
        member_follower.abort_all();
        invitation_check.abort_all();
        late_follower.abort_all();
        bridge_tasks.abort_all();
        drop(emote_handlers);
        drop(room_state_handlers);
        if matches!(end, SessionEnd::Abandoned) {
            verifier.abandon().await;
        } else {
            verifier.stop().await;
        }
        unwedge.stop();
        people_mgr.stop();
        manager.stop();
        devices.stop();
        keywords.stop();
        pusher.stop();
        identities.stop();
        #[cfg(not(target_family = "wasm"))]
        agent.stop();
        collector.stop();
        calls.stop();
        emote_mgr.stop();
        searcher.cancel();
        history.stop().await;
        user_searcher.stop();
        dir_searcher.stop();
        ignore_tracker.stop();
        session_tasks.abort_all();
        drop(measuring);
        left.stop();
        if matches!(end, SessionEnd::Shutdown) {
            // Give files sent right before quitting a moment to reach the send queue's
            // persistent store before tearing timelines down.
            timelines.finish_uploads(upload::SHUTDOWN_WAIT).await;
            // (Until here, for what was written or forwarded right before quitting.)
            Box::pin(keeper.end()).await;
        }
        // (Nothing is stored any more: this loop did it.)
        self.ended.firsts = timelines.first_drafts();
        timelines.stop().await;
        // Do not hang on exit if the server is unreachable (already stopped above on Abandoned).
        if !matches!(end, SessionEnd::Abandoned) {
            let _ = rt::timeout(Duration::from_secs(2), stop_sync(&sync, &sync_started)).await;
        }
        sync_guard.disarm();
        // It begins no save after this. One whose file is being written goes on: what is
        // next done with the session file waits for it ([`TokenWrites`]).
        token_saver.shutdown().await;
        // Once more on the way out, in case a refresh happened during the shutdown
        // (never on `Abandoned` or while fenced).
        let saving = TokenSave {
            paths: self.paths.clone(),
            client: client.clone(),
            passphrase: zeroize::Zeroizing::new(passphrase.to_owned()),
            in_keyring,
            keyring_profile: keyring_profile.map(str::to_owned),
            writes: token_writes.clone(),
        };
        if matches!(end, SessionEnd::Shutdown)
            && !self.is_fenced()
            && let Err(err) = saving.save().await
            // Refused for a fence that came up meanwhile: nothing failed.
            && !self.is_fenced()
        {
            tracing::error!(why = %crate::logsafe::kind_any(&err), "could not save the session");
        }
        Ok(end)
    }
}

/// Panic-guarded wrapper for `MatrixCmd::Recover`: whether the key was accepted.
async fn run_guarded_recover(
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = Result<Recovered, String>>,
) -> bool {
    let events_fail = events.clone();
    let recovered = std::sync::atomic::AtomicBool::new(false);
    crate::reply_guard::run_or_reply_on_panic(
        "session::recover",
        async {
            let result = work.await;
            recovered.store(result.is_ok(), std::sync::atomic::Ordering::Relaxed);
            let _ = events.send(MatrixEvent::RecoverResult(result));
        },
        move || {
            let _ = events_fail.send(MatrixEvent::RecoverResult(Err(
                "Recovery failed unexpectedly.".to_owned(),
            )));
        },
    )
    .await;
    recovered.into_inner()
}

/// Panic-guarded wrapper for what follows `MatrixCmd::Recover`: fetching what was caught
/// while the account was logged out.
async fn run_guarded_fetching(
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = ()>,
) {
    crate::reply_guard::run_or_reply_on_panic("session::fetch_caught", work, move || {
        let _ = events.send(MatrixEvent::Devices(DevicesEvent::Fetching(
            Fetching::Failed(Some("something went wrong on this device")),
        )));
    })
    .await;
}

/// Panic-guarded wrapper for `MatrixCmd::ReportContent`.
async fn run_guarded_report_content(
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = ()>,
) {
    crate::reply_guard::run_or_reply_on_panic("session::report_content", work, move || {
        let _ = events.send(MatrixEvent::ReportResult(Err(
            "Reporting the message failed unexpectedly.".to_owned(),
        )));
    })
    .await;
}

/// Emits `LoggedIn` (plus any post-login notice and initial `Connecting` status) only
/// after `SyncService::build()` and `all_rooms()` both succeeded (`A4-4`).
fn emit_session_started(
    events: &crate::matrix::MatrixEventTx,
    user_id: String,
    post_notice: Option<String>,
) {
    let _ = events.send(MatrixEvent::LoggedIn { user_id });
    if let Some(notice) = post_notice {
        let _ = events.send(MatrixEvent::ActionFailed(notice));
    }
    let _ = events.send(MatrixEvent::Sync(SyncStatus::Connecting));
}

/// The answer a piece of work owes the UI, given once: by [`Self::give`], or, if the
/// work ends without it (the session stopped it, or it was dropped), the one it was
/// made with. So a message or a file whose task is stopped half-way is still answered
/// as not sent, and its text goes back to its conversation instead of waiting for an
/// answer that never comes. The channel counts the answers owed, so that a crash is
/// told only after those of the work it stopped ([`MatrixEventTx::answers_owed`]).
struct Owed {
    events: crate::matrix::MatrixEventTx,
    owed: Option<MatrixEvent>,
}

impl Owed {
    fn new(events: crate::matrix::MatrixEventTx, if_stopped: MatrixEvent) -> Self {
        events.answer_owed();
        Self {
            events,
            owed: Some(if_stopped),
        }
    }

    /// Of something that says by itself what becomes of it: it is only counted.
    fn nothing(events: crate::matrix::MatrixEventTx) -> Self {
        events.answer_owed();
        Self { events, owed: None }
    }

    /// From here on, stopping the work answers nothing.
    fn owe_nothing(&mut self) {
        self.owed = None;
    }

    /// From here on, stopping the work answers with `answer`.
    fn owe(&mut self, answer: MatrixEvent) {
        self.owed = Some(answer);
    }
}

impl Drop for Owed {
    fn drop(&mut self) {
        if let Some(answer) = self.owed.take() {
            let _ = self.events.send(answer);
        }
        self.events.answer_given();
    }
}

/// What a message or files stopped half-way are answered with.
const STOPPED: &str = "The connection stopped before it was sent";

/// How the login by a code ended for the worker's loop.
#[cfg(not(target_family = "wasm"))]
enum ByCode {
    LoggedIn(Box<session::ActiveSession>),
    /// Told already; the login screen goes on.
    Ended,
    /// The app is closing.
    Closing,
}

/// Runs the login `request` by a code beside the command channel, to its end: what stops
/// it (the user, the app closing) is passed on to it, and then it is waited for.
#[cfg(not(target_family = "wasm"))]
async fn log_in_by_code(
    paths: &Paths,
    options: &mut WorkerOptions,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    events: &MatrixEventTx,
    client_slot: &ActiveClientSlot,
    request: u64,
    homeserver: &str,
) -> ByCode {
    use session::by_code::{Attempt, NotLoggedIn, Stop, Times, login};
    let (typed, digits) = unbounded_channel();
    let (stopper, stop) = tokio::sync::watch::channel(Stop::No);
    let tell = |step| {
        let _ = events.send(MatrixEvent::LoginQr { request, step });
    };
    // A copy: the setting may change while the login goes on.
    let login_options = *options;
    let login = login(
        Attempt {
            paths,
            homeserver,
            options: &login_options,
            slot: Some(client_slot),
            digits,
            stop,
            times: Times::default(),
        },
        tell,
    );
    tokio::pin!(login);
    let mut closing = false;
    let result = loop {
        tokio::select! {
            biased;
            result = &mut login => break result,
            command = commands.recv(), if !closing => match command {
                Some(MatrixCmd::Shutdown | MatrixCmd::Abandon) | None => {
                    closing = true;
                    stopper.send_replace(Stop::Quit);
                }
                Some(MatrixCmd::CancelLogin) => {
                    stopper.send_replace(Stop::Cancel);
                }
                Some(MatrixCmd::LoginQrDigits { request: of, digits }) => {
                    if of == request {
                        let _ = typed.send(digits);
                    }
                }
                Some(MatrixCmd::SearchHistory { enabled }) => {
                    options.search_history = enabled;
                }
                // Nothing is sent while a login is under way: a message or files go back
                // to their conversation.
                Some(command) => {
                    refuse_send(events, &command, NOT_CONNECTED);
                }
            },
        }
    };
    match result {
        // Complete before it could be stopped: it is there at the next start.
        Ok(active) if closing => {
            session::close(paths, active).await;
            ByCode::Closing
        }
        Ok(active) => ByCode::LoggedIn(Box::new(active)),
        Err(NotLoggedIn { end, left }) => {
            tell(QrLoginStep::Ended { end, left });
            if closing {
                ByCode::Closing
            } else {
                ByCode::Ended
            }
        }
    }
}

/// Registers a sync event handler that marks `room_id` dirty in [`manage::Manager`] on arrival.
fn watch_room_state<Ev>(
    client: &Client,
    refresh: &std::sync::Arc<manage::Refresh>,
) -> matrix_sdk::event_handler::EventHandlerDropGuard
where
    Ev: matrix_sdk::event_handler::SyncEvent + serde::de::DeserializeOwned + Send + Sync + 'static,
{
    let refresh = refresh.clone();
    let handle = client.add_event_handler(move |_ev: Ev, room: matrix_sdk::Room| {
        let refresh = refresh.clone();
        async move {
            manage::bump_refresh(&refresh, room.room_id().as_str());
        }
    });
    client.event_handler_drop_guard(handle)
}

#[cfg(test)]
mod tests;
