//! For browsers that cannot make a picture smaller while they decode it (Safari before 17). A photo
//! with all its pixels takes a lot of memory, and two at once may cost the page. So there is one at
//! a time (`FallbackGate`), and it has its time: a picture that never comes must not hold up those
//! behind it.
//!
//! An answer that comes after its time brings a picture that nobody waits for, which is closed at
//! once (`bitmap_handoff`). Browsers that can do more hand their pictures over in the same way.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

/// Single-threaded cancel-safe serialization gate for unresized fallback decodes on
/// browsers lacking `ImageBitmapOptions` resize support (Safari < 17).
#[cfg(any(target_family = "wasm", test))]
#[derive(Default)]
pub(crate) struct FallbackGate {
    busy: Cell<bool>,
    waiters: RefCell<VecDeque<Waker>>,
}

#[cfg(any(target_family = "wasm", test))]
pub(crate) struct FallbackGuard(Rc<FallbackGate>);

#[cfg(any(target_family = "wasm", test))]
impl Drop for FallbackGuard {
    fn drop(&mut self) {
        self.0.busy.set(false);
        for waker in self.0.waiters.borrow_mut().drain(..) {
            waker.wake();
        }
    }
}

#[cfg(any(target_family = "wasm", test))]
pub(crate) struct FallbackAcquire(Rc<FallbackGate>);

#[cfg(any(target_family = "wasm", test))]
impl Future for FallbackAcquire {
    type Output = FallbackGuard;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if !self.0.busy.replace(true) {
            Poll::Ready(FallbackGuard(Rc::clone(&self.0)))
        } else {
            self.0.waiters.borrow_mut().push_back(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Acquires `gate`, starts `make_deadline()` *after* acquiring (`R3-5`), checks it before
/// invoking `make_work()` so an expired waiter never starts an unresized full-size decode,
/// and races `make_work()` against that deadline. On timeout, drops `make_work()`'s future
/// and releases `FallbackGuard` immediately so the next queued fallback decode proceeds
/// (`L1`). On `Ok`, returns the guard alongside the value so the caller keeps the gate
/// held until canvas rescaling closes the full-size bitmap.
#[cfg(any(target_family = "wasm", test))]
pub(crate) async fn run_guarded_fallback_with<T, E, D, W>(
    gate: &Rc<FallbackGate>,
    make_deadline: impl FnOnce() -> D,
    make_work: impl FnOnce() -> W,
    mut on_timeout: impl FnMut() -> E,
) -> Result<(FallbackGuard, T), E>
where
    D: Future<Output = ()>,
    W: Future<Output = Result<T, E>>,
{
    let guard = FallbackAcquire(Rc::clone(gate)).await;
    let mut deadline = std::pin::pin!(make_deadline());
    let expired =
        std::future::poll_fn(|cx| Poll::Ready(deadline.as_mut().poll(cx).is_ready())).await;
    if expired {
        return Err(on_timeout());
    }
    let mut work = std::pin::pin!(make_work());
    let value = std::future::poll_fn(|cx| {
        if let Poll::Ready(res) = work.as_mut().poll(cx) {
            return Poll::Ready(res);
        }
        if deadline.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(on_timeout()));
        }
        Poll::Pending
    })
    .await?;
    Ok((guard, value))
}

/// Single-threaded one-shot hand-off for a `createImageBitmap` result that closes any
/// late-resolving bitmap immediately if the receiver timed out or was dropped (`L1`, `N2`).
#[cfg(any(target_family = "wasm", test))]
struct BitmapHandoffState<B> {
    value: Option<Result<B, ()>>,
    waker: Option<Waker>,
    cancelled: bool,
    close: fn(B),
}

#[cfg(any(target_family = "wasm", test))]
pub(super) struct BitmapSender<B>(Rc<RefCell<BitmapHandoffState<B>>>);

#[cfg(any(target_family = "wasm", test))]
pub(super) struct BitmapReceiver<B>(Rc<RefCell<BitmapHandoffState<B>>>);

#[cfg(any(target_family = "wasm", test))]
pub(super) fn bitmap_handoff<B>(close: fn(B)) -> (BitmapSender<B>, BitmapReceiver<B>) {
    let state = Rc::new(RefCell::new(BitmapHandoffState {
        value: None,
        waker: None,
        cancelled: false,
        close,
    }));
    (BitmapSender(Rc::clone(&state)), BitmapReceiver(state))
}

#[cfg(any(target_family = "wasm", test))]
impl<B> BitmapSender<B> {
    pub(super) fn deliver(self, result: Result<B, ()>) {
        let mut state = self.0.borrow_mut();
        if state.cancelled {
            let close = state.close;
            drop(state);
            if let Ok(late) = result {
                close(late);
            }
            return;
        }
        state.value = Some(result);
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }
}

#[cfg(any(target_family = "wasm", test))]
impl<B> Future for BitmapReceiver<B> {
    type Output = Result<B, ()>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.0.borrow_mut();
        if let Some(result) = state.value.take() {
            Poll::Ready(result)
        } else {
            state.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

#[cfg(any(target_family = "wasm", test))]
impl<B> Drop for BitmapReceiver<B> {
    fn drop(&mut self) {
        let mut state = self.0.borrow_mut();
        state.cancelled = true;
        let leftover = state.value.take();
        let close = state.close;
        drop(state);
        if let Some(Ok(bitmap)) = leftover {
            close(bitmap);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Discriminates `images L1` timeout recovery and late-bitmap close:
    /// a hung fallback decode hitting its deadline releases `FallbackGate` immediately so
    /// the next queued decode succeeds, and any late-resolving bitmap is closed immediately.
    #[test]
    fn fallback_gate_timeout_releases_next_decode_and_closes_late_bitmap() {
        let gate = Rc::new(FallbackGate::default());
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        // Fake deadline controllable by a Cell.
        let deadline_fired = Rc::new(Cell::new(false));
        let fired_ref = Rc::clone(&deadline_fired);
        let deadline = std::future::poll_fn(move |_cx| {
            if fired_ref.get() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        });

        // Late-resolving bitmap tracker.
        struct FakeBitmap(Rc<Cell<bool>>);
        fn close_fake(b: FakeBitmap) {
            b.0.set(true);
        }
        let closed_flag = Rc::new(Cell::new(false));
        let (tx, rx) = bitmap_handoff(close_fake);

        let mut first = std::pin::pin!(run_guarded_fallback_with(
            &gate,
            || deadline,
            move || async move { rx.await.map_err(|()| "failed") },
            || "took too long to load",
        ));
        let second_deadline_started = Rc::new(Cell::new(false));
        let sd_ref = Rc::clone(&second_deadline_started);
        let mut second = std::pin::pin!(run_guarded_fallback_with(
            &gate,
            move || {
                sd_ref.set(true);
                std::future::pending::<()>()
            },
            || async { Ok::<_, &str>("second-ok") },
            || "took too long to load",
        ));

        // 1. First acquires gate and hangs; second stays queued behind it WITHOUT starting
        //    its deadline yet (`R3-5`).
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(gate.busy.get());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        assert!(
            !second_deadline_started.get(),
            "R3-5: fallback deadline must not start before FallbackAcquire succeeds"
        );

        // 2. Deadline fires -> first returns Err("took too long to load") and releases gate!
        deadline_fired.set(true);
        assert!(matches!(
            first.as_mut().poll(&mut cx),
            Poll::Ready(Err("took too long to load"))
        ));
        assert!(!gate.busy.get(), "L1: timed-out fallback must release gate");

        // 3. Second acquires gate immediately, starts its deadline, and succeeds.
        match second.as_mut().poll(&mut cx) {
            Poll::Ready(Ok((guard2, val))) => {
                assert_eq!(val, "second-ok");
                assert!(second_deadline_started.get());
                drop(guard2);
            }
            other => panic!(
                "expected second fallback decode to succeed, got {:?}",
                other.is_ready()
            ),
        }
        assert!(!gate.busy.get());

        // 4. R3-5: an already-expired deadline before work begins NEVER invokes `make_work`.
        let work_started = Rc::new(Cell::new(false));
        let ws_ref = Rc::clone(&work_started);
        let mut expired = std::pin::pin!(run_guarded_fallback_with(
            &gate,
            || std::future::ready(()),
            move || {
                ws_ref.set(true);
                async { Ok::<_, &str>("must-not-run") }
            },
            || "took too long to load",
        ));
        assert!(matches!(
            expired.as_mut().poll(&mut cx),
            Poll::Ready(Err("took too long to load"))
        ));
        assert!(
            !work_started.get(),
            "R3-5: expired deadline must never invoke make_work"
        );
        assert!(!gate.busy.get());

        // 5. Late-resolving bitmap from the timed-out call is closed immediately (L1 nit).
        assert!(!closed_flag.get());
        tx.deliver(Ok(FakeBitmap(Rc::clone(&closed_flag))));
        assert!(
            closed_flag.get(),
            "late-resolving bitmap after timeout must be closed immediately"
        );
    }

    #[test]
    fn fallback_gate_serializes_concurrent_acquires_and_is_cancel_safe() {
        let gate = Rc::new(FallbackGate::default());
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        let mut first = FallbackAcquire(Rc::clone(&gate));
        let mut second = FallbackAcquire(Rc::clone(&gate));
        let mut third = FallbackAcquire(Rc::clone(&gate));

        // First acquires immediately; second and third stay pending.
        let guard1 = match Pin::new(&mut first).poll(&mut cx) {
            Poll::Ready(g) => g,
            Poll::Pending => panic!("first acquire should succeed immediately"),
        };
        assert!(Pin::new(&mut second).poll(&mut cx).is_pending());
        assert!(Pin::new(&mut third).poll(&mut cx).is_pending());

        // Dropping a cancelled waiter (`second`) does not break the gate.
        drop(second);
        assert!(Pin::new(&mut third).poll(&mut cx).is_pending());

        // Dropping `guard1` releases the gate so `third` acquires immediately.
        drop(guard1);
        let guard3 = match Pin::new(&mut third).poll(&mut cx) {
            Poll::Ready(g) => g,
            Poll::Pending => panic!("third acquire should succeed after guard1 drops"),
        };
        drop(guard3);
        assert!(!gate.busy.get());
    }
}
