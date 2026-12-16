//! Drop and panic guards for spawned request tasks and worker threads (`A4-6`).
//!
//! Ensures that a panic inside any one-shot background task or encoder thread always
//! clears local busy state and delivers a failure reply to the UI instead of leaving
//! spinners or feature guards permanently wedged.

use std::future::Future;

/// Runs a fallback closure on drop unless disarmed via [`Self::disarm`].
///
/// Use for local busy-set cleanup (which must run on normal completion, panic, and abort
/// alike) and for synchronous threads where unwinding drops stack locals directly.
pub(crate) struct ReplyOnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> ReplyOnDrop<F> {
    pub(crate) fn new(on_drop: F) -> Self {
        Self(Some(on_drop))
    }

    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for ReplyOnDrop<F> {
    fn drop(&mut self) {
        if let Some(on_drop) = self.0.take() {
            on_drop();
        }
    }
}

/// Runs `work` inside [`crate::crash::catch_unwind_future`] and invokes `on_panic` if
/// `work` panics.
///
/// - Normal completion: `work` sends its own reply and `on_panic` does not run.
/// - Explicit cancellation / abort: the future is dropped at `.await` without calling
///   `on_panic`, so cancelled downloads, archives, or replaced queries emit no spurious
///   failure toasts.
/// - Panic: caught without writing to `WORKER_PANIC_SLOT`, logged with `task_label` only
///   (never payloads, IDs, or paths), and `work` is dropped completely before `on_panic`
///   runs (so any [`ReplyOnDrop`] busy guards inside `work` clear first).
pub(crate) async fn run_or_reply_on_panic<F, P>(task_label: &'static str, work: F, on_panic: P)
where
    F: Future<Output = ()>,
    P: FnOnce(),
{
    let panicked = {
        let fut = crate::crash::catch_unwind_future(work);
        fut.await.is_err()
    };
    if panicked {
        tracing::warn!(task = task_label, "request task panicked");
        on_panic();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn reply_on_drop_fires_unless_disarmed() {
        let fired = Arc::new(AtomicBool::new(false));
        {
            let f = Arc::clone(&fired);
            let _guard = ReplyOnDrop::new(move || f.store(true, Ordering::SeqCst));
        }
        assert!(fired.load(Ordering::SeqCst));

        let fired = Arc::new(AtomicBool::new(false));
        {
            let f = Arc::clone(&fired);
            let mut guard = ReplyOnDrop::new(move || f.store(true, Ordering::SeqCst));
            guard.disarm();
        }
        assert!(!fired.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn run_or_reply_on_panic_drops_work_guards_before_panic_reply_and_stays_quiet_on_abort() {
        let busy = Arc::new(AtomicBool::new(true));
        let busy_cleared_before_reply = Arc::new(AtomicBool::new(false));

        let b1 = Arc::clone(&busy);
        let b2 = Arc::clone(&busy);
        let check = Arc::clone(&busy_cleared_before_reply);
        run_or_reply_on_panic(
            "test::panic",
            async move {
                let _guard = ReplyOnDrop::new(move || b1.store(false, Ordering::SeqCst));
                panic!("synthetic task panic");
            },
            move || {
                check.store(!b2.load(Ordering::SeqCst), Ordering::SeqCst);
            },
        )
        .await;
        assert!(!busy.load(Ordering::SeqCst));
        assert!(busy_cleared_before_reply.load(Ordering::SeqCst));

        // Explicit abort must clear the busy guard inside `work` without running `on_panic`.
        let busy = Arc::new(AtomicBool::new(true));
        let panicked_reply = Arc::new(AtomicBool::new(false));
        let b1 = Arc::clone(&busy);
        let p = Arc::clone(&panicked_reply);
        let handle = tokio::spawn(run_or_reply_on_panic(
            "test::abort",
            async move {
                let _guard = ReplyOnDrop::new(move || b1.store(false, Ordering::SeqCst));
                std::future::pending::<()>().await;
            },
            move || p.store(true, Ordering::SeqCst),
        ));
        tokio::task::yield_now().await;
        handle.abort();
        let _ = handle.await;
        assert!(!busy.load(Ordering::SeqCst));
        assert!(!panicked_reply.load(Ordering::SeqCst));
    }
}
