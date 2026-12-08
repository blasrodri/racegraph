//! Assembly diff and profiling support.
//!
//! Provides an [`AssemblyDiff`] record (candidate/baseline build
//! identities, function/symbol, target/features, raw evidence,
//! instruction-class metrics, and attribution limits), a [`Profile`]
//! record for cycles/instructions/cache metrics with explicit
//! availability, [`classify_assembly`] for identical-vs-changed
//! classification, and a `perf` probe stub that reports unavailable on
//! macOS (no `perf_event` counters there).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Candidate vs baseline assembly difference.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssemblyDiff {
    pub candidate_build_id: String,
    pub baseline_build_id: String,
    pub symbol: String,
    pub target: String,
    pub features: Vec<String>,
    pub raw_evidence: String,
    /// Counts per instruction class (e.g. `load`, `store`, `branch`,
    /// `fence`).
    pub instruction_class_metrics: BTreeMap<String, usize>,
    /// Limits on what the diff can be attributed to. Assembly
    /// identity alone does not prove a cost or correctness change.
    pub attribution_limits: Vec<String>,
}

/// Cache metrics with explicit availability.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheMetrics {
    pub hits: Option<u64>,
    pub misses: Option<u64>,
    pub available: bool,
}

/// Cycles/instructions/cache profile with explicit availability.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub cycles: Option<u64>,
    pub instructions: Option<u64>,
    pub cache: CacheMetrics,
    /// `false` when no trustworthy counters were collected (e.g.
    /// `perf` unavailable). `None` metrics then mean "not measured",
    /// never zero.
    pub available: bool,
    /// Why the profile is unavailable, when `available == false`.
    pub reason: Option<String>,
    pub platform: String,
}

impl Profile {
    /// An explicitly unavailable profile (never fabricated numbers).
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Profile {
            cycles: None,
            instructions: None,
            cache: CacheMetrics {
                hits: None,
                misses: None,
                available: false,
            },
            available: false,
            reason: Some(reason.into()),
            platform: platform_tag().to_string(),
        }
    }

    /// A measured profile.
    pub fn measured(cycles: u64, instructions: u64, hits: u64, misses: u64) -> Self {
        Profile {
            cycles: Some(cycles),
            instructions: Some(instructions),
            cache: CacheMetrics {
                hits: Some(hits),
                misses: Some(misses),
                available: true,
            },
            available: true,
            reason: None,
            platform: platform_tag().to_string(),
        }
    }
}

/// Classification of two assembly listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssemblyClass {
    Identical,
    Changed,
}

impl AssemblyClass {
    pub fn is_identical(&self) -> bool {
        matches!(self, AssemblyClass::Identical)
    }
}

impl std::fmt::Display for AssemblyClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AssemblyClass::Identical => write!(f, "identical"),
            AssemblyClass::Changed => write!(f, "changed"),
        }
    }
}

/// Normalize an assembly listing for comparison: trim each line,
/// collapse internal whitespace runs to one space, drop blank lines.
pub fn normalize_assembly(assembly: &str) -> Vec<String> {
    assembly
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect()
}

/// Classify a baseline vs candidate assembly listing.
pub fn classify_assembly(baseline: &str, candidate: &str) -> AssemblyClass {
    if normalize_assembly(baseline) == normalize_assembly(candidate) {
        AssemblyClass::Identical
    } else {
        AssemblyClass::Changed
    }
}

/// Count instructions per coarse class from raw assembly text.
///
/// Classes: `load`, `store`, `branch`, `fence`, `call`, `other`.
/// Matching is on the leading mnemonic (first token, before any
/// `.`/`@` suffix handling); this is a diff metric, not a full
/// decoder.
pub fn count_instruction_classes(assembly: &str) -> BTreeMap<String, usize> {
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    for line in assembly.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('.') || trimmed.ends_with(':') {
            continue;
        }
        let mnemonic = trimmed
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let class = instruction_class(&mnemonic);
        *out.entry(class.to_string()).or_insert(0) += 1;
    }
    out
}

fn instruction_class(mnemonic: &str) -> &'static str {
    let m = mnemonic;
    if m.starts_with("ld") || m.starts_with("ldr") || m.starts_with("mov.*[lr]") {
        "load"
    } else if m.starts_with("st") || m.starts_with("str") {
        "store"
    } else if m.starts_with("dmb")
        || m.starts_with("dsb")
        || m.starts_with("isb")
        || m.starts_with("fence")
        || m.starts_with("membar")
    {
        "fence"
    } else if m.starts_with("bl") || m.starts_with("call") {
        // `bl` is a call even though it shares the `b` prefix.
        "call"
    } else if m.starts_with("b") {
        "branch"
    } else {
        "other"
    }
}

/// Build an [`AssemblyDiff`] from baseline/candidate listings.
///
/// Instruction-class metrics are computed on the candidate; when the
/// class differs from the baseline the diff records that delta in
/// `attribution_limits`. Raw evidence is truncated to keep records
/// bounded but the byte count is always retained in the limits.
pub fn build_diff(
    candidate_build_id: &str,
    baseline_build_id: &str,
    symbol: &str,
    target: &str,
    features: &[String],
    baseline_asm: &str,
    candidate_asm: &str,
) -> AssemblyDiff {
    let raw_evidence = candidate_asm.chars().take(4096).collect::<String>();
    let candidate_metrics = count_instruction_classes(candidate_asm);
    let baseline_metrics = count_instruction_classes(baseline_asm);
    let mut attribution_limits = vec![
        "assembly identity indicates codegen change only; cost/correctness attribution requires measured profile".to_string(),
        "instruction-class counts are mnemonic-coarse, not a full decoder".to_string(),
    ];
    if candidate_metrics != baseline_metrics {
        attribution_limits
            .push("instruction-class metrics differ between baseline and candidate".to_string());
    }
    if raw_evidence.chars().count() < candidate_asm.chars().count() {
        attribution_limits.push(format!(
            "raw evidence truncated to 4096 chars (full length {})",
            candidate_asm.chars().count()
        ));
    }
    AssemblyDiff {
        candidate_build_id: candidate_build_id.to_string(),
        baseline_build_id: baseline_build_id.to_string(),
        symbol: symbol.to_string(),
        target: target.to_string(),
        features: features.to_vec(),
        raw_evidence,
        instruction_class_metrics: candidate_metrics,
        attribution_limits,
    }
}

/// Classify an [`AssemblyDiff`] by its build identities and metrics.
/// Identical build IDs with equal metrics classify as `Identical`;
/// any difference (build ID or instruction-class counts) is `Changed`.
pub fn classify_diff(diff: &AssemblyDiff) -> AssemblyClass {
    let same_build = diff.candidate_build_id == diff.baseline_build_id;
    let metrics_differ = diff
        .attribution_limits
        .iter()
        .any(|l| l.contains("instruction-class metrics differ"));
    if same_build && (!metrics_differ || diff.instruction_class_metrics.is_empty()) {
        AssemblyClass::Identical
    } else {
        AssemblyClass::Changed
    }
}

/// Platform tag used in [`Profile`] records.
pub fn platform_tag() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macos",
        os => os,
    }
}

/// Whether the `perf` counter probe is expected to work here.
///
/// Stub semantics: `perf`-based counter collection requires
/// `perf_event` support, which is unavailable on macOS. On macOS
/// this always returns `false`; elsewhere it reports whether a
/// `perf` binary is resolvable on `PATH`.
pub fn perf_available() -> bool {
    if cfg!(target_os = "macos") {
        return false;
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        if dir.join("perf").is_file() {
            return true;
        }
    }
    false
}

/// Probe for a cycles/instructions/cache profile.
///
/// Stub: on macOS (and whenever [`perf_available`] is `false`) this
/// returns an explicitly unavailable [`Profile`] instead of
/// fabricated numbers. Callers must check `.available` before using
/// any metric.
pub fn probe_perf() -> Profile {
    if cfg!(target_os = "macos") {
        Profile::unavailable(
            "perf probe unavailable on macOS: perf_event counters are not supported on this platform",
        )
    } else if !perf_available() {
        Profile::unavailable("perf probe unavailable: no `perf` binary on PATH")
    } else {
        // perf binary present but counter collection is not exercised
        // by this stub; report unavailable rather than inventing data.
        Profile::unavailable("perf probe stub: counter collection not exercised")
    }
}

/// Back-compat constructor name: `PerfProbe::probe()`.
pub struct PerfProbe;

impl PerfProbe {
    pub fn probe() -> Profile {
        probe_perf()
    }
    pub fn available() -> bool {
        perf_available()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_assembly_classifies_identical() {
        let a = "ldr x0, [x1]\nstr x2, [x3]\nret\n";
        assert_eq!(classify_assembly(a, a), AssemblyClass::Identical);
    }

    #[test]
    fn changed_assembly_classifies_changed() {
        let base = "ldr x0, [x1]\nret\n";
        let cand = "ldr x0, [x1]\ndmb ish\nret\n";
        assert_eq!(classify_assembly(base, cand), AssemblyClass::Changed);
    }

    #[test]
    fn whitespace_only_difference_is_identical() {
        let base = "ldr   x0,   [x1, #8]\n\nret\n";
        let cand = "ldr x0, [x1, #8]\nret";
        assert_eq!(classify_assembly(base, cand), AssemblyClass::Identical);
    }

    #[test]
    fn instruction_classes_are_counted() {
        let asm = "ldr x0, [x1]\nstr x2, [x3]\nb done\ndmb ish\nbl foo\nadd x0, x0, #1\n";
        let m = count_instruction_classes(asm);
        assert_eq!(m.get("load"), Some(&1));
        assert_eq!(m.get("store"), Some(&1));
        assert_eq!(m.get("branch"), Some(&1));
        assert_eq!(m.get("fence"), Some(&1));
        assert_eq!(m.get("call"), Some(&1));
        assert_eq!(m.get("other"), Some(&1));
    }

    #[test]
    fn build_diff_carries_identity_and_limits() {
        let diff = build_diff(
            "cand-1",
            "base-1",
            "queue::push",
            "aarch64-apple-darwin",
            &["nightly".to_string()],
            "ret\n",
            "ldr x0, [x1]\nret\n",
        );
        assert_eq!(diff.candidate_build_id, "cand-1");
        assert_eq!(diff.baseline_build_id, "base-1");
        assert_eq!(diff.symbol, "queue::push");
        assert_eq!(diff.target, "aarch64-apple-darwin");
        assert_eq!(diff.features, vec!["nightly".to_string()]);
        assert!(diff.raw_evidence.contains("ldr"));
        assert!(!diff.instruction_class_metrics.is_empty());
        assert!(!diff.attribution_limits.is_empty());
        assert_eq!(classify_diff(&diff), AssemblyClass::Changed);
    }

    #[test]
    fn profile_unavailable_has_no_fabricated_metrics() {
        let p = Profile::unavailable("stub reason");
        assert!(!p.available);
        assert_eq!(p.cycles, None);
        assert_eq!(p.instructions, None);
        assert!(!p.cache.available);
        assert_eq!(p.reason.as_deref(), Some("stub reason"));
    }

    #[test]
    fn profile_measured_is_available() {
        let p = Profile::measured(100, 200, 30, 5);
        assert!(p.available);
        assert_eq!(p.cycles, Some(100));
        assert_eq!(p.instructions, Some(200));
        assert_eq!(p.cache.hits, Some(30));
        assert_eq!(p.cache.misses, Some(5));
    }

    #[test]
    fn perf_probe_stub_on_macos_is_unavailable() {
        // This crate is exercised on macOS (the development host) and
        // the probe must report unavailable rather than fabricated data.
        #[cfg(target_os = "macos")]
        {
            assert!(!perf_available());
            let p = probe_perf();
            assert!(!p.available);
            assert_eq!(p.cycles, None);
            let reason = p.reason.expect("macOS reason missing");
            assert!(reason.contains("macOS"), "reason: {reason}");
            let via_struct = PerfProbe::probe();
            assert!(!via_struct.available);
            assert!(!PerfProbe::available());
        }
        #[cfg(not(target_os = "macos"))]
        {
            // Off macOS the stub still never fabricates numbers.
            let p = probe_perf();
            assert!(!p.available);
            assert_eq!(p.cycles, None);
        }
    }
}
