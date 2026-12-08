//! RustMC adapter (experimental, never qualified).
//!
//! RustMC is reported as `experimental = true` and `qualified = false`.
//! An adapter exit code alone never establishes completion: a terminal
//! `RUSTMC_*` marker from the harness is required, otherwise the
//! normalized result is `Error`. Qualification is computed by the
//! central policy (`racegraph_core::evaluate_qualification`) with
//! `qualified_backend = false`, so a `Completed` run is at most
//! `ModelLimited` — never `QualifiedBounded`.

use racegraph_core::{
    evaluate_qualification, Candidate, CheckResult, Coverage, Method, Obligation, Outcome,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Identity and support declaration for the RustMC backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub engine: String,
    pub version: String,
    pub model_id: String,
    pub qualified: bool,
    pub experimental: bool,
    pub replay_supported: bool,
    pub known_gaps: Vec<String>,
    pub trace_support: String,
}

/// Experimental RustMC adapter. Exposes `capabilities`, `prepare`,
/// `run`, `normalize`, and `self_test`.
#[derive(Debug, Clone, Copy, Default)]
pub struct RustMcAdapter;

pub fn rustmc_capabilities() -> Capabilities {
    Capabilities {
        engine: "rustmc".into(),
        version: "0.1".into(),
        model_id: "rustmc-sequential".into(),
        qualified: false,
        experimental: true,
        replay_supported: false,
        known_gaps: vec![
            "experimental".into(),
            "no-weak-memory".into(),
            "memory-model-limits".into(),
        ],
        trace_support: "summary".into(),
    }
}

/// Bounds the adapter is allowed to enforce (backend-specific).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Limits {
    pub wall_timeout_s: u64,
    pub max_cases: u64,
    pub max_steps: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            wall_timeout_s: 300,
            max_cases: 10_000,
            max_steps: 100,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreparedRun {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub limits: Limits,
}

#[derive(Debug, Clone)]
pub struct RawRun {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
    pub timed_out: bool,
    pub elapsed_ms: u64,
    pub exit_code: Option<i32>,
}

/// Build the prepare struct for a RustMC harness run.
///
/// Invokes `cargo rustmc` with `--manifest-path`, `--features`, and
/// `--test <exact_test>` plus `-- --nocapture`. The program is always
/// `cargo`; the `rustmc` subcommand is part of `args`.
pub fn prepare_rustmc_run(
    cwd: PathBuf,
    manifest: &str,
    exact_test: &str,
    features: &[String],
    limits: Limits,
) -> PreparedRun {
    let feature_arg = if features.is_empty() {
        "rg-rustmc".to_string()
    } else {
        features.join(" ")
    };
    let args = vec![
        "rustmc".to_string(),
        "--manifest-path".to_string(),
        manifest.to_string(),
        "--features".to_string(),
        feature_arg,
        "--test".to_string(),
        exact_test.to_string(),
        "--".to_string(),
        "--nocapture".to_string(),
    ];
    let mut env = BTreeMap::new();
    // Inherit the caller's setting (the CLI --offline flag sets this):
    // forcing "false" here would silently re-enable network access.
    env.insert(
        "CARGO_NET_OFFLINE".to_string(),
        std::env::var("CARGO_NET_OFFLINE").unwrap_or_else(|_| "false".to_string()),
    );
    PreparedRun {
        program: "cargo".to_string(),
        args,
        env,
        cwd,
        limits,
    }
}

/// Execute a prepared run with bounded wall time. On timeout the child
/// is killed and `timed_out` is set; output is still captured.
pub fn run_prepared(prep: &PreparedRun) -> RawRun {
    let start = Instant::now();
    let timeout = Duration::from_secs(prep.limits.wall_timeout_s.max(1));
    let mut cmd = std::process::Command::new(&prep.program);
    cmd.args(&prep.args)
        .envs(&prep.env)
        .current_dir(&prep.cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return RawRun {
                stdout: String::new(),
                stderr: e.to_string(),
                success: false,
                timed_out: false,
                elapsed_ms: start.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
                exit_code: None,
            };
        }
    };
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_thr = std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        if let Some(mut p) = stdout_pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let err_thr = std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        if let Some(mut p) = stderr_pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed() > timeout {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break None,
        }
    };
    let stdout = out_thr.join().unwrap_or_default();
    let stderr = err_thr.join().unwrap_or_default();
    RawRun {
        stdout,
        stderr,
        success: status.map(|s| s.success()).unwrap_or(false),
        timed_out,
        elapsed_ms: start.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
        exit_code: status.and_then(|s| s.code()),
    }
}

fn completed_markers(raw: &str) -> usize {
    raw.matches("RUSTMC_COMPLETED").count()
}

#[allow(clippy::too_many_arguments)]
fn make_check(
    candidate: &Candidate,
    harness_id: &str,
    outcome: Outcome,
    obligations: Vec<Obligation>,
    explored_cases: u64,
    bounds: BTreeMap<String, String>,
    limit_hit: bool,
    complete: bool,
    has_unsupported: bool,
) -> CheckResult {
    let qualified_backend = false; // RustMC is experimental, never qualified.
    let required_invariants_ok = obligations
        .iter()
        .all(|o| o.status == "pass" || o.status == "fail");
    let qualification = evaluate_qualification(
        outcome,
        qualified_backend,
        required_invariants_ok && outcome == Outcome::Completed,
        limit_hit,
        has_unsupported,
    );
    CheckResult {
        candidate_id: candidate.id.clone(),
        harness_id: harness_id.into(),
        outcome,
        method: Method::SystematicModel,
        coverage: Coverage {
            engine: "rustmc".into(),
            engine_version: "0.1".into(),
            model_id: "rustmc-sequential".into(),
            qualified: qualified_backend,
            known_gaps: rustmc_capabilities().known_gaps,
            explored_cases,
            bounds,
            limit_hit,
            complete,
        },
        obligations,
        assumptions: vec!["rustmc-only; experimental, unqualified".into()],
        qualification,
    }
}

/// Normalize raw RustMC output into a [`CheckResult`].
///
/// Distinguishes: timeout -> `Cancelled`, filtered / missing terminal
/// marker -> `Error`, unsupported -> `Unsupported`, counterexample
/// signal -> `Counterexample`, verified marker -> `Completed`.
/// A `Completed` run is `ModelLimited` at most because
/// `qualified_backend` is forced to `false`.
pub fn normalize_run(
    candidate: &Candidate,
    harness_id: &str,
    required_invariants: &[String],
    raw: &RawRun,
) -> CheckResult {
    let combined = format!("{}\n{}", raw.stdout, raw.stderr);
    let invariants: Vec<String> = if required_invariants.is_empty() {
        vec!["published_value".to_string()]
    } else {
        required_invariants.to_vec()
    };
    let mut bounds: BTreeMap<String, String> = BTreeMap::new();
    bounds.insert("elapsed_ms".into(), raw.elapsed_ms.to_string());
    bounds.insert("success".into(), raw.success.to_string());

    if raw.timed_out {
        bounds.insert("timeout".into(), "true".into());
        let obligations = invariants
            .iter()
            .map(|i| Obligation {
                invariant: i.clone(),
                status: "unknown".into(),
            })
            .collect();
        return make_check(
            candidate,
            harness_id,
            Outcome::Cancelled,
            obligations,
            0,
            bounds,
            true,
            false,
            false,
        );
    }

    let is_filtered = combined.contains("0 tests run") || combined.contains("running 0 tests");
    let is_unsupported = combined.contains("RUSTMC_UNSUPPORTED");
    let is_counterexample = combined.contains("RUSTMC_COUNTEREXAMPLE")
        || combined.contains("test result: FAILED")
        || combined.contains("panicked at");
    let verified = combined.contains("RUSTMC_VERIFIED") || combined.contains("RUSTMC_COMPLETED");
    let permutations = completed_markers(&combined) as u64;
    let ran_harness = verified || permutations > 0;

    if is_unsupported {
        bounds.insert("marker".into(), "unsupported".into());
        let obligations = invariants
            .iter()
            .map(|i| Obligation {
                invariant: i.clone(),
                status: "unknown".into(),
            })
            .collect();
        return make_check(
            candidate,
            harness_id,
            Outcome::Unsupported,
            obligations,
            permutations,
            bounds,
            false,
            false,
            true,
        );
    }

    if is_filtered || (!ran_harness && !is_counterexample) {
        // Harness never executed or no terminal marker: never a pass. A
        // counterexample signal with no marker still counts as execution.
        bounds.insert("marker".into(), "missing".into());
        let obligations = invariants
            .iter()
            .map(|i| Obligation {
                invariant: i.clone(),
                status: "not-exercised".into(),
            })
            .collect();
        return make_check(
            candidate,
            harness_id,
            Outcome::Error,
            obligations,
            permutations,
            bounds,
            false,
            false,
            false,
        );
    }

    if is_counterexample {
        bounds.insert("marker".into(), "counterexample".into());
        let failed = invariants
            .first()
            .cloned()
            .unwrap_or("published_value".into());
        let obligations = invariants
            .iter()
            .map(|i| Obligation {
                invariant: i.clone(),
                status: if i == &failed {
                    "fail".into()
                } else {
                    "pass".into()
                },
            })
            .collect();
        return make_check(
            candidate,
            harness_id,
            Outcome::Counterexample,
            obligations,
            permutations,
            bounds,
            false,
            false,
            false,
        );
    }

    // Verified with terminal marker(s): experimental, unqualified.
    bounds.insert("marker".into(), "completed".into());
    let obligations = invariants
        .iter()
        .map(|i| Obligation {
            invariant: i.clone(),
            status: "pass".into(),
        })
        .collect();
    make_check(
        candidate,
        harness_id,
        Outcome::Completed,
        obligations,
        permutations,
        bounds,
        false,
        true,
        false,
    )
}

impl RustMcAdapter {
    pub fn new() -> Self {
        RustMcAdapter
    }

    pub fn capabilities(&self) -> Capabilities {
        rustmc_capabilities()
    }

    pub fn prepare(
        &self,
        cwd: PathBuf,
        manifest: &str,
        exact_test: &str,
        features: &[String],
        limits: Limits,
    ) -> PreparedRun {
        prepare_rustmc_run(cwd, manifest, exact_test, features, limits)
    }

    pub fn run(&self, prep: &PreparedRun) -> RawRun {
        run_prepared(prep)
    }

    pub fn normalize(
        &self,
        candidate: &Candidate,
        harness_id: &str,
        required_invariants: &[String],
        raw: &RawRun,
    ) -> CheckResult {
        normalize_run(candidate, harness_id, required_invariants, raw)
    }

    /// Adapter self-consistency check: returns `true` iff capabilities
    /// are experimental and unqualified as required for RustMC.
    /// Binary availability (`rustmc` on `PATH`) is reported separately
    /// by [`rustmc_available`] and does not affect this result, so the
    /// check is deterministic on any host.
    pub fn self_test(&self) -> bool {
        let c = self.capabilities();
        c.experimental && !c.qualified && c.engine == "rustmc"
    }
}

/// Whether the `rustmc` binary is resolvable on `PATH`. Informational
/// only; absence does not make [`RustMcAdapter::self_test`] fail.
pub fn rustmc_available() -> bool {
    // Check PATH without spawning a shell.
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("rustmc");
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            let exe = dir.join("rustmc.exe");
            if exe.is_file() {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use racegraph_core::{Candidate, Ordering, Qualification};
    use std::collections::BTreeMap;

    fn test_candidate() -> Candidate {
        let mut assignments = BTreeMap::new();
        assignments.insert("publish.ready.store".into(), Ordering::Release);
        assignments.insert("consume.ready.load".into(), Ordering::Acquire);
        Candidate {
            id: "cand-1".into(),
            parent: None,
            variant: "v1".into(),
            assignments,
            tree_hash: "tree-hash".into(),
        }
    }

    fn raw(stdout: &str, timed_out: bool) -> RawRun {
        RawRun {
            stdout: stdout.into(),
            stderr: String::new(),
            success: true,
            timed_out,
            elapsed_ms: 10,
            exit_code: Some(0),
        }
    }

    #[test]
    fn capabilities_are_experimental_and_unqualified() {
        let c = RustMcAdapter::new().capabilities();
        assert_eq!(c.engine, "rustmc");
        assert!(c.experimental);
        assert!(!c.qualified);
        assert!(!c.replay_supported);
    }

    #[test]
    fn self_test_passes() {
        assert!(RustMcAdapter::new().self_test());
    }

    #[test]
    fn prepare_builds_cargo_rustmc_invocation() {
        let prep = RustMcAdapter::new().prepare(
            PathBuf::from("/tmp"),
            "Cargo.toml",
            "my_harness",
            &[],
            Limits::default(),
        );
        assert_eq!(prep.program, "cargo");
        assert_eq!(prep.args[0], "rustmc");
        assert!(prep.args.iter().any(|a| a == "my_harness"));
    }

    #[test]
    fn normalize_verified_is_completed_but_model_limited() {
        let c = test_candidate();
        let out = raw("RUSTMC_VERIFIED\nRUSTMC_COMPLETED\n", false);
        let check = normalize_run(&c, "harness-1", &[], &out);
        assert_eq!(check.outcome, Outcome::Completed);
        assert_eq!(check.qualification, Qualification::ModelLimited);
        assert!(!check.coverage.qualified);
        assert!(check.coverage.complete);
        // Never QualifiedBounded for RustMC.
        assert_ne!(check.qualification, Qualification::QualifiedBounded);
    }

    #[test]
    fn normalize_missing_marker_is_error() {
        let c = test_candidate();
        let out = raw("some unrelated output\n", false);
        let check = normalize_run(&c, "harness-1", &[], &out);
        assert_eq!(check.outcome, Outcome::Error);
        assert!(check
            .obligations
            .iter()
            .all(|o| o.status == "not-exercised"));
    }

    #[test]
    fn normalize_counterexample_is_rejected() {
        let c = test_candidate();
        let out = raw("RUSTMC_COUNTEREXAMPLE\nRUSTMC_COMPLETED\n", false);
        let check = normalize_run(&c, "harness-1", &[], &out);
        assert_eq!(check.outcome, Outcome::Counterexample);
        assert_eq!(check.qualification, Qualification::Rejected);
    }

    #[test]
    fn normalize_timeout_is_cancelled() {
        let c = test_candidate();
        let out = raw("", true);
        let check = normalize_run(&c, "harness-1", &[], &out);
        assert_eq!(check.outcome, Outcome::Cancelled);
        assert!(check.coverage.limit_hit);
    }

    #[test]
    fn normalize_unsupported_is_inconclusive() {
        let c = test_candidate();
        let out = raw("RUSTMC_UNSUPPORTED: feature\n", false);
        let check = normalize_run(&c, "harness-1", &[], &out);
        assert_eq!(check.outcome, Outcome::Unsupported);
        assert_eq!(check.qualification, Qualification::Inconclusive);
    }
}
