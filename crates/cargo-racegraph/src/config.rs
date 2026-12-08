use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    #[serde(default)]
    pub targets: Vec<Target>,
    #[serde(default)]
    pub harnesses: Vec<Harness>,
    #[serde(default)]
    pub sites: Vec<SiteCfg>,
    #[serde(default)]
    pub benchmarks: Vec<BenchmarkCfg>,
    pub policy: Policy,
    pub search: SearchCfg,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub id: String,
    pub package: String,
    pub manifest: String,
    pub source_roots: Vec<String>,
    pub harnesses: Vec<String>,
    pub benchmarks: Vec<String>,
    pub variants: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Harness {
    pub id: String,
    pub kind: String,
    pub cargo_target: String,
    pub exact_test: String,
    pub features: Vec<String>,
    pub max_threads: u32,
    pub max_steps: u32,
    pub max_preemptions: u32,
    pub max_cases: u64,
    pub wall_timeout_s: u64,
    pub required_invariants: Vec<String>,
    /// Extra environment for the harness process (e.g. RUSTFLAGS=--cfg loom
    /// to run a crate's own loom test suite).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Terminal completion marker expected in harness output. Default:
    /// `RACEGRAPH_COMPLETED`. Existing test suites can use e.g.
    /// `test result: ok` (a pinned cargo-output parser, still not exit 0 alone).
    #[serde(default)]
    pub terminal_marker: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteCfg {
    pub id: String,
    pub kind: String,
    pub path: String,
    pub allowed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkCfg {
    pub id: String,
    pub cargo_target: String,
    pub profiles: Vec<String>,
    pub threads: Vec<u32>,
    pub warmup_s: u64,
    pub sample_s: u64,
    pub min_samples: u32,
    pub max_samples: u32,
    /// Operations per measured trial, passed to the bench binary.
    #[serde(default = "default_ops_per_trial")]
    pub ops_per_trial: u64,
}

fn default_ops_per_trial() -> u64 {
    20_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub mode: String,
    pub required_engines: Vec<String>,
    pub allow_unqualified_benchmarks: bool,
    pub min_effect_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchCfg {
    pub strategy: String,
    pub max_candidates: usize,
    pub beam_width: usize,
    pub seed: u64,
}

pub fn validate(cfg: &Config) -> Vec<String> {
    let mut errs = Vec::new();
    if cfg.schema_version != 1 {
        errs.push(format!(
            "schema_version must be 1, got {}",
            cfg.schema_version
        ));
    }
    if cfg.policy.mode != "preview" && cfg.policy.mode != "qualified" {
        errs.push(format!(
            "policy.mode must be preview|qualified, got {}",
            cfg.policy.mode
        ));
    }
    let mut ids = std::collections::HashSet::new();
    for t in &cfg.targets {
        if !ids.insert(t.id.clone()) {
            errs.push(format!("duplicate target id: {}", t.id));
        }
    }
    let mut hids = std::collections::HashSet::new();
    for h in &cfg.harnesses {
        if !hids.insert(h.id.clone()) {
            errs.push(format!("duplicate harness id: {}", h.id));
        }
    }
    let mut sids = std::collections::HashSet::new();
    for s in &cfg.sites {
        if !sids.insert(s.id.clone()) {
            errs.push(format!("duplicate site id: {}", s.id));
        }
    }
    errs
}

pub fn default_config() -> Config {
    Config {
        schema_version: 1,
        targets: vec![Target {
            id: "queue".into(),
            package: "queue-example".into(),
            manifest: "Cargo.toml".into(),
            source_roots: vec!["src".into()],
            harnesses: vec!["publish".into()],
            benchmarks: vec!["spsc-throughput".into()],
            variants: vec!["baseline".into()],
        }],
        harnesses: vec![Harness {
            id: "publish".into(),
            kind: "loom-test".into(),
            cargo_target: "queue-example".into(),
            exact_test: "publication".into(),
            features: vec!["rg-loom".into()],
            max_threads: 2,
            max_steps: 32,
            max_preemptions: 3,
            max_cases: 100000,
            wall_timeout_s: 60,
            required_invariants: vec!["published_value".into()],
            env: BTreeMap::new(),
            terminal_marker: None,
        }],
        sites: vec![
            SiteCfg {
                id: "publish.ready.store".into(),
                kind: "store-ordering".into(),
                path: "src/queue.rs".into(),
                allowed: vec!["SeqCst".into(), "Release".into(), "Relaxed".into()],
            },
            SiteCfg {
                id: "consume.ready.load".into(),
                kind: "load-ordering".into(),
                path: "src/queue.rs".into(),
                allowed: vec!["SeqCst".into(), "Acquire".into(), "Relaxed".into()],
            },
        ],
        benchmarks: vec![BenchmarkCfg {
            id: "spsc-throughput".into(),
            cargo_target: "rg_spsc_bench".into(),
            profiles: vec!["single-pair".into()],
            threads: vec![2],
            warmup_s: 2,
            sample_s: 1,
            min_samples: 15,
            max_samples: 40,
            ops_per_trial: 20_000,
        }],
        policy: Policy {
            mode: "preview".into(),
            required_engines: vec!["loom".into()],
            allow_unqualified_benchmarks: false,
            min_effect_pct: 3.0,
        },
        search: SearchCfg {
            strategy: "coordinate-beam".into(),
            max_candidates: 100,
            beam_width: 8,
            seed: 42,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_valid() {
        assert!(validate(&default_config()).is_empty());
    }
    #[test]
    fn unknown_keys_fail() {
        let s = "schema_version=1\nunknown=1\n";
        assert!(toml::from_str::<Config>(s).is_err());
    }
}
