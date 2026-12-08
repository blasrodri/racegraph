# Finding: tokio `TryLock` does not need `SeqCst`

Date: 2026-12-08 · Tool: Racegraph (this repo) · Target: tokio @
`feddb7f71e17f7506df1119f9be10f8fdff78ca6`, file `tokio/src/util/try_lock.rs`
Proposed patch: [`upstream-candidate.patch`](upstream-candidate.patch)
Evidence runs: `run-a0301548…` (optimize), `run-f336c636…` (audit),
`run-778a649a…` (baseline check) under `.racegraph/runs/` at the repo root.

## The candidate

`TryLock` is tokio's internal spin try-lock. Its one production use is
guarding the shared I/O-time `Driver` in the multi-thread scheduler:
every parking worker tries to become the driver through it
(`runtime/scheduler/multi_thread/park.rs`). All three ordering sites are
`SeqCst` today. The minimally-ordered equivalent is the textbook lock
pairing:

| Site | Today | Candidate (c-34) |
|---|---|---|
| `trylock.cas.success` | SeqCst | **Acquire** |
| `trylock.cas.failure` | SeqCst | **Relaxed** |
| `trylock.unlock.store` | SeqCst | **Release** |

## Why it is correct (independent of any tool)

A lock needs exactly one synchronization edge: the unlocker's critical-
section writes must happen-before the next acquirer's reads. The unlock
`store(false, Release)` and a successful `compare_exchange(…, Acquire, …)`
that reads that `false` form a release–acquire pair on the same atomic,
which is precisely that edge. A *failed* CAS touches no protected data
(`try_lock` returns `None`), so it needs no ordering at all — `Relaxed`.
`SeqCst` additionally forces these operations into the global sequentially
consistent total order, which nothing here consumes: the only data under
the lock is the `Driver`, accessed solely under the lock, and unpark paths
never touch `TryLock`. (Tokio does have a genuine `SeqCst` need nearby —
the Dekker-style idle/notify protocol in `idle.rs`, whose comments
document it. That protocol orders on `idle::State`, not on this lock.)

## What Racegraph measured

**Exhaustive bounded model (Loom, qualification `model_limited`).** All
45 legal assignments (5 success × 3 failure × 3 unlock) checked against a
lost-update mutual-exclusion harness on the vendored source. The outcome
depends only on (success, unlock); failure ordering never mattered:

| CAS success \ unlock | SeqCst | Release | Relaxed |
|---|---|---|---|
| SeqCst | Completed | Completed | Counterexample |
| AcqRel | Completed | Completed | Counterexample |
| Acquire | Completed | Completed | Counterexample |
| Release | Counterexample | Counterexample | Counterexample |
| Relaxed | Counterexample | Counterexample | Counterexample |

18 completed, 27 counterexamples — exactly the boundary "success carries
acquire ∧ unlock carries release." Baseline passes; negative control
(all-Relaxed) fails.

**Audit.** 44 single-candidate mutants vs the as-written baseline:
27 detected, 17 survived, 0 excluded — detection rate 27/44. Every survivor
is a strictly-weaker-but-still-acquire/release assignment, i.e. the harness
is sensitive exactly where the semantics say it should be.

**Upstream cross-checks.** With the candidate applied to a real tokio
checkout: `rt_threaded` + `rt_basic` — 41 tests pass; tokio's own loom
scheduler test (`loom_multi_thread::yield_now`, `--cfg loom`,
`LOOM_MAX_PREEMPTIONS=1`) passes.

**Benchmarks (honest: neutral here).** Paired trials, candidate vs SeqCst
baseline, 2M ops/trial, Apple AArch64: contended (4 threads) medians
−1.6% / +2.4% / −1.1% over three runs, single-thread +0.1%; every CI
crosses zero and Racegraph's frontier correctly returns
**`retain-baseline`** — it does not recommend this on speed. Assembly
explains why: on AArch64 the unlock store is `stlrb` either way and the
CAS only changes `casalb` → `casab`; under contention the cost is the
cache-line transfer, not the ordering bits. The merge argument is
therefore ordering hygiene (weaker = fewer constraints for the compiler,
no gratuitous SeqCst coupling, matches how the rest of tokio writes
locks), with speed upside only plausible where SeqCst stores are
expensive (x86-64 lowers SeqCst stores to a locked `xchg`; not measured
here — no x86-64 target on this host).

## Evidence boundaries (what this does not establish)

* Loom is a bounded, sequentially-consistency-leaning model: qualification
  is `model_limited`, not a proof. The correctness claim rests on the
  release–acquire lock argument above; the model confirms the harness can
  *detect* weakening past that boundary, and that no interleaving it
  explores breaks the candidate.
* The harness models `TryLock` in isolation. The cross-atomic claim
  ("no caller needs this lock in the SeqCst total order") is manual code
  review of the three call sites, backed by tokio's own tests passing —
  not machine-checked.
* System-level performance impact in tokio is expected to be unmeasurable:
  this lock is taken on park/driver-handoff paths, not per-task.

## Bonus: two product gaps found by dogfooding

1. Loom can fail on permutation #1 before printing any completion marker;
   the normalizer classified those 27 real counterexamples as `Error`.
   Fixed in `racegraph-engine`/`racegraph-rustmc` (+ regression test).
2. The bench runner hardcoded `ops_per_trial = 20_000` and the manifest
   lookup hardcoded `fixtures/queue-example`; both generalized
   (`BenchmarkCfg.ops_per_trial`, `fixtures/<package>/Cargo.toml`).

## Postscript: reproduced through the new `adopt` path

This finding was originally produced with a fully hand-built fixture.
It has since been reproduced from a pristine, unintegrated copy of the
same tokio file using only: `adopt` (dry-run), `adopt --apply`, the
const-fn split adopt itself flagged, and writing this harness's
invariant — after which `optimize` returned the identical verdict
(18 completed / 27 counterexamples, Acquire/Relaxed/Release completed).
The mechanical integration (site discovery, marker insertion, loom
import aliasing, dependencies/feature, config) is now one command; the
invariant remains, by design, a human step.
