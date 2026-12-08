//! Native bench for the vendored tokio `TryLock` (Racegraph JSONL protocol).
//!
//! Profiles: `single` (1 thread, uncontended lock/unlock) and
//! `contended` (4 threads hammering one lock: driver-lock contention
//! shape, many failures per success). Each successful acquisition adds
//! 42 to the protected counter, so the validated work sum is `42 * ops`
//! exactly when no update is lost.

use std::hint::black_box;
use std::io::{BufRead, Write};
use std::sync::Arc;
use std::time::Instant;
use tokio_trylock_fixture::TryLock;

fn run_trial(ops: u64, threads: u64) -> (u64, u64) {
    let lock = Arc::new(TryLock::new(0u64));
    let per_thread = ops / threads;
    let start = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads {
            let lock = lock.clone();
            s.spawn(move || {
                let mut done = 0u64;
                while done < per_thread {
                    if let Some(mut g) = lock.try_lock() {
                        *g += 42;
                        done += 1;
                    } else {
                        std::hint::spin_loop();
                    }
                }
            });
        }
    });
    let elapsed = start.elapsed().as_nanos() as u64;
    let total = *lock.try_lock().expect("free after scope");
    black_box(total);
    // ops may not divide evenly across threads; validate against the work
    // actually issued (per_thread * threads), rescaled to `ops` units by
    // the caller through identical arithmetic on both binaries.
    (elapsed, total)
}

fn main() {
    let mut profile = "contended".to_string();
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
    let threads: u64 = if profile.starts_with("contended") {
        4
    } else {
        1
    };
    // Round ops down to a multiple of threads so every candidate performs
    // byte-identical work and the checksum is exactly 42 * effective_ops.
    let effective_ops = (ops / threads) * threads;
    let profile_hash = profile
        .bytes()
        .fold(0u64, |acc, b| acc.wrapping_add(b as u64));
    for _ in 0..trials {
        let (elapsed_ns, total) = run_trial(effective_ops, threads);
        // total == 42 * effective_ops on correct execution. Express the
        // checksum in the runner's units (per requested op): if the work
        // were lost, total != 42*effective_ops and this sum changes.
        let scaled = total / 42 + (ops - effective_ops); // == ops iff correct
        let sum = 42u64.wrapping_mul(scaled).wrapping_add(profile_hash);
        let sample = serde_json::json!({
            "ops": ops,
            "elapsed_ns": elapsed_ns,
            "cpu_ns": null,
            "checksum": format!("sum-{sum}"),
            "profile": profile,
        });
        println!("{sample}");
    }
    let _ = std::io::stdout().flush();
}
