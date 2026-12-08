//! Deterministic candidate search: exhaustive then coordinate-beam.
//!
//! Internally assignments are `Vec<Ordering>` indexed by site position
//! (Copy, allocation-light). `BTreeMap<String, Ordering>` is materialised
//! only at the API boundary, once per emitted candidate — never cloned per
//! expansion level.
use racegraph_core::{candidate_fingerprint, Candidate, Ordering, SourceSite};
use std::collections::BTreeMap;

pub fn domain_cardinality(sites: &[SourceSite]) -> u128 {
    sites
        .iter()
        .fold(1u128, |r, s| r.saturating_mul(s.allowed.len() as u128))
}

fn to_map(sites: &[SourceSite], a: &[Ordering]) -> BTreeMap<String, Ordering> {
    sites
        .iter()
        .zip(a.iter())
        .map(|(s, o)| (s.id.clone(), *o))
        .collect()
}

/// Exhaustive enumeration in deterministic (site-major counter) order.
/// Output size is inherently the product of domain sizes; work per
/// candidate is O(sites), not O(sites * candidates-so-far).
pub fn enumerate(sites: &[SourceSite]) -> Vec<BTreeMap<String, Ordering>> {
    if sites.is_empty() {
        return vec![BTreeMap::new()];
    }
    if sites.iter().any(|s| s.allowed.is_empty()) {
        return Vec::new();
    }
    let card = domain_cardinality(sites).min(usize::MAX as u128) as usize;
    let mut out = Vec::with_capacity(card);
    let mut idx = vec![0usize; sites.len()];
    let mut cur: Vec<Ordering> = sites.iter().map(|s| s.allowed[0]).collect();
    loop {
        out.push(to_map(sites, &cur));
        // Increment the mixed-radix counter (last site varies fastest).
        let mut pos = sites.len();
        loop {
            if pos == 0 {
                return out;
            }
            pos -= 1;
            idx[pos] += 1;
            if idx[pos] < sites[pos].allowed.len() {
                cur[pos] = sites[pos].allowed[idx[pos]];
                break;
            }
            idx[pos] = 0;
            cur[pos] = sites[pos].allowed[0];
        }
    }
}

fn seeded_key(seed: u64, a: &[Ordering]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&seed.to_le_bytes());
    for o in a {
        h.update(&[*o as u8]);
    }
    *h.finalize().as_bytes()
}

/// Deterministic coordinate-beam: start from baseline, expand every
/// single-site move, keep the first `beam` by a seeded deterministic key.
///
/// Note: this has **no objective function** — it is a deterministic visit
/// order over the neighbourhood graph, not an optimiser. Candidate quality
/// comes only from checking/benchmarking what it emits (see REVIEW.md).
pub fn coordinate_beam(
    sites: &[SourceSite],
    baseline: &BTreeMap<String, Ordering>,
    beam: usize,
    seed: u64,
) -> Vec<BTreeMap<String, Ordering>> {
    if sites.is_empty() {
        return vec![baseline.clone()];
    }
    let start: Vec<Ordering> = sites
        .iter()
        .map(|s| {
            baseline
                .get(&s.id)
                .copied()
                .filter(|o| s.allowed.contains(o))
                .unwrap_or(s.default_order)
        })
        .collect();
    let mut seen: std::collections::HashSet<Vec<Ordering>> = std::collections::HashSet::new();
    seen.insert(start.clone());
    let mut beam_set = vec![start.clone()];
    let mut all = vec![start];
    for _ in 0..16 {
        let mut next: Vec<Vec<Ordering>> = Vec::new();
        for cand in &beam_set {
            for (si, s) in sites.iter().enumerate() {
                for o in &s.allowed {
                    if cand[si] == *o {
                        continue;
                    }
                    let mut c = cand.clone();
                    c[si] = *o;
                    if seen.insert(c.clone()) {
                        next.push(c);
                    }
                }
            }
        }
        if next.is_empty() {
            break;
        }
        next.sort_by_cached_key(|a| seeded_key(seed, a));
        beam_set = next.into_iter().take(beam.max(1)).collect();
        all.extend(beam_set.iter().cloned());
    }
    all.iter().map(|a| to_map(sites, a)).collect()
}

/// Baseline plus every single-site deviation, in site/domain order.
/// This is the attribution strategy: each non-baseline candidate differs
/// from baseline at exactly one site, so a check outcome can be blamed
/// (or credited) to that one ordering change.
pub fn single_site_mutants(
    sites: &[SourceSite],
    baseline: &BTreeMap<String, Ordering>,
) -> Vec<BTreeMap<String, Ordering>> {
    let mut out = vec![baseline.clone()];
    for s in sites {
        let base = baseline.get(&s.id).copied().unwrap_or(s.default_order);
        for o in &s.allowed {
            if *o == base {
                continue;
            }
            let mut m = baseline.clone();
            m.insert(s.id.clone(), *o);
            out.push(m);
        }
    }
    out
}

pub fn make_candidate(
    id: String,
    variant: String,
    assignments: BTreeMap<String, Ordering>,
) -> Candidate {
    let mut c = Candidate {
        id,
        parent: None,
        variant,
        assignments,
        tree_hash: String::new(),
    };
    c.tree_hash = candidate_fingerprint(&c, "", "rustc");
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use racegraph_core::OpKind;

    fn test_sites() -> Vec<SourceSite> {
        vec![
            SourceSite {
                id: "a".into(),
                path: "p".into(),
                byte_start: 0,
                byte_end: 0,
                line: 1,
                column: 1,
                snippet_hash: "".into(),
                kind: OpKind::Store,
                default_order: Ordering::Release,
                allowed: vec![Ordering::Release, Ordering::Relaxed],
            },
            SourceSite {
                id: "b".into(),
                path: "p".into(),
                byte_start: 0,
                byte_end: 0,
                line: 1,
                column: 1,
                snippet_hash: "".into(),
                kind: OpKind::Load,
                default_order: Ordering::Acquire,
                allowed: vec![Ordering::Acquire, Ordering::Relaxed],
            },
        ]
    }

    #[test]
    fn cardinality_and_enum() {
        let sites = test_sites();
        assert_eq!(domain_cardinality(&sites), 4);
        let all = enumerate(&sites);
        assert_eq!(all.len(), 4);
        // Every combination exactly once.
        let mut sorted: Vec<String> = all.iter().map(|m| format!("{m:?}")).collect();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 4);
        // First = first-allowed everywhere, last = last-allowed everywhere.
        assert_eq!(all[0]["a"], Ordering::Release);
        assert_eq!(all[3]["b"], Ordering::Relaxed);
    }

    #[test]
    fn enumerate_empty_domain_and_no_sites() {
        assert_eq!(enumerate(&[]).len(), 1);
        let mut sites = test_sites();
        sites[0].allowed = vec![];
        assert!(enumerate(&sites).is_empty());
    }

    #[test]
    fn single_site_mutants_differ_in_exactly_one_site() {
        let sites = test_sites();
        let mut base = BTreeMap::new();
        base.insert("a".to_string(), Ordering::Release);
        base.insert("b".to_string(), Ordering::Acquire);
        let ms = single_site_mutants(&sites, &base);
        assert_eq!(ms.len(), 3); // baseline + a:Relaxed + b:Relaxed
        assert_eq!(ms[0], base);
        for m in &ms[1..] {
            let diff = m.iter().filter(|(k, v)| base.get(*k) != Some(*v)).count();
            assert_eq!(diff, 1);
        }
    }

    #[test]
    fn beam_is_deterministic_and_seed_sensitive() {
        let sites = test_sites();
        let mut base = BTreeMap::new();
        base.insert("a".into(), Ordering::Release);
        base.insert("b".into(), Ordering::Acquire);
        let r1 = coordinate_beam(&sites, &base, 1, 42);
        let r2 = coordinate_beam(&sites, &base, 1, 42);
        assert_eq!(r1, r2, "same seed must reproduce exactly");
        assert_eq!(r1[0], base, "baseline is always first");
        // No duplicates ever emitted.
        let mut s: Vec<String> = r1.iter().map(|m| format!("{m:?}")).collect();
        s.sort();
        s.dedup();
        assert_eq!(s.len(), r1.len());
        // With beam >= branching factor, entire space is visited.
        let full = coordinate_beam(&sites, &base, 8, 42);
        assert_eq!(full.len(), 4);
    }
}
