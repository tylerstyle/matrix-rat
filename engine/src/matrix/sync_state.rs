//! What the SDK says of the sync, and what it means here: the words of the status bar and of the log,
//! whether an error is the event cache's or the end of the session (a token the server no longer
//! takes), and whether the list of rooms has come. The state of the recovery gets its word here too.

use matrix_sdk::encryption::recovery::RecoveryState;
use matrix_sdk_ui::sync_service::{State, SyncService};

use crate::matrix::{RecoveryStatus, SyncStatus};

/// What made the sync fail, reduced to what may be shown and logged.
pub(super) fn sync_why(err: &matrix_sdk_ui::sync_service::Error) -> crate::logsafe::Why {
    use crate::logsafe::Why;
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};
    match err {
        Error::RoomList(room_list_service::Error::SlidingSync(err))
        | Error::EncryptionSync(
            encryption_sync_service::Error::SlidingSync(err)
            | encryption_sync_service::Error::LockError(err)
            | encryption_sync_service::Error::ClientError(err),
        ) => crate::logsafe::kind(err),
        Error::RoomList(room_list_service::Error::EventCache(err)) => {
            crate::logsafe::event_cache(err)
        }
        Error::RoomList(
            room_list_service::Error::UnknownList(_) | room_list_service::Error::RoomNotFound(_),
        ) => Why::Word("room list"),
        Error::Supervisor => Why::Word("sync supervisor"),
    }
}

/// What that says of the server, for those who fail and are not told why (`reach`). [`sync_why`]
/// does not say it of a token that could not be renewed: it names the step.
pub(super) fn sync_heard(err: &matrix_sdk_ui::sync_service::Error) -> crate::logsafe::Heard {
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};
    match err {
        Error::RoomList(room_list_service::Error::SlidingSync(err))
        | Error::EncryptionSync(
            encryption_sync_service::Error::SlidingSync(err)
            | encryption_sync_service::Error::LockError(err)
            | encryption_sync_service::Error::ClientError(err),
        ) => super::reason::heard(err),
        Error::RoomList(room_list_service::Error::EventCache(err)) => super::reason::heard(err),
        Error::RoomList(
            room_list_service::Error::UnknownList(_) | room_list_service::Error::RoomNotFound(_),
        )
        | Error::Supervisor => crate::logsafe::Heard::Unknown,
    }
}

/// Whether the sync failed in the event cache. matrix-sdk 0.21.0 puts a room's new events
/// into its chain in memory before it stores them (`handle_sync` in its room event cache's
/// state) and keeps them there when the store fails; every later sync of that room then fails
/// against the store ("item not found"), until the event cache starts anew. On an iPhone, one
/// aborted IndexedDB transaction was enough to leave it stuck like that, and a reload of the
/// page cleared it.
pub(super) fn event_cache_failed(err: &matrix_sdk_ui::sync_service::Error) -> bool {
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};
    let in_cache = |err: &matrix_sdk::Error| {
        matches!(
            err,
            matrix_sdk::Error::EventCache(_) | matrix_sdk::Error::EventCacheStore(_)
        )
    };
    match err {
        Error::RoomList(room_list_service::Error::EventCache(_)) => true,
        Error::RoomList(room_list_service::Error::SlidingSync(err))
        | Error::EncryptionSync(
            encryption_sync_service::Error::SlidingSync(err)
            | encryption_sync_service::Error::LockError(err)
            | encryption_sync_service::Error::ClientError(err),
        ) => in_cache(err),
        Error::RoomList(
            room_list_service::Error::UnknownList(_) | room_list_service::Error::RoomNotFound(_),
        )
        | Error::Supervisor => false,
    }
}

/// The sync's state for the session loop, polled only when it woke: an eyeball
/// subscriber, which keeps a waker on every poll that finds nothing new until the state
/// changes. Polled on every turn of the loop, it kept one more each time, for the whole
/// session (`wakers`).
pub(super) fn sync_states(
    sync: &SyncService,
) -> crate::wakers::Woken<impl futures::Stream<Item = State> + use<>> {
    crate::wakers::Woken::new(sync.state())
}

/// The room list's state for the session loop, polled only when it woke (an eyeball
/// subscriber, as [`sync_states`] says).
pub(super) fn list_states(
    sync: &SyncService,
) -> crate::wakers::Woken<
    impl futures::Stream<Item = matrix_sdk_ui::room_list_service::State> + use<>,
> {
    crate::wakers::Woken::new(sync.room_list_service().state())
}

/// Whether the room list has had an answer from the server in this state.
pub(super) fn caught_up_in(state: &matrix_sdk_ui::room_list_service::State) -> bool {
    use matrix_sdk_ui::room_list_service::State;
    matches!(state, State::SettingUp | State::Recovering | State::Running)
}

/// Whether the sync service ended because the server no longer takes the session's
/// token, and if so whether it is a soft logout (the device may log in again), as the
/// server said: what `SessionChange::UnknownToken` tells as well.
pub(super) fn token_rejected(err: &matrix_sdk_ui::sync_service::Error) -> Option<bool> {
    use matrix_sdk::authentication::oauth::OAuthError;
    use matrix_sdk::authentication::oauth::error::{BasicErrorResponseType, RequestTokenError};
    use matrix_sdk::ruma::api::error::ErrorKind;
    use matrix_sdk::{HttpError, RefreshTokenError};
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};
    let (Error::RoomList(room_list_service::Error::SlidingSync(err))
    | Error::EncryptionSync(encryption_sync_service::Error::SlidingSync(err))) = err
    else {
        return None;
    };
    // In a session with a refresh token the SDK refreshes after such an answer; when the
    // server turns the refresh down too, the sync ends with the refresh's error. What
    // counts as turned down is the SDK's own rule (`RefreshTokenError::session_rejection`,
    // which also picks the data it tells as the session change): a 401 "unknown token"
    // says soft or not as a sync's would, an OAuth `invalid_grant` is a hard one. One
    // more is ours, below: a 403 "forbidden". A refresh that just failed (a 502, no
    // network, another OAuth error) is none.
    if let matrix_sdk::Error::Http(http) = err
        && let HttpError::RefreshToken(refresh) = http.as_ref()
    {
        return match refresh {
            RefreshTokenError::MatrixAuth(refused) => {
                let answer = refused.as_client_api_error()?;
                match (
                    answer.status_code.as_u16(),
                    refused.client_api_error_kind()?,
                ) {
                    (401, ErrorKind::UnknownToken(data)) => Some(data.soft_logout),
                    // What Synapse and Tuwunel say of a refresh token that was used
                    // before (a profile put back from an older copy, or a program killed
                    // before it had the new one) or that expired. The SDK takes it for a
                    // refresh that failed and tells no session change, so the sync was
                    // tried again for ever, "offline", with no way to log in. The server
                    // does not say that the device is gone: soft, so that the device and
                    // its store stay.
                    (403, ErrorKind::Forbidden) => Some(true),
                    _ => None,
                }
            }
            RefreshTokenError::OAuth(refused) => matches!(
                refused.as_ref(),
                OAuthError::RefreshToken(RequestTokenError::ServerResponse(answer))
                    if *answer.error() == BasicErrorResponseType::InvalidGrant
            )
            .then_some(false),
            // A session without a refresh token: the SDK never ends a request with this.
            // It hands the request the server's own answer, which the lines below read,
            // and tells the session change with that answer's data, soft or not. Alone
            // it says neither; taken as hard it would forget the store of a device the
            // server only logged out softly, so the session change decides.
            RefreshTokenError::RefreshTokenRequired => None,
        };
    }
    let ErrorKind::UnknownToken(data) = err.client_api_error_kind()? else {
        return None;
    };
    Some(data.soft_logout)
}

/// What the bar says of a sync that is not failing; `answered`: the server has answered since
/// it was started. That it runs means only that its requests go out.
pub(super) fn sync_status(state: &State, answered: bool) -> SyncStatus {
    match state {
        State::Running if answered => SyncStatus::Synced,
        State::Idle | State::Running => SyncStatus::Connecting,
        // (One that failed is not asked about: what is said of it is for `Retry` to say.)
        State::Offline | State::Error(_) => SyncStatus::Offline,
        State::Terminated => SyncStatus::Stopped,
    }
}

pub(super) fn recovery_status(state: RecoveryState) -> RecoveryStatus {
    match state {
        RecoveryState::Unknown => RecoveryStatus::Unknown,
        RecoveryState::Enabled => RecoveryStatus::Ready,
        RecoveryState::Disabled => RecoveryStatus::NotSetUp,
        RecoveryState::Incomplete => RecoveryStatus::NeedsKey,
    }
}

#[cfg(test)]
mod tests;
