//! Whose copy of a message key stays, and which part of it.

use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::{RoomId, UserId, device_id};
use matrix_sdk_base::crypto::olm::{
    KnownSenderData, PickledInboundGroupSession, SenderData, SenderDataType,
};
use matrix_sdk_base::crypto::store::MemoryStore;
use matrix_sdk_base::crypto::{EncryptionSettings, OlmMachine};

use super::*;

const ROOM: &str = "!room:localhost";

/// A message key as its sender has it, from its first message and from its fifth on.
async fn early_and_late() -> (InboundGroupSession, InboundGroupSession) {
    let room = <&RoomId>::try_from(ROOM).unwrap();
    let sender =
        OlmMachine::new(<&UserId>::try_from(house::BOB).unwrap(), device_id!("BOBS")).await;
    sender
        .share_room_key(room, std::iter::empty(), EncryptionSettings::default())
        .await
        .unwrap();
    let plain = Raw::<AnyMessageLikeEventContent>::from_json_string("{}".to_owned()).unwrap();
    let sent = sender
        .encrypt_room_event_raw(room, "m.room.message", &plain)
        .await
        .unwrap();
    let session_id = sent
        .content
        .get_field::<String>("session_id")
        .unwrap()
        .unwrap();
    let early = sender
        .store()
        .get_inbound_group_session(room, &session_id)
        .await
        .unwrap()
        .unwrap();
    let late = InboundGroupSession::from_export(&early.export_at_index(5).await).unwrap();
    (
        as_direct(&early, SenderDataType::UnknownDevice).await,
        as_direct(&late, SenderDataType::UnknownDevice).await,
    )
}

fn known(trust: SenderDataType) -> SenderData {
    let known = KnownSenderData {
        user_id: <&UserId>::try_from(house::BOB).unwrap().to_owned(),
        device_id: Some(device_id!("BOBS").to_owned()),
        master_key: Box::new(
            matrix_sdk_base::crypto::vodozemac::Ed25519SecretKey::new().public_key(),
        ),
    };
    match trust {
        SenderDataType::SenderVerified => SenderData::SenderVerified(known),
        SenderDataType::SenderUnverified => SenderData::SenderUnverified(known),
        _ => SenderData::unknown(),
    }
}

async fn with(
    session: &InboundGroupSession,
    change: impl FnOnce(&mut PickledInboundGroupSession),
) -> InboundGroupSession {
    let mut pickle = session.pickle().await;
    change(&mut pickle);
    InboundGroupSession::from_pickle(pickle).unwrap()
}

/// Came straight from its sender, of whom this much is known.
async fn as_direct(session: &InboundGroupSession, trust: SenderDataType) -> InboundGroupSession {
    with(session, |pickle| {
        pickle.imported = false;
        pickle.forwarder_data = None;
        pickle.sender_data = known(trust);
    })
    .await
}

/// Came out of a file or a backup.
async fn as_imported(session: &InboundGroupSession, trust: SenderDataType) -> InboundGroupSession {
    with(session, |pickle| {
        pickle.imported = true;
        pickle.sender_data = known(trust);
    })
    .await
}

async fn kept(
    ours: &InboundGroupSession,
    new: &InboundGroupSession,
) -> Option<InboundGroupSession> {
    merged(ours, new)
        .await
        .unwrap_or_else(|_| panic!("could not be merged"))
}

#[tokio::test]
async fn the_copy_that_starts_earlier_wins_and_an_equal_or_later_one_changes_nothing() {
    let (early, late) = early_and_late().await;
    let best = kept(&late, &early).await.expect("the earlier one is taken");
    assert_eq!(best.first_known_index(), 0);
    assert!(!best.backed_up(), "the backup has a later one, if any");
    assert!(kept(&early, &late).await.is_none());
    assert!(kept(&early, &early.clone()).await.is_none());
}

#[tokio::test]
async fn a_better_known_sender_is_taken_over_without_losing_the_earlier_start() {
    let (early, late) = early_and_late().await;
    let late = as_direct(&late, SenderDataType::SenderVerified).await;
    let best = kept(&early, &late).await.expect("its sender is known now");
    assert_eq!(best.first_known_index(), 0);
    assert_eq!(best.sender_data_type(), SenderDataType::SenderVerified);
    // The other way round: the earlier start is taken, what is known of ours stays.
    let best = kept(&late, &early)
        .await
        .expect("the earlier start is taken");
    assert_eq!(best.first_known_index(), 0);
    assert_eq!(best.sender_data_type(), SenderDataType::SenderVerified);
    assert!(!best.has_been_imported());
}

#[tokio::test]
async fn a_key_straight_from_its_sender_never_gets_the_record_of_one_passed_on() {
    let (early, late) = early_and_late().await;
    // Ours starts later and is direct; the copy starts earlier, came by a file, and
    // claims a verified sender.
    let ours = as_direct(&late, SenderDataType::SenderUnverified).await;
    let copy = as_imported(&early, SenderDataType::SenderVerified).await;
    let best = kept(&ours, &copy)
        .await
        .expect("the earlier start is taken");
    assert_eq!(best.first_known_index(), 0);
    assert!(!best.has_been_imported());
    assert_eq!(best.sender_data_type(), SenderDataType::SenderUnverified);
    // With nothing to gain, ours stays as it is.
    let ours = as_direct(&early, SenderDataType::UnknownDevice).await;
    for copy in [
        &copy,
        &as_imported(&late, SenderDataType::SenderVerified).await,
    ] {
        assert!(kept(&ours, copy).await.is_none());
    }
}

#[tokio::test]
async fn a_copy_that_does_not_fit_ours_is_not_taken() {
    let (ours, _) = early_and_late().await;
    let (stranger, _) = early_and_late().await;
    let stranger = as_direct(&stranger, SenderDataType::SenderVerified).await;
    assert!(kept(&ours, &stranger).await.is_none());
}

/// The whole way: a device that has a message key from its start on keeps it when the
/// stored device was only given a later part (the SDK's own way loses it:
/// `dehydrated_sdk`).
#[tokio::test(flavor = "multi_thread")]
async fn emptying_the_stored_device_never_makes_a_key_we_have_worse() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let bob = Sender::new().await;
    let message = bob.writes(&house, ROOM).await;
    let key = phone.catcher.own_key().await.ok().flatten().unwrap();
    let stored = phone.catcher.stored().await.ok().flatten().unwrap();
    let mut drain = phone.catcher.open(&stored, &key).await.ok().unwrap();
    assert!(drain.run(|_| ()).await.is_ok());
    assert_eq!(drain.count().keys, 1);
    drop(drain);
    assert!(phone.reads(&message).await);
    let room = <&RoomId>::try_from(ROOM).unwrap();
    let id = message["content"]["session_id"].as_str().unwrap();
    let ours = phone
        .store
        .get_inbound_group_session(room, id)
        .await
        .unwrap()
        .unwrap();
    assert!(!ours.backed_up() && !ours.has_been_imported());
    // Everything once more: no key is new, none is written again.
    let mut drain = phone.catcher.open(&stored, &key).await.ok().unwrap();
    assert!(drain.run(|_| ()).await.is_ok());
    assert_eq!(drain.count().keys, 0);
    drop(drain);
    // A device that has a later copy only gets the earlier start.
    let late = InboundGroupSession::from_export(&ours.export_at_index(5).await).unwrap();
    let other = MemoryStore::new();
    other
        .save_inbound_group_sessions(vec![late], None)
        .await
        .unwrap();
    phone
        .store
        .save_inbound_group_sessions(other.get_inbound_group_sessions().await.unwrap(), None)
        .await
        .unwrap();
    assert!(!phone.reads(&message).await);
    let mut drain = phone.catcher.open(&stored, &key).await.ok().unwrap();
    assert!(drain.run(|_| ()).await.is_ok());
    assert_eq!(drain.count().keys, 1);
    drop(drain);
    assert!(phone.reads(&message).await);
}
