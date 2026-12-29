use matrix_sdk::ruma::OwnedMxcUri;

use super::super::slices::UploadError;
use super::{MAX_ANSWER, answer, upload_answered, upload_url};
use crate::upload;

/// The upload goes to the server's media API under its own path; the session is
/// given in a header, never in the address.
#[test]
fn the_upload_address_is_under_the_servers_path() {
    for (server, upload) in [
        (
            "https://example.org",
            "https://example.org/_matrix/media/v3/upload",
        ),
        (
            "https://example.org/",
            "https://example.org/_matrix/media/v3/upload",
        ),
        (
            "https://example.org/matrix/",
            "https://example.org/matrix/_matrix/media/v3/upload",
        ),
        (
            "http://127.0.0.1:6167?x=1#y",
            "http://127.0.0.1:6167/_matrix/media/v3/upload",
        ),
    ] {
        let url = upload_url(&url::Url::parse(server).unwrap()).unwrap();
        assert_eq!(url.as_str(), upload, "{server}");
    }
}

/// The server's answer: where the file is, a session it did not take, or why not in
/// a few safe words; an answer too long or not understood is no address.
#[test]
fn the_servers_answer_to_an_upload_is_read() {
    let failed = |why: &str| Err(UploadError::Failed(why.to_owned()));
    assert_eq!(
        answer(200, r#"{"content_uri":"mxc://example.org/abc"}"#),
        Ok(OwnedMxcUri::from("mxc://example.org/abc"))
    );
    let not_understood = failed("the server's answer was not understood");
    assert_eq!(
        answer(200, r#"{"content_uri":"https://x/y"}"#),
        not_understood
    );
    assert_eq!(answer(200, "<html>"), not_understood);
    assert_eq!(answer(200, &" ".repeat(MAX_ANSWER + 1)), not_understood);
    // Too long to read, its status still counts.
    let long = " ".repeat(MAX_ANSWER + 1);
    assert_eq!(answer(401, &long), Err(UploadError::Unauthorized));
    assert_eq!(answer(413, &long), failed("too large for the server"));
    assert_eq!(answer(502, &long), failed("the server said: 502"));
    assert_eq!(answer(401, ""), Err(UploadError::Unauthorized));
    assert_eq!(answer(0, ""), failed("the server could not be reached"));
    assert_eq!(answer(413, ""), failed("too large for the server"));
    assert_eq!(
        answer(400, r#"{"errcode":"M_TOO_LARGE","error":"big"}"#),
        failed("too large for the server")
    );
    assert_eq!(answer(429, ""), failed("the server asks to slow down"));
    assert_eq!(answer(403, ""), failed("the server did not allow it"));
    assert_eq!(answer(502, "Bad gateway"), failed("the server said: 502"));
    let Err(UploadError::Failed(why)) = answer(
        500,
        &format!(
            r#"{{"errcode":"M_UNKNOWN","error":"broke\u001b[31m{}"}}"#,
            "x".repeat(300)
        ),
    ) else {
        panic!("not a failure");
    };
    assert!(
        why.starts_with("the server said: 500 M_UNKNOWN: broke"),
        "{why}"
    );
    assert!(
        !why.contains('\u{1b}') && why.chars().count() <= 120,
        "{why}"
    );
}

/// The end of the browser's upload: an answer too long to read is never copied and
/// its status still counts (a 401 renews the session, a 413 is too large); the bar
/// reaches 100% only once the server has taken the file, never for a failure.
#[test]
fn the_browsers_upload_ends_on_the_status_and_fills_its_bar_only_when_taken() {
    let failed = |why: &str| Err(UploadError::Failed(why.to_owned()));
    let long = Some(MAX_ANSWER + 1);
    let never = || -> String { panic!("a long answer was copied") };
    let mut bars = Vec::new();
    let mut progress = |sent, total| bars.push((sent, total));
    assert_eq!(
        upload_answered(401, long, never, 10, &mut progress),
        Err(UploadError::Unauthorized)
    );
    assert_eq!(
        upload_answered(413, long, never, 10, &mut progress),
        failed("too large for the server")
    );
    assert_eq!(
        upload_answered(502, long, never, 10, &mut progress),
        failed("the server said: 502")
    );
    assert_eq!(
        upload_answered(200, long, never, 10, &mut progress),
        failed("the server's answer was not understood")
    );
    assert_eq!(
        upload_answered(0, None, never, 10, &mut progress),
        failed("the server could not be reached")
    );
    assert_eq!(
        upload_answered(413, Some(2), || "{}".to_owned(), 10, &mut progress),
        failed("too large for the server")
    );
    assert_eq!(
        upload_answered(
            200,
            Some(40),
            || r#"{"content_uri":"mxc://example.org/abc"}"#.to_owned(),
            10,
            &mut progress
        ),
        Ok(OwnedMxcUri::from("mxc://example.org/abc"))
    );
    assert_eq!(bars, [(10, 10)], "full only for the file taken");
}
