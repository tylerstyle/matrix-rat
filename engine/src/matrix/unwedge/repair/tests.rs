use matrix_sdk::ruma::{device_id, user_id};

use super::log_outcome;
use crate::matrix::unwedge::Candidate;
use crate::matrix::unwedge::limits::PeerDevice;
use crate::matrix::unwedge::pending::PendingDevices;
use crate::time::Instant;

#[test]
fn debug_and_logs_never_leak_ids_keys_or_server_words() {
    let cand = Candidate {
        sender: user_id!("@secret_alice:example.org").to_owned(),
        sender_key: "secretCurveKey12345".to_owned(),
    };
    let peer = PeerDevice {
        user: user_id!("@secret_alice:example.org").to_owned(),
        device: device_id!("SECRETDEV99").to_owned(),
    };
    let mut pending = PendingDevices::default();
    pending.push(cand.clone(), Instant::now());
    let dbg = format!("{cand:?} {peer:?} {pending:?}");
    for private in [
        "secret_alice",
        "example.org",
        "secretCurveKey",
        "SECRETDEV99",
    ] {
        assert!(!dbg.contains(private), "{private} leaked in Debug: {dbg}");
    }

    // Capture all tracing output from `log_outcome` across every branch.
    let logged = crate::logging::logged("trace", || {
        log_outcome(Ok(Ok(Vec::new())));
        log_outcome(Ok(Ok(vec![(
            user_id!("@secret_alice:example.org").to_owned(),
            device_id!("SECRETDEV99").to_owned(),
        )])));
        let answer = matrix_sdk::ruma::api::error::ErrorBody::Standard(
            matrix_sdk::ruma::api::error::StandardErrorBody::new(
                matrix_sdk::ruma::api::error::ErrorKind::Forbidden,
                "secret server explanation for @secret_alice:example.org".to_owned(),
            ),
        )
        .into_error(matrix_sdk::reqwest::StatusCode::FORBIDDEN);
        let http_err = matrix_sdk::HttpError::from(
            matrix_sdk::ruma::api::error::FromHttpResponseError::Server(
                matrix_sdk::ruma::api::client::uiaa::UiaaResponse::MatrixError(answer),
            ),
        );
        log_outcome(Ok(Err(matrix_sdk::Error::Http(Box::new(http_err)))));
    });

    assert!(logged.contains("sent unwedge dummy"), "{logged}");
    assert!(logged.contains("undelivered=1"), "{logged}");
    assert!(logged.contains("HTTP 403 M_FORBIDDEN"), "{logged}");
    for private in [
        "secret_alice",
        "example.org",
        "SECRETDEV99",
        "secret server explanation",
    ] {
        assert!(
            !logged.contains(private),
            "{private} leaked in log: {logged}"
        );
    }
}
