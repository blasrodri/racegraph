//! Vendored verbatim from tokio (MIT, Copyright (c) Tokio Contributors),
//! file `tokio/src/util/try_lock.rs` at commit
//! `feddb7f71e17f7506df1119f9be10f8fdff78ca6` (tokio master, cloned
//! 2026-12-08). License: see `LICENSE-MIT` in this directory.
//!
//! In tokio this is the lock guarding the shared I/O/time `Driver` in the
//! multi-thread scheduler parker (`runtime/scheduler/multi_thread/park.rs`):
//! every parking worker first tries to become the driver via this lock.
//!
//! Adaptations for Racegraph (and nothing else):
//!  * `crate::loom::sync::atomic::AtomicBool` -> cfg-alias on the
//!    `rg-loom` feature (same pattern as tokio's own `loom` cfg).
//!  * `Ordering::SeqCst` written in full, wrapped in `rg_order!` markers.
//!  * `pub(crate)` -> `pub` so the harness/bench can name the type.

#[cfg(feature = "rg-loom")]
use loom::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(feature = "rg-loom"))]
use std::sync::atomic::{AtomicBool, Ordering};

use racegraph_harness::rg_order;
use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};

pub struct TryLock<T> {
    locked: AtomicBool,
    data: UnsafeCell<T>,
}

pub struct LockGuard<'a, T> {
    lock: &'a TryLock<T>,
    _p: PhantomData<std::rc::Rc<()>>,
}

unsafe impl<T: Send> Send for TryLock<T> {}
unsafe impl<T: Send> Sync for TryLock<T> {}

unsafe impl<T: Sync> Sync for LockGuard<'_, T> {}

macro_rules! new {
    ($data:ident) => {
        TryLock {
            locked: AtomicBool::new(false),
            data: UnsafeCell::new($data),
        }
    };
}

impl<T> TryLock<T> {
    #[cfg(not(feature = "rg-loom"))]
    /// Create a new `TryLock`
    pub const fn new(data: T) -> TryLock<T> {
        new!(data)
    }

    #[cfg(feature = "rg-loom")]
    /// Create a new `TryLock`
    pub fn new(data: T) -> TryLock<T> {
        new!(data)
    }

    /// Attempt to acquire lock
    pub fn try_lock(&self) -> Option<LockGuard<'_, T>> {
        if self
            .locked
            .compare_exchange(
                false,
                true,
                rg_order!("trylock.cas.success", Ordering::SeqCst),
                rg_order!("trylock.cas.failure", Ordering::SeqCst),
            )
            .is_err()
        {
            return None;
        }

        Some(LockGuard {
            lock: self,
            _p: PhantomData,
        })
    }
}

impl<T> Deref for LockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for LockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for LockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock
            .locked
            .store(false, rg_order!("trylock.unlock.store", Ordering::SeqCst));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_try_lock() {
        let lock = TryLock::new(1usize);
        {
            let mut g = lock.try_lock().expect("first lock succeeds");
            assert!(lock.try_lock().is_none(), "second lock must fail");
            *g += 1;
        }
        let g = lock.try_lock().expect("lock after drop succeeds");
        assert_eq!(*g, 2);
    }
}
