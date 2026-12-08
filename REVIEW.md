# Racegraph — adversarial review

Scope of this review: every crate in the workspace (14 crates, ~6,000 lines
of Rust) plus the `queue-example` fixture, read against
`~/Downloads/racegraph-spec.md` (v0.1, 2026-12-07). Claims below marked
**[measured]** were reproduced in this session; the rest are direct code
readings (file + symbol given). Optimizations listed in §6 are implemented
and verified; everything else is an open finding.

---

## 1. What this actually is

A local CLI that, for **hand-marked atomic ordering sites** in one Rust
package, enumerates ordering assignments, compiles each variant in a copied
tree, runs one Loom harness per variant, and classifies the result as
`Completed/ModelLimited`, `Counterexample/Rejected`, or
`Error|Unsupported|Cancelled/Inconclusive`. It additionally has a native
paired-trial benchmark path, a mutation-audit classifier, an artifact store
under `.racegraph/runs/`, and several HTML renderers that no command fully
serves yet.

That is a legitimate v0.1 preview of the spec's M1+M3. It is **not** an
optimizer and **not** a verifier, and several surfaces imply more than that.

## 2. Scope: what it can and cannot do

### CAN (verified end-to-end)

| Capability | Evidence |
|---|---|
| Discover `rg_order!("id", Ordering::X)` sites and patch the ordering token | `racegraph-source::discover_markers`, `generate_patch`; fixture run rejects 5/9 assignments **[measured]** |
| Enumerate all assignments for small domains (≤100), check each under Loom | `commands::optimize` → `run_optimize`; 9 candidates in ~11–14 s **[measured]** |
| Reject assignments that break the harness invariant *under Loom's model* | `SeqCst/Relaxed`, `Release/Relaxed`, all `Relaxed/*` rejected on the publication fixture **[measured]** |
| Refuse to call Loom results qualified: central policy caps at `ModelLimited` | `racegraph-core::evaluate_qualification`; backends cannot self-qualify |
| Distinguish timeout / filtered / missing-marker / unsupported from pass | `racegraph-engine::normalize_run` (marker-required, exit code alone never passes) |
| Paired native benchmarks with checksum validation and bootstrap CI | `racegraph-bench::run_paired`, `commands::bench` **[measured]** |
| Mutation audit with an honest conditional detection rate (exclusions listed, no fake 0.0) | `racegraph-audit::Audit`; fixture: 5/8 detected **[measured]** |
| Persist runs/candidates/checks/witnesses as JSON artifacts | `racegraph-store`, `.racegraph/runs/<id>/` |

### CANNOT (structural — no configuration enables these)

1. **Verify weak-memory correctness.** The only wired backend is Loom,
   whose model omits load-buffering/store-buffering executions — precisely
   the outcomes that make weakening `SeqCst → Relaxed` unsafe on AArch64.
   `QualifiedBounded` is **unreachable**: no qualified backend exists
   (`doctor` reports GenMC "unsupported"; the RustMC adapter crate exists
   but no command ever calls it, and the `--engine` flag is ignored in
   `main.rs`). A `Completed` here means "Loom found no counterexample in
   this bounded harness," nothing more.
2. **Touch any atomic the developer didn't mark.** No discovery of plain
   `.load(Ordering::…)` calls, no mutation inside dependencies, macros, or
   generated code. Unmarked = invisible, so a "search" only covers sites
   someone already suspected.
3. **Mutate CAS pairs, fences, or RMW forms distinctly.** Site *kind* is
   guessed from a config string (`"store-ordering"` vs anything-else →
   Load) in `commands::kind_of`. There is no per-marker operation kind, no
   CAS success/failure pair handling, no fence sites in practice. The
   marker macro (`rg_order!`) carries no kind at all, so a mislabeled
   config silently gives a site the wrong legal domain.
4. **Optimize.** There is no objective feedback loop: `coordinate_beam`
   ranks by a seeded hash of the assignment (previously: lexicographic
   string sort where `seed` was literally a no-op tuple element). Nothing
   prunes by check results, benchmarks only the survivors, or stops early.
   `optimize` = "enumerate then check everything sequentially." The
   Frontier recommendation runs inside one `bench` call over a *single*
   candidate with qualification hard-coded to `"ModelLimited"`
   (`commands::bench`) — it never sees the check results, so a candidate
   Loom rejected can still be "recommended" by invoking `bench` directly.
5. **Produce a real execution graph.** Loom emits no structured trace;
   `build_summary_graph` builds a *derived summary* (one event per site +
   the failed invariant), now at least from the candidate's actual sites
   instead of a hardcoded publication script. There are no genuine
   reads-from/modification-order edges anywhere in the system. Spec §8.2's
   Execution Graph does not exist; §8.1's Ordering Map exists as an HTML
   table function (`racegraph-web::render_ordering_map`) that no CLI path
   renders with real run data (`open` prints a placeholder; there is no
   server despite the crate doc saying "local API").
6. **Benchmark contention.** The only bench binary is single-threaded
   publish/consume in one thread. It measures uncontended ordering cost at
   ~50 µs/trial (spec §9.4 wants ~1 s/trial) — timer noise dominates:
   two consecutive runs gave CI-high of 0.0007 and 0.15 **[measured]**.
   On x86-64 most ordering weakenings emit identical code anyway; nothing
   here would ever detect a real ordering cost win.
7. **Handle more than the first target / first package shape.**
   `--target` is ignored almost everywhere (`target: _` in `main.rs`);
   manifests are resolved by a hardcoded `fixtures/queue-example` probe;
   site files are found by heuristic path guessing (`resolve_site_file`).
   External path dependencies, workspaces with the target not at the
   probed locations, or multiple targets do not work.
8. **Replay.** `replay` re-runs the harness and compares a fingerprint of
   the *first 4 KiB of cargo output* — cargo/compiler chatter included —
   so "matched" is fragile and meaningless across machines. Loom has no
   replay token; the note in the output says so, which is honest, but the
   command name oversells it.

### Half-built surfaces (present, reachable, but stubs)

| Command / crate | Reality |
|---|---|
| `open` | Prints a string; no HTTP server, no loopback bind (spec §3.2/§7.3 unimplemented) |
| `compare` | Always prints "incomparable", exit 0 |
| `report` | Emits one audit row from the first observation only |
| `diff` | Lists `site -> Ordering`; not a unified diff, no stale-fingerprint check (spec §3.2) |
| `explain` | Assembly class computed as `classify_assembly("", "")` → always `Identical` |
| `corpus run` | Returns a plan; executes nothing (by design, but that's all it will ever do today) |
| `racegraph-profile` | `probe_perf()` is unavailable on every platform; assembly metrics never fed real listings |
| `racegraph-web` sync map / witness renderers | Unit-tested, never invoked by any command with real data |
| `racegraph-harness::Harness` | Invariant exercise tracking exists but no harness uses it — see §3.3 |
| `--budget`, `--verbose`, `max_threads/max_steps/max_preemptions/max_cases` | Parsed/stored, never enforced or passed to Loom (no `LOOM_MAX_*` env). Bounds in artifacts are decorative. |

## 3. Challenge: where the evidence semantics are weaker than they look

### 3.1 "Any panic = counterexample" and "marker = pass"
`normalize_run` greps combined stdout/stderr: `panicked at` anywhere ⇒
counterexample against the *first* required invariant, whatever actually
panicked (an unwrap in setup, OOM abort, a bug in test plumbing). Conversely,
any run that prints `RACEGRAPH_COMPLETED` and doesn't panic marks **every**
required invariant as `pass`, whether or not its assertion was ever reached
— spec §4.2 requires exercised-vs-vacuous tracking, and the machinery for it
(`racegraph-harness::Harness`) is dead code. `explored_cases` is a count of
`println!` markers, not a Loom-reported permutation count; a harness that
prints the marker once outside `loom::model` reports "1 case completed."

### 3.2 Failure fingerprinting over cargo chatter
The witness fingerprint hashes candidate + first 4 KiB of raw output. That
prefix includes cargo's "Compiling …" lines with absolute temp paths, so
the same failure fingerprints differently across runs/machines. Replay
matching inherits this.

### 3.3 Baseline is not necessarily your code (fixed)
`check`, `bench` and `audit` used to fabricate the baseline as all-`SeqCst`
(or `candidates[0]`, i.e. whatever the config lists first). If your source
says `Release`, the "baseline" being gated and benchmarked against was a
different program. Now derived from the source's actual marker defaults
(`CheckSession::defaults`), and audit locates the baseline candidate by
matching those defaults.

### 3.4 Silent degradation → false passes (fixed, but instructive)
Two compounding examples, both **[measured]** this session:
- A config file that exists but fails to parse used to fall back *silently*
  to the bundled fixture config (`load_config`), so a typo made the tool
  check the wrong target entirely and exit 0. Now: exit 3 with the parse
  error, and semantic validation gates config-using commands.
- If marker discovery finds nothing for a configured site, patching used to
  no-op and every candidate re-tested the unpatched baseline — all
  "Completed." A lexer fix initially re-introduced exactly this (see §6);
  sessions now fail closed with `Error` when any configured site is
  undiscovered (`CheckSession::missing`).

### 3.5 Exit codes lied (fixed)
`check` returned 0 for `Outcome::Error` (harness never ran); `optimize`
returned 0 whenever ≥1 candidate was generated, even if all were rejected
or errored. Now aligned to spec §3.2: `Error/Cancelled/Exhausted/Unsupported`
⇒ 2; `optimize` ⇒ 0 only with at least one `Completed` candidate.

### 3.6 Identity/fingerprint fabrications (fixed)
`repository_fingerprint` was `hash_str("workspace")` for every repo;
candidate `tree_hash` was a hash of the assignments' `Debug` string, not of
any tree; `candidate_fingerprint` ignores source content entirely. So
cache/reproducibility claims built on them were void. Now:
repository fingerprint = hash(config + site source bytes); session
`tree_hash` = hash of the patched file bytes. `candidate_fingerprint`
still doesn't cover harness/toolchain/dependency state — do not build a
result cache on it yet.

### 3.7 Bench integrity gaps
- The work checksum was the *final value* (42) independent of `ops`, so a
  binary doing 1 op or losing every update but the last validated
  identically. Now accumulates every consumed value; expected
  `42·ops + Σ profile bytes` (`racegraph_bench::fixture_checksum`). **[fixed]**
- Trial order "randomization" used `LCG % 2` — the low bit of that LCG
  strictly alternates, so the order was a deterministic ABAB pattern.
  Bootstrap resampling used the same low-quality bits. Both now use high
  bits (`lcg_next`). **[fixed]**
- Still open: `hardware_fingerprint` is `arch-os-family` — it cannot
  distinguish the machines spec §9.3 cares about, so cross-machine
  comparability gating is fictional. `warmup_s`, `threads`, `sample_s`
  from config are ignored. No held-out confirmation set (spec §9.4), so
  selection over many candidates would be winner's-curse noise even with
  a real workload.

### 3.8 Security-relevant items
- **Corpus fetch RCE (fixed):** `git clone <url>` accepted `ext::sh -c …`
  URLs, which git executes as a shell command. `CorpusRecipe::validate`
  now allowlists transports (`https/http/ssh/git/file`, SCP-like, local
  paths) and rejects any `::` scheme. The license check remains
  name-existence only (misses `LICENSE.md` etc.) — treat it as a presence
  smoke check, not license verification.
- **Path traversal via ids (fixed):** user-supplied run/candidate ids were
  interpolated into temp/store paths and sliced as `&run[4..12]` (panics
  on short/non-ASCII input, and `../` escaped the store). Ids are now
  sanitized segments (`safe_segment`). Store `write_json` relative paths
  are still internal-only; don't expose them to input.
- **`--offline` was overridden (fixed):** adapters forced
  `CARGO_NET_OFFLINE=false` on child cargo processes, silently
  re-enabling network in copied-tree builds. Now inherits caller env.
- Still open: temp trees are predictable paths under `$TMPDIR` containing
  a full copy of your source (spec §6.2 wants private dirs, symlink-escape
  rejection, no secrets copied); `copy_package` follows no symlink policy
  and copies everything except `target/.git/.racegraph` — including any
  `.env` in the tree. Building a copied tree runs its build scripts/tests
  with your full user privileges (documented in the spec; there is no
  sandbox despite temp isolation). `run_prepared` kills only the direct
  child on timeout, not the process group — a hung test binary can
  outlive the "timeout" (both engine crates share this ~200-line
  duplicated runner).
- HTML renderers escape most user content, but `render_ordering_map`
  interpolates `c.id` unescaped. IDs are internal today; fix before any
  of this renders artifact-supplied data.

### 3.9 Panics on adversarial/ordinary input (all fixed, all **[measured]**)
- `discover_markers` panicked on any non-ASCII byte before a marker
  (byte-index slicing of `&str`), matched markers inside comments,
  strings, and longer identifiers (`my_rg_order!`), and errored the whole
  file in those cases. Rewritten as a byte lexer that skips
  comments/strings/raw-strings/char literals and requires identifier
  boundaries. It is still not a Rust parser — `syn` (already a workspace
  dependency, previously unused by this crate) remains the right
  long-term implementation for macro-generated or attribute-wrapped code.
- `witness_fingerprint` panicked when raw output had a multi-byte char
  straddling byte 4096 (`&raw[..4096]`).
- `median(vec![])` and `paired_change` with a zero baseline panicked.
- `validate_patch` returned `true` unconditionally (its own comment
  admitted it). Now actually masks and compares both texts outside the
  spans and checks patched orderings against each site's domain.

### 3.10 Spec conformance gaps worth naming
- No negative controls / litmus fixtures beyond publication (§11.1 lists
  12; 1 exists, plus a lost-update counter that no harness runs under
  Loom — its markers `counter.count.*` aren't even in the default config).
- No compile-gate stage classification: a candidate whose ordering is
  illegal for the op (e.g. `Release` load slipped in via a config whose
  `allowed` list is wrong — config `allowed` is never intersected with
  `legal_domain`) fails as a cargo error in the harness run and normalizes
  to `Error`, indistinguishable from infra failure.
- Artifacts deviate from §7: no `events.jsonl`, no `patch.diff`, no
  `blobs/`, no run timestamps; `Run` lacks most required fields; raw logs
  unbounded (a `log` truncation variable was computed and dropped).
- `atomic_write` had no fsync and a colliding temp name
  (pid + hash of *length*); concurrent same-length writes could clobber.
  Fixed (unique counter + content hash, fsync before rename), and
  `blob_hash` no longer lossy-decodes UTF-8 before hashing.

## 4. Performance architecture: where the time actually went

Per candidate, the old pipeline did: copy the **entire workspace** →
discover markers once *per configured site* (re-reading and re-patching
the same file, O(sites × file)) → `cargo test` with a **fresh `target/`
(rebuilding every dependency)** → delete the tree. Measured baseline:
15.0 s for 3 candidates, 45.9 s user CPU — i.e. ~5 s and ~15 CPU-seconds
of mostly serde/loom recompilation *per candidate*. Search/stats code had
its own quadratic habits (clone-pyramid enumeration; a beam sort whose
comparator rebuilt two format strings per comparison; 10,000 bootstrap
resamples each allocating a Vec and fully sorting it just for a median;
JSON-value-based hashing with cloned maps per candidate).

## 5. What "done" should mean before trusting this on real code

Ranked by leverage:

1. **A qualified or at least weak-memory-aware backend wired in**
   (GenMC/RustMC spike per spec §4.5), with `--engine` honored. Until
   then every "survivor" needs manual weak-memory review — position the
   tool as a *rejection* engine (finds bad assignments) and regression
   guard, not a finder of safe weakenings.
2. **Exercised-invariant evidence**: harness-registered invariants with
   per-invariant pass/fail/not-exercised from structured markers, not
   stdout grep. Negative-control fixtures proving each invariant can fail.
3. **Real bounds plumbing**: pass Loom limits via env, record limit-hits
   truthfully; treat `max_cases` truncation as `Exhausted/Inconclusive`.
4. **Syn-based discovery** with operation-kind inference (load/store/RMW/
   CAS-pair/fence) so domains are per-marker facts, not config strings;
   intersect config `allowed` with the legal domain and error otherwise.
5. **Search with feedback**: prune on rejection only for ranking (never
   for correctness claims), benchmark survivors only, held-out
   confirmation trials; result cache keyed on a fingerprint that actually
   covers source+harness+toolchain+limits.
6. **A contended, multi-threaded bench profile** with ~1 s trials,
   threads/warmup honored, and a real hardware fingerprint; assembly
   diff fed by actual `cargo asm`/objdump output.
7. **Process hygiene**: process-group kill, bounded output capture,
   one shared runner implementation (engine/rustmc duplication removed),
   `--locked`/offline-respecting builds, private (0700) temp dirs,
   symlink policy in the copy, secret-file exclusions.
8. **Parallelism that pays**: `--jobs` now runs per-worker reused trees,
   but each worker still pays one full dependency build (~5 s CPU-heavy
   seconds), so it only wins when Loom exploration dominates (long
   harnesses), not on this fixture (9 candidates: 14.1 s @ jobs=1 vs
   10.9 s @ jobs=3 at 3× the CPU). The real fix is build-once/run-many:
   `cargo test --no-run` per candidate (serialized, incremental), then
   execute test *binaries* in parallel outside Cargo's target-dir lock.

## 6. Implemented in this pass (verified)

**Heavy optimization**
- `CheckSession` (`commands.rs`): one copied tree + persistent Cargo
  target per worker, pristine originals in memory, per-file single
  discovery+patch. Marginal cost ≈0.7 s/candidate (was ≈5 s).
  3 candidates: **15.0 s → 8.7 s**; 9 candidates ≈14 s sequential
  (extrapolated old ≈45 s), 10.9 s @ `--jobs 3` **[measured]**.
  The one regression this introduced mid-pass (lexer balked at
  `use …::rg_order;`, silently testing unpatched code) is fixed and
  regression-tested; sessions fail closed on undiscovered sites.
- `--jobs` wired through (was parsed and discarded): round-robin
  work-stealing partition over per-worker sessions, order-preserving
  results.
- `enumerate`: mixed-radix counter, O(sites) per candidate
  (3⁹: 12.9 ms → 7.6 ms; gap grows with site count). `coordinate_beam`:
  index-vector assignments, `HashSet<Vec<Ordering>>` dedupe,
  `sort_by_cached_key` on a seeded blake3 key (seed now functional).
- `median`: O(n) `select_nth_unstable` (100k: 4.13 ms → 0.18 ms, 23×).
  `bootstrap_ci`: one reusable buffer + O(n) medians (10.6 ms → 3.2 ms).
- Fingerprints: streamed length-prefixed blake3, zero JSON/clones.
  *Hash values changed* — pre-existing `.racegraph` artifacts won't
  fingerprint-match; acceptable pre-release, noted here deliberately.
- `generate_patch`: single forward pass (was per-site `replace_range`
  memmoves); `normalize_run`: no stdout+stderr concatenation for
  classification; unused direct deps dropped from 5 crates
  (`racegraph-source` no longer pulls `syn`/serde it never used).

**Correctness/honesty fixes** — everything marked [fixed] in §3, plus:
generalized witness summary graph (candidate's real sites); bench builds
in one session with binary snapshots (was two full copies + a no-op
`build_bench` stub); `replay` on the session path (no `&run[4..12]` panic
surface); `RG_KEEP_TREE=1` to retain patched trees for debugging.

**Verification:** `cargo test --workspace` — 89 tests, all passing;
`cargo clippy --workspace --all-targets` — 0 warnings; `cargo fmt`
applied. End-to-end: `check` (exit 0), `optimize` 9 candidates (4
Completed / 5 Rejected, matching the pre-change baseline on the shared
prefix), `audit` (detected 5, survived 3, rate 5/8), `bench` (ok,
`retain-baseline` — correctly unwilling to recommend on noise),
`diff` unknown candidate ⇒ exit 2, malformed `--config` ⇒ exit 3.
One unreproduced 15-minute `bench` stall was observed once (near-zero
CPU; rerun: 6.6 s) — consistent with a first-touch cargo index/lock wait
in a fresh tree; `--locked` plus the offline fix mitigate, but it is
recorded here as *observed once, cause unproven*.
