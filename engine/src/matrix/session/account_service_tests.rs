//! What a login by the browser says when the account service has trouble of its own: it is refused
//! only where the service says so.

use std::time::Duration;

use tokio::sync::mpsc::unbounded_channel;

use super::https_tests::{TOKEN, approve_page, by_browser, with_browser_login};
use super::tests::temp_paths;
use crate::matrix::MatrixEvent;
use crate::matrix::spaces::fake::Reply;

/// Where the app makes itself known to the account service.
const REGISTER: &str = "/oauth/register";
/// What stands before a server often answers so while that is down.
const HTML: &str = "<html><body>Service Unavailable</body></html>";

/// What the login says where the account service answers what it is asked at `path` with `status`
/// and `body`.
async fn said(path: &'static str, status: u16, body: &'static str) -> String {
    let (server, base) = with_browser_login(None, move |request| {
        (request.path == path).then(|| Reply::Status(status, body.to_owned()))
    })
    .await;
    base.set(server.url.clone()).unwrap();
    let paths = temp_paths("service-trouble");
    let (events, mut told) = unbounded_channel();
    let browser = tokio::spawn(async move {
        while let Some(event) = told.recv().await {
            if let MatrixEvent::BrowserLoginUrl(page) = event {
                approve_page(&page).await;
            }
        }
    });
    let login = by_browser(&paths, &server.url, &events);
    let login = tokio::time::timeout(Duration::from_secs(20), login).await;
    browser.abort();
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    let Err(err) = login.expect("it waits on") else {
        panic!("{path} answered {status}, and it logged in");
    };
    format!("{err:#}")
}

/// A service that was starting again was said to have refused the login, and people looked for a
/// mistake of their own.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_by_the_browser_is_refused_only_where_the_account_service_says_so() {
    const UNREADABLE: &str = "could not log in: the server's answer could not be read";
    const TROUBLE: &str = "could not log in: the server has a problem; try again later";
    const ERROR: &str = "could not log in: the server answered with an error";
    const REFUSED: &str = "login was refused: the server refused";
    let mut wrong = Vec::new();
    for (path, status, body, expected) in [
        (REGISTER, 503, HTML, UNREADABLE),
        (REGISTER, 503, "", UNREADABLE),
        (REGISTER, 200, HTML, UNREADABLE),
        (REGISTER, 500, r#"{"error":"server_error"}"#, TROUBLE),
        (
            REGISTER,
            429,
            r#"{"errcode":"M_LIMIT_EXCEEDED","error":"Too many requests"}"#,
            ERROR,
        ),
        (
            REGISTER,
            400,
            r#"{"error":"invalid_client_metadata"}"#,
            REFUSED,
        ),
        (TOKEN, 503, HTML, UNREADABLE),
        (TOKEN, 503, "", UNREADABLE),
        (
            TOKEN,
            503,
            r#"{"error":"temporarily_unavailable"}"#,
            TROUBLE,
        ),
        (TOKEN, 400, r#"{"error":"invalid_grant"}"#, REFUSED),
    ] {
        let said = said(path, status, body).await;
        if said != expected {
            wrong.push(format!("{path} {status} {body:?}: {said}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
