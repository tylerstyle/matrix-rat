use std::time::Duration;

use tokio::sync::Notify;

use super::{STORED, noted, signature_arrived};
use crate::matrix::direct::Door;

/// The SDK says that a comparison is over before it writes down what came of it.
#[tokio::test(start_paused = true)]
async fn what_the_store_learns_a_moment_late_still_counts() {
    let began = tokio::time::Instant::now();
    assert!(noted(|| async { began.elapsed() >= Duration::from_secs(3) }).await);
    assert!(noted(|| async { true }).await);
    let began = tokio::time::Instant::now();
    assert!(!noted(|| async { false }).await);
    assert!(began.elapsed() < Duration::from_secs(5));
}

/// A server that takes requests and never answers does not hold up the end.
#[tokio::test(start_paused = true)]
async fn a_server_that_hangs_ends_the_wait_for_a_signature() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", server.local_addr().unwrap());
    let two = crate::matrix::crypto_handle::tests::up_to_the_emoji_at(&address).await;
    let began = tokio::time::Instant::now();
    let (door, hurry) = (Door::default(), Notify::new());
    assert!(!signature_arrived(&two.client, &door, two.theirs.user, &hurry).await);
    assert!(began.elapsed() < STORED * 2, "{:?}", began.elapsed());
}
