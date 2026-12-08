# racegraph-corpus

Corpus recipes for reproducible Racegraph runs (racegraph-spec v0.2 §§7.2–7.3).

- `CorpusRecipe` — pinned upstream URL, full commit, license, source scope,
  commands, tool versions, harness/patch hashes, workload IDs, evaluation
  mode, oracle ref.
- `list(registry_path)` — read the local versioned registry JSON (array or
  `{"schema_version": 1, "recipes": [...]}`); every entry is validated.
- `fetch(recipe, cache_dir, &FetchOptions)` — explicit-opt-in `git clone`,
  detached checkout of the pinned commit, HEAD + license-file verification.
  Without opt-in it returns `OptInRequired` and touches nothing.
- `run(recipe, fetched)` — staging stub: returns planned-only JSON, executes
  nothing.

Note: this crate is a standalone workspace member (the root workspace member
list is intentionally not edited by this crate). Test with:

```sh
cargo test --manifest-path crates/racegraph-corpus/Cargo.toml
```
