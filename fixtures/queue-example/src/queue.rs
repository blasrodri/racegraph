//! Atomic message publication fixture (spec S11.1).
//!
//! `publish` stores the payload, then publishes readiness through an
//! explicitly named ordering site. `consume` observes readiness and must
//! then read the published value. The baseline uses SeqCst on both sites;
//! weaker orderings are candidates for the mutation search.
#[cfg(feature = "rg-loom")]
use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(not(feature = "rg-loom"))]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use racegraph_harness::rg_order;

pub const PUBLISHED_VALUE: usize = 42;

pub struct Publication {
    data: AtomicUsize,
    ready: AtomicBool,
}

impl Default for Publication {
    fn default() -> Self {
        Self::new()
    }
}

impl Publication {
    pub fn new() -> Self {
        Self {
            data: AtomicUsize::new(0),
            ready: AtomicBool::new(false),
        }
    }

    pub fn publish(&self) {
        self.data.store(PUBLISHED_VALUE, Ordering::Relaxed);
        self.ready
            .store(true, rg_order!("publish.ready.store", Ordering::SeqCst));
    }

    /// Returns the published payload if readiness was observed, else `None`.
    /// The `published_value` invariant requires `Some(PUBLISHED_VALUE)`.
    pub fn consume(&self) -> Option<usize> {
        if self
            .ready
            .load(rg_order!("consume.ready.load", Ordering::SeqCst))
        {
            Some(self.data.load(Ordering::Relaxed))
        } else {
            None
        }
    }
}
