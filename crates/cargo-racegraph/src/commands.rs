use crate::config::{default_config, validate, Config};
use racegraph_core::{
    hash_str, Candidate, CheckResult, Outcome as CoreOutcome, Run, Witness, SCHEMA_VERSION,
};
use racegraph_engine::Limits;
use racegraph_engine::{
    normalize_run_with_marker, prepare_lib_test_run, prepare_loom_run, replay_run, run_prepared,
    EngineAdapter, LoomAdapter, DEFAULT_TERMINAL_MARKER,
};

fn prepare_for_harness(
    tree: std::path::PathBuf,
    manifest: &std::path::Path,
    harness: &crate::config::Harness,
    limits: Limits,
) -> racegraph_engine::PreparedRun {
    if harness.kind == "loom-lib-test" {
        prepare_lib_test_run(
            tree,
            &manifest.to_string_lossy(),
            &harness.exact_test,
            &harness.features,
            limits,
            &harness.env,
        )
    } else {
        prepare_loom_run(
            tree,
            &manifest.to_string_lossy(),
            &harness.exact_test,
            &harness.features,
            limits,
            &harness.env,
        )
    }
}

fn marker_of(harness: &crate::config::Harness) -> &str {
    harness
        .terminal_marker
        .as_deref()
        .unwrap_or(DEFAULT_TERMINAL_MARKER)
}
use racegraph_store::Store;
use serde_json::json;
use std::path::{Path, PathBuf};

pub fn run_id() -> String {
    format!(
        "run-{}",
        hash_str(&format!(
            "{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    )
}

pub fn doctor() -> serde_json::Value {
    let loom = LoomAdapter.capabilities();
    let rustc = std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let timer = {
        let t = std::time::Instant::now();
        let _ = t.elapsed();
        "monotonic+std::time::Instant".to_string()
    };
    json!({
        "engines": [{"engine": loom.engine, "version": loom.version,
                     "qualified": loom.qualified, "gaps": loom.known_gaps,
                     "trace_support": loom.trace_support, "replay_supported": loom.replay_supported}],
        "native_target": std::env::consts::ARCH,
        "os": std::env::consts::OS,
        "rustc": rustc,
        "timer": timer,
        "hardware_fingerprint": racegraph_bench::hardware_fingerprint(),
        "genmc": "unsupported"
    })
}

pub fn init(dir: &Path) -> Vec<String> {
    let cfg = default_config();
    let toml = toml::to_string(&cfg).unwrap();
    let p = dir.join(".racegraph").join("config.toml");
    let mut msgs = vec![];
    if !p.exists() {
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(&p, toml);
        msgs.push(format!("wrote {}", p.display()));
    } else {
        msgs.push("config exists, not overwritten".into());
    }
    msgs.push("integration: add rg_order! markers and harnesses".into());
    msgs
}

pub fn inspect(cfg: &Config, root: &Path) -> serde_json::Value {
    let mut sites = vec![];
    let mut errors = validate(cfg);
    for s in &cfg.sites {
        let f = resolve_site_file(root, cfg, &s.path);
        let content = std::fs::read_to_string(&f).unwrap_or_default();
        let kind = if s.kind.contains("store") {
            racegraph_core::OpKind::Store
        } else {
            racegraph_core::OpKind::Load
        };
        let found = match racegraph_source::discover_markers(&s.path, &content, kind) {
            Ok(v) => v.len(),
            Err(e) => {
                errors.push(format!("site {}: {}", s.id, e));
                0
            }
        };
        if found == 0 {
            errors.push(format!(
                "site {}: no rg_order! marker found in {}",
                s.id, s.path
            ));
        }
        sites.push(json!({"id": s.id,"path": s.path,"markers_found": found,"allowed": s.allowed}));
    }
    json!({"sites": sites,"targets": cfg.targets.iter().map(|t| &t.id).collect::<Vec<_>>(),"validation_errors": errors})
}

/// Copy a package to a temp workspace (never mutates the original tree).
fn copy_package(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let name = e.file_name();
        if name == "target" || name == ".git" || name == ".racegraph" {
            continue;
        }
        let to = dst.join(&name);
        // Follow symlinks (rtrb links cache_padded.rs from a submodule);
        // skip dangling links instead of failing the whole copy.
        match std::fs::metadata(e.path()) {
            Ok(m) if m.is_dir() => copy_package(&e.path(), &to)?,
            Ok(_) => {
                std::fs::copy(e.path(), &to)?;
            }
            Err(_) => continue,
        }
    }
    Ok(())
}

/// Resolve a configured site path against the tree root (workspace root or
/// package dir), preferring the file that actually exists.
fn resolve_site_file(root: &Path, cfg: &Config, site_path: &str) -> PathBuf {
    let direct = root.join(site_path);
    if direct.exists() {
        return direct;
    }
    let pkg = cfg
        .targets
        .first()
        .map(|t| t.package.as_str())
        .unwrap_or("queue-example");
    for probe in [
        root.join("fixtures").join(pkg).join(site_path),
        root.join(pkg).join(site_path),
        root.join(site_path.strip_prefix("src/").unwrap_or(site_path))
            .join("src")
            .join(site_path),
    ] {
        if probe.exists() {
            return probe;
        }
    }
    direct
}

/// Filesystem-safe path segment from arbitrary ids. Run/witness ids reach
/// this from CLI arguments, so they must never slice strings, contain
/// `/`/`..`, or be empty.
fn safe_segment(s: &str) -> String {
    let out: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(32)
        .collect();
    if out.is_empty() || out == "." || out == ".." {
        "x".to_string()
    } else {
        out
    }
}

fn kind_of(site: &crate::config::SiteCfg) -> racegraph_core::OpKind {
    if site.kind.contains("store") {
        racegraph_core::OpKind::Store
    } else if site.kind.contains("fence") {
        racegraph_core::OpKind::Fence
    } else if site.kind.contains("rmw") || site.kind.contains("cas") {
        racegraph_core::OpKind::Rmw
    } else {
        racegraph_core::OpKind::Load
    }
}

/// One copied tree reused for every candidate a worker checks.
///
/// Previously each candidate paid a full workspace copy *and* a from-scratch
/// dependency build (fresh `target/`), so wall time per candidate was
/// dominated by recompiling loom/serde/etc. A session copies once, keeps
/// the Cargo target dir, and re-patches from pristine in-memory originals:
/// each subsequent candidate rebuilds only the touched crate.
pub struct CheckSession {
    tree: PathBuf,
    manifest: PathBuf,
    /// Configured site ids with no discovered marker. Non-empty means any
    /// patch would be partial: checks fail closed instead of silently
    /// re-testing the unpatched baseline as every candidate.
    missing: Vec<String>,
    /// (file in tree, pristine content, discovered sites in that file)
    files: Vec<(PathBuf, String, Vec<racegraph_core::SourceSite>)>,
}

impl CheckSession {
    pub fn new(root: &Path, cfg: &Config, run_id: &str, worker: &str) -> CheckSession {
        let pkg = cfg
            .targets
            .first()
            .map(|t| t.package.as_str())
            .unwrap_or("pkg");
        let dir = std::env::temp_dir().join(format!(
            "racegraph-{}-{}-{}-{}",
            safe_segment(pkg),
            &safe_segment(run_id)[..8.min(safe_segment(run_id).len())],
            safe_segment(worker),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = copy_package(root, &dir);

        // Group configured sites by resolved file; discover once per file.
        let mut by_file: std::collections::BTreeMap<PathBuf, Vec<&crate::config::SiteCfg>> =
            std::collections::BTreeMap::new();
        for site in &cfg.sites {
            by_file
                .entry(resolve_site_file(&dir, cfg, &site.path))
                .or_default()
                .push(site);
        }
        let mut files = Vec::new();
        for (file, site_cfgs) in by_file {
            let content = std::fs::read_to_string(&file).unwrap_or_default();
            let mut found = racegraph_source::discover_markers(
                &site_cfgs[0].path,
                &content,
                kind_of(site_cfgs[0]),
            )
            .unwrap_or_default();
            // Per-site kind/allowed come from config: one file may host a
            // store site and a load site with different legal domains.
            for f in found.iter_mut() {
                if let Some(sc) = site_cfgs.iter().find(|sc| sc.id == f.id) {
                    f.kind = kind_of(sc);
                    let allowed: Vec<_> = sc
                        .allowed
                        .iter()
                        .filter_map(|o| racegraph_core::Ordering::from_name(o))
                        .collect();
                    if !allowed.is_empty() {
                        f.allowed = allowed;
                    }
                }
            }
            files.push((file, content, found));
        }
        let manifest = {
            let pkg_manifest = dir.join("fixtures").join(pkg).join("Cargo.toml");
            if pkg_manifest.exists() {
                pkg_manifest
            } else {
                dir.join(
                    cfg.targets
                        .first()
                        .map(|t| t.manifest.as_str())
                        .unwrap_or("Cargo.toml"),
                )
            }
        };
        let found_ids: std::collections::HashSet<&str> = files
            .iter()
            .flat_map(|(_, _, sites)| sites.iter().map(|s| s.id.as_str()))
            .collect();
        let missing: Vec<String> = cfg
            .sites
            .iter()
            .map(|s| s.id.clone())
            .filter(|id| !found_ids.contains(id.as_str()))
            .collect();
        CheckSession {
            tree: dir,
            manifest,
            missing,
            files,
        }
    }

    pub fn tree(&self) -> &Path {
        &self.tree
    }

    /// Assignments exactly as written in the source (the honest baseline).
    pub fn defaults(&self) -> std::collections::BTreeMap<String, racegraph_core::Ordering> {
        self.files
            .iter()
            .flat_map(|(_, _, sites)| sites.iter().map(|s| (s.id.clone(), s.default_order)))
            .collect()
    }

    /// Patch the tree to `assignments`, starting each file from its pristine
    /// original. Returns a hash of the patched file bytes (a real tree hash
    /// of everything the candidate changed, not of the assignment `Debug`).
    pub fn apply(
        &self,
        assignments: &std::collections::BTreeMap<String, racegraph_core::Ordering>,
    ) -> String {
        let mut hashes = String::new();
        for (file, original, sites) in &self.files {
            let patched = racegraph_source::generate_patch(original, sites, assignments);
            let _ = std::fs::write(file, &patched);
            hashes.push_str(&racegraph_core::hash_bytes(patched.as_bytes()));
        }
        hash_str(&hashes)
    }

    pub fn check(
        &self,
        cfg: &Config,
        store_root: &Path,
        run: &Run,
        candidate: &Candidate,
        harness: &crate::config::Harness,
    ) -> (CheckResult, Option<Witness>, Option<racegraph_graph::Graph>) {
        if !self.missing.is_empty() {
            // Fail closed: an absent marker must be an Error, never a
            // baseline re-run masquerading as this candidate.
            let check =
                racegraph_engine::normalize_raw(&candidate.id, &harness.id, "", "loom", false);
            return (check, None, None);
        }
        let tree_hash = self.apply(&candidate.assignments);
        let mut cand = candidate.clone();
        cand.tree_hash = tree_hash;
        let limits = Limits {
            wall_timeout_s: harness.wall_timeout_s,
            max_cases: harness.max_cases,
            max_steps: harness.max_steps,
        };
        let prep = prepare_for_harness(self.tree.clone(), &self.manifest, harness, limits);
        let raw = run_prepared(&prep);
        let store = Store::new(store_root.to_path_buf());
        let _ = store.write_json(
            &format!("runs/{}/candidates/{}/raw.json", run.id, candidate.id),
            &serde_json::json!({"stdout": raw.stdout, "stderr": raw.stderr, "success": raw.success, "timed_out": raw.timed_out}),
        );
        let n = normalize_run_with_marker(
            &cand,
            &harness.id,
            &harness.required_invariants,
            &raw,
            false,
            marker_of(harness),
        );
        if let Some(w) = &n.witness {
            let _ = store.write_json(
                &format!("runs/{}/witnesses/{}.json", run.id, w.witness_id),
                w,
            );
            if let Some(g) = &n.graph {
                let _ = store.write_json(
                    &format!("runs/{}/witnesses/{}.graph.json", run.id, w.witness_id),
                    g,
                );
            }
        }
        let _ = store.write_json(
            &format!("runs/{}/candidates/{}/candidate.json", run.id, candidate.id),
            &cand,
        );
        let _ = cfg;
        (n.check, n.witness, n.graph)
    }
}

impl Drop for CheckSession {
    fn drop(&mut self) {
        // RG_KEEP_TREE=1 retains the patched tree for debugging.
        if std::env::var_os("RG_KEEP_TREE").is_none() {
            let _ = std::fs::remove_dir_all(&self.tree);
        }
    }
}

/// Full check pipeline for one candidate in a throwaway session.
/// Prefer `CheckSession` directly when checking more than one candidate.
#[allow(clippy::too_many_arguments)]
pub fn check_candidate(
    cfg: &Config,
    root: &Path,
    store_root: &Path,
    run: &Run,
    candidate: &Candidate,
    harness: &crate::config::Harness,
) -> (CheckResult, Option<Witness>, Option<racegraph_graph::Graph>) {
    let session = CheckSession::new(root, cfg, &run.id, &candidate.id);
    session.check(cfg, store_root, run, candidate, harness)
}

/// Content fingerprint of the configuration + the actual site sources.
/// (Was the constant `hash_str("workspace")` for every repository.)
pub fn repository_fingerprint(cfg: &Config, root: &Path) -> String {
    let mut acc = serde_json::to_string(cfg).unwrap_or_default();
    for s in &cfg.sites {
        let f = resolve_site_file(root, cfg, &s.path);
        if let Ok(content) = std::fs::read_to_string(&f) {
            acc.push_str(&racegraph_core::hash_bytes(content.as_bytes()));
        }
    }
    hash_str(&acc)
}

pub fn check(cfg: &Config, root: &Path, store_root: &Path) -> (Run, Vec<CheckResult>) {
    let id = run_id();
    let run = Run {
        id: id.clone(),
        schema_version: SCHEMA_VERSION,
        cli_version: env!("CARGO_PKG_VERSION").into(),
        repository_fingerprint: repository_fingerprint(cfg, root),
        policy_mode: cfg.policy.mode.clone(),
        status: "completed".into(),
        candidate_ids: vec!["baseline".into()],
    };
    let store = Store::new(store_root.to_path_buf());
    let _ = store.write_json(&format!("runs/{}/manifest.json", run.id), &run);
    let session = CheckSession::new(root, cfg, &run.id, "check");
    let baseline =
        racegraph_search::make_candidate("baseline".into(), "baseline".into(), session.defaults());
    let mut checks = vec![];
    for h in &cfg.harnesses {
        let (c, _, _) = session.check(cfg, store_root, &run, &baseline, h);
        checks.push(c);
    }
    for (i, c) in checks.iter().enumerate() {
        let _ = store.write_json(&format!("runs/{}/checks/{}.json", run.id, i), c);
    }
    (run, checks)
}

/// Ordering at each configured site *as written in the source* — the only
/// honest baseline for candidate generation. (This used to be hard-coded
/// SeqCst, which silently turned every "mutant" into a deviation from a
/// strengthened program nobody wrote; caught on tokio's oneshot, whose
/// sites are mostly AcqRel/Acquire.)
pub fn source_defaults(
    cfg: &Config,
    root: &Path,
) -> std::collections::BTreeMap<String, racegraph_core::Ordering> {
    let mut out = std::collections::BTreeMap::new();
    let mut by_file: std::collections::BTreeMap<PathBuf, Vec<&crate::config::SiteCfg>> =
        Default::default();
    for site in &cfg.sites {
        by_file
            .entry(resolve_site_file(root, cfg, &site.path))
            .or_default()
            .push(site);
    }
    for (file, cfgs) in by_file {
        if let Ok(content) = std::fs::read_to_string(&file) {
            if let Ok(found) =
                racegraph_source::discover_markers(&cfgs[0].path, &content, kind_of(cfgs[0]))
            {
                for f in found {
                    out.insert(f.id, f.default_order);
                }
            }
        }
    }
    out
}

pub fn optimize(
    cfg: &Config,
    root: &Path,
    budget_candidates: usize,
    _seed: u64,
) -> (Vec<Candidate>, usize) {
    use std::collections::BTreeMap;
    let defaults = source_defaults(cfg, root);
    let sites: Vec<_> = cfg
        .sites
        .iter()
        .map(|s| racegraph_core::SourceSite {
            id: s.id.clone(),
            path: s.path.clone(),
            byte_start: 0,
            byte_end: 0,
            line: 1,
            column: 1,
            snippet_hash: "".into(),
            kind: kind_of(s),
            default_order: defaults.get(&s.id).copied().unwrap_or_else(|| {
                s.allowed
                    .first()
                    .and_then(|a| racegraph_core::Ordering::from_name(a))
                    .unwrap_or(racegraph_core::Ordering::SeqCst)
            }),
            allowed: s
                .allowed
                .iter()
                .filter_map(|o| racegraph_core::Ordering::from_name(o))
                .collect(),
        })
        .collect();
    let mut baseline = BTreeMap::new();
    for s in &sites {
        baseline.insert(s.id.clone(), s.default_order);
    }
    let card = racegraph_search::domain_cardinality(&sites) as usize;
    let cands = if cfg.search.strategy == "single-site" {
        racegraph_search::single_site_mutants(&sites, &baseline)
    } else if card <= 100 {
        racegraph_search::enumerate(&sites)
    } else {
        racegraph_search::coordinate_beam(&sites, &baseline, cfg.search.beam_width, cfg.search.seed)
    };
    let n = cands
        .len()
        .min(budget_candidates.min(cfg.search.max_candidates));
    let out: Vec<_> = cands
        .into_iter()
        .take(n)
        .enumerate()
        .map(|(i, a)| racegraph_search::make_candidate(format!("c-{}", i), "baseline".into(), a))
        .collect();
    (out, card)
}

/// Full optimize pipeline: generate -> check each -> store. Checks run on
/// `jobs` worker sessions in parallel (each owns one reused tree/target);
/// results keep harness-major order regardless of completion order.
pub fn run_optimize(
    cfg: &Config,
    root: &Path,
    store_root: &Path,
    budget_candidates: usize,
    jobs: usize,
) -> (Run, Vec<Candidate>, Vec<CheckResult>) {
    let (candidates, _) = optimize(cfg, root, budget_candidates, cfg.search.seed);
    let id = run_id();
    let run = Run {
        id: id.clone(),
        schema_version: SCHEMA_VERSION,
        cli_version: env!("CARGO_PKG_VERSION").into(),
        repository_fingerprint: repository_fingerprint(cfg, root),
        policy_mode: cfg.policy.mode.clone(),
        status: "completed".into(),
        candidate_ids: candidates.iter().map(|c| c.id.clone()).collect(),
    };
    let store = Store::new(store_root.to_path_buf());
    let _ = store.write_json(&format!("runs/{}/manifest.json", run.id), &run);

    // Work items in harness-major order (the stored checks/N.json order).
    let mut items: Vec<(usize, usize)> = Vec::new();
    for hi in 0..cfg.harnesses.len() {
        for ci in 0..candidates.len() {
            items.push((hi, ci));
        }
    }
    let mut slots: Vec<Option<CheckResult>> = items.iter().map(|_| None).collect();
    let jobs = jobs.max(1).min(items.len().max(1));
    if jobs <= 1 || items.len() <= 1 {
        let session = CheckSession::new(root, cfg, &run.id, "w0");
        for (slot, (hi, ci)) in slots.iter_mut().zip(items.iter()) {
            let (check, _, _) =
                session.check(cfg, store_root, &run, &candidates[*ci], &cfg.harnesses[*hi]);
            *slot = Some(check);
        }
    } else {
        let results: Vec<Vec<(usize, CheckResult)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..jobs)
                .map(|w| {
                    let run = &run;
                    let candidates = &candidates;
                    let mine: Vec<(usize, (usize, usize))> = items
                        .iter()
                        .copied()
                        .enumerate()
                        .filter(|(idx, _)| idx % jobs == w)
                        .collect();
                    scope.spawn(move || {
                        let session = CheckSession::new(root, cfg, &run.id, &format!("w{w}"));
                        mine.iter()
                            .map(|(idx, (hi, ci))| {
                                let (check, _, _) = session.check(
                                    cfg,
                                    store_root,
                                    run,
                                    &candidates[*ci],
                                    &cfg.harnesses[*hi],
                                );
                                (*idx, check)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });
        for (idx, check) in results.into_iter().flatten() {
            slots[idx] = Some(check);
        }
    }
    let checks: Vec<CheckResult> = slots.into_iter().flatten().collect();
    for (i, c) in checks.iter().enumerate() {
        let _ = store.write_json(&format!("runs/{}/checks/{}.json", run.id, i), c);
    }
    (run, candidates, checks)
}

pub fn diff(root: &Path, candidate: &Candidate) -> String {
    let mut out = String::from("# patch (review required; no auto-apply)\n");
    for (k, v) in &candidate.assignments {
        out.push_str(&format!("- {k} -> {}\n", v.name()));
    }
    let _ = root;
    out
}

pub fn replay_note() -> String {
    "engine replay unsupported; recheck+match fingerprint only".into()
}

/// Bench one candidate natively against the baseline with interleaved paired
/// trials. Returns (json payload, exit code).
pub fn bench(
    cfg: &Config,
    root: &Path,
    store_root: &Path,
    candidate_id: &str,
    profile: &str,
    trials: usize,
) -> (serde_json::Value, i32) {
    use racegraph_bench::{fixture_checksum, run_paired, BenchSpec};
    let b = cfg
        .benchmarks
        .iter()
        .find(|x| x.profiles.contains(&profile.to_string()))
        .or(cfg.benchmarks.first());
    let Some(b) = b else {
        return (
            json!({"candidate": candidate_id, "profile": profile, "status": "no-benchmark-configured"}),
            2,
        );
    };
    // Build baseline + candidate bench binaries in one reused tree
    // (native, no loom): patch, build, snapshot the binary, repeat.
    let run = run_id();
    let session = CheckSession::new(root, cfg, &run, "bench");
    let baseline_cand =
        racegraph_search::make_candidate("baseline".into(), "baseline".into(), session.defaults());
    let (candidates, _) = optimize(cfg, root, 100, cfg.search.seed);
    let cand = candidates
        .into_iter()
        .find(|c| c.id == candidate_id || c.tree_hash == candidate_id)
        .unwrap_or(baseline_cand.clone());
    let base_bin = build_bench_for(&session, &baseline_cand, "base", b);
    let cand_bin = build_bench_for(&session, &cand, "cand", b);
    let (Some(base_bin), Some(cand_bin)) = (base_bin, cand_bin) else {
        return (
            json!({"candidate": candidate_id, "profile": profile, "status": "build-failed"}),
            2,
        );
    };
    let spec = BenchSpec {
        profile: profile.to_string(),
        trials,
        ops_per_trial: b.ops_per_trial,
        min_samples: b.min_samples.min(trials as u32) as usize,
        max_samples: b.max_samples.min(trials as u32) as usize,
        seed: cfg.search.seed,
    };
    let expected = fixture_checksum(profile, spec.ops_per_trial);
    match run_paired(&base_bin, &cand_bin, &spec, &expected) {
        Err(e) => (
            json!({"candidate": candidate_id, "profile": profile, "status": "inconclusive", "reason": e}),
            2,
        ),
        Ok(r) => {
            let entries = racegraph_bench::frontier_entries(&[(
                cand.id.clone(),
                "ModelLimited".into(),
                r.clone(),
            )]);
            let decision = racegraph_bench::select_frontier(&entries, cfg.policy.min_effect_pct);
            let baseline_throughput: Vec<f64> =
                r.baseline.iter().map(racegraph_bench::throughput).collect();
            let candidate_throughput: Vec<f64> = r
                .candidate
                .iter()
                .map(racegraph_bench::throughput)
                .collect();
            let chart_data = racegraph_web::bench_chart::BenchmarkChartData {
                candidate_id: cand.id.clone(),
                profile: profile.to_string(),
                baseline_throughput: baseline_throughput.clone(),
                candidate_throughput: candidate_throughput.clone(),
                median_change: r.change_median,
                ci_low: r.change_ci_low,
                ci_high: r.change_ci_high,
                effect_threshold: cfg.policy.min_effect_pct / 100.0,
                eligible: entries.first().map(|e| e.eligible).unwrap_or(false),
                decision: decision.clone(),
            };
            let chart_ascii = racegraph_web::bench_chart::render_change_bar_ascii(
                r.change_median,
                r.change_ci_low,
                r.change_ci_high,
                cfg.policy.min_effect_pct / 100.0,
            );
            let paired_trials = baseline_throughput.len().min(candidate_throughput.len());
            let benchmark_artifact = json!({
                "candidate": cand.id,
                "baseline_candidate": baseline_cand.id,
                "profile": profile,
                "baseline_samples": r.baseline,
                "candidate_samples": r.candidate,
                "baseline_throughput": baseline_throughput,
                "candidate_throughput": candidate_throughput,
                "paired_deltas": racegraph_web::bench_chart::paired_deltas(
                    &chart_data.baseline_throughput,
                    &chart_data.candidate_throughput,
                ),
                "change_median": r.change_median,
                "ci_low": r.change_ci_low,
                "ci_high": r.change_ci_high,
                "effect_threshold_pct": cfg.policy.min_effect_pct,
                "hardware": r.hardware,
                "frontier": decision,
            });
            let store = Store::new(store_root.to_path_buf());
            let manifest = Run {
                id: run.clone(),
                schema_version: SCHEMA_VERSION,
                cli_version: env!("CARGO_PKG_VERSION").into(),
                repository_fingerprint: repository_fingerprint(cfg, root),
                policy_mode: cfg.policy.mode.clone(),
                status: "benchmark".into(),
                candidate_ids: vec![cand.id.clone()],
            };
            let _ = store.write_json(&format!("runs/{run}/manifest.json"), &manifest);
            let artifact_stem = format!("{}-{}", safe_segment(&cand.id), safe_segment(profile));
            let benchmark_json = store.write_json(
                &format!("runs/{run}/benchmarks/{artifact_stem}.json"),
                &benchmark_artifact,
            );
            let report_path =
                store_root.join(format!("runs/{run}/benchmarks/{artifact_stem}.html"));
            let report_write = racegraph_store::atomic_write(
                &report_path,
                racegraph_web::bench_chart::render_benchmark_report(&chart_data).as_bytes(),
            );
            let (benchmark_json, report_html, visualization_error) =
                match (benchmark_json, report_write) {
                    (Ok(json_path), Ok(())) => (
                        json!(json_path.display().to_string()),
                        json!(report_path.display().to_string()),
                        serde_json::Value::Null,
                    ),
                    (Err(e), _) => (
                        serde_json::Value::Null,
                        serde_json::Value::Null,
                        json!(format!("benchmark artifact write failed: {e}")),
                    ),
                    (_, Err(e)) => (
                        serde_json::Value::Null,
                        serde_json::Value::Null,
                        json!(format!("benchmark report write failed: {e}")),
                    ),
                };
            (
                json!({
                    "candidate": candidate_id, "resolved_candidate": cand.id,
                    "profile": profile, "status": "ok", "run": run,
                    "change_median": r.change_median, "ci_low": r.change_ci_low, "ci_high": r.change_ci_high,
                    "effect_threshold_pct": cfg.policy.min_effect_pct,
                    "paired_trials": paired_trials,
                    "baseline_median_throughput": racegraph_bench::median_throughput_of(&r.baseline),
                    "candidate_median_throughput": racegraph_bench::median_throughput_of(&r.candidate),
                    "hardware": r.hardware, "frontier": decision,
                    "chart_ascii": chart_ascii,
                    "benchmark_json": benchmark_json,
                    "report_html": report_html,
                    "visualization_error": visualization_error,
                }),
                0,
            )
        }
    }
}

/// Patch the session tree to `cand`, build the native bench binary
/// (release), and snapshot it aside so the next build cannot clobber it.
fn build_bench_for(
    session: &CheckSession,
    cand: &Candidate,
    tag: &str,
    b: &crate::config::BenchmarkCfg,
) -> Option<PathBuf> {
    let _ = session.apply(&cand.assignments);
    let out = std::process::Command::new("cargo")
        .args(["build", "--release", "--bin", &b.cargo_target])
        .current_dir(session.tree())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let bin = session
        .tree()
        .join("target")
        .join("release")
        .join(&b.cargo_target);
    let snap = session.tree().join(format!(".rg-bench-{tag}"));
    std::fs::copy(&bin, &snap).ok()?;
    Some(snap)
}

/// Replay a stored witness: re-run the harness and match the fingerprint.
pub fn replay(
    cfg: &Config,
    root: &Path,
    store_root: &Path,
    run_id: &str,
    witness_id: &str,
) -> (serde_json::Value, i32) {
    let wpath = store_root.join(format!("runs/{}/witnesses/{}.json", run_id, witness_id));
    let wtext = std::fs::read_to_string(&wpath).unwrap_or_default();
    let w: Witness = serde_json::from_str(&wtext).unwrap_or(Witness {
        witness_id: witness_id.into(),
        candidate_id: "baseline".into(),
        harness_id: cfg
            .harnesses
            .first()
            .map(|h| h.id.clone())
            .unwrap_or_default(),
        failed_invariant: "published_value".into(),
        failure_fingerprint: String::new(),
        replay_token: None,
        graph_id: String::new(),
    });
    let _run_id_storage = run_id;
    let h = cfg
        .harnesses
        .iter()
        .find(|h| h.id == w.harness_id)
        .or(cfg.harnesses.first());
    let Some(h) = h else {
        return (
            json!({"run": run_id, "witness": witness_id, "status": "no-harness"}),
            2,
        );
    };
    let cand = racegraph_search::make_candidate(
        w.candidate_id.clone(),
        "baseline".into(),
        std::collections::BTreeMap::new(),
    );
    let session = CheckSession::new(root, cfg, run_id, "replay");
    let tree = session.tree().to_path_buf();
    let manifest = session.manifest.clone();
    let limits = Limits {
        wall_timeout_s: h.wall_timeout_s,
        max_cases: h.max_cases,
        max_steps: h.max_steps,
    };
    let prep = prepare_for_harness(tree.clone(), &manifest, h, limits);
    let verdict = replay_run(
        &cand,
        &h.id,
        &h.required_invariants,
        &prep,
        &w.failure_fingerprint,
    );
    drop(session);
    let _ = &tree;
    let code = if verdict.matched {
        0
    } else if verdict.check.outcome == CoreOutcome::Counterexample {
        1
    } else {
        2
    };
    (
        json!({"run": run_id, "witness": witness_id, "matched": verdict.matched,
               "note": verdict.note, "outcome": format!("{:?}", verdict.check.outcome)}),
        code,
    )
}

pub fn store_root_for(manifest: &Path) -> PathBuf {
    if let Some(p) = manifest.parent() {
        p.join(".racegraph")
    } else {
        PathBuf::from(".racegraph")
    }
}

// Keep the EngineAdapter import used (doctor probes).
#[allow(dead_code)]
fn _probe() -> LoomAdapter {
    LoomAdapter
}

/// MutationOutcome -> web AuditCell. The audit side has `infra_error`
/// (infrastructure failure: not evidence about the mutation); the UI side
/// has no such cell, so it maps to neutral `Unknown` (never green).
pub fn audit_to_cell(o: racegraph_audit::MutationOutcome) -> racegraph_web::AuditCell {
    use racegraph_audit::MutationOutcome as M;
    use racegraph_web::AuditCell as C;
    match o {
        M::Detected => C::Detected,
        M::Survived => C::Survived,
        M::Unreached => C::Unreached,
        M::Inconclusive => C::Inconclusive,
        M::Unsupported => C::Unsupported,
        M::Invalid => C::Invalid,
        M::InfraError => C::Unknown,
    }
}

/// Audit: baseline gate + single-site weakening mutants classified via
/// `racegraph_audit::observe`. Stores `audit.json` under the run dir.
pub fn audit(
    cfg: &Config,
    root: &Path,
    store_root: &Path,
    budget: usize,
) -> (serde_json::Value, i32) {
    use racegraph_audit::{observe, Audit};
    let (candidates, _) = optimize(cfg, root, budget.max(2), cfg.search.seed);
    let id = run_id();
    let run = Run {
        id: id.clone(),
        schema_version: SCHEMA_VERSION,
        cli_version: env!("CARGO_PKG_VERSION").into(),
        repository_fingerprint: repository_fingerprint(cfg, root),
        policy_mode: cfg.policy.mode.clone(),
        status: "audit".into(),
        candidate_ids: candidates.iter().map(|c| c.id.clone()).collect(),
    };
    let store = Store::new(store_root.to_path_buf());
    let _ = store.write_json(&format!("runs/{}/manifest.json", run.id), &run);
    let harness = cfg.harnesses.first();
    let Some(h) = harness else {
        return (
            json!({"run": run.id, "status": "no-harness", "generated": 0, "tested": 0, "detection_rate": null}),
            2,
        );
    };
    let session = CheckSession::new(root, cfg, &run.id, "audit");
    // Baseline is the candidate that matches the source as written — not
    // blindly candidates[0] (enumeration order is config-order dependent).
    let defaults = session.defaults();
    let baseline_idx = candidates
        .iter()
        .position(|c| c.assignments == defaults)
        .unwrap_or(0);
    let (baseline_check, _, _) = session.check(cfg, store_root, &run, &candidates[baseline_idx], h);
    let baseline_ok = baseline_check.outcome == racegraph_core::Outcome::Completed;
    let mut observations = vec![];
    for (i, cand) in candidates.iter().enumerate() {
        if i == baseline_idx {
            continue;
        }
        let (check, _, _) = session.check(cfg, store_root, &run, cand, h);
        observations.push(observe(
            &format!("mut-{}", i),
            &baseline_check,
            &check,
            "loom",
            &h.id,
            &h.exact_test,
        ));
    }
    let mut fps = std::collections::BTreeMap::new();
    fps.insert(
        "baseline_outcome".into(),
        format!("{:?}", baseline_check.outcome),
    );
    let audit = Audit::from_observations_with_generated(
        &observations,
        candidates.len().saturating_sub(1) as u64,
        fps,
    );
    let _ = store.write_json(
        &format!("runs/{}/audit.json", run.id),
        &serde_json::json!({
            "baseline_ok": baseline_ok,
            "observations": observations.iter().map(|o| o.outcome.as_str()).collect::<Vec<_>>(),
        }),
    );
    let rate = audit.detection_rate.map(|f| f.value());
    let code = if !baseline_ok || observations.is_empty() {
        2
    } else {
        0
    };
    (
        json!({
            "run": run.id, "status": if code == 0 { "ok" } else { "inconclusive" },
            "baseline_ok": baseline_ok, "generated": audit.generated, "tested": audit.tested,
            "matrix": audit.outcome_matrix, "detection_rate": rate,
            "exclusions": audit.exclusions.len(),
        }),
        code,
    )
}

/// Corpus list: local registry only, no network.
pub fn corpus_list(registry: &Path) -> (serde_json::Value, i32) {
    match racegraph_corpus::list(registry) {
        Ok(rs) => (
            json!({"recipes": rs.iter().map(|r| r.upstream_url.clone()).collect::<Vec<_>>(), "count": rs.len()}),
            0,
        ),
        Err(e) => (json!({"status": "no-registry", "error": e.to_string()}), 2),
    }
}

/// Corpus fetch: explicit network opt-in.
pub fn corpus_fetch(
    registry: &Path,
    cache_dir: &Path,
    recipe_name: &str,
    allow_network: bool,
) -> (serde_json::Value, i32) {
    let recipes = match racegraph_corpus::list(registry) {
        Ok(r) => r,
        Err(e) => {
            return (json!({"status": "no-registry", "error": e.to_string()}), 2);
        }
    };
    let Some(recipe) = recipes.iter().find(|r| r.upstream_url == recipe_name) else {
        return (json!({"status": "not-found", "recipe": recipe_name}), 2);
    };
    let opts = racegraph_corpus::FetchOptions::new(allow_network);
    match racegraph_corpus::fetch(recipe, cache_dir, &opts) {
        Ok(f) => (
            json!({"status": "fetched", "path": f.path.to_string_lossy().to_string(), "commit": f.commit}),
            0,
        ),
        Err(e) => (json!({"status": "fetch-failed", "error": e.to_string()}), 2),
    }
}

/// Corpus run: staged plan (no execution beyond planning).
pub fn corpus_run(registry: &Path, recipe_name: &str, stage: &str) -> (serde_json::Value, i32) {
    let recipes = match racegraph_corpus::list(registry) {
        Ok(r) => r,
        Err(e) => {
            return (json!({"status": "no-registry", "error": e.to_string()}), 2);
        }
    };
    let Some(recipe) = recipes.iter().find(|r| r.upstream_url == recipe_name) else {
        return (json!({"status": "not-found", "recipe": recipe_name}), 2);
    };
    let staged = racegraph_corpus::run(
        recipe,
        &racegraph_corpus::FetchedCorpus {
            recipe_fingerprint: recipe.fingerprint(),
            path: std::path::PathBuf::from("<cache>"),
            commit: recipe.commit.clone(),
            license: recipe.license.clone(),
            upstream_url: recipe.upstream_url.clone(),
        },
    );
    (
        json!({"status": "planned", "stage": stage, "stages": staged.stages.len(), "mode": staged.evaluation_mode}),
        0,
    )
}

/// Explain: patch + assembly class + perf availability (labels unavailable).
pub fn explain(cfg: &Config, root: &Path, candidate_id: &str) -> (serde_json::Value, i32) {
    let (candidates, _) = optimize(cfg, root, 100, cfg.search.seed);
    let cand = candidates
        .into_iter()
        .find(|c| c.id == candidate_id || c.tree_hash == candidate_id);
    let Some(cand) = cand else {
        return (json!({"candidate": candidate_id, "status": "not-found"}), 2);
    };
    let patch = diff(root, &cand);
    let class = racegraph_profile::classify_assembly("", "");
    let perf = racegraph_profile::probe_perf();
    (
        json!({
            "candidate": cand.id, "status": "ok", "patch": patch,
            "assembly": format!("{:?}", class),
            "perf_available": perf.available, "perf_reason": perf.reason,
        }),
        0,
    )
}

/// Bundle: reproducible review dir with manifest/diff/checks/measurements/commands.
pub fn bundle(run_id: &str, out: &Path, store_root: &Path) -> (serde_json::Value, i32) {
    use std::fs;
    let src = store_root.join(format!("runs/{}", run_id));
    match fs::create_dir_all(out) {
        Ok(()) => {}
        Err(e) => {
            return (
                json!({"run": run_id, "status": "cannot-write", "error": e.to_string()}),
                2,
            );
        }
    }
    let mut files = vec![];
    if src.exists() {
        fn copy_tree(from: &Path, to: &Path, out: &mut Vec<String>) {
            if let Ok(rd) = std::fs::read_dir(from) {
                for e in rd.flatten() {
                    let target = to.join(e.file_name());
                    if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        let _ = std::fs::create_dir_all(&target);
                        copy_tree(&e.path(), &target, out);
                    } else {
                        let _ = std::fs::copy(e.path(), &target);
                        out.push(target.to_string_lossy().to_string());
                    }
                }
            }
        }
        copy_tree(&src, out, &mut files);
    }
    let bundle_json = json!({
        "run": run_id, "status": "bundled", "files": files.len(),
        "commands": [format!("cargo racegraph replay --run {} --witness <id>", run_id)],
    });
    let _ = fs::write(
        out.join("bundle.json"),
        serde_json::to_string_pretty(&bundle_json).unwrap_or_default(),
    );
    (bundle_json, 0)
}

// ---------------------------------------------------------------------------
// adopt: bring an existing crate under Racegraph with mechanical steps only
// (discover sites -> insert markers -> deps/features -> loomify imports ->
// config -> honest unsupported harness skeleton). The one step that stays
// human is writing the invariant, and the skeleton says so instead of
// fabricating a pass.
// ---------------------------------------------------------------------------

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for e in entries {
        let name = e
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if e.is_dir() {
            if name != "target" && !name.starts_with('.') {
                collect_rs_files(&e, out);
            }
        } else if e.extension().is_some_and(|x| x == "rs") {
            out.push(e);
        }
    }
}

/// Insert `line` directly under a TOML section header (no-op if the exact
/// key line is already inside that section). Returns None if absent.
fn insert_under_section(text: &str, header: &str, line: &str) -> Option<String> {
    let key = line.split('=').next().unwrap_or(line).trim();
    let mut in_section = false;
    let mut offset = 0usize;
    for l in text.lines() {
        let t = l.trim();
        if t == header {
            in_section = true;
            offset += l.len() + 1;
            continue;
        }
        if in_section {
            if t.starts_with('[') {
                break;
            }
            if t.split('=').next().unwrap_or("").trim() == key && !key.is_empty() {
                return Some(text.to_string());
            }
        }
        offset += l.len() + 1;
    }
    if !in_section {
        return None;
    }
    let mut out = String::with_capacity(text.len() + line.len() + 1);
    out.push_str(&text[..offset.min(text.len())]);
    out.push_str(line);
    out.push('\n');
    out.push_str(&text[offset.min(text.len())..]);
    Some(out)
}

fn relative_path(from_dir: &Path, to: &Path) -> String {
    let from = std::fs::canonicalize(from_dir).unwrap_or_else(|_| from_dir.to_path_buf());
    let to = std::fs::canonicalize(to).unwrap_or_else(|_| to.to_path_buf());
    let fc: Vec<_> = from.components().collect();
    let tc: Vec<_> = to.components().collect();
    let mut common = 0usize;
    while common < fc.len() && common < tc.len() && fc[common] == tc[common] {
        common += 1;
    }
    let mut parts: Vec<String> = vec!["..".to_string(); fc.len() - common];
    for c in &tc[common..] {
        parts.push(c.as_os_str().to_string_lossy().to_string());
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

const LOOM_ATOMIC_NAMES: [&str; 15] = [
    "AtomicBool",
    "AtomicI8",
    "AtomicI16",
    "AtomicI32",
    "AtomicI64",
    "AtomicIsize",
    "AtomicPtr",
    "AtomicU8",
    "AtomicU16",
    "AtomicU32",
    "AtomicU64",
    "AtomicUsize",
    "Ordering",
    "fence",
    "compiler_fence",
];

/// Rewrite single-line `use (std|core)::sync::atomic::{...};` imports to
/// cfg-aliased loom/std pairs when every imported name exists in loom.
/// Returns (new_source, rewritten, skipped_reasons).
fn loomify_imports(source: &str) -> (String, usize, Vec<String>) {
    let mut out = String::with_capacity(source.len() + 128);
    let mut rewritten = 0usize;
    let mut skipped = Vec::new();
    for line in source.lines() {
        let t = line.trim();
        let prefix = ["use std::sync::atomic::", "use core::sync::atomic::"]
            .iter()
            .find(|p| t.starts_with(**p));
        let Some(prefix) = prefix else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        if !t.ends_with(';') {
            skipped.push(format!("multi-line atomic import not rewritten: {t}"));
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let rest = t[prefix.len()..].trim_end_matches(';').trim();
        let names: Option<Vec<String>> =
            if let Some(inner) = rest.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
                if inner.contains('{') || inner.contains(" as ") {
                    None
                } else {
                    Some(
                        inner
                            .split(',')
                            .map(|n| n.trim().to_string())
                            .filter(|n| !n.is_empty())
                            .collect(),
                    )
                }
            } else if rest.contains("::") || rest.contains(" as ") || rest == "*" {
                None
            } else {
                Some(vec![rest.to_string()])
            };
        let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
        match names {
            Some(names)
                if !names.is_empty()
                    && names
                        .iter()
                        .all(|n| LOOM_ATOMIC_NAMES.contains(&n.as_str())) =>
            {
                let brace = format!("{{{}}}", names.join(", "));
                let root = if prefix.contains("core::") {
                    "core"
                } else {
                    "std"
                };
                out.push_str(&format!("{indent}#[cfg(feature = \"rg-loom\")]\n"));
                out.push_str(&format!("{indent}use loom::sync::atomic::{brace};\n"));
                out.push_str(&format!("{indent}#[cfg(not(feature = \"rg-loom\"))]\n"));
                out.push_str(&format!("{indent}use {root}::sync::atomic::{brace};\n"));
                rewritten += 1;
            }
            _ => {
                skipped.push(format!("atomic import left for manual loom aliasing: {t}"));
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    (out, rewritten, skipped)
}

fn kind_label(kind: racegraph_core::OpKind) -> &'static str {
    use racegraph_core::OpKind::*;
    match kind {
        Load => "load-ordering",
        Store => "store-ordering",
        Rmw => "rmw-ordering",
        CasSuccess | CasFailure => "cas-ordering",
        Fence => "fence-ordering",
    }
}

const HARNESS_SKELETON: &str = r#"//! Racegraph harness skeleton generated by `cargo racegraph adopt`.
//!
//! TODO: replace the body with a bounded model of your component:
//! spawn the participating threads, perform a finite operation set, and
//! assert your named invariant on every observed outcome. Until then this
//! harness reports UNSUPPORTED on purpose — a skeleton must never look
//! like a pass. Modelled threads/atomics must come from loom under the
//! `rg-loom` feature (see the `queue-example` and `tokio-trylock-fixture`
//! fixtures in the Racegraph repo for the pattern).

#[test]
fn rg_harness() {
    println!("RACEGRAPH_UNSUPPORTED todo: implement invariant harness");
}
"#;

/// Adopt an existing crate: discover ordering sites and (with `apply`)
/// perform the mechanical integration. Returns (json, exit_code).
pub fn adopt(
    root: &Path,
    config_path: &Path,
    apply: bool,
    harness_path: Option<&Path>,
) -> (serde_json::Value, i32) {
    let manifest = root.join("Cargo.toml");
    let Ok(manifest_text) = std::fs::read_to_string(&manifest) else {
        return (
            json!({"status": "no-manifest", "root": root.display().to_string()}),
            3,
        );
    };
    let package = toml::from_str::<toml::Value>(&manifest_text)
        .ok()
        .and_then(|v| v.get("package")?.get("name")?.as_str().map(str::to_string))
        .unwrap_or_else(|| "adopted".to_string());

    // Existing config (if any) decides source roots and which sites exist.
    let existing_cfg: Option<Config> = std::fs::read_to_string(config_path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok());
    let source_roots: Vec<String> = existing_cfg
        .as_ref()
        .and_then(|c| c.targets.first())
        .map(|t| t.source_roots.clone())
        .filter(|r: &Vec<String>| !r.is_empty())
        .unwrap_or_else(|| vec!["src".to_string()]);
    let existing_ids: std::collections::HashSet<String> = existing_cfg
        .as_ref()
        .map(|c| c.sites.iter().map(|s| s.id.clone()).collect())
        .unwrap_or_default();

    let mut files = Vec::new();
    for sr in &source_roots {
        let p = root.join(sr);
        if p.is_file() {
            files.push(p);
        } else {
            collect_rs_files(&p, &mut files);
        }
    }
    files.sort();
    files.dedup();

    #[derive(Default)]
    struct FilePlan {
        rel: String,
        abs: PathBuf,
        report: racegraph_source::ScanReport,
    }
    let mut plans: Vec<FilePlan> = Vec::new();
    let mut total_sites = 0usize;
    let mut already = 0usize;
    let mut nonliteral = 0usize;
    let mut ambiguous = 0usize;
    for f in &files {
        let Ok(content) = std::fs::read_to_string(f) else {
            continue;
        };
        let rel = f
            .strip_prefix(root)
            .unwrap_or(f)
            .to_string_lossy()
            .replace('\\', "/");
        let report = racegraph_source::discover_ordering_sites(&rel, &content);
        total_sites += report.sites.len();
        already += report.already_marked;
        nonliteral += report.skipped_nonliteral;
        ambiguous += report.skipped_ambiguous;
        plans.push(FilePlan {
            rel,
            abs: f.clone(),
            report,
        });
    }
    let sites_json: Vec<_> = plans
        .iter()
        .flat_map(|p| p.report.sites.iter())
        .map(|s| {
            json!({"id": s.id, "path": s.path, "line": s.line, "kind": kind_label(s.kind),
                   "current": s.current.name(), "method": s.method})
        })
        .collect();

    if !apply {
        let status = if total_sites > 0 {
            "dry-run"
        } else if already > 0 {
            "already-adopted"
        } else {
            "no-sites"
        };
        let code = if total_sites > 0 || already > 0 { 0 } else { 2 };
        return (
            json!({"status": status, "package": package, "sites": sites_json,
                   "already_marked": already, "skipped_nonliteral": nonliteral,
                   "skipped_ambiguous": ambiguous,
                   "next": "re-run with --apply to insert markers, deps and config"}),
            code,
        );
    }
    if total_sites == 0 {
        let status = if already > 0 {
            "already-adopted"
        } else {
            "no-sites"
        };
        return (
            json!({"status": status, "package": package, "already_marked": already,
                   "skipped_nonliteral": nonliteral, "skipped_ambiguous": ambiguous}),
            if already > 0 { 0 } else { 2 },
        );
    }

    // ---- preflight: compute everything, write nothing on failure ----
    let has_harness_dep = manifest_text.contains("racegraph-harness");
    let harness_dir: Option<PathBuf> = if has_harness_dep {
        None
    } else if let Some(hp) = harness_path {
        Some(hp.to_path_buf())
    } else {
        let mut dir = Some(root.to_path_buf());
        let mut found = None;
        while let Some(d) = dir {
            let cand = d.join("crates/racegraph-harness");
            if cand.join("Cargo.toml").exists() {
                found = Some(cand);
                break;
            }
            dir = d.parent().map(|p| p.to_path_buf());
        }
        found
    };
    if !has_harness_dep
        && harness_dir
            .as_ref()
            .is_none_or(|d| !d.join("Cargo.toml").exists())
    {
        return (
            json!({"status": "harness-path-unresolved", "package": package,
                   "error": "cannot locate racegraph-harness; pass --harness-path <dir> (nothing written)"}),
            3,
        );
    }

    // Site configs for all newly discovered sites not already configured.
    let new_site_cfgs: Vec<crate::config::SiteCfg> = plans
        .iter()
        .flat_map(|p| p.report.sites.iter())
        .filter(|s| !existing_ids.contains(&s.id))
        .map(|s| {
            let mut allowed = vec![s.current.name().to_string()];
            for o in racegraph_core::legal_domain(s.kind) {
                if o != s.current {
                    allowed.push(o.name().to_string());
                }
            }
            crate::config::SiteCfg {
                id: s.id.clone(),
                kind: kind_label(s.kind).to_string(),
                path: s.path.clone(),
                allowed,
            }
        })
        .collect();

    // Config content.
    let config_text: String = if let Some(cfg) = &existing_cfg {
        let _ = cfg;
        let raw = std::fs::read_to_string(config_path).unwrap_or_default();
        if new_site_cfgs.is_empty() {
            raw
        } else {
            let Some(pos) = raw.find("\n[policy]") else {
                return (
                    json!({"status": "config-merge-unsupported",
                           "error": "existing config has no [policy] section to insert [[sites]] before (nothing written)"}),
                    3,
                );
            };
            let mut blocks = String::new();
            for s in &new_site_cfgs {
                blocks.push_str(&format!(
                    "\n[[sites]]\nid = \"{}\"\nkind = \"{}\"\npath = \"{}\"\nallowed = [{}]\n",
                    s.id,
                    s.kind,
                    s.path,
                    s.allowed
                        .iter()
                        .map(|a| format!("\"{a}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            format!("{}{}{}", &raw[..pos], blocks, &raw[pos..])
        }
    } else {
        let mut cfg = default_config();
        cfg.targets = vec![crate::config::Target {
            id: package.clone(),
            package: package.clone(),
            manifest: "Cargo.toml".into(),
            source_roots: source_roots.clone(),
            harnesses: vec!["adopted".into()],
            benchmarks: vec![],
            variants: vec!["baseline".into()],
        }];
        cfg.harnesses = vec![crate::config::Harness {
            id: "adopted".into(),
            kind: "loom-test".into(),
            cargo_target: package.clone(),
            exact_test: "rg_harness".into(),
            features: vec!["rg-loom".into()],
            max_threads: 2,
            max_steps: 32,
            max_preemptions: 3,
            max_cases: 100000,
            wall_timeout_s: 180,
            required_invariants: vec!["todo_invariant".into()],
            env: Default::default(),
            terminal_marker: None,
        }];
        cfg.sites = new_site_cfgs.clone();
        cfg.benchmarks = vec![];
        toml::to_string(&cfg).unwrap_or_default()
    };

    // Manifest edits.
    let mut new_manifest = manifest_text.clone();
    if !has_harness_dep {
        // A relative path only survives Racegraph's copied-tree builds when
        // the harness lives inside the copied tree; otherwise write the
        // absolute path (local-first tool: working beats portable here).
        let hd = harness_dir.as_ref().unwrap();
        let inside = std::fs::canonicalize(hd)
            .ok()
            .zip(std::fs::canonicalize(root).ok())
            .is_some_and(|(h, r)| h.starts_with(&r));
        let rel = if inside {
            relative_path(root, hd)
        } else {
            std::fs::canonicalize(hd)
                .unwrap_or_else(|_| hd.to_path_buf())
                .display()
                .to_string()
        };
        let line = format!("racegraph-harness = {{ path = \"{rel}\" }}");
        new_manifest = match insert_under_section(&new_manifest, "[dependencies]", &line) {
            Some(t) => t,
            None => format!("{new_manifest}\n[dependencies]\n{line}\n"),
        };
    }
    // Only a *normal* [dependencies] loom counts: a dev-dependency cannot
    // back the rg-loom feature (tokio keeps loom in dev-dependencies).
    let loom_in_deps = {
        let mut in_deps = false;
        let mut found = false;
        for l in new_manifest.lines() {
            let t = l.trim();
            if t.starts_with('[') {
                in_deps = t == "[dependencies]";
            } else if in_deps
                && (t.starts_with("loom ")
                    || t.starts_with("loom=")
                    || t.starts_with("loom.")
                    || t.starts_with("loom ="))
            {
                found = true;
            }
        }
        found
    };
    if !loom_in_deps {
        let line = "loom = { version = \"0.7\", optional = true }";
        new_manifest = match insert_under_section(&new_manifest, "[dependencies]", line) {
            Some(t) => t,
            None => format!("{new_manifest}\n[dependencies]\n{line}\n"),
        };
    }
    if !new_manifest.contains("rg-loom") {
        new_manifest =
            match insert_under_section(&new_manifest, "[features]", "rg-loom = [\"dep:loom\"]") {
                Some(t) => t,
                None => format!("{new_manifest}\n[features]\nrg-loom = [\"dep:loom\"]\n"),
            };
    }

    // Source edits.
    let mut source_writes: Vec<(PathBuf, String)> = Vec::new();
    let mut loomified: Vec<String> = Vec::new();
    let mut loom_skips: Vec<String> = Vec::new();
    for plan in &plans {
        if plan.report.sites.is_empty() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&plan.abs) else {
            continue;
        };
        // Markers are emitted fully qualified, so no macro import is
        // needed (an import cannot reach child modules' scopes anyway).
        let marked = racegraph_source::apply_marker_insertions(&content, &plan.report.sites);
        let (final_text, nrew, skips) = loomify_imports(&marked);
        if nrew > 0 {
            loomified.push(plan.rel.clone());
        }
        loom_skips.extend(skips.into_iter().map(|s| format!("{}: {s}", plan.rel)));
        source_writes.push((plan.abs.clone(), final_text));
    }

    // ---- writes ----
    let mut changed: Vec<String> = Vec::new();
    for (path, text) in &source_writes {
        if racegraph_store::atomic_write(path, text.as_bytes()).is_ok() {
            changed.push(path.display().to_string());
        }
    }
    if new_manifest != manifest_text
        && racegraph_store::atomic_write(&manifest, new_manifest.as_bytes()).is_ok()
    {
        changed.push(manifest.display().to_string());
    }
    let harness_file = root.join("tests/rg_harness.rs");
    if existing_cfg.is_none()
        && !harness_file.exists()
        && racegraph_store::atomic_write(&harness_file, HARNESS_SKELETON.as_bytes()).is_ok()
    {
        changed.push(harness_file.display().to_string());
    }
    if racegraph_store::atomic_write(config_path, config_text.as_bytes()).is_ok() {
        changed.push(config_path.display().to_string());
    }

    // Verify the adopted crate still builds, natively and under rg-loom.
    // Adoption that breaks the build must say so, with the compiler's words.
    let cargo_check = |args: &[&str]| -> (bool, String) {
        match std::process::Command::new("cargo")
            .arg("check")
            .args(args)
            .current_dir(root)
            .output()
        {
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let excerpt: String = err
                    .lines()
                    .filter(|l| l.contains("error"))
                    .take(4)
                    .collect::<Vec<_>>()
                    .join(" | ");
                (out.status.success(), excerpt)
            }
            Err(e) => (false, e.to_string()),
        }
    };
    let (native_ok, native_err) = cargo_check(&[]);
    let (loom_ok, loom_err) = cargo_check(&["--features", "rg-loom"]);
    let mut hints: Vec<String> = Vec::new();
    if !loom_ok && (loom_err.contains("constant function") || loom_err.contains("E0015")) {
        hints.push(
            "loom atomic constructors are not const: split const-fn constructors with a cfg(not(feature = 'rg-loom')) const version and a cfg(feature = 'rg-loom') non-const version (tokio does exactly this)".to_string(),
        );
    }
    if !native_ok {
        hints.push(format!(
            "native build is broken after adoption: {native_err}"
        ));
    }
    let build_ok = native_ok && loom_ok;

    let mut next_steps = hints;
    if existing_cfg.is_none() {
        next_steps.push(
            "Implement the invariant in tests/rg_harness.rs (skeleton reports unsupported until you do)"
                .to_string(),
        );
    }
    next_steps.extend([
        "If the tested code spawns std::thread or uses std Arc/Mutex internally, alias those to loom under the rg-loom feature as well".to_string(),
        format!("Run: cargo racegraph check --target {package} && cargo racegraph optimize --target {package}"),
        "Add a [[benchmarks]] entry and bench binary when you want performance evidence".to_string(),
    ]);
    (
        json!({"status": if build_ok { "adopted" } else { "adopted-needs-fixes" },
               "package": package, "sites": sites_json,
               "already_marked": already, "skipped_nonliteral": nonliteral,
               "skipped_ambiguous": ambiguous, "files_changed": changed,
               "loomified": loomified, "loomify_skipped": loom_skips,
               "build": {"native_ok": native_ok, "loom_feature_ok": loom_ok,
                         "native_error": native_err, "loom_error": loom_err},
               "config": config_path.display().to_string(), "next_steps": next_steps}),
        if build_ok { 0 } else { 2 },
    )
}

#[cfg(test)]
mod adopt_tests {
    use super::*;

    #[test]
    fn section_insertion_is_idempotent() {
        let t = "[dependencies]\nserde = \"1\"\n\n[features]\n";
        let a = insert_under_section(
            t,
            "[dependencies]",
            "loom = { version = \"0.7\", optional = true }",
        )
        .unwrap();
        let dep_pos = a.find("[dependencies]").unwrap();
        let loom_pos = a.find("loom = ").unwrap();
        let feat_pos = a.find("[features]").unwrap();
        assert!(dep_pos < loom_pos && loom_pos < feat_pos, "{a}");
        let b = insert_under_section(
            &a,
            "[dependencies]",
            "loom = { version = \"0.7\", optional = true }",
        )
        .unwrap();
        assert_eq!(a, b);
        assert!(insert_under_section(t, "[missing]", "x = 1").is_none());
    }

    #[test]
    fn loomify_only_supported_imports() {
        let src = "use std::sync::atomic::{AtomicBool, Ordering};\nuse std::sync::atomic::Ordering::SeqCst;\nuse std::sync::atomic::{AtomicU64, AtomicWaker};\n";
        let (out, n, skips) = loomify_imports(src);
        assert_eq!(n, 1);
        assert_eq!(skips.len(), 2);
        assert!(out.contains("use loom::sync::atomic::{AtomicBool, Ordering};"));
        assert!(out.contains("use std::sync::atomic::Ordering::SeqCst;"));
    }

    #[test]
    fn parse_counts_sums_test_results() {
        let out = "test result: ok. 12 passed; 0 failed; 0 ignored\ntest result: FAILED. 3 passed; 2 failed; 0 ignored\nnoise 99 passed\n";
        assert_eq!(parse_test_counts(out), (15, 2));
        assert_eq!(parse_test_counts("nothing"), (0, 0));
    }

    #[test]
    fn adopt_dry_run_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("rg-adopt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"adopt-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let src = "use std::sync::atomic::{AtomicBool, Ordering};\npub fn set(x: &AtomicBool) { x.store(true, Ordering::SeqCst); }\n";
        std::fs::write(dir.join("src/lib.rs"), src).unwrap();
        let (v, code) = adopt(&dir, &dir.join(".racegraph/config.toml"), false, None);
        assert_eq!(code, 0);
        assert_eq!(v["status"], "dry-run");
        assert_eq!(v["sites"].as_array().unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            src
        );
        assert!(!dir.join(".racegraph/config.toml").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// analyze: whole-crate static + dynamic analysis driven by the crate's own
// evidence sources.
//   Static : marked/unmarked ordering sites, ordering histogram, sync
//            groups by receiver expression, coverage gaps, suspicious
//            patterns, test/bench inventory. Syntactic, explicitly
//            heuristic: it proposes questions, never proves answers.
//   Dynamic: the crate's own `cargo test` suite as a mutant oracle
//            (single-site ordering deviations, in a copied tree), plus
//            configured protocol benches run at baseline. Native test
//            survivals are *experimental* evidence: a test suite that
//            cannot distinguish a mutant has said nothing about weak
//            schedules, and the report says so.
// ---------------------------------------------------------------------------

fn error_excerpt(out: &str) -> String {
    out.lines()
        .filter(|l| l.contains("error") || l.contains("panicked") || l.contains("FAILED"))
        .take(5)
        .collect::<Vec<_>>()
        .join(" | ")
        .chars()
        .take(600)
        .collect()
}

fn parse_test_counts(out: &str) -> (u64, u64) {
    let (mut passed, mut failed) = (0u64, 0u64);
    for line in out.lines() {
        if !line.contains("test result:") {
            continue;
        }
        for (word, acc) in [("passed", &mut passed), ("failed", &mut failed)] {
            if let Some(pos) = line.find(&format!(" {word}")) {
                if let Some(n) = line[..pos]
                    .rsplit(|c: char| !c.is_ascii_digit())
                    .find(|s| !s.is_empty())
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    *acc += n;
                }
            }
        }
    }
    (passed, failed)
}

fn run_cargo_test(cwd: &Path, manifest: &Path, timeout_s: u64) -> (bool, bool, u64, u64, String) {
    let prep = racegraph_engine::PreparedRun {
        program: "cargo".to_string(),
        args: vec![
            "test".to_string(),
            "--manifest-path".to_string(),
            manifest.to_string_lossy().to_string(),
        ],
        env: Default::default(),
        cwd: cwd.to_path_buf(),
        limits: Limits {
            wall_timeout_s: timeout_s,
            max_cases: 0,
            max_steps: 0,
        },
    };
    let raw = run_prepared(&prep);
    let combined = format!("{}\n{}", raw.stdout, raw.stderr);
    let (passed, failed) = parse_test_counts(&combined);
    (raw.success, raw.timed_out, passed, failed, combined)
}

#[derive(Clone, Copy)]
pub struct AnalyzeOpts {
    pub max_mutants: usize,
    pub timeout_s: u64,
    pub run_tests: bool,
    pub run_benches: bool,
}

/// Full static + dynamic analysis of one crate. Returns (json, exit_code):
/// 0 baseline tests pass, 1 baseline tests fail, 2 inconclusive (no tests),
/// 3 configuration/manifest error.
pub fn analyze(
    root: &Path,
    config_path: &Path,
    store_root: &Path,
    opts: AnalyzeOpts,
) -> (serde_json::Value, i32) {
    let root_manifest = root.join("Cargo.toml");
    if !root_manifest.exists() && !config_path.exists() {
        return (
            json!({"status": "no-manifest-or-config", "root": root.display().to_string()}),
            3,
        );
    }
    let cfg_exists = config_path.exists();
    let cfg: Config = if cfg_exists {
        match std::fs::read_to_string(config_path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
        {
            Some(c) => c,
            None => {
                return (
                    json!({"status": "bad-config", "config": config_path.display().to_string()}),
                    3,
                )
            }
        }
    } else {
        let mut c = default_config();
        c.sites = vec![];
        c.harnesses = vec![];
        c.benchmarks = vec![];
        c
    };
    let package = cfg
        .targets
        .first()
        .map(|t| t.package.clone())
        .unwrap_or_else(|| "adopted".to_string());
    let source_roots: Vec<String> = cfg
        .targets
        .first()
        .map(|t| t.source_roots.clone())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| vec!["src".to_string()]);

    // ---- static pass ----
    let mut files: Vec<PathBuf> = Vec::new();
    for sr in &source_roots {
        for base in [root.join(sr), root.join("fixtures").join(&package).join(sr)] {
            if base.is_file() {
                files.push(base);
            } else if base.exists() {
                collect_rs_files(&base, &mut files);
            }
        }
    }
    files.sort();
    files.dedup();
    // Test files contribute to inventory only.
    let mut test_files: Vec<PathBuf> = Vec::new();
    for base in [
        root.join("tests"),
        root.join("fixtures").join(&package).join("tests"),
    ] {
        if base.exists() {
            collect_rs_files(&base, &mut test_files);
        }
    }

    let cfg_kind_by_id: std::collections::HashMap<String, racegraph_core::OpKind> = cfg
        .sites
        .iter()
        .map(|s| (s.id.clone(), kind_of(s)))
        .collect();
    let mut marked_json = Vec::new();
    let mut unmarked_json = Vec::new();
    let mut by_ordering: std::collections::BTreeMap<String, usize> = Default::default();
    let mut sync_groups: std::collections::BTreeMap<String, Vec<serde_json::Value>> =
        Default::default();
    let mut findings: Vec<serde_json::Value> = Vec::new();
    let mut test_fns = 0usize;
    let mut loom_models = 0usize;

    let count_invent = |text: &str, tf: &mut usize, lm: &mut usize| {
        *tf += text.matches("#[test]").count();
        *lm += text.matches("loom::model").count();
    };

    for f in files.iter().chain(test_files.iter()) {
        if let Ok(text) = std::fs::read_to_string(f) {
            count_invent(&text, &mut test_fns, &mut loom_models);
        }
    }

    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        let rel = f
            .strip_prefix(root)
            .unwrap_or(f)
            .to_string_lossy()
            .replace('\\', "/");
        if let Ok(markers) =
            racegraph_source::discover_markers(&rel, &text, racegraph_core::OpKind::Load)
        {
            for m in &markers {
                let kind = cfg_kind_by_id.get(&m.id).copied().unwrap_or(m.kind);
                *by_ordering
                    .entry(m.default_order.name().to_string())
                    .or_default() += 1;
                if m.default_order == racegraph_core::Ordering::SeqCst {
                    findings.push(json!({"kind": "seqcst-candidate", "site": m.id, "path": rel, "line": m.line,
                        "note": "SeqCst may be stronger than needed; trial-weaken with optimize and bench before believing either way"}));
                }
                sync_groups
                    .entry(format!("{rel} (marked)"))
                    .or_default()
                    .push(
                        json!({"site": m.id, "ordering": m.default_order.name(), "line": m.line}),
                    );
                marked_json.push(json!({"id": m.id, "path": rel, "line": m.line,
                    "kind": kind_label(kind), "current": m.default_order.name(),
                    "configured": cfg_kind_by_id.contains_key(&m.id)}));
            }
        }
        let scan = racegraph_source::discover_ordering_sites(&rel, &text);
        let mut file_relaxed_store = false;
        let mut file_relaxed_load = false;
        for s in &scan.sites {
            *by_ordering.entry(s.current.name().to_string()).or_default() += 1;
            if s.current == racegraph_core::Ordering::SeqCst {
                let kindf = if s.kind == racegraph_core::OpKind::CasFailure {
                    "cas-failure-seqcst"
                } else {
                    "seqcst-candidate"
                };
                findings.push(json!({"kind": kindf, "site": s.id, "path": rel, "line": s.line,
                    "note": if kindf == "cas-failure-seqcst" {
                        "CAS failure does not synchronize unless data is consumed on the failure path"
                    } else {
                        "unmarked SeqCst: adopt it, then trial-weaken under model + bench evidence"
                    }}));
            }
            if s.kind == racegraph_core::OpKind::Store
                && s.current == racegraph_core::Ordering::Relaxed
            {
                file_relaxed_store = true;
            }
            if s.kind == racegraph_core::OpKind::Load
                && s.current == racegraph_core::Ordering::Relaxed
            {
                file_relaxed_load = true;
            }
            let group = match &s.receiver {
                Some(r) => format!("{rel} :: {r}"),
                None => format!("{rel} :: ?"),
            };
            sync_groups.entry(group).or_default().push(
                json!({"site": s.id, "ordering": s.current.name(), "method": s.method, "line": s.line}),
            );
            unmarked_json.push(json!({"id": s.id, "path": rel, "line": s.line,
                "kind": kind_label(s.kind), "current": s.current.name(),
                "method": s.method, "receiver": s.receiver}));
        }
        if file_relaxed_store && file_relaxed_load {
            findings.push(json!({"kind": "relaxed-publication-suspect", "path": rel,
                "note": "Relaxed store and Relaxed load in one file: if they publish/consume the same data, the flag pair needs Release/Acquire (heuristic, review manually)"}));
        }
    }

    // Benchmark inventory.
    let mut criterion_benches: Vec<String> = Vec::new();
    for base in [
        root.join("benches"),
        root.join("fixtures").join(&package).join("benches"),
    ] {
        let mut bf = Vec::new();
        if base.exists() {
            collect_rs_files(&base, &mut bf);
        }
        criterion_benches.extend(bf.iter().map(|p| p.display().to_string()));
    }
    let manifest_text = std::fs::read_to_string(&root_manifest).unwrap_or_default();
    let fixture_manifest = root.join("fixtures").join(&package).join("Cargo.toml");
    let manifest_text2 = std::fs::read_to_string(&fixture_manifest).unwrap_or_default();
    let mentions_criterion =
        manifest_text.contains("criterion") || manifest_text2.contains("criterion");

    // ---- dynamic pass ----
    let run = Run {
        id: run_id(),
        schema_version: SCHEMA_VERSION,
        cli_version: env!("CARGO_PKG_VERSION").into(),
        repository_fingerprint: repository_fingerprint(&cfg, root),
        policy_mode: cfg.policy.mode.clone(),
        status: "analysis".into(),
        candidate_ids: vec![],
    };
    let mut baseline_json = json!({"status": "skipped"});
    let mut mutants_json: Vec<serde_json::Value> = Vec::new();
    let (mut m_detected, mut m_survived, mut m_invalid, mut m_error) = (0u64, 0u64, 0u64, 0u64);
    let mut benches_json: Vec<serde_json::Value> = Vec::new();
    let mut exit_code: i32 = 0;

    if opts.run_tests {
        if cfg_exists && !cfg.sites.is_empty() {
            let session = CheckSession::new(root, &cfg, &run.id, "analyze");
            let defaults = session.defaults();
            let _ = session.apply(&defaults);
            let (ok, timed_out, passed, failed, out_c) =
                run_cargo_test(session.tree(), &session.manifest.clone(), opts.timeout_s);
            baseline_json = json!({"status": if timed_out { "timeout" } else if ok { "pass" } else { "fail" },
                "passed": passed, "failed": failed, "method": "native test suite (cargo test)",
                "evidence": "experimental: native executions sample few schedules", "error_excerpt": error_excerpt(&out_c)});
            if !ok {
                exit_code = if timed_out { 2 } else { 1 };
            } else if passed == 0 {
                exit_code = 2;
            }
            if ok {
                // Single-site ordering mutants vs the crate's own tests.
                let mut mutants: Vec<(
                    String,
                    racegraph_core::Ordering,
                    std::collections::BTreeMap<String, racegraph_core::Ordering>,
                )> = Vec::new();
                for site in &cfg.sites {
                    let base = defaults
                        .get(&site.id)
                        .copied()
                        .unwrap_or(racegraph_core::Ordering::SeqCst);
                    for alt in site
                        .allowed
                        .iter()
                        .filter_map(|a| racegraph_core::Ordering::from_name(a))
                        .filter(|a| *a != base)
                    {
                        let mut m = defaults.clone();
                        m.insert(site.id.clone(), alt);
                        mutants.push((site.id.clone(), alt, m));
                    }
                }
                mutants.truncate(opts.max_mutants);
                for (site_id, alt, assignments) in &mutants {
                    let _ = session.apply(assignments);
                    let (ok2, to2, p2, f2, out2) =
                        run_cargo_test(session.tree(), &session.manifest.clone(), opts.timeout_s);
                    let class = if out2.contains("could not compile") || out2.contains("error[E") {
                        m_invalid += 1;
                        "invalid"
                    } else if to2 {
                        m_error += 1;
                        "error"
                    } else if !ok2 || f2 > 0 {
                        m_detected += 1;
                        "detected"
                    } else if p2 > 0 {
                        m_survived += 1;
                        "survived"
                    } else {
                        m_error += 1;
                        "error"
                    };
                    mutants_json.push(json!({"site": site_id, "ordering": alt.name(),
                        "classification": class, "passed": p2, "failed": f2}));
                }
                // Restore baseline tree before benches.
                let _ = session.apply(&defaults);
                if opts.run_benches {
                    let baseline_cand = racegraph_search::make_candidate(
                        "baseline".into(),
                        "baseline".into(),
                        defaults.clone(),
                    );
                    for b in &cfg.benchmarks {
                        let profile = b
                            .profiles
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "default".to_string());
                        match build_bench_for(&session, &baseline_cand, "analyze", b) {
                            Some(bin) => {
                                let spec = racegraph_bench::BenchSpec {
                                    profile: profile.clone(),
                                    trials: 5,
                                    ops_per_trial: b.ops_per_trial,
                                    min_samples: 1,
                                    max_samples: 5,
                                    seed: cfg.search.seed,
                                };
                                match racegraph_bench::run_binary_consistent(&bin, &spec) {
                                    Ok(samples) => benches_json.push(json!({
                                        "id": b.id, "profile": profile, "status": "measured",
                                        "samples": samples.len(),
                                        "median_throughput_ops_s": racegraph_bench::median_throughput_of(&samples),
                                        "note": "baseline only, exploratory (5 trials); use bench/optimize for paired decisions"})),
                                    Err(e) => benches_json.push(json!({
                                        "id": b.id, "profile": profile, "status": "inconclusive", "reason": e})),
                                }
                            }
                            None => benches_json.push(json!({
                                "id": b.id, "profile": profile, "status": "build-failed"})),
                        }
                    }
                }
            }
        } else {
            // No configured sites: baseline on the original tree only.
            let manifest = if root_manifest.exists() {
                root_manifest.clone()
            } else {
                fixture_manifest.clone()
            };
            let (ok, timed_out, passed, failed, out_c) =
                run_cargo_test(root, &manifest, opts.timeout_s);
            baseline_json = json!({"status": if timed_out { "timeout" } else if ok { "pass" } else { "fail" },
                "passed": passed, "failed": failed, "method": "native test suite (cargo test)",
                "evidence": "experimental: native executions sample few schedules",
                "note": "no configured sites: mutant analysis skipped, run adopt first", "error_excerpt": error_excerpt(&out_c)});
            if !ok {
                exit_code = if timed_out { 2 } else { 1 };
            } else if passed == 0 {
                exit_code = 2;
            }
        }
    }

    let mut recommendations: Vec<String> = Vec::new();
    if !unmarked_json.is_empty() {
        recommendations.push(format!(
            "Bring {} unmarked ordering site(s) under control: cargo racegraph adopt --apply",
            unmarked_json.len()
        ));
    }
    if m_survived > 0 {
        if loom_models > 0 {
            recommendations.push(format!(
                "{m_survived} ordering mutant(s) survive your native test suite: tests alone cannot distinguish them; use audit/optimize against your loom harness for detection evidence"
            ));
        } else {
            recommendations.push(format!(
                "{m_survived} ordering mutant(s) survive your test suite: native tests do not distinguish them; add a loom harness for those sites before weakening anything"
            ));
        }
    }
    if findings
        .iter()
        .any(|f| f["kind"] == "relaxed-publication-suspect")
    {
        recommendations
            .push("Review Relaxed store/load pairs flagged as publication suspects".to_string());
    }
    if !criterion_benches.is_empty() && cfg.benchmarks.is_empty() {
        recommendations.push(format!(
            "Found {} bench file(s) that Racegraph cannot drive yet (Criterion-style): add a [[benchmarks]] protocol binary to get paired measurements",
            criterion_benches.len()
        ));
    }
    if test_fns == 0 {
        recommendations.push(
            "No tests found: dynamic evidence is impossible until a harness exists".to_string(),
        );
    }
    if marked_json.is_empty() && unmarked_json.is_empty() {
        recommendations.push("No atomic ordering sites found in the scanned roots".to_string());
    }

    let report = json!({
        "status": if exit_code == 0 { "ok" } else if exit_code == 1 { "baseline-failing" } else { "inconclusive" },
        "package": package,
        "configured": cfg_exists,
        "static": {
            "marked_sites": marked_json,
            "unmarked_sites": unmarked_json,
            "ordering_histogram": by_ordering,
            "sync_groups": sync_groups,
            "findings": findings,
            "inventory": {
                "test_functions": test_fns,
                "loom_models": loom_models,
                "criterion_bench_files": criterion_benches,
                "mentions_criterion": mentions_criterion,
                "configured_benchmarks": cfg.benchmarks.iter().map(|b| b.id.clone()).collect::<Vec<_>>(),
            },
            "note": "static findings are syntactic heuristics that propose questions; they are not proofs",
        },
        "dynamic": {
            "baseline_tests": baseline_json,
            "mutants": mutants_json,
            "mutant_summary": {"detected": m_detected, "survived": m_survived, "invalid": m_invalid, "error": m_error},
            "benches": benches_json,
            "note": "native test dynamics are experimental evidence; loom model evidence lives in check/optimize/audit",
        },
        "recommendations": recommendations,
    });
    let store = Store::new(store_root.to_path_buf());
    let _ = store.write_json(&format!("runs/{}/manifest.json", run.id), &run);
    let _ = store.write_json(&format!("runs/{}/analysis.json", run.id), &report);
    let mut out = report;
    out["run"] = json!(run.id);
    (out, exit_code)
}

// ---------------------------------------------------------------------------
// campaign: unattended multi-crate sweep. For each crate, in a scratch copy:
// adopt (dry, then apply) -> analyze (static + native test-suite mutants).
// No per-crate decisions are taken mid-run; the output is one aggregated
// report plus a triage queue of surviving weakenings for a human/agent to
// confirm with stronger oracles. Verdicts stay with the engines: campaign
// code never labels anything correct, it ranks what deserves a second look.
// ---------------------------------------------------------------------------

fn ordering_rank(name: &str) -> i32 {
    match name {
        "Relaxed" => 0,
        "Acquire" | "Release" => 1,
        "AcqRel" => 2,
        "SeqCst" => 3,
        _ => -1,
    }
}

/// Run a campaign over crate roots. Returns (json, exit_code).
pub fn campaign(
    workspace_root: &Path,
    store_root: &Path,
    crates: &[PathBuf],
    max_mutants: usize,
    timeout_s: u64,
) -> (serde_json::Value, i32) {
    if crates.is_empty() {
        return (json!({"status": "no-crates"}), 3);
    }
    let campaign_id = run_id();
    // Scratch copies must live outside this repo: inside a workspace,
    // cargo would claim them as members and refuse to build.
    let campaign_dir = std::env::temp_dir().join(format!(
        "racegraph-campaign-{}-{}",
        &campaign_id[4..12.min(campaign_id.len())],
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&campaign_dir);
    let harness_path = workspace_root.join("crates/racegraph-harness");
    let harness_canon = std::fs::canonicalize(&harness_path).ok();
    let harness_arg = harness_canon
        .as_deref()
        .filter(|d| d.join("Cargo.toml").exists());

    let mut per_crate: Vec<serde_json::Value> = Vec::new();
    let mut triage: Vec<serde_json::Value> = Vec::new();
    let (mut tot_sites, mut tot_detected, mut tot_survived, mut tot_ok) = (0u64, 0u64, 0u64, 0u64);

    for src in crates {
        let name = src
            .file_name()
            .map(|n| safe_segment(&n.to_string_lossy()))
            .unwrap_or_else(|| "crate".to_string());
        let work = campaign_dir.join(&name);
        let _ = std::fs::remove_dir_all(&work);
        if copy_package(src, &work).is_err() {
            per_crate.push(json!({"crate": name, "status": "copy-failed"}));
            continue;
        }
        let cfg_path = work.join(".racegraph/config.toml");
        let (dry, _) = adopt(&work, &cfg_path, false, harness_arg);
        let sites_found = dry["sites"].as_array().map(|a| a.len()).unwrap_or(0);
        tot_sites += sites_found as u64;
        if sites_found == 0 {
            per_crate.push(json!({"crate": name, "status": "no-sites",
                "already_marked": dry["already_marked"]}));
            continue;
        }
        let (applied, _acode) = adopt(&work, &cfg_path, true, harness_arg);
        let (report, _code) = analyze(
            &work,
            &cfg_path,
            &work.join(".racegraph"),
            AnalyzeOpts {
                max_mutants,
                timeout_s,
                run_tests: true,
                run_benches: false,
            },
        );
        let baseline = report["dynamic"]["baseline_tests"].clone();
        let summary = report["dynamic"]["mutant_summary"].clone();
        tot_detected += summary["detected"].as_u64().unwrap_or(0);
        tot_survived += summary["survived"].as_u64().unwrap_or(0);
        if baseline["status"] == "pass" {
            tot_ok += 1;
        }
        // Surviving weakenings go to the triage queue.
        let current: std::collections::HashMap<String, String> = report["static"]["marked_sites"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| {
                        Some((
                            s["id"].as_str()?.to_string(),
                            s["current"].as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(mutants) = report["dynamic"]["mutants"].as_array() {
            for m in mutants {
                if m["classification"] != "survived" {
                    continue;
                }
                let (Some(site), Some(to)) = (m["site"].as_str(), m["ordering"].as_str()) else {
                    continue;
                };
                let from = current.get(site).map(|s| s.as_str()).unwrap_or("?");
                let (rf, rt) = (ordering_rank(from), ordering_rank(to));
                let direction = if rt < rf {
                    "weakening"
                } else if rt == rf {
                    "lateral"
                } else {
                    "strengthening"
                };
                if direction != "strengthening" {
                    triage.push(json!({"crate": name, "site": site, "from": from, "to": to,
                        "direction": direction,
                        "oracle": "native test suite (experimental)",
                        "next": "confirm with a loom harness before believing it"}));
                }
            }
        }
        per_crate.push(json!({
            "crate": name,
            "adopt": applied["status"],
            "sites": sites_found,
            "baseline_tests": baseline["status"],
            "baseline_passed": baseline["passed"],
            "mutant_summary": summary,
            "analyze_run": report["run"],
        }));
    }

    triage.sort_by(|a, b| {
        a["crate"]
            .as_str()
            .unwrap_or("")
            .cmp(b["crate"].as_str().unwrap_or(""))
            .then(
                a["site"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["site"].as_str().unwrap_or("")),
            )
    });
    let report = json!({
        "campaign": campaign_id,
        "status": if tot_ok > 0 { "ok" } else { "inconclusive" },
        "totals": {"crates": crates.len(), "sites": tot_sites,
                   "mutants_detected": tot_detected, "mutants_survived": tot_survived,
                   "crates_baseline_pass": tot_ok},
        "crates": per_crate,
        "triage_queue": triage,
        "note": "survivals are native-test evidence only; nothing here is a correctness verdict",
    });
    let store = Store::new(store_root.to_path_buf());
    let _ = store.write_json(&format!("campaign/{campaign_id}/campaign.json"), &report);
    (report, if tot_ok > 0 { 0 } else { 2 })
}
