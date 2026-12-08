//! Racegraph core domain types, canonical serialization, policy evaluation.
//! No process, filesystem, or UI dependencies.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Ordering {
    Relaxed,
    Acquire,
    Release,
    AcqRel,
    SeqCst,
}

impl Ordering {
    pub fn name(&self) -> &'static str {
        match self {
            Ordering::Relaxed => "Relaxed",
            Ordering::Acquire => "Acquire",
            Ordering::Release => "Release",
            Ordering::AcqRel => "AcqRel",
            Ordering::SeqCst => "SeqCst",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "Relaxed" => Some(Ordering::Relaxed),
            "Acquire" => Some(Ordering::Acquire),
            "Release" => Some(Ordering::Release),
            "AcqRel" => Some(Ordering::AcqRel),
            "SeqCst" => Some(Ordering::SeqCst),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpKind {
    Load,
    Store,
    Rmw,
    CasSuccess,
    CasFailure,
    Fence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Counterexample,
    Completed,
    Exhausted,
    Unsupported,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    NativeStress,
    RandomizedSchedule,
    SystematicModel,
    WeakMemoryModel,
    DynamicUb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Qualification {
    Rejected,
    Experimental,
    ModelLimited,
    QualifiedBounded,
    Inconclusive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSite {
    pub id: String,
    pub path: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub line: usize,
    pub column: usize,
    pub snippet_hash: String,
    pub kind: OpKind,
    pub default_order: Ordering,
    pub allowed: Vec<Ordering>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub parent: Option<String>,
    pub variant: String,
    pub assignments: BTreeMap<String, Ordering>,
    pub tree_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Coverage {
    pub engine: String,
    pub engine_version: String,
    pub model_id: String,
    pub qualified: bool,
    pub known_gaps: Vec<String>,
    pub explored_cases: u64,
    pub bounds: BTreeMap<String, String>,
    pub limit_hit: bool,
    pub complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Obligation {
    pub invariant: String,
    pub status: String, // pass | fail | not-exercised | unknown
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub candidate_id: String,
    pub harness_id: String,
    pub outcome: Outcome,
    pub method: Method,
    pub coverage: Coverage,
    pub obligations: Vec<Obligation>,
    pub assumptions: Vec<String>,
    pub qualification: Qualification,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Witness {
    pub witness_id: String,
    pub candidate_id: String,
    pub harness_id: String,
    pub failed_invariant: String,
    pub failure_fingerprint: String,
    pub replay_token: Option<String>,
    pub graph_id: String,
}

fn hash_field(h: &mut blake3::Hasher, f: &[u8]) {
    h.update(&(f.len() as u64).to_le_bytes());
    h.update(f);
}

pub fn witness_fingerprint(
    candidate: &Candidate,
    harness_id: &str,
    invariant: &str,
    raw: &str,
) -> String {
    // Streamed, length-prefixed: no JSON value, no cloned maps, and the raw
    // excerpt is truncated by *bytes* (hash input needs no char boundary,
    // so non-ASCII engine output can never panic this).
    let mut h = blake3::Hasher::new();
    hash_field(&mut h, harness_id.as_bytes());
    hash_field(&mut h, invariant.as_bytes());
    hash_field(&mut h, candidate.tree_hash.as_bytes());
    for (k, v) in &candidate.assignments {
        hash_field(&mut h, k.as_bytes());
        hash_field(&mut h, v.name().as_bytes());
    }
    let raw_b = raw.as_bytes();
    hash_field(&mut h, &raw_b[..raw_b.len().min(4096)]);
    h.finalize().to_hex().to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub schema_version: u32,
    pub cli_version: String,
    pub repository_fingerprint: String,
    pub policy_mode: String,
    pub status: String,
    pub candidate_ids: Vec<String>,
}

pub fn canonical_json<T: Serialize>(v: &T) -> String {
    serde_json::to_string_pretty(v).expect("serializable")
}

pub fn hash_bytes(b: &[u8]) -> String {
    blake3::hash(b).to_hex().to_string()
}

pub fn hash_str(s: &str) -> String {
    hash_bytes(s.as_bytes())
}

pub fn candidate_fingerprint(candidate: &Candidate, tree_hash: &str, toolchain: &str) -> String {
    let mut h = blake3::Hasher::new();
    hash_field(&mut h, tree_hash.as_bytes());
    hash_field(&mut h, toolchain.as_bytes());
    hash_field(&mut h, candidate.variant.as_bytes());
    for (k, v) in &candidate.assignments {
        hash_field(&mut h, k.as_bytes());
        hash_field(&mut h, v.name().as_bytes());
    }
    h.finalize().to_hex().to_string()
}

/// Legal ordering domains for each operation kind, as a static
/// (allocation-free) slice.
pub const fn legal_domain_slice(kind: OpKind) -> &'static [Ordering] {
    use Ordering::*;
    match kind {
        OpKind::Load => &[Relaxed, Acquire, SeqCst],
        OpKind::Store => &[Relaxed, Release, SeqCst],
        OpKind::Rmw => &[Relaxed, Acquire, Release, AcqRel, SeqCst],
        OpKind::CasSuccess => &[Relaxed, Acquire, Release, AcqRel, SeqCst],
        OpKind::CasFailure => &[Relaxed, Acquire, SeqCst],
        OpKind::Fence => &[Acquire, Release, AcqRel, SeqCst],
    }
}

/// Legal ordering domains for each operation kind.
pub fn legal_domain(kind: OpKind) -> Vec<Ordering> {
    legal_domain_slice(kind).to_vec()
}

/// Central policy evaluation: qualification is computed here, never declared by backend.
pub fn evaluate_qualification(
    outcome: Outcome,
    qualified_backend: bool,
    required_invariants_ok: bool,
    limit_hit: bool,
    has_unsupported: bool,
) -> Qualification {
    match outcome {
        Outcome::Counterexample => Qualification::Rejected,
        Outcome::Cancelled | Outcome::Error => Qualification::Inconclusive,
        Outcome::Unsupported => Qualification::Inconclusive,
        Outcome::Exhausted => Qualification::Inconclusive,
        Outcome::Completed => {
            if !required_invariants_ok || limit_hit || has_unsupported {
                Qualification::Inconclusive
            } else if qualified_backend {
                Qualification::QualifiedBounded
            } else {
                Qualification::ModelLimited
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn domains_are_legal() {
        assert_eq!(legal_domain(OpKind::Load).len(), 3);
        assert_eq!(legal_domain(OpKind::Fence).len(), 4);
        assert!(!legal_domain(OpKind::Load).contains(&Ordering::Release));
    }
    #[test]
    fn policy_truth_table() {
        assert_eq!(
            evaluate_qualification(Outcome::Counterexample, true, true, false, false),
            Qualification::Rejected
        );
        assert_eq!(
            evaluate_qualification(Outcome::Completed, true, true, false, false),
            Qualification::QualifiedBounded
        );
        assert_eq!(
            evaluate_qualification(Outcome::Completed, false, true, false, false),
            Qualification::ModelLimited
        );
        assert_eq!(
            evaluate_qualification(Outcome::Completed, true, false, false, false),
            Qualification::Inconclusive
        );
        assert_eq!(
            evaluate_qualification(Outcome::Cancelled, true, true, false, false),
            Qualification::Inconclusive
        );
    }
    #[test]
    fn witness_fingerprint_utf8_at_truncation_boundary() {
        let c = Candidate {
            id: "c".into(),
            parent: None,
            variant: "v".into(),
            assignments: BTreeMap::new(),
            tree_hash: "t".into(),
        };
        let mut raw = "x".repeat(4095);
        raw.push('\u{1f600}');
        raw.push_str(&"y".repeat(100));
        let fp = witness_fingerprint(&c, "h", "i", &raw);
        assert_eq!(fp.len(), 64);
        // Distinct assignments must give distinct fingerprints.
        let mut a = BTreeMap::new();
        a.insert("s".into(), Ordering::Relaxed);
        let c2 = Candidate {
            assignments: a,
            ..c.clone()
        };
        assert_ne!(witness_fingerprint(&c2, "h", "i", &raw), fp);
        // Length-prefixing: ("ab","c") must not collide with ("a","bc").
        assert_ne!(
            witness_fingerprint(&c, "ab", "c", ""),
            witness_fingerprint(&c, "a", "bc", "")
        );
    }
    #[test]
    fn canonical_hash_is_deterministic() {
        let mut a = BTreeMap::new();
        a.insert("x".into(), Ordering::Release);
        let c = Candidate {
            id: "c".into(),
            parent: None,
            variant: "v".into(),
            assignments: a,
            tree_hash: "t".into(),
        };
        assert_eq!(
            candidate_fingerprint(&c, "t", "rustc"),
            candidate_fingerprint(&c, "t", "rustc")
        );
    }
}
