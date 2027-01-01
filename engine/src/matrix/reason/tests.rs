use std::sync::Arc;

use anyhow::anyhow;
use matrix_sdk::authentication::oauth::OAuthError;
use matrix_sdk::authentication::oauth::error::{
    HttpClientError, OAuthDiscoveryError, RequestTokenError,
};
use matrix_sdk::encryption::identities::RequestVerificationError;
use matrix_sdk::encryption::recovery::RecoveryError;
use matrix_sdk::event_cache::EventCacheError;
use matrix_sdk::paginators::PaginatorError;
use matrix_sdk::reqwest::StatusCode;
use matrix_sdk::room::{edit, reply::ReplyError};
use matrix_sdk::ruma::api::error::ErrorBody;
use matrix_sdk::send_queue::RoomSendQueueError;
use matrix_sdk::{ClientBuildError, StoreError};
use matrix_sdk_ui::timeline::{self, PaginationError, RedactError};

use super::*;
use crate::logsafe::tests::refused;

const NOT_REACHED: &str = "the server could not be reached";

/// What a request fails with that nobody listens to. The port was ours a moment ago, so that nothing
/// else is on it.
pub(in crate::matrix) async fn unreachable() -> HttpError {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", port.local_addr().unwrap());
    drop(port);
    HttpError::from(matrix_sdk::reqwest::get(url).await.unwrap_err())
}

/// What a request fails with whose connection is taken and never answered.
pub(in crate::matrix) async fn unanswered() -> HttpError {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", port.local_addr().unwrap());
    let patience = std::time::Duration::from_millis(50);
    let client = matrix_sdk::reqwest::Client::builder().timeout(patience);
    let answer = client.build().unwrap().get(url).send().await;
    HttpError::from(answer.unwrap_err())
}

/// What a request fails with whose answer breaks off.
pub(in crate::matrix) async fn broken_off() -> HttpError {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 4096]).await;
        let begun = b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n{";
        let _ = stream.write_all(begun).await;
    });
    let answer = matrix_sdk::reqwest::get(url).await.unwrap();
    let err = answer.bytes().await.unwrap_err();
    server.await.unwrap();
    HttpError::from(err)
}

/// A new token was wanted first, and the request for it failed.
pub(in crate::matrix) fn renewing(err: HttpError) -> HttpError {
    HttpError::RefreshToken(RefreshTokenError::MatrixAuth(Arc::new(err)))
}

/// A server that is slow is not one that is not there, and one whose answer breaks off has answered.
#[tokio::test]
async fn only_a_server_that_nobody_reached_is_told_as_one() {
    use Heard::{Answered, Nobody, Unknown};
    let unreadable = "the server's answer could not be read";
    // (That one says nothing of the request which needed the token: only that there is none.)
    let no_token = "your login could not be renewed";
    for (err, says, expected) in [
        (unreachable().await, Nobody, NOT_REACHED),
        (unanswered().await, Unknown, requests::TOO_SLOW),
        (broken_off().await, Answered, unreadable),
        (renewing(unreachable().await), Nobody, NOT_REACHED),
        (renewing(unanswered().await), Unknown, requests::TOO_SLOW),
        (renewing(broken_off().await), Answered, no_token),
        (
            HttpError::RefreshToken(RefreshTokenError::RefreshTokenRequired),
            Unknown,
            no_token,
        ),
    ] {
        let err = matrix_sdk::Error::from(err);
        let why = logsafe::kind(&err);
        assert_eq!(heard(&err), says, "{why}");
        assert_eq!(nobody_was_reached(&err), says == Nobody, "{why}");
        assert_eq!(explain(&err), expected, "{why}");
    }
}

#[test]
fn what_the_server_refused_is_told_with_its_own_words_where_they_tell_more() {
    let said = "You are not invited";
    let told = |status, kind, said| explain(&refused(status, kind, said));
    for (kind, words, expected) in [
        (ErrorKind::NotFound, "", "not found"),
        (ErrorKind::NotFound, said, "not found (You are not invited)"),
        (
            ErrorKind::Forbidden,
            said,
            "not allowed (You are not invited)",
        ),
        (ErrorKind::RoomInUse, said, "that address is already taken"),
        (
            ErrorKind::BadJson,
            said,
            "the server did not accept it (You are not invited)",
        ),
        (ErrorKind::Unknown, "", "the server refused"),
        (ErrorKind::Unknown, said, said),
    ] {
        assert_eq!(told(StatusCode::FORBIDDEN, kind, words), expected);
    }
    // It refused nothing: it could not even look at it.
    let busy = |words| told(StatusCode::SERVICE_UNAVAILABLE, ErrorKind::Unknown, words);
    assert_eq!(busy(""), "the server has a problem; try again later");
    assert_eq!(busy("Down until noon"), "Down until noon");
    // They are somebody else's: safe for the terminal, and not without end.
    let long = format!("\u{1b}[31mNo\u{202e}\n{}", "x".repeat(5_000));
    let shown = told(StatusCode::FORBIDDEN, ErrorKind::Unknown, &long);
    assert!(!shown.contains(['\u{1b}', '\u{202e}', '\n']), "{shown:?}");
    assert!(crate::text::width(&shown) <= SERVER_TEXT, "{shown}");
}

/// A proxy before the server answers with a page of its own.
#[test]
fn an_answer_that_is_none_of_the_matrix_servers_is_told_by_its_status() {
    let page = ErrorBody::NotJson {
        bytes: "<html>nginx/1.29</html>".into(),
        deserialization_error: std::sync::Arc::new(serde_json::from_str::<u8>("<").unwrap_err()),
    };
    let answer = page.into_error(StatusCode::BAD_GATEWAY);
    let err = HttpError::from(matrix_sdk::ruma::api::error::FromHttpResponseError::Server(
        matrix_sdk::ruma::api::client::uiaa::UiaaResponse::MatrixError(answer),
    ));
    assert_eq!(
        explain(&err),
        "the server has a problem; try again later",
        "{err}"
    );
}

/// The SDK's errors hold the failed request in many ways, and some do not name it as their cause.
#[tokio::test]
async fn a_server_nobody_reaches_is_told_so_wherever_the_error_of_the_request_is_kept() {
    let sdk = || async { matrix_sdk::Error::from(unreachable().await) };
    let boxed = || async { Box::new(sdk().await) };
    let cache = || async { EventCacheError::PaginationError(sdk().await.into()) };
    let kept: Vec<(&str, Box<dyn Error>)> = vec![
        ("the request", Box::new(unreachable().await)),
        ("the SDK's own", Box::new(sdk().await)),
        (
            "a cached one",
            Box::new(HttpError::Cached(unreachable().await.into())),
        ),
        (
            "a new token",
            Box::new(HttpError::RefreshToken(RefreshTokenError::MatrixAuth(
                unreachable().await.into(),
            ))),
        ),
        (
            "a new token, over a connection that broke",
            Box::new(HttpError::RefreshToken(RefreshTokenError::OAuth(Arc::new(
                OAuthError::RefreshToken(RequestTokenError::Request(HttpClientError::Io(
                    std::io::ErrorKind::ConnectionReset.into(),
                ))),
            )))),
        ),
        (
            "a client",
            Box::new(ClientBuildError::Http(unreachable().await)),
        ),
        (
            "a login",
            Box::new(OAuthError::Discovery(OAuthDiscoveryError::Http(
                unreachable().await,
            ))),
        ),
        ("recovery", Box::new(RecoveryError::Sdk(sdk().await))),
        ("older messages", Box::new(cache().await)),
        (
            "the event cache's in the SDK's",
            Box::new(matrix_sdk::Error::EventCache(Box::new(cache().await))),
        ),
        (
            "a page around a message",
            Box::new(PaginatorError::SdkError(sdk().await.into())),
        ),
        ("an answer", Box::new(ReplyError::Fetch(boxed().await))),
        (
            "an answer in the SDK's",
            Box::new(matrix_sdk::Error::ReplyError(ReplyError::Fetch(
                boxed().await,
            ))),
        ),
        ("an edit", Box::new(edit::EditError::Fetch(boxed().await))),
        (
            "an edit in the queue",
            Box::new(RoomSendQueueError::Edit(edit::EditError::Fetch(
                boxed().await,
            ))),
        ),
        (
            "a deletion in the timeline",
            Box::new(timeline::Error::RedactError(RedactError::HttpError(
                unreachable().await,
            ))),
        ),
        (
            "a page in the timeline",
            Box::new(timeline::Error::PaginationError(
                PaginationError::EventCache(cache().await),
            )),
        ),
        (
            "an edit in the timeline",
            Box::new(timeline::Error::EditError(timeline::EditError::RoomError(
                edit::EditError::Fetch(boxed().await),
            ))),
        ),
        (
            "an answer in the timeline",
            Box::new(timeline::Error::ReplyError(ReplyError::Fetch(
                boxed().await,
            ))),
        ),
        (
            "the timeline in an answer of ours",
            Box::new(PageError::Timeline(timeline::Error::PaginationError(
                PaginationError::EventCache(cache().await),
            ))),
        ),
    ];
    let told = kept.iter().map(|(kept, err)| (*kept, instead_of(&**err)));
    let wrong: Vec<_> = told
        .filter(|(_, told)| told.as_deref() != Some(NOT_REACHED))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The SDK does not say why a change of the notification rules failed. "The server did not take it"
/// was told where nobody had been there to take it.
#[test]
fn a_change_of_the_notification_rules_says_what_is_known_and_names_no_rule() {
    use NotificationSettingsError as E;
    let reach = Reach::default();
    let of_a_request = [
        E::UnableToAddPushRule,
        E::UnableToRemovePushRule,
        E::UnableToUpdatePushRule,
        E::UnableToSavePushRules,
    ];
    for err in &of_a_request {
        reach.set_lost(true);
        assert_eq!(of_push_rules(err, &reach), NOT_REACHED, "{err}");
        // It can be either of the two.
        reach.set_lost(false);
        let told = of_push_rules(err, &reach);
        assert!(
            told.contains("did not answer or did not take it"),
            "{err}: {told}"
        );
    }
    // These come before the server is asked.
    for (err, expected) in [
        (
            E::RuleNotFound("!secret:example.org".into()),
            "the rule for it is not there any more",
        ),
        (
            E::InvalidParameter("!secret:example.org".into()),
            "the rule for it is not valid",
        ),
    ] {
        for lost in [true, false] {
            reach.set_lost(lost);
            assert_eq!(of_push_rules(&err, &reach), expected);
        }
    }
}

#[tokio::test]
async fn sentences_of_ours_stay_before_the_reason_and_nothing_of_a_library_follows_it() {
    let err = anyhow::Error::from(matrix_sdk::Error::from(unreachable().await))
        .context("could not open the room's messages")
        .context("The room stays closed");
    assert_eq!(
        explain_any(&err),
        format!("The room stays closed: could not open the room's messages: {NOT_REACHED}")
    );
    let err = anyhow!("a poll cannot have these answers");
    assert_eq!(explain_any(&err), "a poll cannot have these answers");
}

#[test]
fn what_a_library_says_of_our_own_failures_is_told_in_our_words() {
    let gone = timeline::Error::RedactError(RedactError::InvalidLocalEchoState);
    let store = StoreError::backend(std::io::Error::other("/home/alice/state.sqlite3"));
    let secret = matrix_sdk::ruma::owned_user_id!("@secret:example.org");
    let no_chat = RequestVerificationError::RoomCreation(secret);
    let cases: [(&(dyn Error + 'static), &str); 6] = [
        // (Its text names the person.)
        (&no_chat, "something unexpected went wrong"),
        (
            &OAuthDiscoveryError::NotSupported,
            "the server does not offer it",
        ),
        (
            &matrix_sdk::Error::InsufficientData,
            "this device does not know enough about it",
        ),
        (&gone, "the message is not there any more"),
        (&store, "this device could not read or write what it keeps"),
        (
            &RoomSendQueueError::RoomNotJoined,
            "your membership in the room does not allow it",
        ),
    ];
    for (err, expected) in cases {
        assert_eq!(instead_of(err).as_deref(), Some(expected), "{err}");
    }
}

/// These are written for the user, or are the system's: they say more than a kind would.
#[test]
fn what_is_written_for_the_user_is_told_as_it_is() {
    let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
    let expected = format!("could not write the file: {full}");
    let err = anyhow::Error::from(full).context("could not write the file");
    assert_eq!(explain_any(&err), expected);
    for err in [
        anyhow::Error::from(PageError::TimedOut),
        anyhow::Error::from(super::super::PlainHttp::Again),
        anyhow::Error::from(super::super::KeyringError::Unavailable("locked".to_owned())),
    ] {
        assert_eq!(explain_any(&err), err.to_string());
    }
}

/// The text of an error gets into a sentence only here, and where the list says so: files of the
/// user's own and the keyring, of which the system's words say what is wrong with them.
#[test]
fn no_other_place_of_the_worker_puts_the_text_of_an_error_into_a_sentence() {
    const FORMS: [&str; 10] = [
        "{err}",
        "{err:#}",
        "{err:?}",
        "{error}",
        "{error:#}",
        "{e}",
        "{e:#}",
        "err.to_string()",
        "error.to_string()",
        "ToString::to_string)?",
    ];
    // What the user picked to write to or read from, or keeps.
    const FILES: [(&str, usize); 6] = [
        ("matrix/collect/archive.rs", 2),
        ("matrix/devices/key_files.rs", 6),
        ("matrix/media/save/folder.rs", 5),
        ("matrix/recovery.rs", 1),
        ("matrix/session/restore.rs", 1),
        ("matrix/session/saved.rs", 3),
    ];
    const KEYRING: [(&str, usize); 4] = [
        ("matrix/keyring/secret_service.rs", 5),
        ("matrix/session/login_again.rs", 1),
        ("matrix/session/new_login.rs", 3),
        ("matrix/session/set_aside.rs", 2),
    ];
    // An error's own `Display`, the copy of one, texts that are only compared, the server's answer
    // to a piece of a file.
    const OTHERS: [(&str, usize); 4] = [
        ("matrix/auth/record/databases.rs", 1),
        ("matrix/big_upload/server_answer.rs", 2),
        ("matrix/paging.rs", 1),
        ("matrix/sdk_error.rs", 1),
    ];
    let mut wrong = Vec::new();
    for (name, code) in crate::sources::of_the_program() {
        if !name.starts_with("matrix/") {
            continue;
        }
        let told = code
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| FORMS.iter().any(|form| line.contains(form)))
            .count();
        let known = [&FILES[..], &KEYRING, &OTHERS].concat();
        let known = known.iter().find(|(file, _)| *file == name);
        let allowed = known.map_or(0, |(_, count)| *count);
        if told != allowed {
            wrong.push(format!("{name}: {told}, not {allowed}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
