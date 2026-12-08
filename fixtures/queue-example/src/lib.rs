//! Original fixtures: atomic lost-update counter + message publication.
pub mod queue;

use racegraph_harness::rg_order;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Counter {
    count: AtomicUsize,
}

impl Default for Counter {
    fn default() -> Self {
        Self::new()
    }
}

impl Counter {
    pub fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
        }
    }
    pub fn inc(&self) {
        // Named ordering sites; the marker drives the actual fetch_add ordering.
        self.count
            .fetch_add(1, rg_order!("counter.count.store", Ordering::SeqCst));
    }
    pub fn get(&self) -> usize {
        self.count
            .load(rg_order!("counter.count.load", Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lost_update_baseline() {
        let c = Counter::new();
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    for _ in 0..1000 {
                        c.inc();
                    }
                });
            }
        });
        assert_eq!(c.get(), 2000);
    }
}
