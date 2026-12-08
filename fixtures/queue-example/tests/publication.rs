//! Loom harness: message publication invariant (`published_value`).
//!
//! Run under `--features rg-loom` for systematic exploration; the same file
//! is a native smoke test otherwise. Emits a racegraph terminal marker so
//! the engine adapter can distinguish real completion from a filtered run.

use queue_example::queue::{Publication, PUBLISHED_VALUE};

#[cfg(feature = "rg-loom")]
type Shared = loom::sync::Arc<Publication>;
#[cfg(not(feature = "rg-loom"))]
type Shared = std::sync::Arc<Publication>;

#[cfg(feature = "rg-loom")]
fn spawn<F: FnOnce() + Send + 'static>(f: F) -> loom::thread::JoinHandle<()> {
    loom::thread::spawn(f)
}
#[cfg(not(feature = "rg-loom"))]
#[allow(dead_code)]
fn spawn<F: FnOnce() + Send + 'static>(f: F) -> std::thread::JoinHandle<()> {
    std::thread::spawn(f)
}

#[test]
fn publication() {
    #[cfg(feature = "rg-loom")]
    loom::model(|| {
        let pub_ = Shared::new(Publication::new());
        let pub_consumer = pub_.clone();
        let producer = spawn(move || {
            pub_.publish();
        });
        // Consume: if ready was observed, data must already be visible.
        if let Some(value) = pub_consumer.consume() {
            assert_eq!(
                value, PUBLISHED_VALUE,
                "published_value violated: stale data observed"
            );
        }
        producer.join().unwrap();
        // After publish completes, the value must be published.
        assert_eq!(
            pub_consumer.consume(),
            Some(PUBLISHED_VALUE),
            "published_value violated after join"
        );
        println!("RACEGRAPH_COMPLETED publication explored");
    });

    #[cfg(not(feature = "rg-loom"))]
    {
        let pub_ = Shared::new(Publication::new());
        pub_.publish();
        assert_eq!(pub_.consume(), Some(PUBLISHED_VALUE));
        println!("RACEGRAPH_COMPLETED publication explored");
    }
}
