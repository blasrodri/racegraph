# Racegraph

Make concurrency visible. Explore alternatives. Find the fastest implementation that satisfies the stated correctness contract within an explicitly supported verification model.

Local-first Rust concurrency development laboratory (v0.1 preview). See `~/Downloads/racegraph-spec.md` for the full contract.

> This is an exploratory laboratory, not a verified optimizer. No candidate is presented as safe/proven unless a qualified weak-memory backend completes the bounded check (see spec §4.3).
>
> See [REVIEW.md](REVIEW.md) for an adversarial audit: exact scope (what it can and cannot do), evidence-semantics limits, and measured performance.

## Quick start

```sh
cargo install --path crates/cargo-racegraph  # provides `cargo-racegraph`; also runnable as `cargo racegraph` when installed
cargo run -p cargo-racegraph -- adopt --path path/to/your-crate            # discover ordering sites (dry-run)
cargo run -p cargo-racegraph -- adopt --path path/to/your-crate --apply    # markers + deps + config + harness skeleton
cargo run -p cargo-racegraph -- analyze --path path/to/your-crate          # static scan + your tests vs ordering mutants + benches
cargo run -p cargo-racegraph -- doctor
cargo run -p cargo-racegraph -- init
cargo run -p cargo-racegraph -- inspect --target queue
cargo run -p cargo-racegraph -- check --target queue --engine loom --format json
cargo run -p cargo-racegraph -- optimize --target queue --max-candidates 9 --format json
cargo run -p cargo-racegraph -- diff --candidate c-0
```

Exit codes: `0` policy passed, `1` counterexample/regression, `2` inconclusive/unsupported, `3` config/build failure, `130` interrupted (see spec §3.2).

## Workspace

| Crate | Role |
|---|---|
| `cargo-racegraph` | CLI, exit codes, config, commands |
| `racegraph-core` | domain types, canonical hashing, policy |
| `racegraph-source` | marker parsing, patch generation |
| `racegraph-harness` | `rg_order!` facade, invariants |
| `racegraph-engine` | Loom adapter, outcome normalization |
| `racegraph-search` | deterministic enumeration / coordinate-beam |
| `racegraph-bench` | timing protocol, bootstrap stats |
| `racegraph-graph` | typed events/edges, witness slicing |
| `racegraph-store` | atomic artifacts, content addressing |
| `racegraph-web` | Ordering Map / witness HTML, report exporter |
| `fixtures/queue-example` | original lost-update fixture |

## Evidence

Every check reports `outcome/method/coverage/obligations/qualification`. `qualified_bounded` appears only with a qualified backend; Loom-only results are `model_limited`. See spec §4 for the full contract.

Benchmarks now visualize their own decision: `bench` prints an ASCII forest bar and writes a standalone HTML report plus raw paired samples under `.racegraph/runs/<run>/benchmarks/`. The report plots the median change and confidence interval against both 0% and the configured practical-effect threshold, and retains every paired trial as evidence rather than hiding it behind a summary.
