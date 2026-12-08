//! Native benchmark protocol and statistics (spec S9).
//!
//! Model checking and benchmarking are separate builds/processes. The runner
//! interleaves randomized paired baseline/candidate trials, validates the
//! work checksum on every sample (failed work invalidates the measurement),
//! and aggregates trials (not individual ops) as the independent units.
//! Frontier selection never invents coordinates for rejected/unmeasured work
//! and recommends only a credible win above the effect threshold.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub ops: u64,
    pub elapsed_ns: u64,
    pub cpu_ns: Option<u64>,
    pub checksum: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkResult {
    pub candidate_id: String,
    pub workload: String,
    pub samples: Vec<Sample>,
    pub median_throughput: f64,
    pub ci_low: f64,
    pub ci_high: f64,
    pub hardware_fingerprint: String,
}

#[derive(Debug, Clone)]
pub struct BenchSpec {
    pub profile: String,
    pub trials: usize,
    pub ops_per_trial: u64,
    pub min_samples: usize,
    pub max_samples: usize,
    pub seed: u64,
}

#[derive(Debug, Clone)]
pub struct PairedResult {
    pub baseline: Vec<Sample>,
    pub candidate: Vec<Sample>,
    pub change_median: f64,
    pub change_ci_low: f64,
    pub change_ci_high: f64,
    pub hardware: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontierEntry {
    pub candidate_id: String,
    pub qualification: String,
    pub median_throughput: f64,
    pub ci_low: f64,
    pub ci_high: f64,
    pub eligible: bool,
    pub decision: String,
}

/// Median of a mutable slice via partial selection: O(n), no allocation.
/// Empty input yields 0.0 (callers that need to distinguish "no data" from
/// a measured zero must check emptiness themselves).
fn median_inplace(v: &mut [f64]) -> f64 {
    let n = v.len();
    if n == 0 {
        return 0.0;
    }
    let mid = n / 2;
    let hi = {
        let (_, hi, _) = v.select_nth_unstable_by(mid, |a, b| a.partial_cmp(b).unwrap());
        *hi
    };
    if n % 2 == 1 {
        hi
    } else {
        let lo = v[..mid].iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (lo + hi) / 2.0
    }
}

pub fn median(mut v: Vec<f64>) -> f64 {
    median_inplace(&mut v)
}

pub fn throughput(s: &Sample) -> f64 {
    if s.elapsed_ns == 0 {
        return 0.0;
    }
    s.ops as f64 / (s.elapsed_ns as f64 / 1e9)
}

/// Advance an LCG and return its *high* 32 bits. Low bits of this LCG are
/// degenerate (bit 0 alternates every step), so `state % n` and especially
/// `state % 2` must never be used as randomness.
fn lcg_next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state >> 32
}

/// Bootstrap CI for median (deterministic, fixed seed LCG, 10k resamples).
/// One reusable resample buffer + O(n) median selection per resample.
pub fn bootstrap_ci(values: &[f64], seed: u64) -> (f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0);
    }
    let mut state = seed.wrapping_add(1);
    let n = values.len();
    let mut meds = Vec::with_capacity(10_000);
    let mut buf = vec![0.0f64; n];
    for _ in 0..10_000 {
        for slot in buf.iter_mut() {
            *slot = values[(lcg_next(&mut state) % (n as u64)) as usize];
        }
        meds.push(median_inplace(&mut buf));
    }
    meds.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (meds[250], meds[9750])
}

pub fn paired_change(baseline: &[f64], candidate: &[f64]) -> f64 {
    let n = baseline.len().min(candidate.len());
    if n == 0 {
        return 0.0;
    }
    let mut d = Vec::new();
    for i in 0..n {
        if baseline[i] > 0.0 {
            d.push((candidate[i] - baseline[i]) / baseline[i]);
        }
    }
    median(d)
}

/// Hardware/environment identity for comparability (spec S9.3).
pub fn hardware_fingerprint() -> String {
    use racegraph_core::hash_str;
    hash_str(&format!(
        "{}-{}-{}",
        std::env::consts::ARCH,
        std::env::consts::OS,
        std::env::consts::FAMILY
    ))
}

/// Parse JSONL bench output, validating the work checksum on every sample.
/// A mismatched checksum invalidates the whole measurement.
pub fn parse_samples(jsonl: &str, expected_checksum: &str) -> Result<Vec<Sample>, String> {
    let mut out = Vec::new();
    for (i, line) in jsonl.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        let v: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("sample {}: {}", i, e))?;
        let s = Sample {
            ops: v["ops"].as_u64().unwrap_or(0),
            elapsed_ns: v["elapsed_ns"].as_u64().unwrap_or(0),
            cpu_ns: v["cpu_ns"].as_u64(),
            checksum: v["checksum"].as_str().unwrap_or("").to_string(),
        };
        if s.checksum != expected_checksum {
            return Err(format!(
                "sample {} checksum mismatch: got {} (failed work invalidates measurement)",
                i, s.checksum
            ));
        }
        if s.ops == 0 || s.elapsed_ns == 0 {
            return Err(format!("sample {}: zero ops/elapsed", i));
        }
        out.push(s);
    }
    Ok(out)
}

/// Run one bench binary invocation and parse its JSONL samples.
pub fn run_binary(
    bin: &Path,
    spec: &BenchSpec,
    expected_checksum: &str,
) -> Result<Vec<Sample>, String> {
    use std::io::Write;
    let mut child = std::process::Command::new(bin)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {}: {}", bin.display(), e))?;
    let mut stdin = child.stdin.take().ok_or("missing stdin")?;
    let input = format!(
        "profile={}\ntrials={}\nops={}\n",
        spec.profile, spec.trials, spec.ops_per_trial
    );
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "bench failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    parse_samples(&String::from_utf8_lossy(&out.stdout), expected_checksum)
}

/// Parse JSONL samples without a workload-specific expected checksum: all
/// samples must agree on one non-empty checksum (internal consistency).
/// Used by whole-crate analysis, where the workload's checksum formula is
/// the bench binary's own business; cross-binary comparisons still use
/// `parse_samples` with an explicit expectation.
pub fn parse_samples_consistent(jsonl: &str) -> Result<Vec<Sample>, String> {
    let mut out = Vec::new();
    let mut checksum: Option<String> = None;
    for (i, line) in jsonl.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        let v: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("sample {}: {}", i, e))?;
        let s = Sample {
            ops: v["ops"].as_u64().unwrap_or(0),
            elapsed_ns: v["elapsed_ns"].as_u64().unwrap_or(0),
            cpu_ns: v["cpu_ns"].as_u64(),
            checksum: v["checksum"].as_str().unwrap_or("").to_string(),
        };
        if s.checksum.is_empty() || s.ops == 0 || s.elapsed_ns == 0 {
            return Err(format!("sample {}: missing checksum or zero work", i));
        }
        match &checksum {
            None => checksum = Some(s.checksum.clone()),
            Some(c) if *c != s.checksum => {
                return Err(format!(
                    "sample {} checksum changed mid-run: {} -> {}",
                    i, c, s.checksum
                ));
            }
            _ => {}
        }
        out.push(s);
    }
    if out.is_empty() {
        return Err("no samples".to_string());
    }
    Ok(out)
}

/// Run one bench binary and parse samples with `parse_samples_consistent`.
pub fn run_binary_consistent(bin: &Path, spec: &BenchSpec) -> Result<Vec<Sample>, String> {
    use std::io::Write;
    let mut child = std::process::Command::new(bin)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {}: {}", bin.display(), e))?;
    let mut stdin = child.stdin.take().ok_or("missing stdin")?;
    let input = format!(
        "profile={}\ntrials={}\nops={}\n",
        spec.profile, spec.trials, spec.ops_per_trial
    );
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "bench failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    parse_samples_consistent(&String::from_utf8_lossy(&out.stdout))
}

/// Median throughput (ops/sec) of parsed samples.
pub fn median_throughput_of(samples: &[Sample]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    median(samples.iter().map(throughput).collect())
}

/// Interleaved paired trials: alternate baseline/candidate per trial with a
/// seeded shuffle order to reduce drift. Enforces min/max sample bounds.
pub fn run_paired(
    baseline_bin: &Path,
    candidate_bin: &Path,
    spec: &BenchSpec,
    expected_checksum: &str,
) -> Result<PairedResult, String> {
    let cap = spec.max_samples.min(spec.trials);
    let mut state = spec.seed.wrapping_add(7);
    let mut order = vec![0u8; cap]; // 0 = baseline first, 1 = candidate first
    for o in order.iter_mut() {
        // High bit: the LCG low bit strictly alternates, which would make
        // the "randomised" order a predictable ABAB pattern.
        *o = (lcg_next(&mut state) % 2) as u8;
    }
    let mut baseline = Vec::new();
    let mut candidate = Vec::new();
    for first in &order[..cap.min(order.len())] {
        let trial_spec = BenchSpec {
            profile: spec.profile.clone(),
            trials: 1,
            ops_per_trial: spec.ops_per_trial,
            ..spec.clone()
        };
        let (b, c) = if *first == 0 {
            (
                run_binary(baseline_bin, &trial_spec, expected_checksum)?,
                run_binary(candidate_bin, &trial_spec, expected_checksum)?,
            )
        } else {
            let c = run_binary(candidate_bin, &trial_spec, expected_checksum)?;
            let b = run_binary(baseline_bin, &trial_spec, expected_checksum)?;
            (b, c)
        };
        baseline.extend(b);
        candidate.extend(c);
    }
    if baseline.len() < spec.min_samples || candidate.len() < spec.min_samples {
        return Err(format!(
            "insufficient samples: baseline={} candidate={} min={}",
            baseline.len(),
            candidate.len(),
            spec.min_samples
        ));
    }
    let b_tp: Vec<f64> = baseline.iter().map(throughput).collect();
    let c_tp: Vec<f64> = candidate.iter().map(throughput).collect();
    let change = paired_change(&b_tp, &c_tp);
    // CI on the per-trial relative changes (bootstrap over paired deltas).
    let n = b_tp.len().min(c_tp.len());
    let deltas: Vec<f64> = (0..n)
        .filter(|&i| b_tp[i] > 0.0)
        .map(|i| (c_tp[i] - b_tp[i]) / b_tp[i])
        .collect();
    let (ci_low, ci_high) = bootstrap_ci(&deltas, spec.seed);
    Ok(PairedResult {
        baseline,
        candidate,
        change_median: change,
        change_ci_low: ci_low,
        change_ci_high: ci_high,
        hardware: hardware_fingerprint(),
    })
}

/// Frontier selection: eligible entries only (rejected/inconclusive/unmeasured
/// excluded, no invented coordinates). Recommends the fastest entry whose
/// credible (CI lower bound) improvement clears the effect threshold;
/// otherwise "retain-baseline" (spec S8.4/S9.4).
pub fn select_frontier(entries: &[FrontierEntry], min_effect_pct: f64) -> String {
    let threshold = min_effect_pct / 100.0;
    let mut best: Option<&FrontierEntry> = None;
    for e in entries {
        if !e.eligible || e.qualification == "Rejected" || e.qualification == "Inconclusive" {
            continue;
        }
        // e.ci_low/ci_high encode relative change bounds vs baseline.
        if e.ci_low > threshold {
            match best {
                Some(b) if b.median_throughput >= e.median_throughput => {}
                _ => best = Some(e),
            }
        }
    }
    match best {
        Some(e) => format!("recommend:{}", e.candidate_id),
        None => "retain-baseline".to_string(),
    }
}

/// Build frontier entries from a paired result + qualification.
pub fn frontier_entries(results: &[(String, String, PairedResult)]) -> Vec<FrontierEntry> {
    results
        .iter()
        .map(|(id, qualification, r)| {
            let c_tp: Vec<f64> = r.candidate.iter().map(throughput).collect();
            let med = if c_tp.is_empty() { 0.0 } else { median(c_tp) };
            let eligible = qualification != "Rejected" && qualification != "Inconclusive";
            FrontierEntry {
                candidate_id: id.clone(),
                qualification: qualification.clone(),
                median_throughput: med,
                ci_low: r.change_ci_low,
                ci_high: r.change_ci_high,
                eligible,
                decision: if eligible {
                    "measured".into()
                } else {
                    "excluded (rejected/inconclusive)".into()
                },
            }
        })
        .collect()
}

/// Checksum emitted by the queue-example `rg_spsc_bench` for a profile.
/// The binary accumulates every consumed value (`42` per successful op),
/// so the expected sum is `42 * ops + sum(profile bytes)`: unlike a bare
/// final-value check, any lost/duplicated/stale consume changes it.
pub fn fixture_checksum(profile: &str, ops_per_trial: u64) -> String {
    let h: u64 = profile.bytes().fold(0u64, |a, b| a.wrapping_add(b as u64));
    format!("sum-{}", 42u64.wrapping_mul(ops_per_trial).wrapping_add(h))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixture_checksum_matches_binary_protocol() {
        // queue-example bin: sum-(42*ops + sum of profile bytes)
        assert_eq!(
            fixture_checksum("single-pair", 20_000),
            format!(
                "sum-{}",
                42 * 20_000 + "single-pair".bytes().map(|b| b as u64).sum::<u64>()
            )
        );
        // Different amounts of work must not share a checksum.
        assert_ne!(
            fixture_checksum("single-pair", 1),
            fixture_checksum("single-pair", 2)
        );
    }
    #[test]
    fn median_works() {
        assert_eq!(median(vec![1.0, 3.0, 2.0]), 2.0);
        assert_eq!(median(vec![4.0, 1.0, 3.0, 2.0]), 2.5);
        assert_eq!(median(vec![]), 0.0);
        assert_eq!(median(vec![7.0]), 7.0);
    }
    #[test]
    fn paired_change_never_panics_on_zero_baseline() {
        assert_eq!(paired_change(&[0.0], &[1.0]), 0.0);
        assert_eq!(paired_change(&[], &[]), 0.0);
    }
    #[test]
    fn ci_bounds_median() {
        let v = vec![
            10.0, 11.0, 10.5, 9.5, 10.2, 10.8, 10.1, 9.9, 10.4, 10.6, 10.3, 9.8, 11.1, 10.0, 10.7,
        ];
        let (lo, hi) = bootstrap_ci(&v, 42);
        assert!(lo <= median(v.clone()) && median(v) <= hi);
    }
    #[test]
    fn checksum_mismatch_invalidates() {
        let s = r#"{"ops":10,"elapsed_ns":100,"cpu_ns":null,"checksum":"sum-1"}"#;
        assert!(parse_samples(s, "sum-2").is_err());
        assert!(parse_samples(s, "sum-1").is_ok());
    }
    fn entry(id: &str, tp: f64, lo: f64, qual: &str) -> FrontierEntry {
        FrontierEntry {
            candidate_id: id.into(),
            qualification: qual.into(),
            median_throughput: tp,
            ci_low: lo,
            ci_high: lo + 0.1,
            eligible: qual != "Rejected",
            decision: "measured".into(),
        }
    }
    #[test]
    fn frontier_retains_baseline_on_noise() {
        let es = vec![entry("c-1", 100.0, 0.01, "ModelLimited")];
        assert_eq!(select_frontier(&es, 3.0), "retain-baseline");
    }
    #[test]
    fn frontier_recommends_credible_win() {
        let es = vec![
            entry("c-1", 100.0, 0.01, "ModelLimited"),
            entry("c-2", 120.0, 0.08, "ModelLimited"),
        ];
        assert_eq!(select_frontier(&es, 3.0), "recommend:c-2");
    }
    #[test]
    fn consistent_samples_require_one_checksum() {
        let ok = "{\"ops\":10,\"elapsed_ns\":100,\"checksum\":\"sum-1\"}\n{\"ops\":10,\"elapsed_ns\":110,\"checksum\":\"sum-1\"}";
        let s = parse_samples_consistent(ok).unwrap();
        assert_eq!(s.len(), 2);
        assert!(median_throughput_of(&s) > 0.0);
        let bad = "{\"ops\":10,\"elapsed_ns\":100,\"checksum\":\"sum-1\"}\n{\"ops\":10,\"elapsed_ns\":100,\"checksum\":\"sum-2\"}";
        assert!(parse_samples_consistent(bad).is_err());
        assert!(parse_samples_consistent("no json here").is_err());
    }
    #[test]
    fn frontier_excludes_rejected() {
        let es = vec![entry("c-1", 999.0, 0.9, "Rejected")];
        assert_eq!(select_frontier(&es, 3.0), "retain-baseline");
    }
}
