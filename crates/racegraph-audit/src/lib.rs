//! Audit mode (spec v0.2 §5.5): mutation-observation classification and
//! aggregate detection-rate reporting.
//!
//! `_outcome distinguishes *what the audit run did* from what the
//! underlying check concluded. [`MutationObservation`] records one
//! mutation/test pair; [`classify`] maps a mutation [`CheckResult`]
//! (against its baseline) to a [`MutationOutcome`]; [`Audit::from_observations`]
//! aggregates observations into an [`Audit`] with a conditional detection
//! rate (`detected / (detected + survived)`).
//!
//! Every outcome is counted; [`Audit::exclusions`] records which mutations
//! were kept out of the rate denominator and why. No mutation is silently
//! dropped and no rate is ever computed over a denominator that hides an
//! unreached, invalid or infra-errored run.

use racegraph_core::{CheckResult, Obligation, Outcome};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Audit outcome of one observed mutation/test pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationOutcome {
    /// Mutation exposed a counterexample (check failed on the mutant).
    Detected,
    /// Mutation survived a completed check (no counterexample seen).
    Survived,
    /// The harness/test never exercised the mutated code (e.g. filtered out).
    Unreached,
    /// The check ran but could not decide (irrelevant, inconclusive evidence).
    Inconclusive,
    /// The engine cannot handle this mutation/surface at all.
    Unsupported,
    /// The mutant did not build / failed the compile gate, so no check ran.
    Invalid,
    /// Infrastructure failure (timeout, crash, runner error) — not evidence
    /// about the mutation.
    InfraError,
}

impl MutationOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            MutationOutcome::Detected => "detected",
            MutationOutcome::Survived => "survived",
            MutationOutcome::Unreached => "unreached",
            MutationOutcome::Inconclusive => "inconclusive",
            MutationOutcome::Unsupported => "unsupported",
            MutationOutcome::Invalid => "invalid",
            MutationOutcome::InfraError => "infra_error",
        }
    }

    /// All outcomes in stable order (used for a dense outcome matrix).
    pub const ALL: [MutationOutcome; 7] = [
        MutationOutcome::Detected,
        MutationOutcome::Survived,
        MutationOutcome::Unreached,
        MutationOutcome::Inconclusive,
        MutationOutcome::Unsupported,
        MutationOutcome::Invalid,
        MutationOutcome::InfraError,
    ];
}

/// One observed mutation/test pair in an audit run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutationObservation {
    /// Stable id of the mutation (e.g. the candidate id it produced).
    pub mutation_id: String,
    /// Id of the baseline the mutant was compared against.
    pub baseline_id: String,
    /// Engine that produced the underlying check result.
    pub engine: String,
    /// Harness id the check ran under.
    pub harness: String,
    /// Exact test selector executed for this observation.
    pub test: String,
    /// Classified audit outcome for this observation.
    pub outcome: MutationOutcome,
    /// Whether the mutated code was actually exercised by the run.
    /// `true` only for the outcomes that required real execution
    /// (`detected`, `survived`); every other outcome reports `false`.
    pub reached: bool,
}

/// Optional extra signals that distinguish the `Outcome::Error` family.
/// `classify` already covers the outcomes derivable from a bare
/// [`CheckResult`]; callers that know *why* the run ended (filtered test
/// list, build output, runner crash) should pass these so the result is
/// precise rather than heuristic.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClassifySignals {
    /// The mutant failed to compile (syntax/compile gate).
    pub build_failed: bool,
    /// The harness/engine crashed (panic in runner, OOM, non-zero exit
    /// without evidence) rather than failing an invariant.
    pub harness_crashed: bool,
    /// The test binary reported zero tests (filtered selection).
    pub filtered: bool,
    /// Independent evidence that mutated code was exercised.
    pub reached: Option<bool>,
}

/// Classify one mutation [`CheckResult`] against its baseline.
///
/// Mapping (spec §5.5):
/// * `Counterexample` → [`MutationOutcome::Detected`]
/// * `Completed` → [`MutationOutcome::Survived`], provided the baseline
///   completed as well; if the baseline itself was rejected
///   (counterexample), a mutant "completion" is not evidence of survival
///   and the pair is [`MutationOutcome::Inconclusive`]
/// * `Error` with no exercised obligation (filtered / `not-exercised`)
///   → [`MutationOutcome::Unreached`]; other `Error` → `Inconclusive`
/// * `Unsupported` → [`MutationOutcome::Unsupported`]
/// * `Cancelled` (timeout/interrupt) → [`MutationOutcome::InfraError`]
/// * `Exhausted` → [`MutationOutcome::Inconclusive`]
///
/// `Invalid` (build failure) and `InfraError` (crash) are not distinct
/// values of the core [`Outcome`] enum, so bare `classify` cannot derive
/// them; use [`classify_with_signals`] when the caller knows the run
/// failed to build or crashed. Otherwise both collapse to the honest
/// `Error` mapping above.
pub fn classify(check: &CheckResult, baseline: &CheckResult) -> MutationOutcome {
    classify_with_signals(check, baseline, &ClassifySignals::default()).0
}

/// Same as [`classify`] but honours [`ClassifySignals`] and also returns
/// the derived `reached` flag (see [`MutationObservation::reached`]).
pub fn classify_with_signals(
    check: &CheckResult,
    baseline: &CheckResult,
    signals: &ClassifySignals,
) -> (MutationOutcome, bool) {
    // Build failure and infrastructure crash outrank result classification:
    // they mean no valid check ran at all.
    if signals.build_failed {
        return (MutationOutcome::Invalid, false);
    }
    if signals.harness_crashed {
        return (MutationOutcome::InfraError, false);
    }

    match check.outcome {
        Outcome::Counterexample => (MutationOutcome::Detected, true),
        Outcome::Completed => {
            // A mutant that "survived" is only meaningful if the baseline
            // itself completed. If the baseline was rejected, completion
            // of the mutant says nothing about detection.
            if baseline.outcome == Outcome::Completed {
                (MutationOutcome::Survived, true)
            } else {
                (MutationOutcome::Inconclusive, false)
            }
        }
        Outcome::Unsupported => (MutationOutcome::Unsupported, false),
        Outcome::Cancelled => (MutationOutcome::InfraError, false),
        Outcome::Exhausted => (MutationOutcome::Inconclusive, false),
        Outcome::Error => {
            let filtered = signals.filtered
                || check
                    .obligations
                    .iter()
                    .any(|o| o.status == "not-exercised")
                || marker_is_filtered(check);
            if signals.reached == Some(true) && !filtered {
                return (MutationOutcome::Inconclusive, false);
            }
            if filtered || signals.reached == Some(false) {
                (MutationOutcome::Unreached, false)
            } else {
                // reached == None and no filtered evidence: the check
                // errored without exercising the mutant, but we cannot
                // tell a filter from a generic runner error.
                (MutationOutcome::Inconclusive, false)
            }
        }
    }
}

/// Whether the check's coverage bounds record a filtered run. Engine
/// adapters record this in `coverage.bounds["marker"]` / `["filtered"]`
/// so audit classification does not have to guess from prose output.
fn marker_is_filtered(check: &CheckResult) -> bool {
    check
        .coverage
        .bounds
        .get("marker")
        .is_some_and(|v| v == "missing" || v == "filtered")
        || check
            .coverage
            .bounds
            .get("filtered")
            .is_some_and(|v| v == "true")
}

/// Build a [`MutationObservation`] from a mutation check result.
pub fn observe(
    mutation_id: &str,
    baseline: &CheckResult,
    check: &CheckResult,
    engine: &str,
    harness: &str,
    test: &str,
) -> MutationObservation {
    let (outcome, reached) = classify_with_signals(check, baseline, &ClassifySignals::default());
    MutationObservation {
        mutation_id: mutation_id.to_string(),
        baseline_id: baseline.candidate_id.clone(),
        engine: engine.to_string(),
        harness: harness.to_string(),
        test: test.to_string(),
        outcome,
        reached,
    }
}

/// Reduced fraction `numer / denom` (never negated, always normalized;
/// positive denominators only). A detection rate is exposed as a
/// [`Fraction`] — never as a bare float — so an empty audit can never
/// render as `0.0` masquerading as a measured zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fraction {
    pub numer: u64,
    pub denom: u64,
}

impl Fraction {
    /// Floating-point value of the fraction.
    pub fn value(self) -> f64 {
        self.numer as f64 / self.denom as f64
    }

    pub fn checked(numer: u64, denom: u64) -> Option<Fraction> {
        if denom == 0 {
            return None;
        }
        let g = gcd(numer, denom);
        Some(Fraction {
            numer: numer / g,
            denom: denom / g,
        })
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}

/// One mutation excluded from the conditional detection rate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Exclusion {
    pub mutation_id: String,
    pub outcome: MutationOutcome,
    pub reason: String,
}

/// Aggregate of one audit run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Audit {
    /// Mutations generated for this audit (including untested ones).
    pub generated: u64,
    /// Mutations actually tested (i.e. with an observation).
    pub tested: u64,
    /// Count of observations per outcome, all 7 outcomes present.
    pub outcome_matrix: BTreeMap<String, u64>,
    /// Conditional detection rate `detected / (detected + survived)`.
    /// `None` when the denominator is zero — never a fake `0.0`.
    pub detection_rate: Option<Fraction>,
    /// Observations excluded from the rate denominator, with reasons.
    pub exclusions: Vec<Exclusion>,
    /// Content fingerprints pinning the audit inputs (source tree, patch,
    /// harness, toolchain, ...). Keys are caller-chosen labels.
    pub source_fingerprints: BTreeMap<String, String>,
}

/// Where `generation` was unavailable (fewer observations than mutants),
/// use [`Audit::from_observations`]; otherwise [`Audit::from_observations_with_generated`].
impl Audit {
    pub fn from_observations_with_generated(
        observations: &[MutationObservation],
        generated: u64,
        source_fingerprints: BTreeMap<String, String>,
    ) -> Audit {
        let mut matrix: BTreeMap<String, u64> = BTreeMap::new();
        for o in MutationOutcome::ALL {
            matrix.insert(o.as_str().to_string(), 0);
        }
        let mut detected: u64 = 0;
        let mut survived: u64 = 0;
        let mut exclusions: Vec<Exclusion> = Vec::new();

        for obs in observations {
            *matrix.get_mut(obs.outcome.as_str()).expect("dense matrix") += 1;
            match obs.outcome {
                MutationOutcome::Detected => detected += 1,
                MutationOutcome::Survived => survived += 1,
                other => exclusions.push(Exclusion {
                    mutation_id: obs.mutation_id.clone(),
                    outcome: other,
                    reason: match other {
                        MutationOutcome::Unreached => {
                            "mutated code never exercised; cannot detect or survive".into()
                        }
                        MutationOutcome::Inconclusive => {
                            "check inconclusive; not evidence either way".into()
                        }
                        MutationOutcome::Unsupported => "engine cannot handle this mutation".into(),
                        MutationOutcome::Invalid => "mutant failed to build; no check ran".into(),
                        MutationOutcome::InfraError => {
                            "infrastructure failure; not evidence about the mutation".into()
                        }
                        MutationOutcome::Detected | MutationOutcome::Survived => unreachable!(),
                    },
                }),
            }
        }

        let tested = observations.len() as u64;
        let denom = detected.saturating_add(survived);
        let detection_rate = Fraction::checked(detected, denom);
        Audit {
            generated,
            tested,
            outcome_matrix: matrix,
            detection_rate,
            exclusions,
            source_fingerprints,
        }
    }

    /// Assume every generated mutation was tested (`generated == tested`).
    pub fn from_observations(
        observations: &[MutationObservation],
        source_fingerprints: BTreeMap<String, String>,
    ) -> Audit {
        Self::from_observations_with_generated(
            observations,
            observations.len() as u64,
            source_fingerprints,
        )
    }
}

/// A check result with an arbitrary outcome (test helper; also documents
/// that `Outcome` is the only input `classify` needs besides baseline).
pub fn check_with(outcome: Outcome) -> CheckResult {
    CheckResult {
        candidate_id: "c-mutant".into(),
        harness_id: "publish".into(),
        outcome,
        method: racegraph_core::Method::SystematicModel,
        coverage: racegraph_core::Coverage {
            engine: "loom".into(),
            engine_version: "0.7".into(),
            model_id: "loom-seqcons".into(),
            qualified: false,
            known_gaps: vec![],
            explored_cases: 1,
            bounds: BTreeMap::new(),
            limit_hit: false,
            complete: false,
        },
        obligations: vec![Obligation {
            invariant: "published_value".into(),
            status: "unknown".into(),
        }],
        assumptions: vec![],
        qualification: racegraph_core::Qualification::Inconclusive,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline_completed() -> CheckResult {
        let mut c = check_with(Outcome::Completed);
        c.candidate_id = "c-base".into();
        c
    }

    #[test]
    fn counterexample_is_detected() {
        let (o, reached) = classify_with_signals(
            &check_with(Outcome::Counterexample),
            &baseline_completed(),
            &ClassifySignals::default(),
        );
        assert_eq!(o, MutationOutcome::Detected);
        assert!(reached);
    }

    #[test]
    fn completed_vs_completed_baseline_is_survived() {
        assert_eq!(
            classify(&check_with(Outcome::Completed), &baseline_completed()),
            MutationOutcome::Survived
        );
    }

    #[test]
    fn mutant_completed_against_rejected_baseline_is_inconclusive() {
        let base = check_with(Outcome::Counterexample);
        assert_eq!(
            classify(&check_with(Outcome::Completed), &base),
            MutationOutcome::Inconclusive
        );
    }

    #[test]
    fn error_without_exercised_obligations_is_unreached() {
        let mut c = check_with(Outcome::Error);
        c.obligations = vec![Obligation {
            invariant: "published_value".into(),
            status: "not-exercised".into(),
        }];
        assert_eq!(
            classify(&c, &baseline_completed()),
            MutationOutcome::Unreached
        );
    }

    #[test]
    fn filtered_signal_maps_error_to_unreached() {
        let (o, reached) = classify_with_signals(
            &check_with(Outcome::Error),
            &baseline_completed(),
            &ClassifySignals {
                filtered: true,
                ..Default::default()
            },
        );
        assert_eq!(o, MutationOutcome::Unreached);
        assert!(!reached);
    }

    #[test]
    fn unsupported_outcome() {
        assert_eq!(
            classify(&check_with(Outcome::Unsupported), &baseline_completed()),
            MutationOutcome::Unsupported
        );
    }

    #[test]
    fn build_failure_signal_is_invalid() {
        let (o, _) = classify_with_signals(
            &check_with(Outcome::Error),
            &baseline_completed(),
            &ClassifySignals {
                build_failed: true,
                ..Default::default()
            },
        );
        assert_eq!(o, MutationOutcome::Invalid);
    }

    #[test]
    fn crash_signal_is_infra_error() {
        let (o, reached) = classify_with_signals(
            &check_with(Outcome::Cancelled),
            &baseline_completed(),
            &ClassifySignals {
                harness_crashed: true,
                ..Default::default()
            },
        );
        assert_eq!(o, MutationOutcome::InfraError);
        assert!(!reached);
    }

    #[test]
    fn cancelled_and_exhausted_are_not_survived() {
        assert_eq!(
            classify(&check_with(Outcome::Cancelled), &baseline_completed()),
            MutationOutcome::InfraError
        );
        assert_eq!(
            classify(&check_with(Outcome::Exhausted), &baseline_completed()),
            MutationOutcome::Inconclusive
        );
    }

    #[test]
    fn fraction_reduces_and_rejects_zero_denominator() {
        assert_eq!(
            Fraction::checked(2, 4),
            Some(Fraction { numer: 1, denom: 2 })
        );
        assert_eq!(Fraction::checked(0, 0), None);
        assert_eq!(Fraction::checked(3, 4).unwrap().value(), 0.75);
    }

    #[test]
    fn audit_aggregates_matrix_rate_and_exclusions() {
        let base = baseline_completed();
        let obs = vec![
            observe(
                "m1",
                &base,
                &check_with(Outcome::Counterexample),
                "loom",
                "h",
                "t1",
            ),
            observe(
                "m2",
                &base,
                &check_with(Outcome::Completed),
                "loom",
                "h",
                "t1",
            ),
            observe(
                "m3",
                &base,
                &check_with(Outcome::Completed),
                "loom",
                "h",
                "t1",
            ),
            observe(
                "m4",
                &base,
                &{
                    let mut c = check_with(Outcome::Error);
                    c.obligations = vec![Obligation {
                        invariant: "published_value".into(),
                        status: "not-exercised".into(),
                    }];
                    c
                },
                "loom",
                "h",
                "t1",
            ),
        ];
        let mut fps = BTreeMap::new();
        fps.insert("source_tree".into(), "deadbeef".into());
        let a = Audit::from_observations_with_generated(&obs, 5, fps);
        assert_eq!(a.generated, 5);
        assert_eq!(a.tested, 4);
        assert_eq!(a.outcome_matrix["detected"], 1);
        assert_eq!(a.outcome_matrix["survived"], 2);
        assert_eq!(a.outcome_matrix["unreached"], 1);
        assert_eq!(a.outcome_matrix["infra_error"], 0);
        // 1 / (1 + 2) — conditional, not 1/5 or 1/4.
        assert_eq!(a.detection_rate, Some(Fraction { numer: 1, denom: 3 }));
        assert_eq!(a.exclusions.len(), 1);
        assert_eq!(a.exclusions[0].mutation_id, "m4");
        assert_eq!(a.source_fingerprints["source_tree"], "deadbeef");
    }

    #[test]
    fn empty_audit_has_no_fake_zero_rate() {
        let a = Audit::from_observations(&[], BTreeMap::new());
        assert_eq!(a.detection_rate, None);
        assert_eq!(a.tested, 0);
        // Dense matrix: all 7 outcomes zero-counted.
        assert_eq!(a.outcome_matrix.len(), 7);
    }
}
