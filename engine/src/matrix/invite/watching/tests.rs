use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::{RoomId, UserId};
use serde_json::json;

use super::{Watched, watched};
use crate::matrix::direct::Door;
use crate::matrix::invite::PastShared;
use crate::matrix::invite::doubts::{Doubt, doubt, known};
use crate::matrix::invite::failures::Asked;
use crate::matrix::invite::tests::{
    BOB, BUDGET, Bobs, ROOM, alice_who_met_bob, alice_with_a_past, count, encryption, error,
    have_a_past, invite, is_asking_for_bob, is_invitation, is_membership, is_to_device, is_upload,
    keys_of, meet_bob, server_of_alice, visibility,
};
use crate::matrix::spaces::fake::{Reply, Request};

/// Waits for something the server sees, for a few seconds at most.
async fn until(seen: impl Fn() -> bool) {
    for _ in 0..1000 {
        if seen() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the server did not see it");
}

/// Something else, as a sync does, hears of another identity while the invitation itself
/// is out: it is not said that nobody was invited when they were.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changes_when_the_past_is_out_is_told_with_the_invitation() {
    for arrived in [true, false] {
        let bobs = Bobs::new(2).await;
        let answering = bobs.clone();
        let out = AtomicBool::new(false);
        let (server, client, _room) = alice_with_a_past(None, move |request| {
            if is_invitation(request) {
                out.store(true, Ordering::SeqCst);
                return Some(Reply::Late("{}".into()));
            }
            if is_membership(request) {
                return Some(if arrived && out.load(Ordering::SeqCst) {
                    Reply::Json(json!({ "membership": "invite" }).to_string())
                } else {
                    error(404, "M_NOT_FOUND")
                });
            }
            answering.answer(request)
        })
        .await;
        meet_bob(&client).await;
        let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
        let syncing = async {
            until(|| count(&server, is_invitation) > 0).await;
            bobs.now_has(1);
            meet_bob(&client).await;
        };
        let (result, ()) = tokio::join!(sharing, syncing);
        if arrived {
            assert_eq!(result, Ok(PastShared::Changed));
        } else {
            assert!(matches!(result.unwrap_err().doubt, Some(Doubt::Changed(_))));
        }
        // They were on their way to the identity that was looked at.
        let told = server.requests().into_iter().find(is_to_device).unwrap();
        assert!(told.body.contains("BOBDEVICE0"));
        assert_eq!(count(&server, is_to_device), 1);
    }
}

/// Which of the two asked, the SDK or a sync beside it, cannot be told from the news: so
/// the server is asked each time before it is said that nobody was invited. One that
/// gives no answer leaves it open.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_heard_of_the_change_the_server_says_whether_the_invitation_went_out() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Says {
        Nobody,
        Has(&'static str),
        /// It does not say.
        Nothing,
        /// An answer without what was asked for.
        Blank,
        /// Not in time.
        Silence,
    }
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Told {
        Invited,
        NotInvited,
        /// Invited some time ago: that says nothing of this invitation.
        Earlier,
        Unknown,
    }
    use Says::{Blank, Has, Nobody, Nothing, Silence};
    // Each with a server and an account of its own, so all at once.
    let mut rows = tokio::task::JoinSet::new();
    for (before, after, expected) in [
        (Nobody, Nobody, Told::NotInvited),
        (Nobody, Has("invite"), Told::Invited),
        (Nobody, Has("join"), Told::Invited),
        (Nobody, Has("leave"), Told::NotInvited),
        (Has("leave"), Has("invite"), Told::Invited),
        (Has("invite"), Has("invite"), Told::Earlier),
        (Has("join"), Nothing, Told::Earlier),
        (Nobody, Nothing, Told::Unknown),
        (Nobody, Blank, Told::Unknown),
        (Nobody, Silence, Told::Unknown),
        (Nothing, Nothing, Told::Unknown),
        (Nothing, Has("invite"), Told::Unknown),
        (Nothing, Nobody, Told::NotInvited),
    ] {
        rows.spawn(async move {
            let bobs = Bobs::new(2).await;
            let answering = bobs.clone();
            let uploaded = AtomicBool::new(false);
            let (server, client, _room) = alice_with_a_past(None, move |request| {
                if is_upload(request) {
                    uploaded.store(true, Ordering::SeqCst);
                }
                if is_membership(request) {
                    let now = uploaded.load(Ordering::SeqCst);
                    return Some(match if now { after } else { before } {
                        Has(known) => Reply::Json(json!({ "membership": known }).to_string()),
                        Nobody => error(404, "M_NOT_FOUND"),
                        Nothing => error(403, "M_FORBIDDEN"),
                        Blank => Reply::Json("{}".to_owned()),
                        Silence => Reply::Never,
                    });
                }
                answering.answer(request)
            })
            .await;
            meet_bob(&client).await;
            bobs.next_on_upload.store(true, Ordering::SeqCst);
            let budget = match after {
                Silence => Duration::from_secs(5),
                Nobody | Has(_) | Nothing | Blank => BUDGET,
            };
            let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, budget).await;
            let shown = format!("{before:?}, {after:?}: {result:?}");
            assert_eq!(
                result == Ok(PastShared::Changed),
                expected == Told::Invited,
                "{shown}"
            );
            if let Err(failed) = result {
                let text = failed.text;
                assert!(matches!(failed.doubt, Some(Doubt::Changed(_))), "{shown}");
                assert!(text.starts_with("Identity changed"), "{shown}: {text}");
                assert_eq!(
                    text.ends_with("Not invited yet."),
                    expected == Told::NotInvited,
                    "{shown}: {text}"
                );
                assert_eq!(
                    text.ends_with(
                        "It is not known whether the invitation went out with the past messages."
                    ),
                    expected == Told::Unknown,
                    "{shown}: {text}"
                );
            }
            let asked = |which: fn(&Request) -> bool| {
                let requests = server.requests();
                let at = requests.iter().position(is_upload).unwrap();
                requests[at..].iter().filter(|r| which(r)).count()
            };
            assert_eq!(
                asked(is_membership),
                usize::from(expected != Told::Earlier),
                "{shown}"
            );
            assert_eq!(asked(is_to_device), 0, "{shown}");
        });
    }
    while let Some(row) = rows.join_next().await {
        row.unwrap();
    }
}

/// Between the news and the message to the device the SDK waits for the server. On a busy
/// machine that answer can be there by the time it is looked for, and then nothing waits.
#[tokio::test(flavor = "multi_thread")]
async fn news_of_another_identity_stops_the_next_step_also_when_nothing_has_to_be_waited_for() {
    let (_server, client, room, bobs) = alice_who_met_bob(2).await;
    let bob = <&UserId>::try_from(BOB).unwrap();
    let before = known(&room, bob).await.unwrap().key;
    let updates = client.encryption().user_identities_stream().await.unwrap();
    bobs.now_has(1);
    let free = tokio::sync::Mutex::new(());
    let sent = AtomicBool::new(false);
    let sharing = async {
        meet_bob(&client).await;
        drop(free.lock().await);
        sent.store(true, Ordering::SeqCst);
        Ok(())
    };
    let ended = watched(sharing, updates, bob, before.as_ref()).await;
    assert!(matches!(ended, Watched::Stopped(Doubt::Changed(_))));
    assert!(!sent.load(Ordering::SeqCst));
}

/// The same while the file goes up: nothing went to anyone.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changes_during_the_upload_stops_it_there() {
    let bobs = Bobs::new(2).await;
    let answering = bobs.clone();
    let (server, client, _room) = alice_with_a_past(None, move |request| {
        if is_membership(request) {
            return Some(error(404, "M_NOT_FOUND"));
        }
        is_upload(request)
            .then_some(Reply::Never)
            .or_else(|| answering.answer(request))
    })
    .await;
    meet_bob(&client).await;
    let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
    let syncing = async {
        until(|| count(&server, is_upload) > 0).await;
        bobs.now_has(1);
        meet_bob(&client).await;
    };
    let both = async { tokio::join!(sharing, syncing) };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("it waited for the upload");
    assert!(matches!(result.unwrap_err().doubt, Some(Doubt::Changed(_))));
    assert_eq!(count(&server, is_to_device), 0);
    assert_eq!(count(&server, is_invitation), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn news_of_others_or_of_the_same_identity_stop_no_invitation() {
    const CAROL: &str = "@carol:localhost";
    let bobs = Bobs::new(1).await;
    let answering = bobs.clone();
    let carols = [
        keys_of(CAROL, "FIRST").await.query,
        keys_of(CAROL, "SECOND").await.query,
    ];
    let asked = AtomicUsize::new(0);
    let (server, client, room) = alice_with_a_past(None, move |request| {
        if request.path.ends_with("/keys/query") && request.body.contains(CAROL) {
            let n = asked.fetch_add(1, Ordering::SeqCst);
            return Some(Reply::Json(carols[n.min(1)].to_string()));
        }
        if is_upload(request) {
            let file = json!({ "content_uri": "mxc://localhost/keys" });
            return Some(Reply::Late(file.to_string()));
        }
        answering.answer(request)
    })
    .await;
    meet_bob(&client).await;
    let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
    let syncing = async {
        until(|| count(&server, is_upload) > 0).await;
        let carol = <&UserId>::try_from(CAROL).unwrap();
        for _ in 0..2 {
            let met = crate::matrix::direct::identity_now(&client, carol).await;
            assert!(met.unwrap().is_some());
        }
        let changed = crate::matrix::identity::changed_unaccepted(&client, carol).await;
        assert_eq!(changed, Some(true));
        // Stored anew, which the SDK tells as a change.
        let bob = <&UserId>::try_from(BOB).unwrap();
        let identity = client.encryption().get_user_identity(bob).await;
        identity.unwrap().unwrap().pin().await.unwrap();
    };
    let (result, ()) = tokio::join!(sharing, syncing);
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(count(&server, is_to_device), 1);
    assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
}

/// The SDK asks for the person's keys once more after the file with the keys to the past
/// went up: what the server says then is what the user has to hear of, and nothing goes
/// to that identity's devices before.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changes_while_the_past_is_on_its_way_stops_it() {
    let (server, client, _room, bobs) = alice_who_met_bob(2).await;
    bobs.next_on_upload.store(true, Ordering::SeqCst);
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
        .await
        .unwrap_err();
    assert_eq!(count(&server, is_upload), 1);
    assert_eq!(count(&server, is_to_device), 0);
    assert_eq!(count(&server, is_invitation), 0);
    assert!(failed.sharing);
    let told = failed.doubt.unwrap();
    assert!(matches!(told, Doubt::Changed(_)));
    // Dropped half-way, it left nothing behind that stands in the way of the next one.
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, Some(&told), BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(count(&server, is_to_device), 1);
    assert_eq!(count(&server, is_invitation), 1);
}

/// The identity that was looked at is back in the store by the time the invitation is
/// through, and nothing there tells of the other one.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changes_and_changes_back_is_not_passed_over() {
    let bobs = Bobs::new(2).await;
    let answering = bobs.clone();
    let (server, client, _room) = alice_with_a_past(None, move |request| {
        let reply = answering.answer(request);
        // Told of the second one once, after the upload.
        if is_asking_for_bob(request) {
            answering.now_has(0);
        }
        if is_invitation(request) {
            return Some(Reply::Late("{}".into()));
        }
        reply
    })
    .await;
    meet_bob(&client).await;
    bobs.next_on_upload.store(true, Ordering::SeqCst);
    // What a sync would do that says Bob's keys are to be asked for.
    let asking = async {
        for _ in 0..200 {
            if count(&server, is_invitation) > 0 {
                meet_bob(&client).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
    let (result, ()) = tokio::join!(sharing, asking);
    assert!(
        matches!(&result, Err(failed) if matches!(failed.doubt, Some(Doubt::Changed(_)))),
        "{result:?}"
    );
    assert_eq!(count(&server, is_to_device), 0);
}

/// With the stores the app has, and with a device that Alice talks to already: then
/// the SDK has no key to ask the server for between the new identity and the sending.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_identity_on_a_known_device_stops_the_past_too() {
    let bobs = Bobs::on_one_device(2).await;
    let answering = bobs.clone();
    let state = vec![encryption(), visibility("shared")];
    let server = server_of_alice(state, None, move |request| answering.answer(request)).await;
    let (paths, client, _crypto) =
        crate::matrix::session::test_profile(&server.url, "invite-known-device").await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    have_a_past(&client, &room).await;
    meet_bob(&client).await;
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
    let is_claim = |request: &Request| request.path.ends_with("/keys/claim");
    assert_eq!(count(&server, is_claim), 1);
    assert_eq!(count(&server, is_to_device), 1);
    bobs.next_on_upload.store(true, Ordering::SeqCst);
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert!(
        matches!(&result, Err(failed) if matches!(failed.doubt, Some(Doubt::Changed(_)))),
        "{result:?}"
    );
    assert_eq!(count(&server, is_to_device), 1);
    let told = result.unwrap_err().doubt;
    let result = invite(
        &client,
        ROOM,
        BOB,
        Asked::Invite,
        true,
        told.as_ref(),
        BUDGET,
    )
    .await;
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(count(&server, is_to_device), 2);
    assert_eq!(count(&server, is_claim), 1);
    drop(room);
    assert!(crate::matrix::session::test_profile_closes(client, &paths).await);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
