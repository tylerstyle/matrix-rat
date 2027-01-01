use matrix_sdk_ui::sync_service::SyncService;

use super::{event_cache_failed, list_states, sync_heard, sync_states, sync_why, token_rejected};
use crate::matrix::tests::TURNS;
use crate::matrix::{left, verify};

/// A sync that ended on a token the server no longer takes ends the session as the
/// session change would (signing in again, or again on this device for a soft
/// logout); any other sync error does not.
#[test]
fn a_sync_that_ends_on_a_rejected_token_ends_the_session() {
    use matrix_sdk::reqwest::StatusCode;
    use matrix_sdk::ruma::api::error::{
        ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody, UnknownTokenErrorData,
    };
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};

    let refused = |status: StatusCode, kind: ErrorKind| {
        let answer =
            ErrorBody::Standard(StandardErrorBody::new(kind, "no".to_owned())).into_error(status);
        matrix_sdk::Error::from(matrix_sdk::HttpError::from(FromHttpResponseError::Server(
            matrix_sdk::RumaApiError::MatrixError(answer),
        )))
    };
    let token = |soft_logout: bool| {
        let mut data = UnknownTokenErrorData::new();
        data.soft_logout = soft_logout;
        refused(StatusCode::UNAUTHORIZED, ErrorKind::UnknownToken(data))
    };
    let rooms = |err| Error::RoomList(room_list_service::Error::SlidingSync(err));
    let keys = |err| Error::EncryptionSync(encryption_sync_service::Error::SlidingSync(err));

    assert_eq!(token_rejected(&rooms(token(false))), Some(false));
    assert_eq!(token_rejected(&keys(token(false))), Some(false));
    assert_eq!(token_rejected(&rooms(token(true))), Some(true));
    // The refresh after it turned down as well (it was taken for a sync that just
    // failed, retried as one until the session change came); one that failed is not.
    let refresh = |refused: matrix_sdk::Error| {
        let matrix_sdk::Error::Http(refused) = refused else {
            unreachable!()
        };
        matrix_sdk::Error::from(matrix_sdk::HttpError::RefreshToken(
            matrix_sdk::RefreshTokenError::MatrixAuth(std::sync::Arc::new(*refused)),
        ))
    };
    assert_eq!(token_rejected(&rooms(refresh(token(true)))), Some(true));
    assert_eq!(token_rejected(&keys(refresh(token(false)))), Some(false));
    assert_eq!(
        token_rejected(&rooms(refresh(refused(
            StatusCode::BAD_GATEWAY,
            ErrorKind::Unknown
        )))),
        None
    );
    let mut data = UnknownTokenErrorData::new();
    data.soft_logout = true;
    assert_eq!(
        token_rejected(&rooms(refresh(refused(
            StatusCode::BAD_REQUEST,
            ErrorKind::UnknownToken(data)
        )))),
        None,
        "a 401 only, as the SDK has it"
    );
    // A refresh token used before, as Synapse and Tuwunel answer it: soft, the device
    // may still be there. A 403 of something in between (a proxy) is not Matrix's.
    assert_eq!(
        token_rejected(&rooms(refresh(refused(
            StatusCode::FORBIDDEN,
            ErrorKind::Forbidden
        )))),
        Some(true)
    );
    assert_eq!(
        token_rejected(&keys(refresh(refused(
            StatusCode::FORBIDDEN,
            ErrorKind::Forbidden
        )))),
        Some(true)
    );
    assert_eq!(
        token_rejected(&rooms(refresh(refused(
            StatusCode::FORBIDDEN,
            ErrorKind::Unknown
        )))),
        None
    );
    // An OAuth refresh the server turned down (`invalid_grant`) is a hard logout, as
    // the SDK tells it; any other OAuth failure is none.
    let oauth = |kind: matrix_sdk::authentication::oauth::error::BasicErrorResponseType| {
        use matrix_sdk::authentication::oauth::error::{RequestTokenError, StandardErrorResponse};
        matrix_sdk::Error::from(matrix_sdk::HttpError::RefreshToken(
            matrix_sdk::RefreshTokenError::OAuth(std::sync::Arc::new(
                matrix_sdk::authentication::oauth::OAuthError::RefreshToken(
                    RequestTokenError::ServerResponse(StandardErrorResponse::new(kind, None, None)),
                ),
            )),
        ))
    };
    {
        use matrix_sdk::authentication::oauth::error::BasicErrorResponseType as Kind;
        assert_eq!(
            token_rejected(&rooms(oauth(Kind::InvalidGrant))),
            Some(false)
        );
        assert_eq!(
            token_rejected(&keys(oauth(Kind::InvalidGrant))),
            Some(false)
        );
        assert_eq!(token_rejected(&rooms(oauth(Kind::InvalidRequest))), None);
        assert_eq!(token_rejected(&rooms(oauth(Kind::InvalidClient))), None);
    }
    // A session without a refresh token: the request ends with the server's own
    // answer, whose data counts (here: soft); alone, the refresh's "no refresh token"
    // is left to the session change.
    assert_eq!(token_rejected(&rooms(token(true))), Some(true));
    assert_eq!(
        token_rejected(&rooms(matrix_sdk::Error::from(
            matrix_sdk::HttpError::RefreshToken(
                matrix_sdk::RefreshTokenError::RefreshTokenRequired
            )
        ))),
        None
    );
    assert_eq!(
        token_rejected(&rooms(refused(StatusCode::FORBIDDEN, ErrorKind::Forbidden))),
        None
    );
    assert_eq!(
        token_rejected(&rooms(matrix_sdk::Error::InsufficientData)),
        None
    );
    assert_eq!(token_rejected(&Error::Supervisor), None);
}

/// What the bar's retry and Settings get to know of a sync's failure: a few safe words,
/// whichever of the two syncs failed, and nothing of the error's text.
#[test]
fn a_failed_sync_is_told_in_a_few_safe_words() {
    use matrix_sdk::reqwest::StatusCode;
    use matrix_sdk::ruma::api::error::{
        ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody,
    };
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};

    let rooms = |err| Error::RoomList(room_list_service::Error::SlidingSync(err));
    let keys = |err| Error::EncryptionSync(encryption_sync_service::Error::SlidingSync(err));
    let stored = || {
        matrix_sdk::Error::StateStore(Box::new(matrix_sdk::StoreError::backend(
            std::io::Error::other("DomException TransactionInactiveError (0): !secret:example.org"),
        )))
    };
    let answer = ErrorBody::Standard(StandardErrorBody::new(
        ErrorKind::Unknown,
        "@alice:example.org broke it".to_owned(),
    ))
    .into_error(StatusCode::BAD_GATEWAY);
    let refused = matrix_sdk::Error::from(matrix_sdk::HttpError::from(
        FromHttpResponseError::Server(matrix_sdk::RumaApiError::MatrixError(answer)),
    ));
    // As on an iPhone: the browser's event cache holds a chunk its store never got.
    let missed = || {
        matrix_sdk::Error::EventCache(Box::new(matrix_sdk::event_cache::EventCacheError::Storage(
            matrix_sdk_base::event_cache::store::EventCacheStoreError::InvalidData {
                details: "item not found".to_owned(),
            },
        )))
    };
    assert!(event_cache_failed(&rooms(missed())));
    assert!(!event_cache_failed(&rooms(stored())));
    assert!(!event_cache_failed(&Error::Supervisor));
    for (err, expected) in [
        (rooms(stored()), "store: TransactionInactiveError"),
        (keys(stored()), "store: TransactionInactiveError"),
        (rooms(missed()), "event cache: item not found"),
        (rooms(refused), "HTTP 502 M_UNKNOWN"),
        (
            Error::RoomList(room_list_service::Error::UnknownList(
                "!secret:example.org".to_owned(),
            )),
            "room list",
        ),
        (Error::Supervisor, "sync supervisor"),
    ] {
        let why = sync_why(&err).to_string();
        assert_eq!(why, expected);
        assert!(!why.contains("secret") && !why.contains("alice"), "{why}");
    }
}

/// Who fails and is not told why goes by what the sync heard last of the server. The token that
/// the sync could not renew is no failure of the server's, and the request for it says what is.
#[tokio::test]
async fn a_failed_sync_tells_whether_the_server_was_heard() {
    use crate::logsafe::Heard::{Answered, Nobody, Unknown};
    use crate::logsafe::tests::refused;
    use crate::matrix::reason::tests::{broken_off, renewing, unanswered, unreachable};
    use matrix_sdk::reqwest::StatusCode;
    use matrix_sdk::ruma::api::error::ErrorKind;
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};

    let busy = || refused(StatusCode::BAD_GATEWAY, ErrorKind::Unknown, "");
    let busy_to_renew = || match busy() {
        matrix_sdk::Error::Http(err) => renewing(*err).into(),
        other => panic!("{other:?}"),
    };
    let store = || {
        matrix_sdk::Error::StateStore(Box::new(matrix_sdk::StoreError::backend(
            std::io::Error::other("full"),
        )))
    };
    for (err, heard) in [
        (busy(), Answered),
        (broken_off().await.into(), Answered),
        (unreachable().await.into(), Nobody),
        (unanswered().await.into(), Unknown),
        (store(), Unknown),
        (busy_to_renew(), Answered),
        (renewing(broken_off().await).into(), Answered),
        (renewing(unreachable().await).into(), Nobody),
        (renewing(unanswered().await).into(), Unknown),
    ] {
        let why = crate::logsafe::kind(&err);
        let keys = encryption_sync_service::Error::SlidingSync(err);
        assert_eq!(sync_heard(&Error::EncryptionSync(keys)), heard, "{why}");
    }
    let lost = matrix_sdk::Error::from(unreachable().await);
    let rooms = |err| Error::RoomList(room_list_service::Error::SlidingSync(err));
    assert_eq!(sync_heard(&rooms(lost)), Nobody);
    assert_eq!(sync_heard(&Error::Supervisor), Unknown);
}

/// The session loop's states (the sync's, the room list's, recovery's) keep no waker
/// for the loop's turns for other things.
#[tokio::test(flavor = "multi_thread")]
async fn a_state_of_the_sdk_keeps_no_waker_for_turns_of_the_loop_it_did_not_wake() {
    use crate::wakers::testing::kept_over_turns;

    let client = left::testing::Server::default().client().await;
    let sync = SyncService::builder(client.clone()).build().await.unwrap();

    // As the SDK hands it out (eyeball's `Subscriber`): a waker more on every turn
    // while the state stays as it is. Not started, the sync stays idle.
    let mut bare = sync.state();
    let kept = kept_over_turns(&mut bare, TURNS);
    assert!(kept >= TURNS, "the state kept {kept} wakers");

    // As the session loop has them: the wrapper keeps the loop's waker once, the
    // state one of the wrapper's (recovery's state may change meanwhile, which lets
    // go of what it kept).
    let mut state = sync_states(&sync);
    assert_eq!(kept_over_turns(&mut state, TURNS), 0);
    assert!(state.kept() <= 1, "the state kept {} wakers", state.kept());
    let mut list = list_states(&sync);
    assert_eq!(kept_over_turns(&mut list, TURNS), 0);
    assert!(
        list.kept() <= 1,
        "the room list's state kept {} wakers",
        list.kept()
    );
    let mut recovery = verify::recovery_states(&client.encryption());
    assert_eq!(kept_over_turns(&mut recovery, TURNS), 0);
    assert!(
        recovery.kept() <= 1,
        "recovery's state kept {} wakers",
        recovery.kept()
    );
}
