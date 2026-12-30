//! Panics that the program expects and catches, above all those of the SDK. They are no crash: in
//! the terminal program no note is written for them.

#[cfg(not(target_family = "wasm"))]
use super::native;

#[cfg(not(target_family = "wasm"))]
struct SuppressWorkerSlot;

#[cfg(not(target_family = "wasm"))]
impl SuppressWorkerSlot {
    fn enter() -> Self {
        native::enter_caught_unwind();
        Self
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for SuppressWorkerSlot {
    fn drop(&mut self) {
        native::leave_caught_unwind();
    }
}

#[cfg(target_family = "wasm")]
struct SuppressWorkerSlot;

#[cfg(target_family = "wasm")]
impl SuppressWorkerSlot {
    fn enter() -> Self {
        Self
    }
}

struct CatchUnwindFuture<F> {
    inner: F,
}

impl<F: core::future::Future> core::future::Future for CatchUnwindFuture<F> {
    type Output = Result<F::Output, Box<dyn core::any::Any + Send>>;

    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        // SAFETY: structural pin projection to `self.inner`: `CatchUnwindFuture` never
        // moves `inner` out of `self`, has no custom `Drop` that moves `inner`, and only
        // auto-implements `Unpin` when `F: Unpin` (matching `pin-project` invariants).
        let inner = unsafe { self.map_unchecked_mut(|s| &mut s.inner) };
        let _suppress = SuppressWorkerSlot::enter();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(core::task::Poll::Pending) => core::task::Poll::Pending,
            Ok(core::task::Poll::Ready(out)) => core::task::Poll::Ready(Ok(out)),
            Err(payload) => core::task::Poll::Ready(Err(payload)),
        }
    }
}

/// Runs `fut` inside `catch_unwind` while suppressing writes to the native worker panic
/// slot during each poll, so caught SDK panics (such as matrix-sdk `#5416`) can never
/// clobber an uncaught worker panic's location.
pub fn catch_unwind_future<F: core::future::Future>(
    fut: F,
) -> impl core::future::Future<Output = Result<F::Output, Box<dyn core::any::Any + Send>>> {
    CatchUnwindFuture { inner: fut }
}

/// Synchronous companion to [`catch_unwind_future`]: catches panics in `f` without letting
/// them touch the native worker panic slot.
pub fn catch_unwind_sync<R>(f: impl FnOnce() -> R) -> Result<R, Box<dyn core::any::Any + Send>> {
    let _suppress = SuppressWorkerSlot::enter();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
}
