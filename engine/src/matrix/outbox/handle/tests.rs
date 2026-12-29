//! What those hear who wait until something can be sent, or until nothing can be. A session in the
//! hands of the test stands in for the owner ([`ByHand`]).

use std::pin::{Pin, pin};

use super::*;
use crate::matrix::MatrixHandle;
use crate::matrix::outbox::testing::ByHand;

/// Whether something has changed since this was asked last. (Several changes may be told as one, or
/// one after the other.)
async fn has_moved(moves: &mut Moves) -> bool {
    let mut any = false;
    while futures::poll!(pin!(moves.next())).is_ready() {
        any = true;
    }
    any
}

async fn is_over(wait: Pin<&mut impl Future<Output = ()>>) -> bool {
    futures::poll!(wait).is_ready()
}

/// Whoever waits asks again after each of these, and goes by the new answer.
#[tokio::test]
async fn whoever_waits_hears_of_everything_that_may_change_the_answer() {
    type Happens = fn(&ByHand, &watch::Sender<bool>);
    let all: [(&str, Happens, Option<Shut>); 12] = [
        ("a pause", |by, _| by.pause(), Some(Shut::Paused)),
        ("its end", |by, _| by.goes_on_and_nobody_heard_yet(), None),
        ("what that means", |by, _| by.hears(Input::Resumed), None),
        ("a breakdown", |by, _| by.breaks(), Some(Shut::Broken)),
        ("its end", |by, _| by.is_mended(), None),
        (
            "the fence",
            |_, fence| {
                fence.send_replace(true);
            },
            Some(Shut::Fenced),
        ),
        (
            "its end",
            |_, fence| {
                fence.send_replace(false);
            },
            None,
        ),
        (
            "a fence that is down again before anybody looks",
            |_, fence| {
                fence.send_replace(true);
                fence.send_replace(false);
            },
            None,
        ),
        ("an answer", |by, _| by.comes_back(), None),
        ("an outage", |by, _| by.hears(Input::NetworkGone), None),
        (
            "a breakdown for good",
            |by, _| by.breaks_for_good(),
            Some(Shut::BrokenForGood),
        ),
        (
            "the end of the session",
            |by, _| by.ends(),
            Some(Shut::Over),
        ),
    ];
    let fence = watch::Sender::new(false);
    let session = ByHand::new(&fence, Duration::ZERO);
    let outbox = session.outbox();
    let mut moves = outbox.moves();
    for (what, happens, shut) in all {
        assert!(!has_moved(&mut moves).await, "before {what}");
        happens(&session, &fence);
        assert!(has_moved(&mut moves).await, "{what}");
        assert_eq!(outbox.why_shut(), shut, "{what}");
        let for_good = (shut == Some(Shut::BrokenForGood)).then_some(BROKEN);
        assert_eq!(outbox.broken_for_good(), for_good, "{what}");
    }
}

/// It is asked for before the answer is looked at, so nothing falls between the two.
#[tokio::test]
async fn whoever_begins_to_wait_is_not_woken_by_what_was_before() {
    let fence = watch::Sender::new(false);
    let session = ByHand::new(&fence, Duration::ZERO);
    fence.send_replace(true);
    session.pause();
    session.comes_back();
    assert!(!has_moved(&mut session.outbox().moves()).await);
}

/// What is used without a session goes out as if all were well, and nobody is missed there.
#[tokio::test]
async fn without_a_session_only_the_fence_holds() {
    let fence = watch::Sender::new(false);
    let nobody = Outbox::nobody_behind(fence.subscribe());
    let now = Instant::now();
    let session = nobody.session().borrow().clone();
    assert_eq!(session.waits_for_the_list(now, now), None);
    assert!(!session.waits_for_devices() && !session.is_blind() && !session.is_paused());

    let mut moves = nobody.moves();
    fence.send_replace(true);
    assert!(has_moved(&mut moves).await);
    assert_eq!(nobody.why_shut(), Some(Shut::Fenced));
    fence.send_replace(false);
    nobody.tell(Input::Failed(room()));
    nobody.try_all();
    assert_eq!(nobody.why_shut(), None);
    assert_eq!(nobody.broken_for_good(), None);
    assert_eq!(Outbox::nobody().why_shut(), None);
}

fn room() -> matrix_sdk::ruma::OwnedRoomId {
    "!room:localhost".try_into().unwrap()
}

/// Whoever has to give up what is under way hears of the fence as it goes up, and also if it began to
/// wait only then.
#[tokio::test]
async fn the_fence_is_heard_of_as_it_goes_up_and_also_after_that() {
    let (handle, _commands) = MatrixHandle::for_test();
    let outbox = Outbox::nobody_behind(handle.fence_is_up.subscribe());
    let mut before = pin!(outbox.until_fenced());
    assert!(!is_over(before.as_mut()).await, "it is down");
    handle.arm_write_fence();
    assert!(is_over(before).await);
    assert!(is_over(pin!(outbox.until_fenced())).await);
    // Up and down again meanwhile: whoever begins now has nothing to fear.
    handle.disarm_write_fence();
    let mut before = pin!(outbox.until_fenced());
    assert!(!is_over(before.as_mut()).await);
    // But whoever began before has, also if nobody has looked while it was up.
    handle.arm_write_fence();
    handle.disarm_write_fence();
    assert!(is_over(before).await);
    // That a fence is down which was not up is no news.
    let mut before = pin!(outbox.until_fenced());
    assert!(!is_over(before.as_mut()).await);
    handle.disarm_write_fence();
    assert!(!is_over(before).await);
    assert!(!is_over(pin!(Outbox::nobody().until_fenced())).await);
}

#[tokio::test]
async fn whoever_waits_for_the_fence_goes_on_once_it_is_down() {
    let fence = watch::Sender::new(false);
    let outbox = ByHand::new(&fence, Duration::ZERO).outbox();
    assert!(is_over(pin!(outbox.while_fenced())).await, "it is down");
    fence.send_replace(true);
    let mut waits = pin!(outbox.while_fenced());
    assert!(!is_over(waits.as_mut()).await);
    // Something else that is told, and a fence that comes back at once.
    fence.send_replace(false);
    fence.send_replace(true);
    assert!(!is_over(waits.as_mut()).await);
    fence.send_replace(false);
    assert!(is_over(waits).await);
}
