use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::UserId;
use matrix_sdk_base::crypto::{OlmError, SessionRecipientCollectionError};
use serde_json::json;

use super::{
    Asked, Invitation, InviteFailed, KEYS_OUT, KEYS_OUT_AGAIN, KEYS_OUT_CHANGED, Stopped, keys_out,
    may_be_done, not_shared, stopped_at, without_stop,
};
use crate::matrix::direct::Door;
use crate::matrix::invite::PastShared;
use crate::matrix::invite::doubts::{Doubt, IdentityKey, doubt, known};
use crate::matrix::invite::past::given;
use crate::matrix::invite::tests::{
    BOB, BUDGET, Bobs, ROOM, alice_who_met_bob, alice_with_a_past, count, error, invite,
    is_invitation, is_members, is_membership, is_to_device, is_upload, keys_of, meet_bob, say,
};
use crate::matrix::reason::explain;
use crate::matrix::spaces::fake::{Reply, Request};

#[tokio::test(flavor = "multi_thread")]
async fn when_past_messages_cannot_be_shared_nobody_is_invited_and_that_is_what_is_said() {
    for (status, errcode, start) in [
        (
            413,
            "M_TOO_LARGE",
            "Not invited. Past messages could not be shared: ",
        ),
        // Said of the file or of the invitation: no more is claimed than is known. (Bob
        // was never met, so there is no device yet that could have the keys.)
        (400, "M_UNKNOWN", "Not invited: words of the server"),
    ] {
        let bob = keys_of(BOB, "BOBDEVICE").await;
        let (server, client, _room) = alice_with_a_past(Some(bob), move |request| {
            is_upload(request).then(|| error(status, errcode))
        })
        .await;
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
            .await
            .unwrap_err();
        assert!(failed.sharing, "{errcode}");
        assert!(failed.text.starts_with(start), "{}", failed.text);
        assert!(
            failed.text.ends_with(". Try again, or turn sharing off."),
            "{}",
            failed.text
        );
        assert_eq!(count(&server, is_invitation), 0);
        // And without the past it goes through.
        let result = invite(&client, ROOM, BOB, Asked::Invite, false, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::No));
        assert_eq!(count(&server, is_invitation), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_that_is_refused_is_not_blamed_on_past_messages() {
    let refused = "Could not invite: not allowed (words of the server)";
    // Refused after the keys were sent, which is said; not where none were.
    let with_keys = format!("{refused}. {KEYS_OUT}");
    for (share, device, text) in [
        (true, true, with_keys.as_str()),
        (true, false, refused),
        (false, true, refused),
    ] {
        let bob = if device {
            Some(keys_of(BOB, "BOBDEVICE").await)
        } else {
            None
        };
        let (server, client, _room) = alice_with_a_past(bob, |request| {
            is_invitation(request).then(|| error(403, "M_FORBIDDEN"))
        })
        .await;
        let failed = invite(&client, ROOM, BOB, Asked::Invite, share, None, BUDGET)
            .await
            .unwrap_err();
        assert_eq!(failed.text, text);
        assert!(!failed.sharing);
        assert_eq!(count(&server, is_to_device) > 0, share && device);
        // The server has said it: it is asked no more than before the keys were sent.
        assert_eq!(count(&server, is_membership), usize::from(share));
    }
}

/// The server can take an invitation and its answer get lost. Nobody is told then that
/// someone was not invited who was, whichever way it was asked for.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_whose_answer_is_lost_is_told_as_the_server_has_it() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Lost {
        Cut,
        /// A server in front of it answers. (501, which the SDK does not try again on its
        /// own, as it does others for minutes.)
        Broken,
        /// Not in time. (With past messages it is the SDK that waits, for longer.)
        Silence,
    }
    use Lost::{Broken, Cut, Silence};
    let ways = [
        (Asked::Invite, true, Cut),
        (Asked::Invite, true, Broken),
        (Asked::Invite, false, Cut),
        (Asked::Invite, false, Broken),
        (Asked::Invite, false, Silence),
        (Asked::Accept, true, Cut),
        (Asked::Accept, false, Cut),
    ];
    let mut rows = tokio::task::JoinSet::new();
    for (asked, share, lost) in ways {
        for has in [Some("invite"), Some("join"), Some("leave"), None] {
            rows.spawn(async move {
                let bob = keys_of(BOB, "BOBDEVICE").await;
                let out = AtomicBool::new(false);
                let (server, client, room) = alice_with_a_past(Some(bob), move |request| {
                    if is_invitation(request) {
                        out.store(true, Ordering::SeqCst);
                        return Some(match lost {
                            Cut => Reply::Cut,
                            Broken => error(501, "M_UNKNOWN"),
                            Silence => Reply::Never,
                        });
                    }
                    if !is_membership(request) {
                        return None;
                    }
                    Some(match has {
                        _ if !out.load(Ordering::SeqCst) => error(404, "M_NOT_FOUND"),
                        Some(known) => Reply::Json(json!({ "membership": known }).to_string()),
                        None => error(403, "M_FORBIDDEN"),
                    })
                })
                .await;
                let budget = match lost {
                    Silence => Duration::from_secs(2),
                    Cut | Broken => BUDGET,
                };
                let result = invite(&client, ROOM, BOB, asked, share, None, budget).await;
                let shown = format!("{asked:?}, {share}, {lost:?}, {has:?}");
                assert_eq!(count(&server, is_to_device), usize::from(share), "{shown}");
                let members = count(&server, is_members);
                say(&room, "after").await;
                // They may be in: the next message is not sent without asking who is.
                assert_eq!(count(&server, is_members), members + 1, "{shown}");
                let why = match lost {
                    Cut => "the server could not be reached",
                    Broken => "words of the server",
                    Silence => "the server did not answer in time",
                };
                let expected = match (asked, has) {
                    (_, Some("invite" | "join")) => {
                        let past = if share {
                            PastShared::Given
                        } else {
                            PastShared::No
                        };
                        assert_eq!(result, Ok(past), "{shown}");
                        return;
                    }
                    (Asked::Invite, Some(_)) if share && lost == Broken => {
                        format!("Not invited: {why}. {KEYS_OUT_AGAIN}")
                    }
                    (_, Some(_)) => {
                        let text = format!("Could not {}: {why}", asked.what());
                        if share {
                            format!("{text}. {KEYS_OUT}")
                        } else {
                            text
                        }
                    }
                    (_, None) => {
                        let done = match asked {
                            Asked::Invite => "the invitation went out",
                            Asked::Accept => "@bob:localhost was let in",
                        };
                        let text = format!("It is not known whether {done} ({why}).");
                        if share {
                            format!("{text} {KEYS_OUT}")
                        } else {
                            text
                        }
                    }
                };
                let failed = result.expect_err(&shown);
                assert_eq!(failed.text, expected, "{shown}");
                assert_eq!(failed.to_be_read, share || has.is_none(), "{shown}");
                assert_eq!(failed.look, has.is_none(), "{shown}");
            });
        }
    }
    while let Some(row) = rows.join_next().await {
        row.unwrap();
    }
}

/// Which step failed is not always known. What is said of the keys is true either way,
/// and turning sharing off is not named as if it took them back.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_may_be_out_are_told_of_whichever_step_failed() {
    let again = "Try again, or turn sharing off.";
    let out = KEYS_OUT_AGAIN;
    let mut rows = tokio::task::JoinSet::new();
    for (step, cut, device, text) in [
        (
            is_upload as fn(&Request) -> bool,
            true,
            true,
            format!(
                "Not invited. Past messages could not be shared: the server could not be \
                 reached. {again}"
            ),
        ),
        (
            is_to_device,
            true,
            true,
            format!("Not invited: the server could not be reached. {out}"),
        ),
        (
            is_to_device,
            false,
            true,
            format!("Not invited: words of the server. {out}"),
        ),
        (
            is_invitation,
            false,
            true,
            format!("Not invited: words of the server. {out}"),
        ),
        // There was nobody to send them to.
        (
            is_invitation,
            false,
            false,
            format!("Not invited: words of the server. {again}"),
        ),
    ] {
        rows.spawn(async move {
            let bob = keys_of(BOB, "BOBDEVICE").await;
            let bob = device.then_some(bob);
            let (_server, client, _room) = alice_with_a_past(bob, move |request| {
                step(request).then(|| {
                    if cut {
                        Reply::Cut
                    } else {
                        error(501, "M_UNKNOWN")
                    }
                })
            })
            .await;
            let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
                .await
                .unwrap_err();
            assert_eq!(failed.text, text);
            assert!(failed.sharing, "{text}");
            assert_eq!(failed.to_be_read, text.contains("the keys"), "{text}");
        });
    }
    while let Some(row) = rows.join_next().await {
        row.unwrap();
    }
}

/// That somebody is invited says something of this invitation only if they were not
/// before it; and of the past, only if it was the invitation that failed.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_invitation_is_not_taken_for_word_of_the_past() {
    let unsure = "It is not known whether past messages were shared: words of the server. \
                  Try again.";
    let before = Reply::Json(json!({ "membership": "invite" }).to_string());
    for (membership, step, reply, expected) in [
        // His devices were not even asked for yet.
        (
            before.clone(),
            is_upload as fn(&Request) -> bool,
            error(501, "M_UNKNOWN"),
            Err("Past messages could not be shared: words of the server. Try again."),
        ),
        (
            before.clone(),
            is_to_device,
            error(501, "M_UNKNOWN"),
            Err(unsure),
        ),
        // What was before is not known.
        (
            error(403, "M_FORBIDDEN"),
            is_invitation,
            error(501, "M_UNKNOWN"),
            Err(unsure),
        ),
        (
            before.clone(),
            is_upload,
            Reply::Cut,
            Err(
                "Past messages could not be shared: the server could not be reached. Try \
                 again.",
            ),
        ),
        (before, is_invitation, Reply::Cut, Ok(PastShared::Given)),
    ] {
        let bob = keys_of(BOB, "BOBDEVICE").await;
        let failed = AtomicBool::new(false);
        let (_server, client, _room) = alice_with_a_past(Some(bob), move |request| {
            if step(request) {
                failed.store(true, Ordering::SeqCst);
                return Some(reply.clone());
            }
            is_membership(request).then(|| {
                if failed.load(Ordering::SeqCst) {
                    Reply::Json(json!({ "membership": "invite" }).to_string())
                } else {
                    membership.clone()
                }
            })
        })
        .await;
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(
            result.map_err(|failed| failed.text),
            expected.map_err(str::to_owned)
        );
    }
}

/// What became of the keys is told of somebody invited before as of anyone else: that
/// there was no device to send them to, and that the identity changed while they were sent.
#[test]
fn what_became_of_the_keys_is_told_of_someone_invited_before_too() {
    let err = matrix_sdk::Error::NoOlmMachine;
    let why = explain(&err);
    let why = without_stop(&why);
    let could_not = format!("Past messages could not be shared: {why}. Try again.");
    let unsure = format!("It is not known whether past messages were shared: {why}.");
    let user = <&UserId>::try_from(BOB).unwrap();
    for (shared, text, to_be_read) in [
        (
            Some(PastShared::Changed),
            format!(
                "{unsure} Their devices may already have the keys to past messages, and their \
                 identity changed while these were sent: ask them whether they reset it."
            ),
            true,
        ),
        (None, could_not.clone(), false),
        (Some(PastShared::NoVerifiedDevice), could_not, false),
        (
            Some(PastShared::Given),
            format!("{unsure} Try again."),
            true,
        ),
        (
            Some(PastShared::Unsure),
            format!("{unsure} Try again."),
            true,
        ),
    ] {
        for asked in [Asked::Invite, Asked::Accept] {
            let failed = not_shared(asked, user, &err, Invitation::Earlier, shared);
            assert_eq!(failed.text, text, "{asked:?}, {shared:?}");
            assert_eq!(failed.to_be_read, to_be_read, "{asked:?}, {shared:?}");
            assert!(failed.sharing, "{asked:?}, {shared:?}");
        }
    }
}

/// Whoever pressed "accept" is not told of an invitation they know nothing of.
#[tokio::test(flavor = "multi_thread")]
async fn of_a_join_request_it_is_said_who_was_not_let_in() {
    let bobs = Bobs::new(2).await;
    let answering = bobs.clone();
    let failing = Arc::new(AtomicBool::new(true));
    let fails = failing.clone();
    let (_server, client, _room) = alice_with_a_past(None, move |request| {
        if fails.load(Ordering::SeqCst) && is_upload(request) {
            return Some(error(413, "M_TOO_LARGE"));
        }
        answering.answer(request)
    })
    .await;
    meet_bob(&client).await;
    let accept = || invite(&client, ROOM, BOB, Asked::Accept, true, None, BUDGET);
    assert_eq!(
        accept().await.unwrap_err().text,
        "@bob:localhost was not let in. Past messages could not be shared: words of the \
         server. Try again, or turn sharing off."
    );
    failing.store(false, Ordering::SeqCst);
    bobs.now_has(1);
    let stopped = accept().await.unwrap_err();
    assert!(
        stopped.text.ends_with(" @bob:localhost is not let in yet."),
        "{}",
        stopped.text
    );
    assert!(!stopped.text.contains("invited"), "{}", stopped.text);
    let user = <&UserId>::try_from(BOB).unwrap();
    let doubt = stopped.doubt.unwrap();
    assert_eq!(
        InviteFailed::doubtful(doubt, Invitation::Unknown, Asked::Accept, user).text,
        "Identity changed: ask them. It is not known whether @bob:localhost was let in with \
         the past messages."
    );
}

/// The second net, for a change that nobody told of in time.
#[tokio::test(flavor = "multi_thread")]
async fn after_the_invitation_the_identity_is_compared_once_more() {
    let (_server, _client, room, bobs) = alice_who_met_bob(2).await;
    let bob = <&UserId>::try_from(BOB).unwrap();
    let key = known(&room, bob).await.unwrap().key;
    assert_eq!(
        given(&room, bob, key.as_ref(), false).await,
        PastShared::Given
    );
    assert_eq!(
        given(&room, bob, key.as_ref(), true).await,
        PastShared::Changed
    );
    bobs.now_has(1);
    assert!(doubt(&room, &Door::default(), BOB).await.is_some());
    let changed = given(&room, bob, key.as_ref(), false).await;
    assert_eq!(changed, PastShared::Changed);
    assert_eq!(keys_out(changed), Some(KEYS_OUT_CHANGED));
    // Never met before: nothing to compare.
    assert_eq!(given(&room, bob, None, false).await, PastShared::Given);
}

#[test]
fn an_error_that_no_request_made_is_of_the_sharing() {
    let olm = |err| matrix_sdk::Error::OlmError(Box::new(err));
    let changed = olm(OlmError::SessionRecipientCollectionError(
        SessionRecipientCollectionError::VerifiedUserChangedIdentity(vec![BOB.try_into().unwrap()]),
    ));
    let user = <&UserId>::try_from(BOB).unwrap();
    let told = |err| not_shared(Asked::Invite, user, err, Invitation::None, None);
    for err in [&changed, &matrix_sdk::Error::NoOlmMachine] {
        assert_eq!(stopped_at(err), Stopped::Before);
        assert!(!may_be_done(err));
        assert!(told(err).sharing);
    }
    assert_eq!(
        told(&changed).text,
        "Not invited. Past messages could not be shared: their identity or yours changed since \
         you verified them. Verify them again or withdraw the verification in their User info, \
         or turn sharing off."
    );
}

#[test]
fn the_debug_output_of_a_failed_invitation_holds_no_text() {
    let failed = InviteFailed {
        text: "Not invited. words of the server".into(),
        look: false,
        sharing: true,
        doubt: None,
        to_be_read: false,
    };
    assert_eq!(format!("{failed:?}"), "InviteFailed(sharing: true)");
    // Nor the key that tells one identity from another.
    let failed = InviteFailed::doubtful(
        Doubt::Changed(IdentityKey("bobs key".into())),
        Invitation::Unknown,
        Asked::Accept,
        <&UserId>::try_from(BOB).unwrap(),
    );
    assert_eq!(
        format!("{failed:?}"),
        "InviteFailed(sharing: true, Changed(IdentityKey))"
    );
}
