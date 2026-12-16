//! Locks that stay usable after a panic of whoever held them.
//!
//! A `std::sync::Mutex` is marked poisoned when a thread panics while holding it, and
//! `lock()` fails from then on. The locks of the core guard sets of busy keys, caches and
//! lists of running tasks: every state of them is whole between two statements, so what a
//! panicking holder left behind is still sound. Refusing it would turn one panic (a bad
//! picture in a decoder) into a panic at every later use of the lock, and a panic inside
//! a `drop` that runs while the first one unwinds aborts the whole program.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks `mutex`, taking its guard even when an earlier holder panicked (see the module).
pub(crate) fn lock_or_recover<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Poisons `mutex` the way a panic does: a thread takes the lock and panics holding it.
#[cfg(test)]
pub(crate) fn poison<T: Send + ?Sized>(mutex: &Mutex<T>) {
    std::thread::scope(|scope| {
        let holder = scope.spawn(|| {
            let _held = mutex.lock();
            panic!("poisoning the lock on purpose");
        });
        assert!(holder.join().is_err());
    });
    assert!(mutex.is_poisoned());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_whose_holder_panicked_is_taken_with_what_it_held() {
        let mutex = Mutex::new(vec![1, 2]);
        mutex.lock().unwrap().push(3);
        poison(&mutex);
        lock_or_recover(&mutex).push(4);
        assert_eq!(*lock_or_recover(&mutex), [1, 2, 3, 4]);
    }
}
