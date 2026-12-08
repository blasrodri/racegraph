//! Source catalog, marker parsing, patch generation and validation.
//! Uses byte spans; preserves formatting/comments outside exact replacement.
//!
//! The scanner is a small hand-written lexer, not a substring search: it
//! skips line/block comments, string/char literals and raw strings, requires
//! identifier boundaries around `rg_order`, and works on bytes throughout so
//! arbitrary UTF-8 source can never panic it. It is still *not* a full Rust
//! parser (macros that generate `rg_order!` calls are invisible); see
//! REVIEW.md for why `syn` with span support is the long-term answer.
use racegraph_core::{hash_str, OpKind, Ordering, SourceSite};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SourceError {
    #[error("duplicate site id: {0}")]
    Duplicate(String),
    #[error("nonliteral site id at byte {0}")]
    NonLiteral(usize),
    #[error("ambiguous marker")]
    Ambiguous,
    #[error("outside allowed roots: {0}")]
    OutsideRoot(String),
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Skip a `//` comment starting at `i` (which points at the first `/`).
fn skip_line_comment(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i] != b'\n' {
        i += 1;
    }
    i
}

/// Skip a nested `/* */` comment starting at `i`.
fn skip_block_comment(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0usize;
    while i < b.len() {
        if b[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if b[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    i
}

/// Skip a `"..."` string starting at the opening quote, honouring `\` escapes.
fn skip_string(b: &[u8], mut i: usize) -> usize {
    i += 1; // opening quote
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    i
}

/// Skip a raw string `r#"..."#` starting at the `r`. Returns None if `i`
/// does not start a raw string.
fn skip_raw_string(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'r') {
        return None;
    }
    let mut j = i + 1;
    let mut hashes = 0usize;
    while b.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    if b.get(j) != Some(&b'"') {
        return None;
    }
    j += 1;
    while j < b.len() {
        if b[j] == b'"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&b'#')) {
            return Some(j + 1 + hashes);
        }
        j += 1;
    }
    Some(j)
}

/// Skip a char literal `'x'` / `'\n'`. Lifetimes (`'a`) are not literals:
/// a `'` followed by an identifier char and no closing `'` soon after is a
/// lifetime and only the quote itself is consumed by the caller.
fn skip_char_literal(b: &[u8], i: usize) -> Option<usize> {
    let c = *b.get(i + 1)?;
    if c == b'\\' {
        // Escape sequence: '\n', '\u{...}', '\xNN', ...
        let mut j = i + 2;
        while j < b.len() && b[j] != b'\'' && b[j] != b'\n' {
            j += 1;
        }
        if b.get(j) == Some(&b'\'') {
            return Some(j + 1);
        }
        return None;
    }
    // Single char literal: quote must close 1..=4 bytes later (UTF-8 char).
    for len in 1..=4usize {
        if b.get(i + 1 + len) == Some(&b'\'') {
            return Some(i + 2 + len);
        }
    }
    None
}

/// Discover `rg_order!("site.id", Ordering)` markers in `source`.
/// Returns sites with byte spans covering the ordering *variant* token only
/// (e.g. `SeqCst`, not `Ordering::SeqCst`) so patches replace one token and
/// preserve the `Ordering::` prefix. Spans are absolute byte offsets.
pub fn discover_markers(
    path: &str,
    source: &str,
    kind_hint: OpKind,
) -> Result<Vec<SourceSite>, SourceError> {
    let b = source.as_bytes();
    let mut sites = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut line_start = 0usize;

    let skip_ws_from = |mut p: usize| -> usize {
        while p < b.len() && is_ws(b[p]) {
            p += 1;
        }
        p
    };

    while i < b.len() {
        match b[i] {
            b'\n' => {
                line += 1;
                line_start = i + 1;
                i += 1;
            }
            b'/' if b[i..].starts_with(b"//") => {
                i = skip_line_comment(b, i);
            }
            b'/' if b[i..].starts_with(b"/*") => {
                let end = skip_block_comment(b, i);
                let seg = &b[i..end];
                line += seg.iter().filter(|&&c| c == b'\n').count();
                if let Some(nl) = seg.iter().rposition(|&c| c == b'\n') {
                    line_start = i + nl + 1;
                }
                i = end;
            }
            b'"' => {
                let end = skip_string(b, i);
                line += b[i..end].iter().filter(|&&c| c == b'\n').count();
                i = end;
            }
            b'r' if skip_raw_string(b, i).is_some() && (i == 0 || !is_ident(b[i - 1])) => {
                let end = skip_raw_string(b, i).unwrap_or(i + 1);
                line += b[i..end].iter().filter(|&&c| c == b'\n').count();
                i = end;
            }
            b'\'' => match skip_char_literal(b, i) {
                Some(end) => i = end,
                None => i += 1, // lifetime
            },
            b'r' if b[i..].starts_with(b"rg_order")
                && (i == 0 || !is_ident(b[i - 1]))
                && b.get(i + 8).is_none_or(|&c| !is_ident(c)) =>
            {
                let mut p = skip_ws_from(i + 8);
                // Track newlines crossed by the parser so line stays exact.
                macro_rules! advance_to {
                    ($to:expr) => {{
                        let to = $to;
                        for k in i..to.min(b.len()) {
                            if b[k] == b'\n' {
                                line += 1;
                                line_start = k + 1;
                            }
                        }
                        to
                    }};
                }
                if b.get(p) != Some(&b'!') {
                    // Just the identifier (e.g. `use racegraph_harness::rg_order;`
                    // or a plain function named rg_order): not a marker.
                    i += 8;
                    continue;
                }
                p = skip_ws_from(p + 1);
                if b.get(p) != Some(&b'(') {
                    return Err(SourceError::Ambiguous);
                }
                p = skip_ws_from(p + 1);
                if b.get(p) != Some(&b'"') {
                    return Err(SourceError::NonLiteral(p));
                }
                let id_start = p + 1;
                let mut close = id_start;
                loop {
                    match b.get(close) {
                        Some(b'"') => break,
                        Some(b'\\') => close += 2,
                        Some(_) => close += 1,
                        None => return Err(SourceError::Ambiguous),
                    }
                }
                let id = source[id_start..close].to_string();
                p = skip_ws_from(close + 1);
                if b.get(p) != Some(&b',') {
                    return Err(SourceError::Ambiguous);
                }
                p = skip_ws_from(p + 1);
                // Accept a bare variant, `Ordering::Variant`, or any longer
                // path (`std::sync::atomic::Ordering::Variant`): the span
                // covers only the final variant token.
                let after_prefix = {
                    let mut q = if b[p..].starts_with(b"::") { p + 2 } else { p };
                    loop {
                        let mut e = q;
                        while e < b.len() && is_ident(b[e]) {
                            e += 1;
                        }
                        if e > q && b[e..].starts_with(b"::") {
                            q = e + 2;
                        } else {
                            break q;
                        }
                    }
                };
                let mut variant_end = after_prefix;
                while variant_end < b.len() && b[variant_end].is_ascii_alphabetic() {
                    variant_end += 1;
                }
                let variant = &source[after_prefix..variant_end];
                let order = Ordering::from_name(variant).ok_or(SourceError::Ambiguous)?;
                if !seen.insert(id.clone()) {
                    return Err(SourceError::Duplicate(id));
                }
                let site_line = line + b[i..after_prefix].iter().filter(|&&c| c == b'\n').count();
                let site_line_start = source[..after_prefix]
                    .rfind('\n')
                    .map(|x| x + 1)
                    .unwrap_or(0)
                    .max(line_start.min(after_prefix));
                sites.push(SourceSite {
                    id,
                    path: path.to_string(),
                    byte_start: after_prefix,
                    byte_end: variant_end,
                    line: site_line,
                    column: after_prefix - site_line_start,
                    snippet_hash: hash_str(variant),
                    kind: kind_hint,
                    default_order: order,
                    allowed: racegraph_core::legal_domain(kind_hint),
                });
                i = advance_to!(variant_end);
            }
            _ => i += 1,
        }
    }
    Ok(sites)
}

/// Generate a patched source replacing only the ordering literals per
/// assignments. Single forward pass: O(source len), no repeated memmoves.
pub fn generate_patch(
    source: &str,
    sites: &[SourceSite],
    assignments: &BTreeMap<String, Ordering>,
) -> String {
    let mut sorted: Vec<&SourceSite> = sites
        .iter()
        .filter(|s| assignments.contains_key(&s.id))
        .collect();
    sorted.sort_by_key(|s| s.byte_start);
    let mut out = String::with_capacity(source.len() + sorted.len() * 2);
    let mut cursor = 0usize;
    for site in sorted {
        if site.byte_start < cursor || site.byte_end > source.len() {
            continue; // overlapping/stale span: never panic on user input
        }
        out.push_str(&source[cursor..site.byte_start]);
        out.push_str(assignments[&site.id].name());
        cursor = site.byte_end;
    }
    out.push_str(&source[cursor..]);
    out
}

/// Validate that a patch changes only marker regions: both texts must be
/// byte-identical outside the marker spans, carry the same site ids in the
/// same order, and every patched ordering must be in the site's domain.
pub fn validate_patch(original: &str, patched: &str, sites: &[SourceSite]) -> bool {
    fn masked(text: &str, spans: &[(usize, usize)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len());
        let mut cursor = 0usize;
        for &(s, e) in spans {
            if s < cursor || e > text.len() {
                continue;
            }
            out.extend_from_slice(&text.as_bytes()[cursor..s]);
            out.push(0);
            cursor = e;
        }
        out.extend_from_slice(&text.as_bytes()[cursor..]);
        out
    }
    let Some(first) = sites.first() else {
        return original == patched;
    };
    let kind = first.kind;
    let Ok(patched_sites) = discover_markers(&first.path, patched, kind) else {
        return false;
    };
    if patched_sites.len() != sites.len() {
        return false;
    }
    // Same ids, patched values inside each site's allowed domain.
    let mut sorted_orig: Vec<&SourceSite> = sites.iter().collect();
    sorted_orig.sort_by_key(|s| s.byte_start);
    for (o, p) in sorted_orig.iter().zip(patched_sites.iter()) {
        if o.id != p.id || !o.allowed.contains(&p.default_order) {
            return false;
        }
    }
    let orig_spans: Vec<(usize, usize)> = sorted_orig
        .iter()
        .map(|s| (s.byte_start, s.byte_end))
        .collect();
    let patched_spans: Vec<(usize, usize)> = patched_sites
        .iter()
        .map(|s| (s.byte_start, s.byte_end))
        .collect();
    masked(original, &orig_spans) == masked(patched, &patched_spans)
}

// ---------------------------------------------------------------------------
// Adoption scanner: find *unmarked* atomic ordering expressions so a crate
// can be brought under Racegraph without hand-hunting every site.
// Conservative by design: only literal ordering arguments of known atomic
// methods, outside comments/strings, not already inside `rg_order!`.
// Anything else (variables, nested ordering expressions, exotic forms) is
// counted as skipped for a human to review, never guessed at.
// ---------------------------------------------------------------------------

/// One suggested ordering site in unmarked source.
#[derive(Debug, Clone)]
pub struct SuggestedSite {
    pub id: String,
    pub path: String,
    /// Span of the variant token (e.g. `SeqCst`).
    pub byte_start: usize,
    pub byte_end: usize,
    /// Start of the full ordering expression (`Ordering::` path or bare token).
    pub expr_start: usize,
    pub line: usize,
    pub column: usize,
    pub kind: OpKind,
    pub current: Ordering,
    pub method: String,
    /// Best-effort receiver expression text for method calls (`self.ready`,
    /// `x`, `self.inner.head`); used only to group sites that plausibly
    /// share one atomic object in static reports. Syntactic, not aliasing.
    pub receiver: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub sites: Vec<SuggestedSite>,
    /// Ordering arguments that were not plain literals (left for a human).
    pub skipped_nonliteral: usize,
    /// Ordering expressions already wrapped in `rg_order!`.
    pub already_marked: usize,
    /// Atomic calls whose arguments were too complex to classify safely.
    pub skipped_ambiguous: usize,
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

/// End offset of the identifier starting at `i` (== i if none).
fn ident_end(b: &[u8], i: usize) -> usize {
    let mut e = i;
    while e < b.len() && is_ident(b[e]) {
        e += 1;
    }
    e
}

/// Find the matching `}`/`]`/`)` for the opener at `open`, skipping
/// comments and string/char literals. Returns the offset just past it.
fn balanced_end(b: &[u8], open: usize) -> Option<usize> {
    let (o, c) = match b.get(open)? {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        b'{' => (b'{', b'}'),
        _ => return None,
    };
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'/' if b[i..].starts_with(b"//") => i = skip_line_comment(b, i),
            b'/' if b[i..].starts_with(b"/*") => i = skip_block_comment(b, i),
            b'"' => i = skip_string(b, i),
            b'\'' => i = skip_char_literal(b, i).unwrap_or(i + 1),
            x if x == o => {
                depth += 1;
                i += 1;
            }
            x if x == c => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// Split the region `b[start..end]` at top-level commas.
fn split_args(b: &[u8], start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut args = Vec::new();
    let mut depth_paren = 0i32;
    let mut depth_brack = 0i32;
    let mut depth_brace = 0i32;
    let mut cur = start;
    let mut i = start;
    while i < end {
        match b[i] {
            b'/' if b[i..].starts_with(b"//") => i = skip_line_comment(b, i).min(end),
            b'/' if b[i..].starts_with(b"/*") => i = skip_block_comment(b, i).min(end),
            b'"' => i = skip_string(b, i).min(end),
            b'\'' => i = skip_char_literal(b, i).unwrap_or(i + 1),
            b'(' => {
                depth_paren += 1;
                i += 1;
            }
            b')' => {
                depth_paren -= 1;
                i += 1;
            }
            b'[' => {
                depth_brack += 1;
                i += 1;
            }
            b']' => {
                depth_brack -= 1;
                i += 1;
            }
            b'{' => {
                depth_brace += 1;
                i += 1;
            }
            b'}' => {
                depth_brace -= 1;
                i += 1;
            }
            b',' if depth_paren == 0 && depth_brack == 0 && depth_brace == 0 => {
                args.push((cur, i));
                cur = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if cur < end {
        args.push((cur, end));
    }
    args
}

fn trim_span(b: &[u8], mut s: usize, mut e: usize) -> (usize, usize) {
    while s < e && is_ws(b[s]) {
        s += 1;
    }
    while e > s && is_ws(b[e - 1]) {
        e -= 1;
    }
    (s, e)
}

/// If `b[s..e]` is exactly an ordering expression (`Variant`,
/// `Ordering::Variant`, or `path::Ordering::Variant`), return
/// (expr_start, variant_start, variant_end, Ordering).
fn ordering_expr_in(b: &[u8], s: usize, e: usize) -> Option<(usize, usize, usize, Ordering)> {
    let (s, e) = trim_span(b, s, e);
    if s >= e {
        return None;
    }
    // Walk path segments; the final segment must be the variant and, if
    // there are earlier segments, one of them must be `Ordering` (bare
    // single-segment variants are accepted only in atomic-call position,
    // which the caller guarantees).
    let mut seg_start = s;
    let mut last = s;
    let mut saw_ordering = false;
    let mut segments = 0usize;
    let mut i = s;
    while i < e {
        let end = ident_end(b, i);
        if end == i {
            return None;
        }
        let seg = &b[i..end];
        if seg == b"Ordering" {
            saw_ordering = true;
        }
        last = i;
        segments += 1;
        i = end;
        if i < e {
            if b[i..].starts_with(b"::") {
                seg_start = i + 2;
                i += 2;
            } else {
                return None;
            }
        }
    }
    let _ = seg_start;
    if segments > 1 && !saw_ordering {
        return None;
    }
    let variant = std::str::from_utf8(&b[last..e]).ok()?;
    let ord = Ordering::from_name(variant)?;
    Some((s, last, e, ord))
}

fn classify_method(name: &str) -> Option<(&'static str, usize)> {
    // (kind-label, expected ordering args)
    Some(match name {
        "load" => ("load", 1),
        "store" => ("store", 1),
        "compare_exchange" | "compare_exchange_weak" => ("cas", 2),
        "swap" => ("rmw", 1),
        "fence" | "compiler_fence" => ("fence", 1),
        _ if name.starts_with("fetch_") => ("rmw", 1),
        _ => return None,
    })
}

fn sanitize_id(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c.to_ascii_lowercase()
            } else {
                '.'
            }
        })
        .collect();
    out.trim_matches('.').to_string()
}

/// Scan `source` for adoptable ordering sites. See module docs for the
/// conservative rules. Never panics on arbitrary UTF-8 input.
pub fn discover_ordering_sites(path: &str, source: &str) -> ScanReport {
    let b = source.as_bytes();
    let mut report = ScanReport::default();
    // Existing markers (any span set) so wrapped orderings are recognised.
    let marked_spans: std::collections::HashSet<(usize, usize)> =
        match discover_markers(path, source, OpKind::Load) {
            Ok(sites) => sites.iter().map(|s| (s.byte_start, s.byte_end)).collect(),
            Err(_) => Default::default(),
        };
    let excluded = test_code_ranges(b);
    let in_test_code = |pos: usize| excluded.iter().any(|(a, z)| pos >= *a && pos < *z);
    let file_stem = std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "site".to_string());
    let mut used_ids: std::collections::HashSet<String> = Default::default();

    let mut i = 0usize;
    let mut last_fn = String::from("toplevel");
    while i < b.len() {
        match b[i] {
            b'/' if b[i..].starts_with(b"//") => i = skip_line_comment(b, i),
            b'/' if b[i..].starts_with(b"/*") => i = skip_block_comment(b, i),
            b'"' => i = skip_string(b, i),
            b'r' if skip_raw_string(b, i).is_some() && (i == 0 || !is_ident(b[i - 1])) => {
                i = skip_raw_string(b, i).unwrap_or(i + 1);
            }
            b'\'' => i = skip_char_literal(b, i).unwrap_or(i + 1),
            c if is_ident_start(c) => {
                let end = ident_end(b, i);
                let word = &source[i..end];
                if word == "fn" {
                    let mut p = end;
                    while p < b.len() && is_ws(b[p]) {
                        p += 1;
                    }
                    let ne = ident_end(b, p);
                    if ne > p {
                        last_fn = source[p..ne].to_string();
                    }
                    i = end;
                    continue;
                }
                // Atomic method call? Ident followed by optional ws + '('.
                let mut p = end;
                while p < b.len() && is_ws(b[p]) {
                    p += 1;
                }
                let is_call = b.get(p) == Some(&b'(');
                let kind_info = if is_call { classify_method(word) } else { None };
                if let Some((label, expected)) = kind_info {
                    // `fence` may be a free fn; other methods need a `.` receiver.
                    // Method-call receiver: a simple a.b.c chain before the
                    // dot. Whitespace/newlines around dots are normal
                    // formatting and must not hide the call.
                    let (has_dot, receiver): (bool, Option<String>) = {
                        let mut q = i;
                        while q > 0 && is_ws(b[q - 1]) {
                            q -= 1;
                        }
                        if q == 0 || b[q - 1] != b'.' {
                            (false, None)
                        } else {
                            let mut start = q - 1;
                            let mut end = start;
                            loop {
                                let mut e = start;
                                while e > 0 && is_ws(b[e - 1]) {
                                    e -= 1;
                                }
                                if end == start {
                                    end = e;
                                }
                                let mut s0 = e;
                                while s0 > 0 && is_ident(b[s0 - 1]) {
                                    s0 -= 1;
                                }
                                if s0 == e {
                                    start = e;
                                    break;
                                }
                                start = s0;
                                let mut d = start;
                                while d > 0 && is_ws(b[d - 1]) {
                                    d -= 1;
                                }
                                if d > 0 && b[d - 1] == b'.' {
                                    start = d - 1;
                                } else {
                                    break;
                                }
                            }
                            let text: String = source[start..end]
                                .chars()
                                .filter(|c| !c.is_whitespace())
                                .collect();
                            (true, if text.is_empty() { None } else { Some(text) })
                        }
                    };
                    let prev_ok = label == "fence" || has_dot;
                    if prev_ok {
                        if let Some(call_end) = balanced_end(b, p) {
                            // Already-wrapped ordering inside this call:
                            // count it and leave the call alone.
                            let marked_inside = marked_spans
                                .iter()
                                .filter(|(ms, me)| *ms >= p && *me <= call_end)
                                .count();
                            if marked_inside > 0 {
                                report.already_marked += marked_inside;
                                i = p + 1;
                                continue;
                            }
                            let args = split_args(b, p + 1, call_end - 1);
                            let mut found: Vec<(usize, usize, usize, Ordering)> = Vec::new();
                            let mut nonliteral_in_call = false;
                            for &(as_, ae) in &args {
                                if let Some(o) = ordering_expr_in(b, as_, ae) {
                                    found.push(o);
                                }
                            }
                            // Are there additional Ordering:: tokens nested in
                            // args (e.g. inside a closure)? Then be conservative.
                            let nested = count_ordering_tokens(b, p + 1, call_end - 1);
                            if nested > found.len() {
                                nonliteral_in_call = true;
                            }
                            if found.is_empty() {
                                // Ordering passed as a variable/expr: human step.
                                // Calls with no ordering token at all are most
                                // likely non-atomic methods: ignore silently.
                                if nested > 0 {
                                    report.skipped_nonliteral += 1;
                                }
                            } else if nonliteral_in_call || found.len() != expected {
                                report.skipped_ambiguous += 1;
                            } else {
                                for (idx, (expr_start, vs, ve, ord)) in found.iter().enumerate() {
                                    if in_test_code(*vs) {
                                        continue;
                                    }
                                    if marked_spans.contains(&(*vs, *ve)) {
                                        report.already_marked += 1;
                                        continue;
                                    }
                                    let (kind, suffix) = match label {
                                        "load" => (OpKind::Load, "load"),
                                        "store" => (OpKind::Store, "store"),
                                        "fence" => (OpKind::Fence, "fence"),
                                        "rmw" => (OpKind::Rmw, "rmw"),
                                        "cas" if idx == 0 => (OpKind::CasSuccess, "cas.success"),
                                        _ => (OpKind::CasFailure, "cas.failure"),
                                    };
                                    let base_id = sanitize_id(&format!(
                                        "{}.{}.{}",
                                        file_stem, last_fn, suffix
                                    ));
                                    let mut id = base_id.clone();
                                    let mut n = 2usize;
                                    while !used_ids.insert(id.clone()) {
                                        id = format!("{base_id}-{n}");
                                        n += 1;
                                    }
                                    let line = source[..*vs].matches('\n').count() + 1;
                                    let col =
                                        vs - source[..*vs].rfind('\n').map(|x| x + 1).unwrap_or(0);
                                    report.sites.push(SuggestedSite {
                                        id,
                                        path: path.to_string(),
                                        byte_start: *vs,
                                        byte_end: *ve,
                                        expr_start: *expr_start,
                                        line,
                                        column: col,
                                        kind,
                                        current: *ord,
                                        method: word.to_string(),
                                        receiver: receiver.clone(),
                                    });
                                }
                            }
                            // Continue *inside* the call so nested atomic
                            // calls in arguments are still discovered.
                            i = p + 1;
                            continue;
                        }
                    }
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    report
}

/// Byte ranges of test code (`#[cfg(test)]` items and `#[test]` functions).
/// Adoption deliberately ignores test-only atomics: they are assertion
/// bookkeeping, not production synchronization, and a file-top macro
/// import does not reach into child `mod tests` scopes anyway.
fn test_code_ranges(b: &[u8]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for pat in [&b"#[cfg(test)]"[..], b"#[cfg(any(test)", b"#[test]"] {
        let mut i = 0usize;
        while i + pat.len() <= b.len() {
            if &b[i..i + pat.len()] == pat {
                // Find the item body: first `{` before any `;` at depth 0.
                let mut j = i + pat.len();
                let mut depth = 0i32;
                let body = loop {
                    if j >= b.len() {
                        break None;
                    }
                    match b[j] {
                        b'(' | b'[' => depth += 1,
                        b')' | b']' => depth -= 1,
                        b'{' if depth == 0 => break Some(j),
                        b';' if depth == 0 => break None,
                        _ => {}
                    }
                    j += 1;
                };
                if let Some(open) = body {
                    if let Some(end) = balanced_end(b, open) {
                        ranges.push((i, end));
                        i = end;
                        continue;
                    }
                }
                i += pat.len();
            } else {
                i += 1;
            }
        }
    }
    ranges
}

fn count_ordering_tokens(b: &[u8], start: usize, end: usize) -> usize {
    // Count `Ordering::Variant` occurrences and bare variant tokens that are
    // whole identifiers within the region (upper bound; used only to flag
    // nesting conservatively).
    let mut count = 0usize;
    let mut i = start;
    while i < end {
        if is_ident_start(b[i]) && (i == 0 || !is_ident(b[i - 1])) {
            let e2 = ident_end(b, i).min(end);
            let w = &b[i..e2];
            if w == b"Ordering" && b[e2..end.min(b.len())].starts_with(b"::") {
                count += 1;
                i = e2 + 2;
                continue;
            }
            i = e2;
        } else {
            i += 1;
        }
    }
    count
}

/// Wrap each suggested ordering expression in `rg_order!("id", …)`.
/// Edits are span-precise; everything else is byte-preserved.
pub fn apply_marker_insertions(source: &str, sites: &[SuggestedSite]) -> String {
    // Bare variants (`SeqCst`) rely on variant imports that may not cover
    // the *replacement* variants a patch can later write. Qualify them so
    // every legal replacement token always resolves: `Ordering::` when the
    // type name is in scope, else the always-available core path.
    let ordering_in_scope = source.contains("Ordering::{self")
        || source
            .lines()
            .any(|l| l.contains("::Ordering;") || l.trim().starts_with("use Ordering;"));
    let qualifier = if ordering_in_scope {
        "Ordering::"
    } else {
        "::core::sync::atomic::Ordering::"
    };
    let mut out = source.to_string();
    let mut sorted: Vec<&SuggestedSite> = sites.iter().collect();
    sorted.sort_by_key(|s| s.expr_start);
    for site in sorted.iter().rev() {
        if site.expr_start > site.byte_end || site.byte_end > out.len() {
            continue;
        }
        let orig0 = out[site.expr_start..site.byte_end].to_string();
        let orig = if orig0.contains("::") {
            orig0
        } else {
            format!("{qualifier}{orig0}")
        };
        out.replace_range(
            site.expr_start..site.byte_end,
            &format!("racegraph_harness::rg_order!(\"{}\", {})", site.id, orig),
        );
    }
    out
}

/// Insert `use racegraph_harness::rg_order;` after leading inner-doc and
/// inner-attribute lines, unless the file already references `rg_order`.
pub fn ensure_rg_order_import(source: &str) -> String {
    if source.contains("use racegraph_harness::rg_order")
        || source.contains("racegraph_harness::rg_order!")
    {
        return source.to_string();
    }
    // Insertion point: after the whole leading region of whitespace,
    // comments (including `//!` module docs, which are only legal before
    // the first item) and inner attributes. Inserting inside a doc block
    // makes the remaining `//!` lines illegal (E0753).
    let b = source.as_bytes();
    let mut offset = 0usize;
    loop {
        let mut p = offset;
        while p < b.len() && is_ws(b[p]) {
            p += 1;
        }
        if b[p..].starts_with(b"//") {
            offset = skip_line_comment(b, p);
        } else if b[p..].starts_with(b"/*") {
            offset = skip_block_comment(b, p);
        } else if b[p..].starts_with(b"#![") {
            match balanced_end(b, p + 2) {
                Some(e) => offset = e,
                None => break,
            }
        } else {
            offset = p;
            break;
        }
    }
    let mut out = String::with_capacity(source.len() + 40);
    out.push_str(&source[..offset.min(source.len())]);
    if offset > 0 && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("use racegraph_harness::rg_order;\n");
    out.push_str(&source[offset.min(source.len())..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovers_marker() {
        let src = r#"let x = rg_order!("publish.ready.store", Ordering::Release);"#;
        let s = discover_markers("src/queue.rs", src, OpKind::Store).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].id, "publish.ready.store");
        assert_eq!(s[0].default_order, Ordering::Release);
    }
    #[test]
    fn patch_preserves_comments() {
        let src = "// hi\nlet x = rg_order!(\"a\", Ordering::Relaxed);\n";
        let s = discover_markers("src/q.rs", src, OpKind::Store).unwrap();
        let mut m = BTreeMap::new();
        m.insert("a".into(), Ordering::Release);
        let p = generate_patch(src, &s, &m);
        assert!(p.contains("// hi"));
        assert!(p.contains("Release"));
    }
    #[test]
    fn span_covers_variant_only() {
        let src = r#"let x = rg_order!("publish.ready.store", Ordering::Release);"#;
        let s = discover_markers("src/queue.rs", src, OpKind::Store).unwrap();
        assert_eq!(&src[s[0].byte_start..s[0].byte_end], "Release");
        let mut m = BTreeMap::new();
        m.insert("publish.ready.store".into(), Ordering::Relaxed);
        let p = generate_patch(src, &s, &m);
        assert_eq!(
            p,
            r#"let x = rg_order!("publish.ready.store", Ordering::Relaxed);"#
        );
    }
    #[test]
    fn duplicate_rejected() {
        let src = r#"rg_order!("a", Ordering::Relaxed); rg_order!("a", Ordering::Release);"#;
        assert!(discover_markers("f", src, OpKind::Store).is_err());
    }
    #[test]
    fn utf8_source_never_panics() {
        let src =
            "// caf\u{e9} \u{1f600} \u{4e2d}\u{6587}\nlet x = rg_order!(\"a\", Ordering::Release);";
        let s = discover_markers("f", src, OpKind::Store).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].line, 2);
        assert_eq!(&src[s[0].byte_start..s[0].byte_end], "Release");
    }
    #[test]
    fn markers_in_comments_strings_and_longer_idents_ignored() {
        let src = concat!(
            "// rg_order!(\"fake1\", Ordering::Relaxed)\n",
            "/* rg_order!(\"fake2\", Ordering::Relaxed) */\n",
            "let s = \"rg_order!(\\\"fake3\\\", Ordering::Relaxed)\";\n",
            "let r = r#\"rg_order!(\"fake4\", Ordering::Relaxed)\"#;\n",
            "let y = my_rg_order!(\"fake5\", Ordering::Relaxed);\n",
            "let c = '!'; let x = rg_order!(\"real\", Ordering::Release);\n",
        );
        let s = discover_markers("f", src, OpKind::Store).unwrap();
        assert_eq!(
            s.len(),
            1,
            "sites: {:?}",
            s.iter().map(|x| &x.id).collect::<Vec<_>>()
        );
        assert_eq!(s[0].id, "real");
        assert_eq!(s[0].line, 6);
    }
    #[test]
    fn validate_patch_rejects_outside_changes() {
        let src = "let x = rg_order!(\"a\", Ordering::Relaxed); let y = 1;";
        let s = discover_markers("f", src, OpKind::Store).unwrap();
        assert!(!validate_patch(src, "COMPLETELY DIFFERENT EVIL CODE", &s));
        let mut m = BTreeMap::new();
        m.insert("a".into(), Ordering::Release);
        let good = generate_patch(src, &s, &m);
        assert!(validate_patch(src, &good, &s));
        let evil = good.replacen("let y = 1", "let y = 2", 1);
        assert!(!validate_patch(src, &evil, &s));
        // Illegal ordering for a Store site (Acquire) must not validate.
        let illegal = good.replacen("Release", "Acquire", 1);
        assert!(!validate_patch(src, &illegal, &s));
    }
    #[test]
    fn use_import_of_rg_order_is_not_a_marker() {
        // Regression: the import path must be skipped, and the real marker
        // after it still discovered (the old substring scanner only worked
        // here by accident, by hunting forward for the next '!').
        let src = "use racegraph_harness::rg_order;\nlet v = rg_order!(\"s\", Ordering::Release);";
        let s = discover_markers("f", src, OpKind::Store).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].id, "s");
    }
    #[test]
    fn adopt_scanner_finds_unmarked_sites() {
        let src = concat!(
            "use std::sync::atomic::{AtomicBool, Ordering};\n",
            "fn publish(x: &AtomicBool, y: &AtomicBool) {\n",
            "    x.store(true, Ordering::SeqCst);\n",
            "    let _ = y.load(Ordering::SeqCst);\n",
            "    let _ = x.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst);\n",
            "    let _ = y.fetch_and(false, std::sync::atomic::Ordering::AcqRel);\n",
            "}\n",
            "// y.store(true, Ordering::Relaxed) in a comment\n",
        );
        let r = discover_ordering_sites("src/queue.rs", src);
        assert_eq!(
            r.sites.len(),
            5,
            "sites: {:?}",
            r.sites.iter().map(|s| &s.id).collect::<Vec<_>>()
        );
        assert_eq!(r.sites[0].kind, OpKind::Store);
        assert_eq!(r.sites[0].id, "queue.publish.store");
        assert_eq!(r.sites[1].kind, OpKind::Load);
        assert_eq!(r.sites[2].kind, OpKind::CasSuccess);
        assert_eq!(r.sites[3].kind, OpKind::CasFailure);
        assert_eq!(r.sites[4].kind, OpKind::Rmw);
        assert_eq!(r.sites[4].current, Ordering::AcqRel);
        for s in &r.sites {
            assert_eq!(&src[s.byte_start..s.byte_end], s.current.name());
        }
        // Insertion round-trips through the marker parser.
        let patched = ensure_rg_order_import(&apply_marker_insertions(src, &r.sites));
        let kinds = [OpKind::Store];
        let found = discover_markers("src/queue.rs", &patched, kinds[0]).unwrap();
        assert_eq!(found.len(), 5);
        let mut m = BTreeMap::new();
        m.insert("queue.publish.store".to_string(), Ordering::Release);
        let cand = generate_patch(&patched, &found, &m);
        assert!(
            cand.contains("rg_order!(\"queue.publish.store\", Ordering::Release)"),
            "{cand}"
        );
    }
    #[test]
    fn adopt_scanner_sees_multiline_method_chains() {
        // tokio's own formatting: receiver and method on separate lines.
        let src = "fn f(&self) { if self\n .locked\n .compare_exchange(false, true, SeqCst, SeqCst)\n .is_err() {} }";
        let r = discover_ordering_sites("src/util/try_lock.rs", src);
        assert_eq!(r.sites.len(), 2, "{r:?}");
        assert_eq!(r.sites[0].receiver.as_deref(), Some("self.locked"));
    }
    #[test]
    fn adopt_scanner_ignores_test_code() {
        let src = "fn f(x: &AtomicBool) { x.store(true, Ordering::SeqCst); }\n#[cfg(test)]\nmod tests { fn t(x: &AtomicBool) { x.store(true, Ordering::Relaxed); } }\n#[test]\nfn g(x: &AtomicBool) { x.store(true, Ordering::Relaxed); }";
        let r = discover_ordering_sites("src/x.rs", src);
        assert_eq!(r.sites.len(), 1, "{r:?}");
        assert_eq!(r.sites[0].current, Ordering::SeqCst);
    }
    #[test]
    fn adopt_scanner_bare_variants_and_skips() {
        let src = concat!(
            "use std::sync::atomic::Ordering::SeqCst;\n",
            "fn f(x: &AtomicBool, ord: Ordering) {\n",
            "    x.store(true, SeqCst);\n", // bare variant: adoptable
            "    x.store(true, ord);\n",    // variable: skipped (no token -> silent)
            "    x.store(true, rg_order!(\"done\", Ordering::Relaxed));\n", // already marked
            "}\n",
        );
        let r = discover_ordering_sites("src/lock.rs", src);
        assert_eq!(r.sites.len(), 1, "{r:?}");
        assert_eq!(r.sites[0].current, Ordering::SeqCst);
        assert_eq!(r.already_marked, 1);
    }
    #[test]
    fn bare_variant_insertion_is_qualified_and_repatchable() {
        // `use Ordering::SeqCst` brings only that variant into scope, so a
        // patch to Release must not depend on the import list.
        let src = "use std::sync::atomic::Ordering::SeqCst;\nfn f(x: &AtomicBool) { x.store(true, SeqCst); }";
        let r = discover_ordering_sites("src/x.rs", src);
        let patched = apply_marker_insertions(src, &r.sites);
        assert!(
            patched.contains("::core::sync::atomic::Ordering::SeqCst"),
            "{patched}"
        );
        let found = discover_markers("src/x.rs", &patched, OpKind::Store).unwrap();
        assert_eq!(found.len(), 1);
        let mut m = BTreeMap::new();
        m.insert(found[0].id.clone(), Ordering::Release);
        let cand = generate_patch(&patched, &found, &m);
        assert!(
            cand.contains("::core::sync::atomic::Ordering::Release"),
            "{cand}"
        );
    }
    #[test]
    fn import_never_splits_module_docs() {
        // tokio shape: inner attr, blank line, then a //! module doc block.
        let src = "#![cfg_attr(not(feature = \"sync\"), allow(dead_code))]\n\n//! Module docs.\n//! More docs.\n\nuse std::cell::UnsafeCell;\n";
        let out = ensure_rg_order_import(src);
        let imp = out.find("use racegraph_harness::rg_order;").unwrap();
        let docs_end = out.find("More docs.").unwrap();
        let first_use = out.find("use std::cell").unwrap();
        assert!(docs_end < imp && imp < first_use, "{out}");
    }
    #[test]
    fn adopt_import_inserted_after_inner_docs() {
        let src = "//! docs\n#![allow(dead_code)]\nfn f() {}\n";
        let out = ensure_rg_order_import(src);
        assert!(
            out.starts_with("//! docs\n#![allow(dead_code)]\nuse racegraph_harness::rg_order;\n"),
            "{out}"
        );
        assert_eq!(ensure_rg_order_import(&out), out);
    }
    #[test]
    fn lifetime_and_char_do_not_confuse_scanner() {
        let src =
            "fn f<'a>(x: &'a u8) -> char { 'x' }\nlet v = rg_order!(\"s\", Ordering::SeqCst);";
        let s = discover_markers("f", src, OpKind::Load).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].id, "s");
    }
}
