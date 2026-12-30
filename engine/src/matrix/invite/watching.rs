//! An identity that changes while the keys to past messages are on their way.
//!
//! The SDK shares the past and invites in one go, and asks for the person's keys once more right
//! before it sends. [`watched`] runs that and hears of every identity that the SDK stores
//! meanwhile: another one than the one that was looked at before ends it on the spot.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use futures::Stream;
use futures::task::AtomicWaker;
use matrix_sdk::encryption::identities::IdentityUpdates;
use matrix_sdk::ruma::UserId;

use super::doubts::{Doubt, IdentityKey, key_of};

/// How sharing the past and inviting went while the person's identity was [`watched`].
pub(super) enum Watched {
    /// To its end. `changed`: another identity was told of just as it ended.
    Done {
        result: matrix_sdk::Result<()>,
        changed: bool,
    },
    /// Given up on, because of another identity. When the SDK itself was told of it, as it
    /// asked for the person's keys, nothing went out. But something else can have asked, as a
    /// sync does, and then `sharing` may have been anywhere.
    Stopped(Doubt),
}

/// Runs `sharing`, the SDK's invitation with past messages, for as long as the identity of
/// `user` stays the one they had `before`. The first word of another one ends it on the
/// spot.
///
/// The SDK tells of what it has stored about an identity (`updates`) while it takes in the
/// server's answer. From there to the first message to a device it reads its stores
/// several times and writes to them, and asks the server for keys to devices it has not
/// talked to: at each of these it comes back here, where `updates` is looked at first. On a
/// busy machine an answer can be there by the time it is looked for, and nothing waits:
/// [`News`] sees to it that it comes back here all the same.
///
/// Dropping it there is safe: its locks go with it, what it writes it writes in one go, and
/// what stays is an uploaded file whose key nobody has.
pub(super) async fn watched(
    sharing: impl Future<Output = matrix_sdk::Result<()>>,
    updates: impl Stream<Item = IdentityUpdates>,
    user: &UserId,
    before: Option<&IdentityKey>,
) -> Watched {
    // On the heap, as it is large.
    let mut sharing = Box::pin(sharing);
    let mut updates = std::pin::pin!(updates);
    let news = Arc::new(News::default());
    let news_waker = Waker::from(news.clone());
    std::future::poll_fn(move |cx| {
        news.task.register(cx.waker());
        let mut noted = Context::from_waker(&news_waker);
        if let Some(doubt) = another_identity(updates.as_mut(), &mut noted, user, before) {
            return Poll::Ready(Watched::Stopped(doubt));
        }
        let step = sharing.as_mut().poll(cx);
        let doubt = another_identity(updates.as_mut(), &mut noted, user, before);
        match (step, doubt) {
            (Poll::Ready(result), doubt) => Poll::Ready(Watched::Done {
                result,
                changed: doubt.is_some(),
            }),
            (Poll::Pending, Some(doubt)) => Poll::Ready(Watched::Stopped(doubt)),
            (Poll::Pending, None) => Poll::Pending,
        }
    })
    .await
}

/// Wakes the task that shares the past when there is news of an identity.
///
/// This runs in the middle of the step that brought the news. If that is a step of the
/// sharing itself, it must not go on to the next one: so its turn ends here. Tokio gives a
/// task a budget for each, and with none left the next lock or answer it asks for hands
/// control back, whether there is something to wait for or not.
#[derive(Default)]
struct News {
    task: AtomicWaker,
}

impl Wake for News {
    fn wake(self: Arc<Self>) {
        // In the browser every answer comes in a turn of its own.
        #[cfg(not(target_family = "wasm"))]
        end_turn();
        self.task.wake();
    }
}

/// Uses up what is left of the running task's budget. Somebody else's task, as a sync's, is
/// only put off by a turn.
#[cfg(not(target_family = "wasm"))]
fn end_turn() {
    /// More than Tokio gives (128); where there is no limit, outside a task, this ends too.
    const ENOUGH: usize = 1024;
    #[expect(
        clippy::disallowed_methods,
        reason = "nothing waits for this, and Tokio alone sees it"
    )]
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..ENOUGH {
        let unit = std::pin::pin!(tokio::task::consume_budget());
        if unit.poll(&mut cx).is_pending() {
            return;
        }
    }
}

/// Whether `updates` tell by now of another identity of `user` than the one they had
/// `before`. One that the user has verified is none to stop at, and neither is the first
/// one of somebody never met.
fn another_identity(
    mut updates: Pin<&mut impl Stream<Item = IdentityUpdates>>,
    cx: &mut Context<'_>,
    user: &UserId,
    before: Option<&IdentityKey>,
) -> Option<Doubt> {
    let before = before?;
    while let Poll::Ready(Some(update)) = updates.as_mut().poll_next(cx) {
        let theirs = update.changed.get(user).or_else(|| update.new.get(user));
        let Some(identity) = theirs.filter(|identity| !identity.is_verified()) else {
            continue;
        };
        let key = key_of(identity);
        if key != *before {
            return Some(if identity.has_verification_violation() {
                Doubt::NoLongerVerified
            } else {
                Doubt::Changed(key)
            });
        }
    }
    None
}

#[cfg(test)]
mod tests;
