use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use tokio::sync::watch;

use super::People;
use crate::matrix::MatrixEvent;
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::people::OwnProfileAction;
use crate::matrix::people::own_names::OwnRoomNames;

/// The window of the own profile waits for the answer to the change it asked for.
#[tokio::test]
async fn a_change_of_the_own_profile_that_panics_is_answered_as_that_change() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut people = People::start(
        client,
        tx,
        Arc::new(watch::channel(0).0),
        OwnRoomNames::default(),
        LeftRooms::default(),
        Door::default(),
    );
    for what in [
        OwnProfileAction::DisplayName,
        OwnProfileAction::Avatar,
        OwnProfileAction::RemoveAvatar,
    ] {
        people.change_own(what.clone(), "Could not do that.", async {
            panic!("a secret name")
        });
        let answer = async {
            loop {
                if let MatrixEvent::OwnProfileResult { what, result } = rx.recv().await.unwrap() {
                    return (what, result);
                }
            }
        };
        let answer = tokio::time::timeout(Duration::from_secs(20), answer).await;
        assert_eq!(
            answer.expect("not answered"),
            (what, Err("Could not do that.".to_owned()))
        );
    }
    people.stop();
}
