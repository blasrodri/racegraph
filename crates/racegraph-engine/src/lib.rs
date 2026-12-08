//! Engine adapter traits + Loom adapter (spec S6.3).
//!
//! Contract: `capabilities()` declares identity/support, `prepare()` returns a
//! command/env/cwd, `run()` executes with timeout + captured output,
//! `normalize()` produces evidence (+ optional witness). A backend exit code
//! alone never establishes completion: a terminal `RACEGRAPH_*` marker from
//! the harness is required, otherwise the result is `Error`/`Inconclusive`.

use racegraph_core::{
    evaluate_qualification, hash_str, witness_fingerprint, Candidate, CheckResult, Coverage,
    Method, Obligation, Outcome, Witness,
};
use racegraph_graph::{Edge, Event, Graph, Provenance, Relation};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub engine: String,
    pub version: String,
    pub model_id: String,
    pub qualified: bool,
    pub replay_supported: bool,
    pub known_gaps: Vec<String>,
    /// Structured trace support for witness graphs.
    pub trace_support: String,
}

pub trait EngineAdapter {
    fn capabilities(&self) -> Capabilities;
    fn self_test(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoomAdapter;

impl EngineAdapter for LoomAdapter {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            engine: "loom".into(),
            version: "0.7".into(),
            model_id: "loom-seqcons".into(),
            qualified: false,
            replay_supported: false,
            known_gaps: vec!["load-buffering".into(), "weak-memory".into()],
            trace_support: "summary".into(),
        }
    }
}

/// Bounds the adapter is allowed to enforce (backend-specific; never translated
/// into an unrelated setting, spec S3.3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Limits {
    pub wall_timeout_s: u64,
    pub max_cases: u64,
    pub max_steps: u32,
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

pub struct NormalizedRun {
    pub check: CheckResult,
    pub witness: Option<Witness>,
    pub graph: Option<Graph>,
}

pub struct ReplayVerdict {
    pub matched: bool,
    pub note: String,
    pub check: CheckResult,
}

/// Build the prepare struct for a Loom harness run.
pub fn prepare_loom_run(
    cwd: PathBuf,
    manifest: &str,
    exact_test: &str,
    features: &[String],
    limits: Limits,
    extra_env: &BTreeMap<String, String>,
) -> PreparedRun {
    let mut args = vec![
        "test".to_string(),
        "--manifest-path".to_string(),
        manifest.to_string(),
        "--features".to_string(),
        if features.is_empty() {
            "rg-loom".to_string()
        } else {
            features.join(" ")
        },
        "--test".to_string(),
        exact_test.to_string(),
    ];
    args.push("--".to_string());
    args.push("--nocapture".to_string());
    let mut env = BTreeMap::new();
    // Inherit the caller's setting (the CLI --offline flag sets this):
    // forcing "false" here would silently re-enable network access.
    env.insert(
        "CARGO_NET_OFFLINE".to_string(),
        std::env::var("CARGO_NET_OFFLINE").unwrap_or_else(|_| "false".to_string()),
    );
    env.extend(extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    PreparedRun {
        program: "cargo".to_string(),
        args,
        env,
        cwd,
        limits,
    }
}

/// Prepare a run of a crate's *own* library tests (filter substring),
/// for harnesses that already live inside the crate (e.g. tokio's
/// `--cfg loom` suites). Same marker discipline as integration harnesses.
pub fn prepare_lib_test_run(
    cwd: PathBuf,
    manifest: &str,
    test_filter: &str,
    features: &[String],
    limits: Limits,
    extra_env: &BTreeMap<String, String>,
) -> PreparedRun {
    let mut args = vec![
        "test".to_string(),
        "--lib".to_string(),
        "--manifest-path".to_string(),
        manifest.to_string(),
    ];
    if !features.is_empty() {
        args.push("--features".to_string());
        args.push(features.join(" "));
    }
    args.push("--".to_string());
    args.push(test_filter.to_string());
    args.push("--nocapture".to_string());
    let mut env = BTreeMap::new();
    env.insert(
        "CARGO_NET_OFFLINE".to_string(),
        std::env::var("CARGO_NET_OFFLINE").unwrap_or_else(|_| "false".to_string()),
    );
    env.extend(extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    PreparedRun {
        program: "cargo".to_string(),
        args,
        env,
        cwd,
        limits,
    }
}

/// Execute a prepared run with bounded wall time; kills the process group
/// equivalent (child + awaits) on timeout and returns timed_out.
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

/// Count terminal markers (loom harnesses print one per permutation).
fn completed_markers(raw: &str, marker: &str) -> usize {
    if marker.is_empty() {
        return 0;
    }
    raw.matches(marker).count()
}

/// The default harness terminal marker.
pub const DEFAULT_TERMINAL_MARKER: &str = "RACEGRAPH_COMPLETED";

/// Normalize raw output into evidence. Distinguishes: timeout -> Cancelled,
/// filtered (0 tests) -> Error, unsupported op -> Unsupported, harness panic
/// -> Counterexample, missing marker -> Error. Qualified only via central
/// policy; loom is never qualified (spec S4.3/S4.5).
pub fn normalize_run(
    candidate: &Candidate,
    harness_id: &str,
    required_invariants: &[String],
    raw: &RawRun,
    qualified_backend: bool,
) -> NormalizedRun {
    normalize_run_with_marker(
        candidate,
        harness_id,
        required_invariants,
        raw,
        qualified_backend,
        DEFAULT_TERMINAL_MARKER,
    )
}

/// Like `normalize_run`, with a caller-pinned terminal marker for
/// pre-existing test suites (still never the exit code alone).
pub fn normalize_run_with_marker(
    candidate: &Candidate,
    harness_id: &str,
    required_invariants: &[String],
    raw: &RawRun,
    qualified_backend: bool,
    terminal_marker: &str,
) -> NormalizedRun {
    let has = |needle: &str| raw.stdout.contains(needle) || raw.stderr.contains(needle);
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
        let mut c = CheckResult {
            candidate_id: candidate.id.clone(),
            harness_id: harness_id.into(),
            outcome: Outcome::Cancelled,
            method: Method::SystematicModel,
            coverage: Coverage {
                engine: "loom".into(),
                engine_version: "0.7".into(),
                model_id: "loom-seqcons".into(),
                qualified: false,
                known_gaps: vec!["load-buffering".into(), "weak-memory".into()],
                explored_cases: 0,
                bounds,
                limit_hit: true,
                complete: false,
            },
            obligations: invariants
                .iter()
                .map(|i| Obligation {
                    invariant: i.clone(),
                    status: "unknown".into(),
                })
                .collect(),
            assumptions: vec!["loom-only".into()],
            qualification: evaluate_qualification(Outcome::Cancelled, false, false, true, false),
        };
        let _ = &mut c;
        return NormalizedRun {
            check: c,
            witness: None,
            graph: None,
        };
    }

    let is_filtered = has("0 tests run") || has("running 0 tests");
    let is_unsupported = has("RACEGRAPH_UNSUPPORTED");
    let is_panic =
        has("test result: FAILED") || has("panicked at") || has("RACEGRAPH_COUNTEREXAMPLE");
    let permutations = (completed_markers(&raw.stdout, terminal_marker)
        + completed_markers(&raw.stderr, terminal_marker)) as u64;
    let ran_harness = permutations > 0;

    if is_unsupported {
        bounds.insert("marker".into(), "unsupported".into());
        let check = CheckResult {
            candidate_id: candidate.id.clone(),
            harness_id: harness_id.into(),
            outcome: Outcome::Unsupported,
            method: Method::SystematicModel,
            coverage: Coverage {
                engine: "loom".into(),
                engine_version: "0.7".into(),
                model_id: "loom-seqcons".into(),
                qualified: false,
                known_gaps: vec!["load-buffering".into(), "weak-memory".into()],
                explored_cases: permutations,
                bounds,
                limit_hit: false,
                complete: false,
            },
            obligations: invariants
                .iter()
                .map(|i| Obligation {
                    invariant: i.clone(),
                    status: "unknown".into(),
                })
                .collect(),
            assumptions: vec!["loom-only".into()],
            qualification: evaluate_qualification(Outcome::Unsupported, false, false, false, true),
        };
        return NormalizedRun {
            check,
            witness: None,
            graph: None,
        };
    }

    if is_filtered || (!ran_harness && !is_panic) {
        // Harness never executed (filtered) or no terminal marker: never a pass.
        // A panic with no marker still counts as execution: Loom may fail
        // on its very first permutation, before any completed-marker
        // prints (observed on the tokio TryLock harness).
        bounds.insert("marker".into(), "missing".into());
        let check = CheckResult {
            candidate_id: candidate.id.clone(),
            harness_id: harness_id.into(),
            outcome: Outcome::Error,
            method: Method::SystematicModel,
            coverage: Coverage {
                engine: "loom".into(),
                engine_version: "0.7".into(),
                model_id: "loom-seqcons".into(),
                qualified: false,
                known_gaps: vec!["load-buffering".into(), "weak-memory".into()],
                explored_cases: permutations,
                bounds,
                limit_hit: false,
                complete: false,
            },
            obligations: invariants
                .iter()
                .map(|i| Obligation {
                    invariant: i.clone(),
                    status: "not-exercised".into(),
                })
                .collect(),
            assumptions: vec!["loom-only".into()],
            qualification: evaluate_qualification(Outcome::Error, false, false, false, false),
        };
        return NormalizedRun {
            check,
            witness: None,
            graph: None,
        };
    }

    if is_panic {
        bounds.insert("marker".into(), "counterexample".into());
        let inv = invariants
            .first()
            .cloned()
            .unwrap_or("published_value".into());
        let combined = format!("{}\n{}", raw.stdout, raw.stderr);
        let fp = witness_fingerprint(candidate, harness_id, &inv, &combined);
        let graph = build_summary_graph(candidate, &inv);
        let witness = Witness {
            witness_id: format!("w-{}", &fp[..12]),
            candidate_id: candidate.id.clone(),
            harness_id: harness_id.into(),
            failed_invariant: inv.clone(),
            failure_fingerprint: fp.clone(),
            replay_token: None,
            graph_id: format!("g-{}", &fp[..12]),
        };
        let check = CheckResult {
            candidate_id: candidate.id.clone(),
            harness_id: harness_id.into(),
            outcome: Outcome::Counterexample,
            method: Method::SystematicModel,
            coverage: Coverage {
                engine: "loom".into(),
                engine_version: "0.7".into(),
                model_id: "loom-seqcons".into(),
                qualified: false,
                known_gaps: vec!["load-buffering".into(), "weak-memory".into()],
                explored_cases: permutations,
                bounds,
                limit_hit: false,
                complete: false,
            },
            obligations: invariants
                .iter()
                .map(|i| Obligation {
                    invariant: i.clone(),
                    status: if i == &inv {
                        "fail".into()
                    } else {
                        "pass".into()
                    },
                })
                .collect(),
            assumptions: vec!["loom-only; summary graph (no full trace)".into()],
            qualification: evaluate_qualification(
                Outcome::Counterexample,
                false,
                false,
                false,
                false,
            ),
        };
        return NormalizedRun {
            check,
            witness: Some(witness),
            graph: Some(graph),
        };
    }

    // Completed with terminal marker(s): model-limited (loom never qualified).
    bounds.insert("marker".into(), "completed".into());
    let check = CheckResult {
        candidate_id: candidate.id.clone(),
        harness_id: harness_id.into(),
        outcome: Outcome::Completed,
        method: Method::SystematicModel,
        coverage: Coverage {
            engine: "loom".into(),
            engine_version: "0.7".into(),
            model_id: "loom-seqcons".into(),
            qualified: qualified_backend,
            known_gaps: vec!["load-buffering".into(), "weak-memory".into()],
            explored_cases: permutations,
            bounds: bounds.clone(),
            limit_hit: false,
            complete: true,
        },
        obligations: invariants
            .iter()
            .map(|i| Obligation {
                invariant: i.clone(),
                status: "pass".into(),
            })
            .collect(),
        assumptions: vec!["loom-only".into()],
        qualification: evaluate_qualification(
            Outcome::Completed,
            qualified_backend,
            true,
            false,
            false,
        ),
    };
    NormalizedRun {
        check,
        witness: None,
        graph: None,
    }
}

/// Summary witness graph for a publication counterexample. Loom does not emit
/// structured reads-from events, so this graph is explicitly marked as a
/// derived summary, not full trace evidence (spec S6.4).
pub fn build_summary_graph(candidate: &Candidate, failed_invariant: &str) -> Graph {
    let mut events: Vec<Event> = candidate
        .assignments
        .iter()
        .enumerate()
        .map(|(i, (site, order))| Event {
            id: format!("e{}", i + 1),
            thread: "unknown".into(),
            site: Some(site.clone()),
            order: order.name().into(),
            value: None,
        })
        .collect();
    let failed_id = format!("e{}", events.len() + 1);
    let edges: Vec<Edge> = events
        .iter()
        .map(|e| Edge {
            from: e.id.clone(),
            to: failed_id.clone(),
            relation: Relation::ProgramOrder,
            provenance: Provenance::Derived,
        })
        .collect();
    events.push(Event {
        id: failed_id.clone(),
        thread: "unknown".into(),
        site: None,
        order: "n/a".into(),
        value: Some(format!("invariant violated: {failed_invariant}")),
    });
    Graph {
        events,
        edges,
        failed_invariant: Some(failed_invariant.to_string()),
        failed_event: Some(failed_id),
    }
}

/// Replay: re-run the harness and match the witness fingerprint. Never
/// fabricates deterministic replay (loom is not replayable); returns the
/// recheck verdict + fingerprint match.
pub fn replay_run(
    candidate: &Candidate,
    harness_id: &str,
    required_invariants: &[String],
    prep: &PreparedRun,
    expected_fingerprint: &str,
) -> ReplayVerdict {
    let raw = run_prepared(prep);
    let n = normalize_run(candidate, harness_id, required_invariants, &raw, false);
    let observed = n
        .witness
        .as_ref()
        .map(|w| w.failure_fingerprint.clone())
        .unwrap_or_else(|| hash_str(&format!("{}{}", raw.stdout, raw.stderr)));
    let matched = observed == expected_fingerprint;
    ReplayVerdict {
        matched,
        note: "loom replay unsupported (no replay token); recheck + fingerprint match only"
            .to_string(),
        check: n.check,
    }
}

/// Normalize raw harness output into a CheckResult. A backend exit code alone is
/// never treated as completion: the terminal marker is required.
pub fn normalize_raw(
    candidate_id: &str,
    harness_id: &str,
    raw: &str,
    engine: &str,
    qualified_backend: bool,
) -> CheckResult {
    let mut status = "unknown";
    if raw.contains("RACEGRAPH_COMPLETED") {
        status = "completed";
    } else if raw.contains("RACEGRAPH_COUNTEREXAMPLE") {
        status = "counterexample";
    } else if raw.contains("RACEGRAPH_UNSUPPORTED") {
        status = "unsupported";
    }
    let mut bounds = BTreeMap::new();
    bounds.insert("marker".into(), status.into());
    let outcome = match status {
        "completed" => Outcome::Completed,
        "counterexample" => Outcome::Counterexample,
        "unsupported" => Outcome::Unsupported,
        _ => Outcome::Error,
    };
    let q = evaluate_qualification(outcome, qualified_backend, true, false, false);
    CheckResult {
        candidate_id: candidate_id.into(),
        harness_id: harness_id.into(),
        outcome,
        method: Method::SystematicModel,
        coverage: Coverage {
            engine: engine.into(),
            engine_version: "0.7".into(),
            model_id: "loom-seqcons".into(),
            qualified: qualified_backend,
            known_gaps: vec!["load-buffering".into()],
            explored_cases: 0,
            bounds,
            limit_hit: false,
            complete: matches!(outcome, Outcome::Completed),
        },
        obligations: vec![Obligation {
            invariant: "published_value".into(),
            status: if outcome == Outcome::Completed {
                "pass".into()
            } else if outcome == Outcome::Counterexample {
                "fail".into()
            } else {
                "unknown".into()
            },
        }],
        assumptions: vec!["loom-only".into()],
        qualification: q,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use racegraph_core::{Ordering, Qualification};

    fn candidate() -> Candidate {
        let mut a = BTreeMap::new();
        a.insert("publish.ready.store".into(), Ordering::Relaxed);
        a.insert("consume.ready.load".into(), Ordering::Relaxed);
        Candidate {
            id: "c-0".into(),
            parent: None,
            variant: "baseline".into(),
            assignments: a,
            tree_hash: "tree".into(),
        }
    }

    fn raw(out: &str, timed_out: bool) -> RawRun {
        RawRun {
            stdout: out.into(),
            stderr: String::new(),
            success: !timed_out,
            timed_out,
            elapsed_ms: 10,
            exit_code: Some(0),
        }
    }

    #[test]
    fn requires_marker() {
        let r = normalize_raw("c", "h", "cargo test ok", "loom", false);
        assert_eq!(r.outcome, Outcome::Error);
        let r = normalize_raw("c", "h", "RACEGRAPH_COMPLETED", "loom", false);
        assert_eq!(r.qualification, Qualification::ModelLimited);
    }

    #[test]
    fn timeout_is_cancelled_and_inconclusive() {
        let n = normalize_run(&candidate(), "publish", &[], &raw("hung", true), false);
        assert_eq!(n.check.outcome, Outcome::Cancelled);
        assert_eq!(n.check.qualification, Qualification::Inconclusive);
        assert!(n.check.coverage.limit_hit);
        assert!(n.witness.is_none());
    }

    #[test]
    fn filtered_is_error_not_pass() {
        let n = normalize_run(
            &candidate(),
            "publish",
            &[],
            &raw("test result: ok. 0 tests run", false),
            false,
        );
        assert_eq!(n.check.outcome, Outcome::Error);
        assert_eq!(n.check.obligations[0].status, "not-exercised");
    }

    #[test]
    fn panic_without_marker_is_counterexample_not_error() {
        // Loom failing on permutation #1 prints no RACEGRAPH_COMPLETED yet.
        let n = normalize_run(
            &candidate(),
            "mutex",
            &[],
            &raw(
                "thread 'main' panicked at 'lost update', src/lib.rs:10\ntest result: FAILED",
                false,
            ),
            false,
        );
        assert_eq!(n.check.outcome, Outcome::Counterexample);
        assert!(n.witness.is_some());
    }

    #[test]
    fn missing_marker_is_error() {
        let n = normalize_run(
            &candidate(),
            "publish",
            &[],
            &raw("cargo test ok", false),
            false,
        );
        assert_eq!(n.check.outcome, Outcome::Error);
    }

    #[test]
    fn counterexample_yields_witness_and_graph() {
        let n = normalize_run(
            &candidate(),
            "publish",
            &[],
            &raw(
                "RACEGRAPH_COMPLETED panicked at assertion published_value",
                false,
            ),
            false,
        );
        assert_eq!(n.check.outcome, Outcome::Counterexample);
        assert_eq!(n.check.qualification, Qualification::Rejected);
        let w = n.witness.expect("witness");
        assert_eq!(w.failed_invariant, "published_value");
        let g = n.graph.expect("graph");
        assert_eq!(g.events.len(), 3);
        // Reads-from must be derived, never engine-fabricated.
        assert!(g.edges.iter().all(|e| e.provenance == Provenance::Derived));
    }

    #[test]
    fn loom_completion_is_model_limited() {
        let n = normalize_run(
            &candidate(),
            "publish",
            &["published_value".into()],
            &raw("RACEGRAPH_COMPLETED\nRACEGRAPH_COMPLETED", false),
            false,
        );
        assert_eq!(n.check.outcome, Outcome::Completed);
        assert_eq!(n.check.qualification, Qualification::ModelLimited);
        assert_eq!(n.check.coverage.explored_cases, 2);
    }

    #[test]
    fn lib_test_prepare_and_custom_marker() {
        let mut env = BTreeMap::new();
        env.insert("RUSTFLAGS".to_string(), "--cfg loom".to_string());
        let prep = prepare_lib_test_run(
            PathBuf::from("."),
            "tokio/Cargo.toml",
            "loom_oneshot",
            &["full".to_string()],
            Limits {
                wall_timeout_s: 10,
                max_cases: 0,
                max_steps: 0,
            },
            &env,
        );
        assert!(prep.args.iter().any(|a| a == "--lib"));
        assert!(prep.args.iter().any(|a| a == "loom_oneshot"));
        assert_eq!(
            prep.env.get("RUSTFLAGS").map(|s| s.as_str()),
            Some("--cfg loom")
        );
        let n = normalize_run_with_marker(
            &candidate(),
            "h",
            &[],
            &raw("running 7 tests\ntest result: ok. 7 passed", false),
            false,
            "test result: ok",
        );
        assert_eq!(n.check.outcome, Outcome::Completed);
        // And without the marker the same output is not a pass.
        let n2 = normalize_run_with_marker(
            &candidate(),
            "h",
            &[],
            &raw("running 7 tests", false),
            false,
            "test result: ok",
        );
        assert_eq!(n2.check.outcome, Outcome::Error);
    }

    #[test]
    fn summary_graph_carries_candidate_orders() {
        let mut a = BTreeMap::new();
        a.insert("publish.ready.store".into(), Ordering::Relaxed);
        a.insert("consume.ready.load".into(), Ordering::Relaxed);
        let c = Candidate {
            id: "c-relaxed".into(),
            parent: None,
            variant: "x".into(),
            assignments: a,
            tree_hash: "t".into(),
        };
        let g = build_summary_graph(&c, "published_value");
        assert_eq!(g.events[0].order, "Relaxed");
    }
}
