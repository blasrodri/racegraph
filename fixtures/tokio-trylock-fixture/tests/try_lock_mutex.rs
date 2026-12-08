//! Loom harness for the vendored tokio `TryLock`.
//!
//! Invariant `mutual_exclusion_count`: two threads each perform one
//! read-modify-write of the protected counter inside the lock. If the
//! lock's acquire/release pairing fails to create happens-before between
//! successive critical sections, the second thread can read a stale
//! counter and an update is lost (final count 1 instead of 2). An
//! `in_cs` flag additionally asserts critical sections never overlap
//! (that part is guaranteed by CAS atomicity at any ordering; the
//! ordering-sensitive part is counter visibility).

use tokio_trylock_fixture::TryLock;

#[cfg(feature = "rg-loom")]
use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(not(feature = "rg-loom"))]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Payload {
    count: AtomicUsize,
    in_cs: AtomicBool,
}

#[cfg(feature = "rg-loom")]
fn spawn<F: FnOnce() + Send + 'static>(f: F) -> loom::thread::JoinHandle<()> {
    loom::thread::spawn(f)
}
#[cfg(not(feature = "rg-loom"))]
fn spawn<F: FnOnce() + Send + 'static>(f: F) -> std::thread::JoinHandle<()> {
    std::thread::spawn(f)
}

#[cfg(feature = "rg-loom")]
type Shared = loom::sync::Arc<TryLock<Payload>>;
#[cfg(not(feature = "rg-loom"))]
type Shared = std::sync::Arc<TryLock<Payload>>;

fn increment_once(lock: &TryLock<Payload>) {
    loop {
        if let Some(guard) = lock.try_lock() {
            assert!(
                !guard.in_cs.swap(true, Ordering::Relaxed),
                "mutual_exclusion_count violated: overlapping critical sections"
            );
            let v = guard.count.load(Ordering::Relaxed);
            guard.count.store(v + 1, Ordering::Relaxed);
            guard.in_cs.store(false, Ordering::Relaxed);
            return;
        }
        #[cfg(feature = "rg-loom")]
        loom::thread::yield_now();
        #[cfg(not(feature = "rg-loom"))]
        std::hint::spin_loop();
    }
}

fn run_model() {
    let lock = Shared::new(TryLock::new(Payload {
        count: AtomicUsize::new(0),
        in_cs: AtomicBool::new(false),
    }));
    let l2 = lock.clone();
    let t = spawn(move || increment_once(&l2));
    increment_once(&lock);
    t.join().unwrap();
    let guard = lock
        .try_lock()
        .expect("lock must be free after both threads finish");
    assert_eq!(
        guard.count.load(Ordering::Relaxed),
        2,
        "mutual_exclusion_count violated: lost update"
    );
    println!("RACEGRAPH_COMPLETED try_lock_mutex explored");
}

#[test]
fn try_lock_mutex() {
    #[cfg(feature = "rg-loom")]
    loom::model(run_model);
    #[cfg(not(feature = "rg-loom"))]
    run_model();
}
