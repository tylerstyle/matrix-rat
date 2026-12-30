use std::time::Duration;

use super::{VerifyCmd, VerifyUpdate};
use crate::matrix::{MatrixCmd, MatrixEvent};

// `invite/on_a_server.rs` still takes them from here.
pub(in crate::matrix) use crate::matrix::testing::{
    first_device, new_account, plain_login, wait_for,
};

#[test]
fn debug_output_hides_the_password() {
    let command = MatrixCmd::Verification(VerifyCmd::SetUp {
        password: Some(String::from("hunter2").into()),
    });
    assert!(!format!("{command:?}").contains("hunter2"));
}

/// The next verification update, skipping other news.
pub(super) async fn next_update(
    events: &mut crate::matrix::MatrixEventRx,
    what: &str,
) -> VerifyUpdate {
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Verification(update) => {
                    eprintln!("{what}: flow {} {:?}", update.flow, update.stage);
                    return update;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}
