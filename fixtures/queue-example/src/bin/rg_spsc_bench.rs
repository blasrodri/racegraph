//! Native SPSC throughput bench (separate build/process from model checking).
//!
//! Emits versioned JSONL samples (one per trial) so the bench runner can
//! aggregate statistics. Each trial does identical useful work across
//! candidates; the final checksum must match the expected value.

use queue_example::queue::Publication;
use std::hint::black_box;
use std::io::{BufRead, Write};
use std::time::Instant;

fn checksum(sum: u64) -> String {
    format!("sum-{sum}")
}

fn run_trial(ops: u64) -> (u64, u64) {
    // Producer/consumer ping-pong over the publication fixture.
    // NOTE: single-threaded — this measures uncontended ordering cost only;
    // it says nothing about behaviour under contention (see REVIEW.md).
    let pub_ = Publication::new();
    let mut sum: u64 = 0;
    let start = Instant::now();
    for _ in 0..ops {
        pub_.publish();
        // Accumulate every consumed value: a lost (None) or stale consume
        // changes the checksum, so failed work cannot validate.
        sum = sum.wrapping_add(pub_.consume().unwrap_or(0) as u64);
    }
    let elapsed = start.elapsed().as_nanos() as u64;
    black_box(sum);
    (elapsed, sum)
}

fn main() {
    // Read profile/trials from CLI-style k=v pairs on stdin (or defaults).
    let mut profile = "single-pair".to_string();
    let mut trials: u64 = 15;
    let mut ops: u64 = 20_000;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        if let Some(v) = line.strip_prefix("profile=") {
            profile = v.to_string();
        } else if let Some(v) = line.strip_prefix("trials=") {
            trials = v.parse().unwrap_or(15);
        } else if let Some(v) = line.strip_prefix("ops=") {
            ops = v.parse().unwrap_or(20_000);
        }
    }
    // Include the request in the checksum so mismatched workloads are caught.
    let profile_hash = profile
        .bytes()
        .fold(0u64, |acc, b| acc.wrapping_add(b as u64));
    for _ in 0..trials {
        let (elapsed_ns, final_value) = run_trial(ops);
        let sum = final_value.wrapping_add(profile_hash);
        let sample = serde_json::json!({
            "ops": ops,
            "elapsed_ns": elapsed_ns,
            "cpu_ns": null,
            "checksum": checksum(sum),
            "profile": profile,
        });
        println!("{sample}");
    }
    let _ = std::io::stdout().flush();
}
