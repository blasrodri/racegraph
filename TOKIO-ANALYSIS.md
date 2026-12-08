# Racegraph on tokio (second run, real tree)

Date: 2026-12-08 · Target: tokio @ `feddb7f71e17f7506df1119f9be10f8fdff78ca6`
Working copy: `/tmp/rg-tokio` (scratch; nothing under `tokio/` was left with
candidate orderings applied) · First run: `fixtures/tokio-trylock-fixture/FINDING.md`

This time nothing was vendored or hand-marked. Racegraph operated on the
actual tokio checkout, and the dynamic oracle for the deep dive was
**tokio's own loom test suite**, not a harness written for the occasion.

## Static sweep (whole `tokio` crate, `adopt` dry-run)

380 Rust files, **416 unmarked ordering sites** found
(150 Relaxed, 102 Acquire, 79 SeqCst, 44 AcqRel, 41 Release;
2 ambiguous, 0 already-marked). Calibration: raw `grep` sees 97 `SeqCst`
tokens; the scanner attributes 79 to atomic calls (the rest are imports,
comments, and non-call contexts). Known undercount: orderings passed as
function parameters (e.g. `State::load(cell, order)`) carry no literal and
are invisible to a syntactic scanner.

Densest files: `sync/notify.rs` (29), `runtime/scheduler/multi_thread/queue.rs`
(22), `runtime/park.rs` (21), `sync/broadcast.rs` (21), `sync/batch_semaphore.rs`
(19), `sync/mpsc/chan.rs` (19). `SeqCst` concentrates in the parking state
machines (`runtime/park.rs` 21, `multi_thread/park.rs` 14) and in test code.
`idle.rs`'s 4 SeqCst sites carry comments documenting why SeqCst is load-bearing
there (Dekker-style pairing) — a case where Loom, being SC-leaning, must not be
trusted to bless a weakening.

Scanner bug found and fixed by this sweep: multi-line method chains
(`self\n .locked\n .compare_exchange(...)`, tokio's house style) were invisible
— 77 sites (339 → 416), including the entire TryLock CAS from the first run.

## Deep dive: `sync::oneshot` state bits (8 sites)

Scoped via config source root `tokio/src/sync/oneshot.rs`; `adopt --apply`
inserted the 8 markers and deps. The oracle is tokio's own
`loom_oneshot` suite (7 loom models), run by Racegraph as a `loom-lib-test`
harness (`RUSTFLAGS=--cfg loom`, completion =
pinned cargo marker `test result: ok`, never exit code alone).
Baseline (code as written upstream): **Completed / model_limited**.

Single-site mutant sweep from the true upstream baseline
(strategy `single-site`, 28 deviations, jobs=3, 54 s):

| Site (upstream) | Surviving deviations | Rejected deviations |
|---|---|---|
| `set_complete.load` (Relaxed) | Acquire, SeqCst (strengthenings) | — |
| `set_complete.cas.success` (AcqRel) | SeqCst only | Relaxed, Acquire, Release |
| `set_complete.cas.failure` (Acquire) | **Relaxed**, SeqCst | — |
| `set_rx_task` fetch_or (AcqRel) | SeqCst only | Relaxed, Acquire, Release |
| `unset_rx_task` fetch_and (AcqRel) | **Relaxed, Acquire, Release**, SeqCst | — |
| `set_closed` fetch_or (Acquire) | AcqRel, SeqCst | Relaxed, Release |
| `set_tx_task` fetch_or (AcqRel) | **Release**, SeqCst | Relaxed, Acquire |
| `unset_tx_task` fetch_and (AcqRel) | **Relaxed, Acquire, Release**, SeqCst | — |

19 completed, 10 counterexamples. Read as minimal-ordering evidence:
`set_complete` really needs both directions; `set_closed` needs the Acquire
its comment claims; `set_tx_task` needs Release but not Acquire; the CAS
failure in the `set_complete` loop does not need Acquire (the successful
retry acquires). Both `unset_*_task` bit-clears survive every weakening —
plausibly because each usage's acquire responsibility is discharged by a
neighbouring operation (`set_rx_task` re-acquires before value consumption;
`set_closed`'s modification-order argument guards the drop path). That last
sentence is manual reasoning, not model output.

**Combined candidate** (failure→Relaxed, both unsets→Relaxed,
`set_tx_task`→Release): passes the loom suite through Racegraph, passes it
directly at `LOOM_MAX_PREEMPTIONS=3`, and passes tokio's native
`sync_oneshot` tests (22). Performance was **not** measured for oneshot (no
protocol bench was built); on AArch64 these orderings differ by one barrier
flavour on RMW instructions, so any gain would be small and needs a
contended oneshot ping-pong bench to claim.

## Evidence boundaries

* Model-limited throughout: Loom, bounded, `LOOM_MAX_PREEMPTIONS=1` for the
  sweep (3 for the combined check). Not weak-memory qualification.
* Single-site survival was composed only after an explicit combined check.
* The abandoned first sweep (run `run-feba6d83…`) measured deviations from a
  fabricated all-SeqCst baseline — a Racegraph bug, since fixed
  (`source_defaults`). Its numbers should be disregarded; the table above is
  from the corrected run `run-af9302b8…`.

## Racegraph gaps this run exposed (all fixed unless noted)

1. Multi-line method chains invisible to the scanner (77 sites on tokio).
2. `optimize` baseline was hard-coded all-SeqCst instead of source defaults —
   silently wrong attribution on any non-SeqCst codebase.
3. The harness contract could not express "the crate's own loom tests":
   added harness `env`, `terminal_marker`, and `loom-lib-test` kind.
4. `rg_order` import insertion split `//!` module docs (122 × E0753).
5. Bare imported variants (`SeqCst`) would break on patch to unimported
   variants; insertions are now fully qualified.
6. Empty `[[sites]]`-less configs failed to parse; a dev-dependency counted
   as satisfying the loom feature. Workspace-subdir crates still need a
   hand-relocated config (repo-root vs crate-root paths) — open.

## Deep dive 2: `sync::Notify` (29 sites)

Method as for oneshot: scoped `adopt --apply`, baseline against tokio's own
`loom_notify` suite (9 models), then all 70 single-site deviations.
At `LOOM_MAX_PREEMPTIONS=1` only **2 of 70** were rejected
(`store_release` Release→Relaxed; one `poll_notified` Acquire load→Relaxed),
run `run-e745627b…`, 1m41s at jobs=3. Six representative survivors also
passed at bound 3. Baseline cost by bound: 0.78 s (2), ~6 s (3), ~44 s (4),
~4 m (5) — roughly ×7 per preemption, so oracle strength is a budget dial,
not a boolean.

**But the survivors were mostly oracle blindness, not slack.** Tokio's loom
tests assert wake/no-wake behaviour; none publishes a payload *through* the
notification. Adding one such test (Relaxed store 42 → `notify_one()` →
`notified().await` → assert 42) changes the picture immediately:

| Mutant | stock `loom_notify` | + publication test |
|---|---|---|
| all sites → Relaxed | (not run in sweep) | **rejected** (0.01 s) |
| `notify_with_strategy.cas.success` AcqRel→Relaxed | survived (bound 3) | **rejected** |
| `poll_notified.cas.success` AcqRel→Relaxed | survived (bound 3) | **rejected** |
| `inner_notify_waiters.store` Release→Relaxed | survived | survived |
| `lock_waiter_list.load` Acquire→Relaxed | survived | survived |
| `notified.load` Acquire→Relaxed | survived | survived |
| `notify_locked.cas.success` AcqRel→Relaxed | survived | survived |
| `notify_locked.store` Release→Relaxed | survived | survived |
| `poll_notified.load` Acquire→Relaxed | survived | survived |

Interpretation: the two permit-path CAS operations carry Notify's
release/acquire publication edge and are minimal as written. The remaining
survivors sit on paths where the waiter-list `Mutex` plausibly provides the
happens-before edge instead (locked notifications, entry-point loads that
are rechecked under stronger operations) — weakening candidates only in the
weak sense that neither loom suite refutes them at bound ≤3 with this new
invariant; no claim is made for them. Lessons, in order of generality: a
surviving mutant measures the oracle before it measures the code; one
payload-publication invariant is worth more than raising the preemption
bound; and single-site sweeps on stock suites should always be reported
with a sensitivity control (here: all-Relaxed must fail) before any table
is believed.
