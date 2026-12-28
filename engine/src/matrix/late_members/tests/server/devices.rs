//! Somebody who was in the room all along logs in on a new device while we have no connection.
//! (A server need not say so at once when we are back: Continuwuity holds that answer until
//! something else happens.)

use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::*;

/// The way between ann's app and the server, which can be cut.
struct Way {
    url: String,
    cut: watch::Sender<bool>,
}

impl Way {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = homeserver().trim_start_matches("http://").to_owned();
        let (cut, is_cut) = watch::channel(false);
        tokio::spawn(async move {
            while let Ok((mut app, _)) = listener.accept().await {
                let (server, mut is_cut) = (server.clone(), is_cut.clone());
                tokio::spawn(async move {
                    let carry = async {
                        let mut server = TcpStream::connect(server).await?;
                        tokio::io::copy_bidirectional(&mut app, &mut server).await
                    };
                    tokio::select! {
                        _ = is_cut.wait_for(|cut| *cut) => {}
                        _ = carry => {}
                    }
                });
            }
        });
        Self { url, cut }
    }
}

/// Bob on one more device.
struct Device {
    client: Client,
    /// The text of what came, or nothing if it could not be read.
    came: UnboundedReceiver<Option<String>>,
    syncing: tokio::task::JoinHandle<()>,
}

impl Device {
    async fn new((name, password): &(String, String)) -> Self {
        let client = another_login(name, password).await;
        let (tell, came) = unbounded_channel();
        let tell_too = tell.clone();
        client.add_event_handler(async move |event: OriginalSyncRoomMessageEvent| {
            let _ = tell.send(Some(event.content.body().to_owned()));
        });
        client.add_event_handler(async move |_: OriginalSyncRoomEncryptedEvent| {
            let _ = tell_too.send(None);
        });
        let syncing = tokio::spawn({
            let client = client.clone();
            async move {
                let _ = client.sync(SyncSettings::default()).await;
            }
        });
        Self {
            client,
            came,
            syncing,
        }
    }

    /// Whether the next message is `text`, and can be read.
    async fn reads(mut self, text: &str) -> bool {
        let came = tokio::time::timeout(Duration::from_secs(60), self.came.recv()).await;
        self.syncing.abort();
        let _ = self.client.matrix_auth().logout().await;
        came.expect("the message in time").expect("bob's device") == Some(text.to_owned())
    }
}

/// A message waits for the connection, which comes back by itself or once the page goes on.
///
/// In a real browser: `written_while_offline` in `worker_scenarios/browser.rs`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_that_is_new_since_an_outage_can_read_what_waited_in_it() {
    let way = Way::new().await;
    let mut stage = Stage::at("devices", way.url.clone()).await;
    let room = stage.room("Devices").await;
    let there = stage.bob_joins(&room).await;
    stage.bob_writes(&there, "bob is here", true).await;
    stage.open(&room).await;
    stage.write(&room, "before").await;
    assert!(stage.bob_reads("before").await);
    let mut unread = Vec::new();
    for round in 0..3 {
        for paused in [false, true] {
            let text = format!("round {round}, paused: {paused}");
            while stage.events.try_recv().is_ok() {}
            way.cut.send_replace(true);
            wait_for(&mut stage.events, "the failure", |e| {
                matches!(e, MatrixEvent::SyncTrouble(_))
            })
            .await;
            stage.write(&room, &text).await;
            // (The SDK encrypts it once and tries it three times, over two seconds. With the
            // connection back in the middle of that it goes as it is.)
            wait_for(&mut stage.events, "the tries to be over", |e| {
                matches!(e, MatrixEvent::Timeline { messages, .. } if messages
                    .iter()
                    .any(|m| m.body == text && m.send_error.is_some()))
            })
            .await;
            if paused {
                stage.ann.send(MatrixCmd::PauseSync);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let device = Device::new(&stage.bobs).await;
            way.cut.send_replace(false);
            if paused {
                stage.ann.send(MatrixCmd::ResumeSync);
            }
            if !device.reads(&text).await {
                unread.push(text);
            }
            // Ann knows of the logout, and has nothing under way.
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    stage.end().await;
    assert_eq!(unread, [""; 0]);
}

/// Nothing waited in the outage. What is written right after it is the first to go, and the server need
/// not have told of the device by then.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_device_that_is_new_since_an_outage_can_read_the_first_message_after_it() {
    let way = Way::new().await;
    let mut stage = Stage::at("devices-after", way.url.clone()).await;
    let room = stage.room("Devices").await;
    let there = stage.bob_joins(&room).await;
    stage.bob_writes(&there, "bob is here", true).await;
    stage.open(&room).await;
    stage.write(&room, "before").await;
    assert!(stage.bob_reads("before").await);
    let mut unread = Vec::new();
    for round in 0..3 {
        for paused in [false, true] {
            let text = format!("round {round}, paused: {paused}");
            while stage.events.try_recv().is_ok() {}
            if paused {
                stage.ann.send(MatrixCmd::PauseSync);
                tokio::time::sleep(Duration::from_secs(1)).await;
            } else {
                way.cut.send_replace(true);
                wait_for(&mut stage.events, "the failure", |e| {
                    matches!(e, MatrixEvent::SyncTrouble(_))
                })
                .await;
            }
            let device = Device::new(&stage.bobs).await;
            if paused {
                stage.ann.send(MatrixCmd::ResumeSync);
            } else {
                way.cut.send_replace(false);
            }
            stage.write(&room, &text).await;
            if !device.reads(&text).await {
                unread.push(text);
            }
            // Ann knows of the logout, and has nothing under way.
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    stage.end().await;
    assert_eq!(unread, [""; 0]);
}
