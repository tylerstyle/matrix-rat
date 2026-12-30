//! Other people and their identities: what the user is told when theirs changes, or when our own is
//! replaced and nobody counts as verified any more. The members of the open room are watched for it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::UserId;
use serde_json::{Value, json};

use super::{
    Folder, Home, OTHER, OURS, Pair, known_to_the_server, makes_the_identity, me, room_with,
};
use crate::identity::Warning;
use crate::matrix::crypto_handle::tests::{
    FLOW, Side, Two, room, them, them_on, up_to_the_emoji_with,
};
use crate::matrix::direct::Door;
use crate::matrix::identity::{
    Identities, IdentityCmd, IdentityEvent, OWN_REPLACED, Watch as IdentityWatch, seen,
};
use crate::matrix::invite::tests::encryption;
use crate::matrix::people::{self, UserVerifyStatus};
use crate::matrix::spaces::fake;
use crate::matrix::verify::flow::Target;
use crate::matrix::verify::signature::{NoSignature, no_signature};
use crate::matrix::verify::{THIS_DEVICE_FIRST, Verifier, VerifyCmd, VerifyStage};
use crate::matrix::{MatrixEvent, MatrixEventRx};

async fn lookup_verify_status(client: &Client, user: &UserId) -> UserVerifyStatus {
    people::lookup_verify_status(client, &Door::default(), user)
        .await
        .0
}

/// The room with the other person is the open one.
fn watch() -> IdentityCmd {
    IdentityCmd::Watch(Some(IdentityWatch {
        id: 1,
        room_id: room().to_string(),
    }))
}

/// Someone we had verified is not verified any more once our own identity is replaced. That
/// is not said to be a change of theirs, until theirs changes, too.
#[tokio::test(flavor = "multi_thread")]
async fn people_are_told_apart_from_our_own_replaced_identity() {
    let mut pair = Pair::new(OURS).await;
    let identity = pair.knows_them(them().await.published()).await;
    let client = pair.client.clone();
    let status = || lookup_verify_status(&client, room_with().1);
    identity.verify().await.unwrap();
    assert!(pair.they_are_looked_up().await.is_verified());
    assert_eq!(status().await, UserVerifyStatus::Verified);

    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    people.handle(watch());
    pair.warned(&mut warnings, None).await;

    makes_the_identity(&pair.third, &pair.home).await;
    pair.until_own(false).await;
    assert_eq!(status().await, UserVerifyStatus::Lapsed);
    // The room is open all the time.
    pair.warned(&mut warnings, Some(Warning::Lapsed)).await;
    // To withdraw it would be for good, and says nothing about them.
    let refused = pair
        .decides(&mut people, &mut warnings, Warning::Lapsed)
        .await;
    assert_eq!(refused, Err(OWN_REPLACED.to_owned()));
    assert_eq!(status().await, UserVerifyStatus::Lapsed);

    // This device knows the new one for sure: it has not signed them yet.
    let own = pair.client.encryption().get_user_identity(me()).await;
    own.unwrap().unwrap().verify().await.unwrap();
    pair.until_own(true).await;
    assert_eq!(status().await, UserVerifyStatus::Lapsed);
    while let Ok(event) = warnings.try_recv() {
        if let MatrixEvent::Identity(IdentityEvent::Changed { people, .. }) = event {
            assert!(
                people
                    .iter()
                    .all(|person| person.warning == Warning::Lapsed)
            );
        }
    }

    // Now they have another identity themselves.
    pair.home.lock().unwrap().them = them().await.published();
    pair.they_are_looked_up().await;
    assert_eq!(status().await, UserVerifyStatus::Violation);
    pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
        .await;
    // Whoever was told before that only the verification lapsed is told this first.
    let refused = pair
        .decides(&mut people, &mut warnings, Warning::Lapsed)
        .await;
    assert!(refused.is_err());
    assert_eq!(status().await, UserVerifyStatus::Violation);
    let withdrawn = pair
        .decides(&mut people, &mut warnings, Warning::VerifiedChanged)
        .await;
    assert_eq!(withdrawn, Ok(()));
    pair.warned(&mut warnings, None).await;
    people.stop();
    pair.verifier.abandon().await;
}

/// Their identity changes twice, before the user decides about the first change: the decision
/// does not count for the second, which is told of its own. As well when it is asked for from
/// their details.
#[tokio::test(flavor = "multi_thread")]
async fn a_decision_counts_only_for_the_identity_it_was_about() {
    for verified in [false, true] {
        let mut pair = Pair::new(OURS).await;
        let identity = pair.knows_them(them().await.published()).await;
        let mut warning = Warning::Changed;
        let mut status = UserVerifyStatus::Changed;
        if verified {
            identity.verify().await.unwrap();
            assert!(pair.they_are_looked_up().await.is_verified());
            (warning, status) = (Warning::VerifiedChanged, UserVerifyStatus::Violation);
        }
        let (tx, mut warnings) = crate::matrix::matrix_event_channel();
        let mut people = Identities::new(pair.client.clone(), tx);
        people.handle(watch());
        pair.warned(&mut warnings, None).await;
        let user = room_with().1;
        let mut told = Vec::new();
        for _ in 0..2 {
            pair.home.lock().unwrap().them = them().await.published();
            pair.they_are_looked_up().await;
            let now = people::lookup_verify_status(&pair.client, &Door::default(), user).await;
            assert_eq!(now.0, status);
            // The list says so, too, of the same identity.
            while pair.told != now.1 {
                pair.warned(&mut warnings, Some(warning)).await;
            }
            told.push(now.1.expect("their key"));
        }
        assert_ne!(told[0], told[1]);
        pair.told = Some(told[0]);
        let refused = pair.decides(&mut people, &mut warnings, warning).await;
        assert!(refused.unwrap_err().contains("changed again"));
        let now = people::lookup_verify_status(&pair.client, &Door::default(), user).await;
        assert_eq!(now, (status, Some(told[1])), "the warning stays");
        pair.told = Some(told[1]);
        let decided = pair.decides(&mut people, &mut warnings, warning).await;
        assert_eq!(decided, Ok(()));
        pair.warned(&mut warnings, None).await;
        // It is done already: said once more, there is nothing to refuse.
        if verified {
            pair.told = Some(told[0]);
            let again = pair.decides(&mut people, &mut warnings, warning).await;
            assert_eq!(again, Ok(()));
        }
        people.stop();
        pair.verifier.abandon().await;
    }
}

/// A device that is not verified does not ask other people, nor invite them to a chat for it.
/// And what else a verification of them needs.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_verified_device_with_the_keys_verifies_other_people() {
    let mut pair = Pair::new(OTHER).await;
    pair.knows_them(them().await.published()).await;
    let user = room_with().1;
    let missing = no_signature(&pair.client, user, true).await;
    assert_eq!(missing, Some(NoSignature::ThisDevice));
    let ask = VerifyCmd::RequestUser {
        user_id: user.to_string(),
    };
    pair.verifier.handle(ask).await;
    pair.until("the answer", |pair| {
        pair.stage().is_some_and(VerifyStage::is_final)
    })
    .await;
    let refused = VerifyStage::Cancelled {
        reason: THIS_DEVICE_FIRST.to_owned(),
    };
    assert_eq!(pair.stage(), Some(&refused));
    for request in pair.server.requests() {
        for to_them in ["/createRoom", "/invite", "/send/"] {
            assert!(!request.path.contains(to_them), "{}", request.path);
        }
    }
    // The device knows the identity for sure now, but was not given the keys.
    let own = pair.client.encryption().get_user_identity(me()).await;
    own.unwrap().unwrap().verify().await.unwrap();
    pair.until_own(true).await;
    let missing = no_signature(&pair.client, user, true).await;
    assert_eq!(missing, Some(NoSignature::Keys));
    pair.verifier.abandon().await;

    // With them, it takes somebody who has an identity.
    let mut pair = Pair::new(OURS).await;
    let missing = no_signature(&pair.client, user, true).await;
    assert_eq!(missing, Some(NoSignature::Theirs));
    pair.knows_them(them().await.published()).await;
    assert_eq!(no_signature(&pair.client, user, true).await, None);
    // And whose device vouches for it.
    let missing = no_signature(&pair.client, user, false).await;
    assert_eq!(missing, Some(NoSignature::TheirDevice));
    for why in [
        NoSignature::ThisDevice,
        NoSignature::Keys,
        NoSignature::Theirs,
        NoSignature::TheirDevice,
    ] {
        assert!(why.reason("Bob").starts_with("You both confirmed, but "));
    }
    pair.verifier.abandon().await;
}

/// What was looked at once the other person was verified, before anything changed again.
#[derive(Debug, Clone, Copy)]
enum Looked {
    TheirDetails,
    /// The room was open as they were verified.
    RoomMeanwhile,
    /// It was opened after that.
    RoomLater,
}

/// This device saw them with the identity `first`, and then with another one, which was
/// verified, and looked at as `looked` says.
async fn verified_with_another_identity(
    looked: Looked,
) -> (Pair, Identities, MatrixEventRx, Value) {
    let mut pair = Pair::new(OURS).await;
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    let first = them().await.published();
    pair.knows_them(first.clone()).await;
    pair.home.lock().unwrap().them = them().await.published();
    let identity = pair.they_are_looked_up().await;
    if matches!(looked, Looked::RoomMeanwhile) {
        people.handle(watch());
        pair.warned(&mut warnings, Some(Warning::Changed)).await;
    }
    identity.verify().await.unwrap();
    assert!(pair.they_are_looked_up().await.is_verified());
    match looked {
        Looked::TheirDetails => {
            let status = lookup_verify_status(&pair.client, room_with().1).await;
            assert_eq!(status, UserVerifyStatus::Verified);
        }
        Looked::RoomMeanwhile => pair.warned(&mut warnings, None).await,
        Looked::RoomLater => {
            people.handle(watch());
            pair.warned(&mut warnings, None).await;
        }
    }
    pair.until_kept().await;
    (pair, people, warnings, first)
}

const LOOKS: [Looked; 3] = [
    Looked::TheirDetails,
    Looked::RoomMeanwhile,
    Looked::RoomLater,
];

/// What was verified is what a change is measured by, not what this device saw first: they are
/// back at that one, and it is a change.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_back_at_an_identity_from_before_the_verification_has_changed_it() {
    for looked in LOOKS {
        let (mut pair, mut people, mut warnings, first) =
            verified_with_another_identity(looked).await;
        pair.home.lock().unwrap().them = first;
        assert!(!pair.they_are_looked_up().await.is_verified());
        let status = lookup_verify_status(&pair.client, room_with().1).await;
        assert_eq!(status, UserVerifyStatus::Violation, "{looked:?}");
        people.handle(watch());
        pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
            .await;
        people.stop();
        pair.verifier.abandon().await;
    }
}

/// Their identity is written as it was read, by the SDK, to be kept. If another one came from the
/// server in between, that one is gone from the store then, and comes back.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_is_written_over_while_an_identity_is_kept_comes_back() {
    let (mut pair, mut people, mut warnings, _) =
        verified_with_another_identity(Looked::RoomLater).await;
    let user = room_with().1;
    let read = seen(&pair.client, user).await.unwrap();
    pair.home.lock().unwrap().them = them().await.published();
    assert!(!pair.they_are_looked_up().await.is_verified());
    pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
        .await;
    read.pin_current_master_key().await.unwrap();

    let began = std::time::Instant::now();
    while lookup_verify_status(&pair.client, user).await != UserVerifyStatus::Violation {
        assert!(began.elapsed() < Duration::from_secs(20), "it is lost");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
        .await;
    people.stop();
    pair.verifier.abandon().await;
}

/// And nothing is said of a change of theirs when only our own identity is replaced.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_verified_after_a_change_of_theirs_has_not_changed_with_our_own_identity() {
    for looked in LOOKS {
        let (mut pair, mut people, mut warnings, _) = verified_with_another_identity(looked).await;
        makes_the_identity(&pair.third, &pair.home).await;
        pair.until_own(false).await;
        let status = lookup_verify_status(&pair.client, room_with().1).await;
        assert_eq!(status, UserVerifyStatus::Lapsed, "{looked:?}");
        people.handle(watch());
        pair.warned(&mut warnings, Some(Warning::Lapsed)).await;
        people.stop();
        pair.verifier.abandon().await;
    }
}

/// `theirs` and our verified device, up to the emoji, with a server that has the keys of
/// both, after this device saw them with the keys `before`.
async fn meets_at_the_server(
    theirs: Side,
    before: Option<Side>,
) -> (Two, Arc<Mutex<Home>>, fake::Server) {
    let chat = fake::joined(false, vec![encryption()]);
    let (client, handle, ours, home, server) =
        known_to_the_server(before.as_ref().unwrap_or(&theirs), chat).await;
    if let Some(before) = before {
        ours.meets(&before).await;
        home.lock().unwrap().them = theirs.published();
    }
    let two = up_to_the_emoji_with((client, handle, ours), theirs).await;
    (two, home, server)
}

/// How a verification of the other person ends here once both have said that the emoji match.
async fn ends_with_them(two: &Two) -> VerifyStage {
    let them = two.theirs.user;
    let encryption = two.client.encryption();
    let request = encryption.get_verification_request(them, FLOW).await;
    let (tx, mut events) = crate::matrix::matrix_event_channel();
    let mut verifier = Verifier::start(&two.client, &two.handle, tx, Door::default());
    verifier.launch(
        Some(request.expect("the request")),
        Target::User(them.to_owned()),
    );
    let their_mac = two.their_done_comes_first().await;
    two.ours.gets(&their_mac).await;
    let end = async {
        loop {
            // What waits to be sent goes with a sync.
            let synced = two.client.sync_once(SyncSettings::default()).await;
            synced.unwrap();
            while let Ok(event) = events.try_recv() {
                if let MatrixEvent::Verification(update) = event
                    && update.stage.is_final()
                {
                    return update.stage;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let end = tokio::time::timeout(Duration::from_secs(40), end).await;
    verifier.abandon().await;
    end.expect("no end")
}

/// The comparison itself settles what they are compared with from then on.
#[tokio::test(flavor = "multi_thread")]
async fn the_identity_that_was_compared_is_the_one_a_change_is_measured_by() {
    let before = them_on("EARLIER").await;
    let first = before.published();
    let (two, home, _server) = meets_at_the_server(them().await, Some(before)).await;
    assert_eq!(ends_with_them(&two).await, VerifyStage::Done);
    home.lock().unwrap().them = first;
    let them = two.theirs.user;
    let back = crate::matrix::direct::identity_now(&two.client, them)
        .await
        .unwrap()
        .unwrap();
    assert!(!back.is_verified());
    assert_eq!(
        lookup_verify_status(&two.client, them).await,
        UserVerifyStatus::Violation
    );
}

/// Their device does not know their identity for sure, so it says nothing about it: what is in
/// the way is over there, and verifying again changes nothing before that.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_on_a_device_that_is_not_verified_itself_is_not_verified_by_it() {
    let theirs = Side::unverified_them().await;
    let (two, _home, _server) = meets_at_the_server(theirs, None).await;
    let VerifyStage::Cancelled { reason } = ends_with_them(&two).await else {
        panic!("not said to have verified nobody");
    };
    assert_eq!(
        reason,
        "You both confirmed, but the device @them:localhost used is not verified itself, so \
         they do not count as verified. Once they have verified it, verify each other again."
    );
}

/// Opening a room looks at each of its members once, and again when our own identity is another
/// one: but at nobody while this device does not know that one for sure.
#[tokio::test(flavor = "multi_thread")]
async fn the_members_of_a_room_are_looked_at_once() {
    let mut pair = Pair::new(OTHER).await;
    pair.knows_them(them().await.published()).await;
    let chat = pair.client.get_room(room_with().0).unwrap();
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    assert_eq!(people.still_to_look_at(&chat).await, 0, "not verified");
    pair.knows_our_own().await;
    // Its signature of our own identity goes to the server and comes back from there: later
    // than this device looks at anybody, everybody would count anew once more.
    let began = std::time::Instant::now();
    while !people.own_is_signed_by(&chat, "OURS").await {
        assert!(began.elapsed() < Duration::from_secs(20), "not signed");
        pair.round().await;
    }
    let everybody = people.still_to_look_at(&chat).await;
    assert!(everybody > 0);

    people.handle(watch());
    pair.warned(&mut warnings, None).await;
    pair.looks_at(&people, 0).await;
    people.handle(IdentityCmd::Watch(None));
    for _ in 0..5 {
        pair.round().await;
        assert_eq!(people.still_to_look_at(&chat).await, 0, "once is enough");
    }

    // Our own is replaced while no room is open.
    makes_the_identity(&pair.third, &pair.home).await;
    pair.until_own(false).await;
    assert_eq!(
        people.still_to_look_at(&chat).await,
        0,
        "not verified again"
    );
    pair.knows_our_own().await;
    pair.looks_at(&people, everybody).await;
    people.stop();
    pair.verifier.abandon().await;
}

/// Our own identity is another one for a while, and then the one from before again. Somebody
/// changed theirs meanwhile, and another device of ours had verified the new one, too: that is
/// what counts from then on. So when our own is replaced once more, theirs is not said to have
/// changed. `open`: a room with them is, all the time.
async fn changes_while_our_own_identity_is_another(open: bool) {
    let mut pair = Pair::new(OTHER).await;
    let first = pair.the_other_signs(them().await.published()).await;
    let second = pair.the_other_signs(them().await.published()).await;
    pair.behind = true;
    pair.knows_them(first).await;
    pair.knows_our_own().await;
    assert!(pair.they_are_looked_up().await.is_verified());
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    people.handle(watch());
    pair.warned(&mut warnings, None).await;
    pair.looks_at(&people, 0).await;
    if !open {
        people.handle(IdentityCmd::Watch(None));
    }

    let ours = pair.home.lock().unwrap().identity.clone();
    makes_the_identity(&pair.third, &pair.home).await;
    let another = pair.home.lock().unwrap().identity.clone();
    pair.until_own(false).await;
    pair.until("nobody counts as looked at", |_| people.looked_at() == 0)
        .await;
    pair.home.lock().unwrap().them = second;
    assert!(!pair.they_are_looked_up().await.is_verified());
    if open {
        pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
            .await;
    }

    pair.home.lock().unwrap().identity = ours;
    crate::matrix::direct::identity_now(&pair.client, me())
        .await
        .unwrap();
    pair.knows_our_own().await;
    assert!(pair.they_are_looked_up().await.is_verified());
    if !open {
        people.handle(watch());
    }
    pair.warned(&mut warnings, None).await;
    pair.until_kept().await;

    pair.home.lock().unwrap().identity = another;
    pair.until_own(false).await;
    pair.warned(&mut warnings, Some(Warning::Lapsed)).await;
    people.stop();
    pair.verifier.abandon().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_changed_while_our_own_was_another_is_looked_at_again_in_an_open_room() {
    changes_while_our_own_identity_is_another(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_changed_while_our_own_was_another_is_looked_at_again_when_a_room_opens() {
    changes_while_our_own_identity_is_another(false).await;
}

/// Our own identity is known for sure and becomes another one, over and over, while the chat with
/// the other person is watched; `meanwhile` comes before each time. Nothing may wait for good for
/// what the watch has begun and does not go on with, neither the sync nor the watch itself.
async fn goes_on_while_our_own_changes(mut pair: Pair, meanwhile: impl Fn(&Pair)) {
    pair.knows_them(them().await.published()).await;
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    people.handle(watch());
    pair.warned(&mut warnings, None).await;
    let goes_on = async {
        for _ in 0..3 {
            meanwhile(&pair);
            pair.knows_our_own().await;
            meanwhile(&pair);
            makes_the_identity(&pair.third, &pair.home).await;
            pair.until_own(false).await;
        }
        // And the list is still kept.
        pair.home.lock().unwrap().them = them().await.published();
        pair.they_are_looked_up().await;
        pair.warned(&mut warnings, Some(Warning::Changed)).await;
    };
    let went_on = tokio::time::timeout(Duration::from_secs(60), goes_on).await;
    assert!(went_on.is_ok(), "all of them wait");
    people.stop();
    pair.verifier.abandon().await;
}

/// A store has one connection to read.
#[tokio::test(flavor = "multi_thread")]
async fn a_watched_room_keeps_no_connection_that_the_others_wait_for() {
    let dir = Folder::new("one-connection");
    let pair = Pair::on_one_connection(&dir.0, OTHER).await;
    goes_on_while_our_own_changes(pair, |_| {}).await;
}

/// The SDK asks for the members of the room, once for all who want them, and the answer takes a
/// moment. In that time more people come than any channel between the SDK and the watch holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_watched_room_waits_for_no_list_of_members_that_it_asked_for_itself() {
    let pair = Pair::new(OTHER).await;
    pair.home.lock().unwrap().members_late = true;
    let chat = |pair: &Pair| {
        let chat = pair.client.get_room(room_with().0).unwrap();
        chat.mark_members_missing();
        let crowd = (0..100).map(|n| {
            let user = format!("@crowd{n}:localhost");
            let mut joined = fake::state("m.room.member", &user, json!({ "membership": "join" }));
            joined["sender"] = json!(user);
            joined
        });
        pair.home.lock().unwrap().chat = Some(fake::joined(false, crowd.collect()));
    };
    goes_on_while_our_own_changes(pair, chat).await;
}

/// They are verified while no room is watched, after they were looked at in one: what was
/// verified counts all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_verified_while_no_room_is_watched_is_known_by_that_identity() {
    let mut pair = Pair::new(OURS).await;
    let (tx, mut warnings) = crate::matrix::matrix_event_channel();
    let mut people = Identities::new(pair.client.clone(), tx);
    let first = them().await.published();
    pair.knows_them(first.clone()).await;
    pair.home.lock().unwrap().them = them().await.published();
    let identity = pair.they_are_looked_up().await;
    people.handle(watch());
    pair.warned(&mut warnings, Some(Warning::Changed)).await;
    people.handle(IdentityCmd::Watch(None));
    identity.verify().await.unwrap();
    assert!(pair.they_are_looked_up().await.is_verified());
    for _ in 0..5 {
        pair.round().await;
    }
    people.handle(watch());
    pair.warned(&mut warnings, None).await;
    // And the identity that comes after it is noticed, with the graver words.
    pair.home.lock().unwrap().them = first;
    assert!(!pair.they_are_looked_up().await.is_verified());
    pair.warned(&mut warnings, Some(Warning::VerifiedChanged))
        .await;
    people.stop();
    pair.verifier.abandon().await;
}
