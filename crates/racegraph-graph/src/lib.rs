//! Typed event graphs, witness slicing, indexing.
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Relation {
    ProgramOrder,
    ReadsFrom,
    ModificationOrder,
    SynchronizesWith,
    HappensBefore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Provenance {
    Engine,
    Derived,
    Observed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub thread: String,
    pub site: Option<String>,
    pub order: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub relation: Relation,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Graph {
    pub events: Vec<Event>,
    pub edges: Vec<Edge>,
    pub failed_invariant: Option<String>,
    pub failed_event: Option<String>,
}

/// Backward slice from failed event through provenance-supported relations.
pub fn slice(g: &Graph) -> Graph {
    let mut keep = HashSet::new();
    let mut stack = Vec::new();
    if let Some(f) = &g.failed_event {
        stack.push(f.clone());
    }
    let mut rev: HashMap<String, Vec<String>> = HashMap::new();
    for e in &g.edges {
        rev.entry(e.to.clone()).or_default().push(e.from.clone());
    }
    while let Some(cur) = stack.pop() {
        if keep.insert(cur.clone()) {
            if let Some(ins) = rev.get(&cur) {
                for p in ins {
                    stack.push(p.clone());
                }
            }
        }
    }
    let events = g
        .events
        .iter()
        .filter(|e| keep.contains(&e.id))
        .cloned()
        .collect();
    let edges = g
        .edges
        .iter()
        .filter(|e| keep.contains(&e.from) && keep.contains(&e.to))
        .cloned()
        .collect();
    Graph {
        events,
        edges,
        failed_invariant: g.failed_invariant.clone(),
        failed_event: g.failed_event.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slice_backwards() {
        let g = Graph {
            events: vec![
                Event {
                    id: "a".into(),
                    thread: "t0".into(),
                    site: None,
                    order: "Release".into(),
                    value: None,
                },
                Event {
                    id: "b".into(),
                    thread: "t1".into(),
                    site: None,
                    order: "Acquire".into(),
                    value: None,
                },
            ],
            edges: vec![Edge {
                from: "a".into(),
                to: "b".into(),
                relation: Relation::ReadsFrom,
                provenance: Provenance::Engine,
            }],
            failed_invariant: Some("published_value".into()),
            failed_event: Some("b".into()),
        };
        let s = slice(&g);
        assert_eq!(s.events.len(), 2);
    }
}
