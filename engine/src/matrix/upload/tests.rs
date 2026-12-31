mod on_a_server;

use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;

use super::{UnderWay, Uploads};

/// The note of a file that waited its turn, whose forget was cut short as it reached
/// the send queue (the session ended while the browser's store read before writing;
/// here, as the fence holds it back), is written whole when the send is stopped: the
/// file is not told as not sent at the next start. Before, the forget the stop said
/// again found nothing left to change, and wrote nothing.
#[tokio::test]
async fn a_waiting_files_note_whose_write_a_stop_cut_short_is_written_whole() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::super::big_upload::{BigUploads, WaitingFile, take_interrupted};

    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut big = BigUploads::new(client.clone(), events.clone());
    let fence = Arc::new(AtomicBool::new(false));
    big.set_write_fence(Arc::clone(&fence));
    let waiting = WaitingFile {
        upload: 101,
        name: "one.txt".into(),
        size: 3,
    };
    big.note_waiting("!room:localhost", vec![waiting]).await;
    let noted = big.sent_notes(vec![101]);
    // Its file is in the send queue; the forget is gone from memory, not the store.
    fence.store(true, Ordering::SeqCst);
    big.forget_waiting(&[101]).await;
    fence.store(false, Ordering::SeqCst);
    let mut uploads = Uploads::new(client.clone(), events);
    uploads.noted.push(noted);
    uploads.stop().await;
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn shutting_down_waits_for_files_on_their_way_but_not_for_long() {
    use crate::matrix::rooms::tests::fake_client_with_cache;
    use crate::matrix::spaces::fake;

    let server = fake::Server::start(serde_json::json!({})).await;
    let client = fake_client_with_cache(&server.url).await;
    let (events, _told) = crate::matrix::matrix_event_channel();
    let mut uploads = Uploads::new(client, events);
    let quick = UnderWay::new(&uploads.under_way);
    let goes = Duration::from_millis(50);
    tokio::spawn(async move {
        tokio::time::sleep(goes).await;
        drop(quick);
    });
    let started = std::time::Instant::now();
    uploads.finish(Duration::from_secs(10)).await;
    assert!((goes..Duration::from_secs(5)).contains(&started.elapsed()));

    // One that is stuck is waited for no longer than this.
    let _stuck = UnderWay::new(&uploads.under_way);
    let started = std::time::Instant::now();
    uploads.finish(Duration::from_millis(40)).await;
    assert!(started.elapsed() < Duration::from_secs(5));
}
