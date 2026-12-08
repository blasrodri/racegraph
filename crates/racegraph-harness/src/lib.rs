//! Public facade/marker APIs. No model backend in default production build.
pub use racegraph_core::Ordering;
use serde::{Deserialize, Serialize};

#[macro_export]
macro_rules! rg_order {
    ($site:literal, $ordering:expr) => {
        $ordering
    };
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invariant {
    pub id: String,
}

#[derive(Default)]
pub struct Harness {
    pub exercised: std::collections::BTreeMap<String, bool>,
}

impl Harness {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn exercise(&mut self, id: &str) {
        self.exercised.insert(id.to_string(), true);
    }
    pub fn is_exercised(&self, id: &str) -> bool {
        self.exercised.get(id).copied().unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_expands_to_ordering() {
        let o = rg_order!("publish.ready.store", Ordering::Release);
        assert_eq!(o, Ordering::Release);
    }
    #[test]
    fn invariant_tracking() {
        let mut h = Harness::new();
        assert!(!h.is_exercised("published_value"));
        h.exercise("published_value");
        assert!(h.is_exercised("published_value"));
    }
}
