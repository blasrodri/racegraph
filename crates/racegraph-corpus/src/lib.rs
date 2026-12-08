//! Corpus recipes: pinned upstream sources for reproducible Racegraph runs.
//!
//! Implements the `CorpusRecipe` data model from racegraph-spec v0.2 §7.1
//! (field set) and the run-directory / API protocol of §§7.2–7.3:
//! versioned local JSON registry, explicit-opt-in `git clone` with full-commit
//! and license validation, and a `run()` staging stub that returns planned
//! (never executed) JSON. Network access always requires explicit opt-in;
//! no shell execution is performed — `git` is invoked with an argv array.
//!
//! # Example
//! ```no_run
//! use racegraph_corpus::{list, fetch, run, FetchOptions};
//! use std::path::Path;
//! let recipes = list(Path::new("registry.json"))?;
//! // read-only: errors unless the caller approves the network fetch
//! let fetched = fetch(&recipes[0], Path::new("cache"), &FetchOptions::allow_network())?;
//! let staged = run(&recipes[0], &fetched);
//! println!("{}", staged.to_json());
//! # Ok::<(), racegraph_corpus::CorpusError>(())
//! ```

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const REGISTRY_SCHEMA_VERSION: u32 = 1;
pub const STAGED_RUN_VERSION: u32 = 1;

/// How a corpus entry is meant to be evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum EvaluationMode {
    #[default]
    ModelLimited,
    QualifiedBounded,
    NativeBenchmark,
}

impl EvaluationMode {
    pub fn name(&self) -> &'static str {
        match self {
            EvaluationMode::ModelLimited => "model-limited",
            EvaluationMode::QualifiedBounded => "qualified-bounded",
            EvaluationMode::NativeBenchmark => "native-benchmark",
        }
    }
}

/// One pinned corpus entry (spec §7.1 `CorpusRecipe`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusRecipe {
    /// Upstream repository URL (`https://`, `git@`, `ssh://`, `file://`, or a
    /// local path). Must never start with `-` (argument-injection guard).
    pub upstream_url: String,
    /// Full 40-hex commit to check out.
    pub commit: String,
    /// Expected SPDX/license identifier (e.g. `MIT`, `Apache-2.0`).
    pub license: String,
    /// Repository-relative paths this corpus entry covers.
    pub source_scope: Vec<String>,
    /// Ordered argv commands to run (planned only; never executed by `run()`).
    pub commands: Vec<Vec<String>>,
    /// Pinned tool versions (e.g. `{"rustc": "1.97.1", "loom": "0.7"}`).
    pub tool_versions: BTreeMap<String, String>,
    /// Harness content hashes (name -> hex digest).
    pub harness_hashes: BTreeMap<String, String>,
    /// Patch/diff content hashes (name -> hex digest).
    pub patch_hashes: BTreeMap<String, String>,
    /// Workload ids this entry must be evaluated against.
    pub workload_ids: Vec<String>,
    /// Evaluation mode for this entry.
    #[serde(default)]
    pub evaluation_mode: EvaluationMode,
    /// Oracle reference (commit, tag, or artifact id used as the oracle).
    pub oracle_ref: String,
}

impl CorpusRecipe {
    /// Validate the recipe invariants that must hold before any fetch.
    pub fn validate(&self) -> Result<(), CorpusError> {
        if self.upstream_url.trim().is_empty() {
            return Err(CorpusError::InvalidRecipe(
                "upstream_url must not be empty".into(),
            ));
        }
        if self.upstream_url.starts_with('-') {
            return Err(CorpusError::InvalidRecipe(
                "upstream_url must not start with '-'".into(),
            ));
        }
        if !is_safe_upstream_url(&self.upstream_url) {
            return Err(CorpusError::InvalidRecipe(format!(
                "upstream_url uses a disallowed transport: {}",
                self.upstream_url
            )));
        }
        if !is_full_hex_commit(&self.commit) {
            return Err(CorpusError::InvalidRecipe(
                "commit must be a full 40-hex string".into(),
            ));
        }
        if self.license.trim().is_empty() {
            return Err(CorpusError::InvalidRecipe(
                "license must not be empty".into(),
            ));
        }
        if self.oracle_ref.trim().is_empty() {
            return Err(CorpusError::InvalidRecipe(
                "oracle_ref must not be empty".into(),
            ));
        }
        for entry in &self.source_scope {
            if !is_repo_relative(entry) {
                return Err(CorpusError::InvalidRecipe(format!(
                    "source_scope entry is not a safe repo-relative path: {entry}"
                )));
            }
        }
        for cmd in &self.commands {
            if cmd.is_empty() || cmd[0].is_empty() || cmd[0].starts_with('-') {
                return Err(CorpusError::InvalidRecipe(
                    "each command must be a non-empty argv array".into(),
                ));
            }
        }
        Ok(())
    }

    /// Stable content fingerprint (blake3 of canonical JSON).
    pub fn fingerprint(&self) -> String {
        let v = serde_json::json!({
            "upstream_url": self.upstream_url,
            "commit": self.commit,
            "license": self.license,
            "source_scope": self.source_scope,
            "commands": self.commands,
            "tool_versions": self.tool_versions,
            "harness_hashes": self.harness_hashes,
            "patch_hashes": self.patch_hashes,
            "workload_ids": self.workload_ids,
            "evaluation_mode": self.evaluation_mode.name(),
            "oracle_ref": self.oracle_ref,
        });
        blake3::hash(serde_json::to_string(&v).unwrap().as_bytes())
            .to_hex()
            .to_string()
    }
}

/// Errors from registry listing, validation, fetch, and staging.
#[derive(Debug, thiserror::Error)]
pub enum CorpusError {
    #[error("invalid registry: {0}")]
    InvalidRegistry(String),
    #[error("invalid corpus recipe: {0}")]
    InvalidRecipe(String),
    #[error("fetch requires explicit opt-in: set allow_network")]
    OptInRequired,
    #[error("git error: {0}")]
    Git(String),
    #[error("commit mismatch: expected {expected}, found {found}")]
    CommitMismatch { expected: String, found: String },
    #[error("license check failed: {0}")]
    LicenseMissing(String),
    #[error("io: {0}")]
    Io(String),
    #[error("json: {0}")]
    Json(String),
}

/// Git transports allowed for corpus fetch. Anything with a `::` scheme
/// (e.g. `ext::sh -c ...`, which git executes as a shell command) or any
/// other `scheme://` outside the allowlist is rejected: a registry entry
/// must never be able to turn `fetch` into arbitrary command execution.
fn is_safe_upstream_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if url.contains("::") {
        return false;
    }
    if let Some(pos) = url.find("://") {
        return matches!(&url[..pos], "https" | "http" | "ssh" | "git" | "file");
    }
    // SCP-like SSH (`git@host:path`) or a plain local path.
    true
}

fn is_full_hex_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_repo_relative(p: &str) -> bool {
    !p.is_empty()
        && !Path::new(p).is_absolute()
        && !p.starts_with('/')
        && !p.starts_with('\\')
        && p.split(['/', '\\']).all(|c| c != "..")
}

/// Options for `fetch`. Network clones happen only with explicit opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FetchOptions {
    /// Caller explicitly approved the network fetch for this recipe.
    pub allow_network: bool,
}

impl FetchOptions {
    pub fn new(allow_network: bool) -> Self {
        Self { allow_network }
    }
    /// Explicit opt-in (the only way to clone).
    pub fn allow_network() -> Self {
        Self {
            allow_network: true,
        }
    }
}

/// Result of a validated fetch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchedCorpus {
    pub recipe_fingerprint: String,
    pub path: PathBuf,
    pub commit: String,
    pub license: String,
    pub upstream_url: String,
}

/// Read the local corpus registry JSON (§7.2 on-disk artifact, versioned).
///
/// Accepts either a top-level array or an object
/// `{"schema_version": 1, "recipes": [...]}`. Every entry is validated;
/// unknown fields are ignored. Returns recipes in registry order.
pub fn list(registry_path: &Path) -> Result<Vec<CorpusRecipe>, CorpusError> {
    let raw = std::fs::read_to_string(registry_path).map_err(|e| CorpusError::Io(e.to_string()))?;
    let value: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| CorpusError::Json(e.to_string()))?;
    let recipes_json = match &value {
        serde_json::Value::Array(_) => value.clone(),
        serde_json::Value::Object(_) => {
            let schema = value.get("schema_version").and_then(|v| v.as_u64());
            if let Some(s) = schema {
                if s != u64::from(REGISTRY_SCHEMA_VERSION) {
                    return Err(CorpusError::InvalidRegistry(format!(
                        "unsupported registry schema_version: {s}"
                    )));
                }
            }
            value
                .get("recipes")
                .cloned()
                .ok_or_else(|| CorpusError::InvalidRegistry("missing 'recipes' key".into()))?
        }
        _ => {
            return Err(CorpusError::InvalidRegistry(
                "registry must be a JSON array or object".into(),
            ));
        }
    };
    let recipes: Vec<CorpusRecipe> =
        serde_json::from_value(recipes_json).map_err(|e| CorpusError::Json(e.to_string()))?;
    for recipe in &recipes {
        recipe.validate()?;
    }
    Ok(recipes)
}

/// Derive a safe cache directory name from the upstream URL.
pub fn cache_dir_name(upstream_url: &str) -> String {
    let trimmed = upstream_url.trim_end_matches(['/', '#']).trim();
    let last = trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("corpus")
        .trim_end_matches(".git");
    let safe: String = last
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if safe.is_empty() {
        "corpus".to_string()
    } else {
        safe
    }
}

fn git(args: &[&str], cwd: Option<&Path>) -> Result<String, CorpusError> {
    let mut cmd = Command::new("git");
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let out = cmd.output().map_err(|e| CorpusError::Git(e.to_string()))?;
    if !out.status.success() {
        return Err(CorpusError::Git(format!(
            "{}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// License file names searched (case-insensitive) under the checkout root.
const LICENSE_FILES: &[&str] = &[
    "license",
    "license-mit",
    "license-apache",
    "copyright",
    "notice",
];

fn validate_license(checkout: &Path, license: &str) -> Result<(), CorpusError> {
    for entry in std::fs::read_dir(checkout)
        .map_err(|e| CorpusError::Io(e.to_string()))?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if LICENSE_FILES.iter().any(|f| name == *f) {
            let meta = entry
                .metadata()
                .map_err(|e| CorpusError::Io(e.to_string()))?;
            if meta.len() > 0 && license.trim().len() > 2 {
                return Ok(());
            }
            return Err(CorpusError::LicenseMissing(format!(
                "license file '{}' present but empty",
                entry.file_name().to_string_lossy()
            )));
        }
    }
    Err(CorpusError::LicenseMissing(
        "no license file found in corpus checkout".into(),
    ))
}

/// Fetch a corpus recipe into `cache_dir` (§§7.2–7.3, explicit opt-in).
///
/// Validates the recipe, clones with `git` (argv array, no shell), checks out
/// the pinned full commit in detached-HEAD state, then verifies the checked
/// out commit and the presence of a non-empty license file. If the checkout
/// already exists it is reused only when its HEAD matches the pinned commit;
/// a mismatch is an error, never a silent re-clone. Without
/// `FetchOptions { allow_network: true }` this returns `OptInRequired` and
/// touches nothing.
pub fn fetch(
    recipe: &CorpusRecipe,
    cache_dir: &Path,
    opts: &FetchOptions,
) -> Result<FetchedCorpus, CorpusError> {
    if !opts.allow_network {
        return Err(CorpusError::OptInRequired);
    }
    recipe.validate()?;
    std::fs::create_dir_all(cache_dir).map_err(|e| CorpusError::Io(e.to_string()))?;

    let dest = cache_dir.join(cache_dir_name(&recipe.upstream_url));
    if dest.join(".git").exists() {
        // Reuse only on exact commit match.
        let head = git(&["rev-parse", "HEAD"], Some(&dest))?;
        if head.to_lowercase() != recipe.commit.to_lowercase() {
            return Err(CorpusError::CommitMismatch {
                expected: recipe.commit.clone(),
                found: head,
            });
        }
    } else {
        let url = recipe.upstream_url.clone();
        git(
            &[
                "clone",
                "--quiet",
                &url,
                dest.to_str()
                    .ok_or(CorpusError::Io("non-UTF8 destination".into()))?,
            ],
            None,
        )?;
        git(&["checkout", "--quiet", &recipe.commit], Some(&dest))?;
    }

    let head = git(&["rev-parse", "HEAD"], Some(&dest))?;
    if head.to_lowercase() != recipe.commit.to_lowercase() {
        return Err(CorpusError::CommitMismatch {
            expected: recipe.commit.clone(),
            found: head,
        });
    }
    validate_license(&dest, &recipe.license)?;

    Ok(FetchedCorpus {
        recipe_fingerprint: recipe.fingerprint(),
        path: dest,
        commit: recipe.commit.clone(),
        license: recipe.license.clone(),
        upstream_url: recipe.upstream_url.clone(),
    })
}

/// One planned stage in a staged run (stub: planned, never executed).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stage {
    pub name: String,
    /// Always `"planned"` while `run()` is a stub.
    pub status: String,
    pub commands: Vec<Vec<String>>,
}

/// Staged-run JSON (§7.2 artifact): what *would* run, nothing executed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedRun {
    pub schema_version: u32,
    pub stage: String,
    pub recipe_fingerprint: String,
    pub upstream_url: String,
    pub commit: String,
    pub license: String,
    pub checkout: PathBuf,
    pub evaluation_mode: String,
    pub workload_ids: Vec<String>,
    pub oracle_ref: String,
    pub tool_versions: BTreeMap<String, String>,
    pub stages: Vec<Stage>,
}

/// Stub `run()` for a fetched recipe: build the staging plan as JSON.
///
/// This intentionally executes nothing (spec §7.3: local-first, no
/// instruction in source/logs is trusted as a command). The returned value
/// serializes via [`StagedRun::to_json`] and can be dropped into a
/// `runs/<run-id>/manifest.json` (§7.2) by the caller.
pub fn run(recipe: &CorpusRecipe, fetched: &FetchedCorpus) -> StagedRun {
    let stage_names = ["fetch", "build", "check", "benchmark", "report"];
    let mut stages = Vec::new();
    for name in stage_names {
        stages.push(Stage {
            name: name.to_string(),
            status: "planned".to_string(),
            commands: if name == "check" {
                recipe.commands.clone()
            } else {
                Vec::new()
            },
        });
    }
    StagedRun {
        schema_version: STAGED_RUN_VERSION,
        stage: "staged".to_string(),
        recipe_fingerprint: fetched.recipe_fingerprint.clone(),
        upstream_url: recipe.upstream_url.clone(),
        commit: recipe.commit.clone(),
        license: recipe.license.clone(),
        checkout: fetched.path.clone(),
        evaluation_mode: recipe.evaluation_mode.name().to_string(),
        workload_ids: recipe.workload_ids.clone(),
        oracle_ref: recipe.oracle_ref.clone(),
        tool_versions: recipe.tool_versions.clone(),
        stages,
    }
}

impl StagedRun {
    /// Serialize the stage plan as pretty JSON (the stub's "staged JSON").
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("staged run is serializable")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn recipe() -> CorpusRecipe {
        let mut tv = BTreeMap::new();
        tv.insert("rustc".to_string(), "1.97.1".to_string());
        CorpusRecipe {
            upstream_url: "https://github.com/example/queue.git".to_string(),
            commit: "a".repeat(40),
            license: "MIT".to_string(),
            source_scope: vec!["src/queue.rs".to_string()],
            commands: vec![vec!["cargo".to_string(), "test".to_string()]],
            tool_versions: tv,
            harness_hashes: BTreeMap::new(),
            patch_hashes: BTreeMap::new(),
            workload_ids: vec!["spsc-1p1c".to_string()],
            evaluation_mode: EvaluationMode::ModelLimited,
            oracle_ref: "oracle-v1".to_string(),
        }
    }

    #[test]
    fn valid_recipe_passes() {
        assert!(recipe().validate().is_ok());
    }

    #[test]
    fn short_commit_rejected() {
        let mut r = recipe();
        r.commit = "abc123".to_string();
        assert!(matches!(r.validate(), Err(CorpusError::InvalidRecipe(_))));
    }

    #[test]
    fn ext_transport_rejected() {
        let mut r = recipe();
        r.upstream_url = "ext::sh -c 'id >&2'".to_string();
        assert!(r.validate().is_err());
        r.upstream_url = "fd::/tmp/x".to_string();
        assert!(r.validate().is_err());
        r.upstream_url = "ftp://example.com/repo.git".to_string();
        assert!(r.validate().is_err());
        r.upstream_url = "git@github.com:example/queue.git".to_string();
        assert!(r.validate().is_ok());
    }

    #[test]
    fn traversal_scope_rejected() {
        let mut r = recipe();
        r.source_scope = vec!["../escape".to_string()];
        assert!(r.validate().is_err());
    }

    #[test]
    fn empty_command_rejected() {
        let mut r = recipe();
        r.commands = vec![vec![]];
        assert!(r.validate().is_err());
    }

    #[test]
    fn fingerprint_is_stable() {
        assert_eq!(recipe().fingerprint(), recipe().fingerprint());
    }

    #[test]
    fn registry_array_roundtrip() {
        let r = recipe();
        let dir = std::env::temp_dir().join(format!("rg-corpus-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("registry.json");
        std::fs::write(&path, serde_json::to_string(&vec![r.clone()]).unwrap()).unwrap();
        let listed = list(&path).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].fingerprint(), r.fingerprint());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn registry_object_envelope() {
        let r = recipe();
        let dir = std::env::temp_dir().join(format!("rg-corpus-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("registry.json");
        let v = serde_json::json!({"schema_version": 1, "recipes": [r.clone()]});
        std::fs::write(&path, v.to_string()).unwrap();
        assert_eq!(list(&path).unwrap().len(), 1);
        let bad = serde_json::json!({"schema_version": 99, "recipes": []});
        std::fs::write(&path, bad.to_string()).unwrap();
        assert!(matches!(list(&path), Err(CorpusError::InvalidRegistry(_))));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fetch_requires_explicit_opt_in() {
        let r = recipe();
        let dir = std::env::temp_dir().join(format!("rg-corpus-opt-{}", std::process::id()));
        let err = fetch(&r, &dir, &FetchOptions::default()).unwrap_err();
        assert!(matches!(err, CorpusError::OptInRequired));
        assert!(!dir.join("queue").exists());
    }

    #[test]
    fn fetch_rejects_invalid_recipe_before_network() {
        let mut r = recipe();
        r.commit = "short".to_string();
        let dir = std::env::temp_dir().join(format!("rg-corpus-bad-{}", std::process::id()));
        let err = fetch(&r, &dir, &FetchOptions::allow_network()).unwrap_err();
        assert!(matches!(err, CorpusError::InvalidRecipe(_)));
    }

    #[test]
    fn run_stub_returns_planned_json_without_execution() {
        let r = recipe();
        let fetched = FetchedCorpus {
            recipe_fingerprint: r.fingerprint(),
            path: PathBuf::from("/cache/queue"),
            commit: r.commit.clone(),
            license: r.license.clone(),
            upstream_url: r.upstream_url.clone(),
        };
        let staged = run(&r, &fetched);
        assert_eq!(staged.stage, "staged");
        assert_eq!(staged.stages.len(), 5);
        assert!(staged.stages.iter().all(|s| s.status == "planned"));
        let json = staged.to_json();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["commit"], r.commit);
        assert_eq!(v["stages"][2]["status"], "planned");
    }

    #[test]
    fn cache_dir_name_is_safe() {
        assert_eq!(cache_dir_name("https://github.com/a/b.git"), "b");
        assert!(!cache_dir_name("https://github.com/a/b.git").contains('/'));
        assert!(!cache_dir_name("git@github.com:a/b.git").starts_with(':'));
    }

    #[test]
    fn local_clone_roundtrip_with_license_and_commit_check() {
        // Build a tiny local repo, then fetch it via opt-in.
        let base = std::env::temp_dir().join(format!("rg-corpus-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src-repo");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("LICENSE"), "MIT License\n").unwrap();
        git(&["init", "-q"], Some(&src)).unwrap();
        git(&["config", "user.email", "t@example.com"], Some(&src)).unwrap();
        git(&["config", "user.name", "t"], Some(&src)).unwrap();
        git(&["add", "-A"], Some(&src)).unwrap();
        git(&["commit", "-qm", "init"], Some(&src)).unwrap();
        let commit = git(&["rev-parse", "HEAD"], Some(&src)).unwrap();

        let mut r = recipe();
        r.upstream_url = src.to_str().unwrap().to_string();
        r.commit = commit.clone();
        let cache = base.join("cache");
        let fetched = fetch(&r, &cache, &FetchOptions::allow_network()).unwrap();
        assert_eq!(fetched.commit, commit);
        assert!(fetched.path.join("LICENSE").exists());
        // Reuse on matching commit works.
        let again = fetch(&r, &cache, &FetchOptions::allow_network()).unwrap();
        assert_eq!(again.path, fetched.path);
        // Wrong commit is an error, not a re-clone.
        r.commit = "b".repeat(40);
        let err = fetch(&r, &cache, &FetchOptions::allow_network()).unwrap_err();
        assert!(matches!(err, CorpusError::CommitMismatch { .. }));
        std::fs::remove_dir_all(&base).ok();
    }
}
