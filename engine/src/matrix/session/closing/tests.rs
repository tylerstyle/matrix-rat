use std::time::Duration;

use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::{AuthSession, Client};

use super::super::new_login::commit_fresh_session;
use super::{close, close_for_good, open_in};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::ActiveSession;
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::session::ending::clear_with;
use crate::matrix::session::tests::{
    TestKeyring, closed_while_held, logged_in, logged_in_target, no_proc, store_open, temp_paths,
};
use crate::matrix::session::{offline_client, on_disk};

/// The end of a session closes its stores also where the client lives on (the SDK's
/// own tasks hold it a while): when it returns nothing in the store folder is open,
/// and what still holds the client can no longer use them, so nothing is written
/// into a store set aside, or made again in a folder being deleted.
#[tokio::test]
async fn the_end_of_a_session_closes_its_stores_while_a_task_still_holds_the_client() {
    let paths = temp_paths("close-held");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let held = active.client.clone();
    let Some(open) = store_open(&paths).await else {
        return no_proc();
    };
    assert!(open);
    close(&paths, active).await;
    assert!(closed_while_held(&paths, &held).await);
    drop(held);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A session that ends for good (a logout, an expired session) closes its search
/// index before the index's folder is deleted ([`close_for_good`]), also where the
/// client lives on (the SDK's own tasks hold it a while): what still holds it has
/// no room's index open any more, which would write into the room's folder, nothing
/// of the index is open, and the folder goes whole.
#[tokio::test(flavor = "multi_thread")]
async fn the_end_for_good_closes_the_search_index_while_a_task_holds_the_client() {
    use crate::matrix::spaces::fake;
    use matrix_sdk::authentication::SessionTokens;
    const ROOM: &str = "!indexed:localhost";
    const WORD: &str = "mooncake";
    let said = serde_json::json!({
        "type": "m.room.message",
        "content": { "msgtype": "m.text", "body": format!("a {WORD} for everyone") },
        "sender": "@bob:localhost",
        "event_id": "$said",
        "origin_server_ts": 1_700_000_000_000_u64,
    });
    let mut room = fake::joined(false, vec![]);
    room["timeline"] = serde_json::json!({ "events": [said], "limited": false });
    let server = fake::Server::start(serde_json::json!({ "join": { ROOM: room } })).await;
    let paths = temp_paths("index-closed");
    let client = offline_client(&paths, &server.url, "a passphrase", false)
        .await
        .unwrap();
    let session = AuthSession::Matrix(MatrixSession {
        meta: matrix_sdk::SessionMeta {
            user_id: fake::ME.try_into().unwrap(),
            device_id: "FAKE".into(),
        },
        tokens: SessionTokens {
            access_token: "token".into(),
            refresh_token: None,
        },
    });
    client.restore_session(session).await.unwrap();
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    // How many messages a search of the room's index finds.
    async fn found(client: &Client) -> usize {
        let room = client.get_room(ROOM.try_into().unwrap()).expect("the room");
        room.search(WORD, 10, None)
            .await
            .map_or(0, |result| result.total_count)
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while found(&client).await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the index never found it");
    assert!(paths.search_dir().join(ROOM).is_dir());

    let held = client.clone();
    let active = ActiveSession {
        client,
        passphrase: "a passphrase".to_owned(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
        target: logged_in_target("FAKE"),
    };
    close_for_good(&paths, active).await;
    assert_eq!(found(&held).await, 0, "the room's index is still open");
    assert!(!paths.search_dir().join(ROOM).exists());
    let search = paths.search_dir();
    match on_disk(move |disk| open_in(disk, &search)).await {
        Some(open) => assert!(!open, "a file of the index stayed open"),
        None => no_proc(),
    }
    clear_with(&paths, None, &TestKeyring::default()).await;
    assert!(!paths.search_dir().exists());
    drop(held);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
