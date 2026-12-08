# Campaign mode: unattended multi-crate sweeps

Run `run-c04648b5…`, 2026-12-08. One command, no per-crate decisions:

```sh
cargo racegraph campaign \
  --crate /tmp/rg-corpus/spin --crate /tmp/rg-corpus/once_cell \
  --crate /tmp/rg-corpus/triple_buffer --crate /tmp/rg-corpus/rtrb \
  --max-mutants 8
```

For each crate, in a scratch copy outside any workspace: `adopt`
(discover sites, insert markers, deps, loomify, config) → `analyze`
(static inventory + the crate's own `cargo test` as baseline and as
single-site-mutant oracle) → aggregate. The output is a report plus a
**triage queue** of surviving weakenings. Nothing in a campaign is a
correctness verdict; survivals are routed to stronger oracles.

## Result (4 crates, 118 production ordering sites, 7m36s wall)

| Crate | Commit | Sites | Baseline tests | Mutants (cap 8) |
|---|---|---|---|---|
| spin | `9ad6b8c` | 59 | 79 pass | 0 detected / 8 survived |
| once_cell | `80fe900` | 31 | 118 pass | 0 / 8 |
| triple_buffer | `7a52ce2` | 7 | 15 pass | 0 / 8 |
| rtrb | `778c018` | 21 | 64 pass | 0 / 8 |

**Headline: the native test suites of four mature concurrency crates
detected 0 of 32 ordering mutants.** That is the campaign's most valuable
output — a measured statement about oracle blindness, per crate, rather
than an anecdote. Native tests sample too few schedules on too-strong
hardware to distinguish Acquire from Relaxed; they are a build/smoke gate
for ordering work, never evidence of correctness.

## Triage queue (11 items) — manual review outcome

Every top item is a *false candidate* on inspection, which is the system
working as designed (queue ≠ recommendation):

* `triple_buffer::publish` AcqRel→{Relaxed, Acquire, Release}: refuted by
  upstream's own comment documenting why both directions are required.
* `spin::FairMutex` lock CAS Acquire→Relaxed: removes the lock's acquire
  edge; protected data would have no happens-before from the previous
  unlock.
* `once_cell` initialize/is_initialized Release/Acquire→Relaxed: the
  crate's documented publication contract ("side-effects of the setter
  are visible after `get` returns").
* `rtrb` drop refcount Release→Relaxed: the classic Arc-drop shape;
  prior accesses must happen-before the final destructor.

The correct next step for any queue item a maintainer still likes is a
loom harness (the queue says so per item). Two were already settled that
way in the tokio exercises in this repo.

## What it took to run unattended on arbitrary crates

Found and fixed by campaign failures, in order: scratch copies inside a
workspace are claimed as members (use temp dir); relative harness path
deps break in copied trees (absolute when outside); dangling submodule
symlinks aborted copies (skip); test-module atomics got markers their
scope cannot see (test code is now excluded from discovery — sites went
148 → 118); production child modules have the same macro-scope problem
(markers are now emitted fully qualified, no import needed). A campaign
that cannot survive contact with four ordinary crates is a demo; now it
can, and each failure mode above is a regression test or a documented rule.

## Where the value is, and is not

Is: repeatable, unattended evidence production at corpus scale — site
inventories, per-crate detective power of existing tests, and a ranked
queue — with an LLM or human doing only triage and invariant-writing.
Is not: discovery of optimizations by itself, correctness proof, or a
substitute for model checking. Mutant sampling is capped per crate
(`--max-mutants`, discovery order), so queue composition is a sample,
not a census.

## Next scale step (not yet built)

Per-candidate rebuilds dominate cost. The designed fix is runtime
ordering dispatch for screening (one built test binary, assignments via
environment, parallel direct execution), with patched builds reserved
for confirmation — plus pairwise/random coverage strategies so case
count grows sub-exponentially in site count. Until then, campaign cost
scales as ~1 incremental `cargo test` per mutant.
