//! Read-only local API + embedded report exporter (std only, no server dep).
use racegraph_core::{Candidate, CheckResult};
use racegraph_graph::{slice, Graph};

pub mod bench_chart;

pub fn render_ordering_map(candidates: &[Candidate], checks: &[CheckResult]) -> String {
    let mut html = String::from(
        r#"<!doctype html><html><head><meta charset=utf-8><title>Racegraph Ordering Map</title><style>body{font-family:system-ui,sans-serif;margin:2rem}table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:4px 8px}</style></head><body><h1>Ordering Map</h1><table><tr><th>Candidate</th><th>Assignment</th><th>Qualification</th></tr>"#,
    );
    for c in candidates {
        let q = checks
            .iter()
            .find(|x| x.candidate_id == c.id)
            .map(|x| format!("{:?}", x.qualification))
            .unwrap_or("untested".into());
        let a: Vec<String> = c
            .assignments
            .iter()
            .map(|(k, v)| format!("{}={}", k, v.name()))
            .collect();
        html.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
            c.id,
            html_escape(&a.join(", ")),
            q
        ));
    }
    html.push_str("</table></body></html>");
    html
}

pub fn render_witness(g: &Graph) -> String {
    let s = slice(g);
    format!(
        r#"<!doctype html><html><head><meta charset=utf-8><title>Witness</title></head><body><h1>Execution Graph (sliced: {} events)</h1><p>Failed: {}</p><ul>{}</ul></body></html>"#,
        s.events.len(),
        g.failed_invariant.clone().unwrap_or_default(),
        s.events
            .iter()
            .map(|e| format!("<li>{} [{}] {}</li>", e.id, e.thread, e.order))
            .collect::<String>()
    )
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escapes() {
        assert_eq!(html_escape("<a>"), "&lt;a&gt;");
    }
}

/// One cell of the audit matrix: the outcome of running one test/engine (column)
/// against one mutation/site (row). `Invalid` and `Unknown` are neutral (no verdict).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditCell {
    Detected,
    Survived,
    Unreached,
    Inconclusive,
    Unsupported,
    Invalid,
    Unknown,
}

impl AuditCell {
    pub fn name(&self) -> &'static str {
        match self {
            AuditCell::Detected => "detected",
            AuditCell::Survived => "survived",
            AuditCell::Unreached => "unreached",
            AuditCell::Inconclusive => "inconclusive",
            AuditCell::Unsupported => "unsupported",
            AuditCell::Invalid => "invalid",
            AuditCell::Unknown => "unknown",
        }
    }

    /// Neutral cells carry no verdict: `invalid` and `unknown` are neutral.
    pub fn is_neutral(&self) -> bool {
        matches!(self, AuditCell::Invalid | AuditCell::Unknown)
    }

    /// Surviving mutants are highlighted as review candidates.
    pub fn is_review_candidate(&self) -> bool {
        matches!(self, AuditCell::Survived)
    }

    fn css_class(&self) -> &'static str {
        match self {
            AuditCell::Detected => "cell-detected",
            AuditCell::Survived => "cell-survived review-candidate",
            AuditCell::Unreached => "cell-unreached",
            AuditCell::Inconclusive => "cell-inconclusive",
            AuditCell::Unsupported => "cell-unsupported",
            AuditCell::Invalid => "cell-invalid neutral",
            AuditCell::Unknown => "cell-unknown neutral",
        }
    }
}

/// One audit-matrix row: a site/mutation label plus one cell per column.
/// Rows shorter than `columns` are padded with neutral `Unknown`; extra
/// cells beyond the column count are truncated so the table stays rectangular.
#[derive(Debug, Clone)]
pub struct AuditRow {
    pub label: String,
    pub cells: Vec<AuditCell>,
}

/// Render the audit matrix: rows = sites/mutations, columns = tests/engines,
/// cells = detected/survived/unreached/inconclusive/unsupported/invalid/unknown.
/// Survived cells are highlighted as review candidates. All user content is escaped.
pub fn render_audit_matrix(rows: &[AuditRow], columns: &[String]) -> String {
    let mut html = String::from(
        r#"<!doctype html><html><head><meta charset=utf-8><title>Mutation Audit Matrix</title><style>body{font-family:system-ui,sans-serif;margin:2rem}table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:4px 8px}.cell-survived,.review-candidate{background:#ffe08a;font-weight:bold}.neutral{color:#666}.legend{margin-top:1rem;font-size:0.9em}</style></head><body><h1>Audit Matrix</h1><table><thead><tr><th>Site / Mutation</th>"#,
    );
    for c in columns {
        html.push_str(&format!("<th>{}</th>", html_escape(c)));
    }
    html.push_str("</tr></thead><tbody>");
    for row in rows {
        html.push_str(&format!("<tr><td>{}</td>", html_escape(&row.label)));
        for i in 0..columns.len() {
            let cell = row.cells.get(i).copied().unwrap_or(AuditCell::Unknown);
            html.push_str(&format!(
                r#"<td class="{}">{}</td>"#,
                cell.css_class(),
                html_escape(cell.name())
            ));
        }
        html.push_str("</tr>");
    }
    html.push_str(
        r#"</tbody></table><p class="legend">detected/survived/unreached/inconclusive/unsupported/invalid/unknown; invalid and unknown are neutral (no verdict); survived cells are review candidates.</p></body></html>"#,
    );
    html
}

/// Synchronization map data: three independent layers. The layers are never
/// joined: rendering shows each layer on its own and implies no cross-layer
/// correspondence or edge between entries of different layers.
#[derive(Debug, Clone, Default)]
pub struct SynchronizationMap {
    pub logical: Vec<String>,
    pub compiler: Vec<String>,
    pub physical: Vec<String>,
}

/// Render the synchronization map as three separate sections in logical,
/// compiler, physical order. No cross-layer links or edges are emitted;
/// an explicit disclaimer states the layers are never joined. All content escaped.
pub fn render_synchronization_map(map: &SynchronizationMap) -> String {
    let mut html = String::from(
        r#"<!doctype html><html><head><meta charset=utf-8><title>Synchronization Map</title><style>body{font-family:system-ui,sans-serif;margin:2rem}section{border:1px solid #ccc;padding:1rem;margin-bottom:1rem}</style></head><body><h1>Synchronization Map</h1><p>Three layers shown independently and never joined: no cross-layer edge or correspondence is implied.</p>"#,
    );
    for (title, entries) in [
        ("Logical", &map.logical),
        ("Compiler", &map.compiler),
        ("Physical", &map.physical),
    ] {
        html.push_str(&format!(
            r#"<section data-layer="{}"><h2>{}</h2>"#,
            title.to_lowercase(),
            html_escape(title)
        ));
        if entries.is_empty() {
            html.push_str("<p>No entries.</p>");
        } else {
            html.push_str("<ul>");
            for e in entries {
                html.push_str(&format!("<li>{}</li>", html_escape(e)));
            }
            html.push_str("</ul>");
        }
        html.push_str("</section>");
    }
    html.push_str("</body></html>");
    html
}

#[cfg(test)]
mod audit_ui_tests {
    use super::*;

    fn cell_names() -> Vec<&'static str> {
        [
            AuditCell::Detected,
            AuditCell::Survived,
            AuditCell::Unreached,
            AuditCell::Inconclusive,
            AuditCell::Unsupported,
            AuditCell::Invalid,
            AuditCell::Unknown,
        ]
        .iter()
        .map(|c| c.name())
        .collect()
    }

    #[test]
    fn audit_cell_names_and_neutral() {
        assert_eq!(
            cell_names(),
            vec![
                "detected",
                "survived",
                "unreached",
                "inconclusive",
                "unsupported",
                "invalid",
                "unknown"
            ]
        );
        assert!(AuditCell::Invalid.is_neutral());
        assert!(AuditCell::Unknown.is_neutral());
        assert!(!AuditCell::Detected.is_neutral());
        assert!(!AuditCell::Survived.is_neutral());
        assert!(AuditCell::Survived.is_review_candidate());
        assert!(!AuditCell::Detected.is_review_candidate());
    }

    #[test]
    fn audit_matrix_escapes_and_highlights_survived() {
        let cols = vec!["<test-a>".to_string(), "engine-b".to_string()];
        let rows = vec![
            AuditRow {
                label: "<script>alert(1)</script>".into(),
                cells: vec![AuditCell::Survived, AuditCell::Detected],
            },
            AuditRow {
                label: "site-2".into(),
                cells: vec![AuditCell::Unknown],
            },
        ];
        let html = render_audit_matrix(&rows, &cols);
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("<test-a>"));
        assert!(html.contains("&lt;test-a&gt;"));
        assert!(html.contains("survived"));
        assert!(html.contains("review-candidate"));
        // Short row padded with neutral unknown for the missing column.
        assert!(html.contains("unknown"));
        assert!(html.contains("neutral"));
        // Legend documents neutral semantics.
        assert!(html.contains("no verdict"));
    }

    #[test]
    fn audit_matrix_empty_is_valid() {
        let html = render_audit_matrix(&[], &[]);
        assert!(html.contains("Audit Matrix"));
        assert!(html.contains("</table>"));
    }

    #[test]
    fn sync_map_layers_separate_never_joined() {
        let map = SynchronizationMap {
            logical: vec!["logical-entry <b>".into()],
            compiler: vec!["compiler-entry".into()],
            physical: vec!["physical-entry".into()],
        };
        let html = render_synchronization_map(&map);
        // Three separate sections in fixed order.
        assert_eq!(html.matches("<section").count(), 3);
        let l = html.find("Logical").unwrap();
        let c = html.find("Compiler").unwrap();
        let p = html.find("Physical").unwrap();
        assert!(l < c && c < p);
        // Explicit never-joined disclaimer.
        assert!(html.contains("never joined"));
        // No cross-layer links/edges emitted (disclaimer text excepted).
        assert!(!html.contains("data-join"));
        assert!(!html.contains("data-to"));
        assert!(!html.contains("edge-"));
        assert!(!html.contains("<a "));
        // Escaping.
        assert!(!html.contains("logical-entry <b>"));
        assert!(html.contains("&lt;b&gt;"));
    }

    #[test]
    fn sync_map_empty_layers() {
        let html = render_synchronization_map(&SynchronizationMap::default());
        assert_eq!(html.matches("<section").count(), 3);
        assert_eq!(html.matches("No entries.").count(), 3);
    }
}
