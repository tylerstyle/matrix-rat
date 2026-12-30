mod on_a_server;

use std::time::Duration;

use matrix_sdk::ruma::MxcUri;
use tokio::sync::watch;

use super::ignored::{IgnoreOp, IgnoredSet, LOCAL_IGNORE_GRACE, Recent, handle_ignore_op};
use super::report::report_within;
use super::safe_mxc;
use crate::matrix::MatrixEvent;
use crate::matrix::spaces::fake;

/// A change of the ignore list and a report the server never answers are given up
/// after their budget and told: the ignore queue waited on (and every change behind
/// it), and in the browser so did the report's popup, for ever.
#[tokio::test]
async fn an_ignore_and_a_report_the_server_never_answers_are_told_as_too_slow() {
    let room = "!r:localhost";
    let server = fake::Server::answering(
        serde_json::json!({ "join": { room: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            (request.method == "PUT" && request.path.contains("/account_data/")
                || request.path.contains("/report/"))
            .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let (tx, _rx) = watch::channel(IgnoredSet::default());
    let mut recent = Recent::new(LOCAL_IGNORE_GRACE);
    let op = IgnoreOp::Set {
        request: 7,
        user_id: "@bob:localhost".to_owned(),
        ignore: true,
    };
    let short = Duration::from_millis(300);
    let ignored = tokio::time::timeout(
        Duration::from_secs(5),
        handle_ignore_op(&client, &events, &tx, &mut recent, op, short),
    )
    .await;
    assert!(ignored.is_ok(), "the ignore queue waited on");
    let Ok(MatrixEvent::IgnoreResult {
        request: 7,
        result: Err(why),
        ..
    }) = shown.try_recv()
    else {
        panic!("not told");
    };
    assert_eq!(why, "the server did not answer in time");

    let reported = tokio::time::timeout(
        Duration::from_secs(5),
        report_within(&client, room, "$e:localhost", None, short),
    )
    .await
    .expect("the report waited on");
    assert_eq!(
        reported,
        Err("the server did not answer in time".to_owned())
    );
}

#[test]
fn safe_mxc_validates_scheme_authority_media_and_control_chars() {
    fn uri(s: &str) -> &MxcUri {
        s.into()
    }
    assert_eq!(
        safe_mxc(uri("mxc://example.org/abc123")),
        Some("mxc://example.org/abc123".to_owned())
    );
    assert_eq!(safe_mxc(uri("mxc://example.org/")), None);
    assert_eq!(safe_mxc(uri("https://example.org/abc")), None);
    assert_eq!(safe_mxc(uri("mxc://../abc")), None);
    assert_eq!(safe_mxc(uri("mxc://example.org/abc\ndef")), None);
}
