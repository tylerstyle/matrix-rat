//! The tasks and timers of the core: `spawn`, `JoinHandle`, `JoinSet`, `AbortHandle`,
//! sleeps, timeouts and intervals.
//!
//! On the terminal these are tokio's own items, re-exported or wrapped without a change of
//! behaviour, so nothing changes there. The browser has no tokio runtime: there they are
//! [`local`]'s, on `wasm_bindgen_futures::spawn_local` and gloo-timers (the glue at the end
//! of this file), with a `JoinHandle` and a `JoinSet` of our own (`local` says why).
//!
//! Deadlines are `crate::time::Instant`, the crate's one clock: there is no second `Instant`
//! to convert to and from (on the terminal it becomes tokio's with `From`, which is the same
//! clock).
//!
//! `spawn` asks for `SendOutsideWasm`, which is `Send` on the terminal (so tokio's bounds
//! stay) and nothing in the browser, whose futures are not `Send`.
//!
//! `spawn_blocking` is not here: it stays native-only, at its places
//! (`tokio::task::spawn_blocking`), as do the programs, sockets and signals of the
//! terminal's edges (audio, `textcmd`, `catchup`, `portal`, `watch`, `agent`).

use std::future::Future;
#[cfg(not(target_family = "wasm"))]
use std::future::IntoFuture;

use matrix_sdk::SendOutsideWasm;

#[cfg(not(target_family = "wasm"))]
use crate::time::Instant;

#[cfg(any(test, target_family = "wasm"))]
mod local;

#[cfg(not(target_family = "wasm"))]
pub use tokio::task::{AbortHandle, JoinError, JoinHandle, JoinSet};
#[cfg(not(target_family = "wasm"))]
pub use tokio::time::error::Elapsed;
#[cfg(not(target_family = "wasm"))]
pub use tokio::time::{MissedTickBehavior, interval, sleep, timeout};

#[cfg(target_family = "wasm")]
pub use browser::{JoinSet, interval, sleep, sleep_until, timeout, timeout_at, yield_turn};
#[cfg(target_family = "wasm")]
pub use local::{AbortHandle, Elapsed, JoinError, JoinHandle, MissedTickBehavior};

/// Runs `future` as a task of its own, at once.
#[cfg(not(target_family = "wasm"))]
#[track_caller]
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + SendOutsideWasm + 'static,
    F::Output: SendOutsideWasm + 'static,
{
    tokio::spawn(future)
}

/// Runs `future` as a task of its own, at once.
#[cfg(target_family = "wasm")]
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + SendOutsideWasm + 'static,
    F::Output: SendOutsideWasm + 'static,
{
    local::spawn::<browser::Browser, F>(future)
}

/// Ends at `deadline` (at once if it has passed).
#[cfg(not(target_family = "wasm"))]
pub fn sleep_until(deadline: Instant) -> tokio::time::Sleep {
    tokio::time::sleep_until(deadline.into())
}

/// Ends at `at` (at once if it has passed), or never without one: the branch of a `select!`
/// for a deadline that is not always there.
pub async fn until(at: Option<crate::time::Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// `future`'s output, or `Elapsed` if it is not ready by `deadline`.
#[cfg(not(target_family = "wasm"))]
pub fn timeout_at<F: IntoFuture>(
    deadline: Instant,
    future: F,
) -> tokio::time::Timeout<F::IntoFuture> {
    tokio::time::timeout_at(deadline.into(), future)
}

/// Lets others have their turn between heavy synchronous steps.
#[cfg(not(target_family = "wasm"))]
pub async fn yield_turn() {
    tokio::task::yield_now().await;
}

/// The browser's half: [`local`] on the page's one thread and gloo's timers.
#[cfg(target_family = "wasm")]
mod browser {
    use std::future::{Future, IntoFuture};
    use std::time::Duration;

    use super::local::{self, Elapsed, Platform};
    use crate::time::Instant;

    /// The page's thread, `setTimeout` and `performance.now()`.
    pub enum Browser {}

    impl Platform for Browser {
        type Sleep = gloo_timers::future::TimeoutFuture;

        fn spawn_local(task: impl Future<Output = ()> + 'static) {
            wasm_bindgen_futures::spawn_local(task);
        }

        fn sleep(duration: Duration) -> Self::Sleep {
            gloo_timers::future::TimeoutFuture::new(local::timer_millis(duration))
        }

        fn now() -> Instant {
            Instant::now()
        }
    }

    pub type JoinSet<T> = local::JoinSet<T, Browser>;

    pub fn sleep(duration: Duration) -> local::Sleep<Browser> {
        local::sleep(duration)
    }

    pub fn sleep_until(deadline: Instant) -> local::Sleep<Browser> {
        local::sleep_until(deadline)
    }

    pub fn timeout<F: IntoFuture>(
        duration: Duration,
        future: F,
    ) -> impl Future<Output = Result<F::Output, Elapsed>> {
        local::timeout::<Browser, F>(duration, future)
    }

    pub fn timeout_at<F: IntoFuture>(
        deadline: Instant,
        future: F,
    ) -> impl Future<Output = Result<F::Output, Elapsed>> {
        local::timeout_at::<Browser, F>(deadline, future)
    }

    pub fn interval(period: Duration) -> local::Interval<Browser> {
        local::interval(period)
    }

    /// Yields a turn to the browser's event loop so queued timers, network/sync fetch
    /// callbacks, painting, and user input (such as `Esc` cancel) run fairly between heavy
    /// synchronous steps.
    ///
    /// Schedules an unthrottled macrotask via `MessageChannel` (avoiding both
    /// `setTimeout(0)`'s >= 1 s throttling in hidden tabs and `scheduler.yield()`
    /// continuations running ahead of queued timers/fetch callbacks). Falls back to
    /// `TimeoutFuture::new(0)` only if `MessageChannel` is unavailable.
    pub async fn yield_turn() {
        use wasm_bindgen::JsCast;
        use wasm_bindgen::closure::Closure;

        if let Ok(channel) = web_sys::MessageChannel::new() {
            struct PortGuard {
                port1: web_sys::MessagePort,
                port2: web_sys::MessagePort,
                _cb: Closure<dyn FnMut()>,
            }
            impl Drop for PortGuard {
                fn drop(&mut self) {
                    self.port1.set_onmessage(None);
                    self.port1.close();
                    self.port2.close();
                }
            }

            let port1 = channel.port1();
            let port2 = channel.port2();
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            let mut tx = Some(tx);
            let cb = Closure::<dyn FnMut()>::new(move || {
                if let Some(tx) = tx.take() {
                    let _ = tx.send(());
                }
            });
            port1.set_onmessage(Some(cb.as_ref().unchecked_ref()));
            let guard = PortGuard {
                port1,
                port2,
                _cb: cb,
            };
            if guard
                .port2
                .post_message(&wasm_bindgen::JsValue::UNDEFINED)
                .is_ok()
            {
                let _ = rx.await;
                return;
            }
        }

        gloo_timers::future::TimeoutFuture::new(0).await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{sleep, until};
    use crate::time::Instant;

    #[tokio::test(start_paused = true)]
    async fn a_wait_ends_at_its_moment_and_never_without_one() {
        let now = Instant::now();
        tokio::select! {
            biased;
            () = until(None) => panic!("no moment came"),
            () = until(Some(now + Duration::from_secs(60))) => panic!("a minute is not over"),
            () = sleep(Duration::from_secs(50)) => {}
        }
        // Passed already: at once, before a timer of this length.
        tokio::select! {
            () = until(Some(now)) => {}
            () = sleep(Duration::from_secs(1)) => panic!("the moment had passed"),
        }
        tokio::select! {
            () = until(Some(now + Duration::from_secs(60))) => {}
            () = sleep(Duration::from_secs(20)) => panic!("the minute was over"),
        }
    }
}
