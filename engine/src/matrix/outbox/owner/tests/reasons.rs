//! Whoever shows a room hears why something waits there, and when that is over.

use super::*;
use crate::matrix::outbox::Why;
use crate::matrix::outbox::reasons::ReasonHere;
use crate::matrix::sync_retry::GRACE;

impl World {
    fn reason_in(&self, room: &str) -> ReasonHere {
        self.outbox.reason_in(room.try_into().unwrap())
    }
}

/// Ends when something else is said than before, which is this.
async fn comes(reason: &mut ReasonHere, why: Option<Why>) {
    let changed = tokio::time::timeout(LONG, reason.changed()).await;
    changed.expect("nothing else is said");
    assert_eq!(reason.now(), why);
}

/// Ends when nothing is said any more. (Until then it may say that the people are looked up.)
async fn is_over(reason: &mut ReasonHere) {
    let over = async {
        while reason.now().is_some() {
            reason.changed().await;
        }
    };
    let over = tokio::time::timeout(LONG, over).await;
    over.expect("something is still said");
}

async fn stays(reason: &mut ReasonHere, why: Option<Why>) {
    let changed = tokio::time::timeout(QUIET, reason.changed()).await;
    assert!(changed.is_err(), "something else is said");
    assert_eq!(reason.now(), why);
}

/// Ends when this is said and stays, whatever was said before.
async fn settles(reason: &mut ReasonHere, why: Option<Why>) {
    let settled = async {
        loop {
            while reason.now() != why {
                reason.changed().await;
            }
            if tokio::time::timeout(QUIET, reason.changed()).await.is_err() {
                return;
            }
        }
    };
    let settled = tokio::time::timeout(LONG, settled).await;
    settled.expect("it is not said");
}

#[tokio::test(flavor = "multi_thread")]
async fn why_something_waits_is_told_to_whoever_shows_that_room() {
    let world = World::all_is_well().await;
    let (mut here, mut there) = (world.reason_in(HERE), world.reason_in(THERE));
    world.outbox.tell(Input::NetworkGone);
    world.stage.write(HERE, "hello").await;
    stays(&mut here, None).await;
    world.time_goes_on(GRACE, GRACE);
    world.outbox.tell(Input::NetworkGone);
    comes(&mut here, Some(Why::NoConnection)).await;
    stays(&mut there, None).await;
    // Who comes later sees it at once.
    let mut later = world.reason_in(HERE);
    assert_eq!(later.now(), Some(Why::NoConnection));

    world.sync_is_up();
    is_over(&mut here).await;
    world.stage.only_these_go(HERE, &["hello"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_message_is_the_reason_for_its_room_until_it_is_thrown_away() {
    let world = World::all_is_well().await;
    let mut here = world.reason_in(HERE);
    world.stage.plan("bad", Does::Refuses);
    let bad = world.stage.write(HERE, "bad").await;
    comes(&mut here, Some(Why::Earlier)).await;
    world.stage.write(HERE, "after").await;
    stays(&mut here, Some(Why::Earlier)).await;
    assert!(bad.abort().await.unwrap());
    comes(&mut here, None).await;
    world.stage.only_these_go(HERE, &["bad", "after"]).await;
}

/// The next owner knows nothing at first, and looks. (For a moment nothing is said. Whether somebody sees
/// that depends on who is faster.)
#[tokio::test(flavor = "multi_thread")]
async fn the_reason_is_told_again_after_the_owner_has_broken_down() {
    let world = World::all_is_well().await;
    let mut here = world.reason_in(HERE);
    world.stage.plan("bad", Does::Refuses);
    let bad = world.stage.write(HERE, "bad").await;
    comes(&mut here, Some(Why::Earlier)).await;
    world.clocks.breaks.store(true, Ordering::SeqCst);
    world.outbox.tell(Input::Answered);
    settles(&mut here, Some(Why::Earlier)).await;
    assert!(bad.abort().await.unwrap());
    settles(&mut here, None).await;
}
