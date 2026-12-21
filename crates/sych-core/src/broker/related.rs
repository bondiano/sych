//! Related HEAD code for change discovery. Resolved project references survive a
//! missing language server, but they cannot prove that a call graph is complete.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::build::{Candidate, HUNK_CONTEXT_LINES, Limits};
use super::{Priority, Relation};
use crate::architecture::{FileId, ItemKind, Model};
use crate::{
    Completeness, DiffManifest, FileChange, PathClass, RepoPath, SourceSide, classify,
    is_secret_path,
};

// Bound the search before reading blobs. The broker still applies the run-wide
// file limit and each packet's byte budget after merging overlapping spans.
const MAX_RELATED: usize = 2;
const MAX_LINES: u32 = 24;
const MAX_VISITS: usize = 16;

#[derive(Default)]
pub struct RelatedContext(BTreeMap<RepoPath, Vec<Neighbour>>);

struct Neighbour {
    path: RepoPath,
    line: u32,
    lines: u32,
    reason: String,
    link: Option<u32>,
}

#[derive(Clone, Copy)]
struct Edge<'a> {
    to: FileId,
    line: u32,
    at: Option<(u32, u32)>,
    symbol: &'a str,
    incoming: bool,
    runtime: bool,
}

type Changes<'a> = BTreeMap<&'a str, &'a FileChange>;

/// Index both directions once. An occurrence is evidence of use, not necessarily
/// a function call. Import declarations alone do not create an edge.
fn edges<'a>(model: &'a Model, changed: &Changes<'_>, depth: u32) -> Vec<Vec<Edge<'a>>> {
    let eligible: Vec<_> = model
        .files
        .iter()
        .map(|f| {
            !f.test
                && f.lines > 0
                && classify(&f.path, false) == PathClass::Production
                && !is_secret_path(&f.path)
                && !changed.get(f.path.as_str()).is_some_and(|c| c.hidden())
        })
        .collect();
    let mut graph = vec![Vec::new(); model.files.len()];
    for r in &model.references {
        let item = &model.items[r.item.index()];
        let Some(to) = item.file else { continue };
        if r.file == to || r.test || !eligible[r.file.index()] || !eligible[to.index()] {
            continue;
        }

        let def = model.definition_spans.get(&r.item).copied();
        let usage = Edge {
            to: r.file,
            line: r.line,
            at: def,
            symbol: &item.name,
            incoming: true,
            runtime: matches!(item.kind, ItemKind::Function | ItemKind::Constant),
        };
        graph[to.index()].push(usage);
        // Without an extent only a small definition file can be shown reliably.
        if def.is_some() || model.files[to.index()].lines <= MAX_LINES as usize {
            graph[r.file.index()].push(Edge {
                to,
                line: def.map_or(1, |(start, _)| start),
                at: Some((r.line, r.line)),
                incoming: false,
                ..usage
            });
        }
    }

    for (file, neighbours) in model.files.iter().zip(&mut graph) {
        let ranges = changed
            .get(file.path.as_str())
            .map(|c| c.changed_lines(SourceSide::Head))
            .unwrap_or_default();
        if depth == 1 && ranges.is_empty() {
            continue;
        }

        // A large source file can have many unrelated uses. Only start from
        // symbols in the hunk or its visible context. At greater depth the
        // intermediate file can be unchanged.
        let distance = |edge: &Edge<'_>| {
            edge.at.and_then(|(start, end)| {
                ranges
                    .iter()
                    .map(|&(a, b)| start.saturating_sub(b).max(a.saturating_sub(end)))
                    .min()
            })
        };
        neighbours.retain(|e| distance(e).is_none_or(|d| d <= HUNK_CONTEXT_LINES));
        neighbours.sort_by_cached_key(|e| {
            let target = &model.files[e.to.index()];
            (
                !e.runtime,
                distance(e).unwrap_or(u32::MAX),
                !e.incoming,
                target.lines,
                &target.path,
                e.line,
                e.symbol,
            )
        });
    }
    graph
}

impl RelatedContext {
    /// Only actual hunks start a search. Renames without edits keep their
    /// existing review scope. Retain the selected locations, not the index.
    pub fn from_models<'a>(
        manifest: &DiffManifest,
        models: impl IntoIterator<Item = &'a Model>,
        depth: u32,
    ) -> Self {
        let mut related = Self::default();
        if depth == 0 {
            return related;
        }

        let changed: Changes<'_> = manifest
            .files
            .iter()
            .filter_map(|f| Some((f.new.as_ref()?.path.as_str(), f)))
            .collect();
        for model in models {
            let graph = edges(model, &changed, depth);
            for (i, file) in model.files.iter().enumerate() {
                let Some(change) = changed.get(file.path.as_str()) else {
                    continue;
                };
                if change.hunks.is_empty() || graph[i].is_empty() {
                    continue;
                }

                let Some(side) = &change.new else { continue };
                let out = related.0.entry(side.path.clone()).or_default();
                collect(model, &graph, &changed, FileId::new(i), depth, out);
            }
        }
        related
    }

    pub(super) fn append(&self, seed: &RepoPath, limits: Limits, out: &mut Vec<Candidate>) {
        let Some(related) = self.0.get(seed) else {
            return;
        };
        let width = MAX_LINES.min(limits.max_span_lines);
        for n in related {
            if n.line == 0 || n.line > n.lines || width == 0 {
                continue;
            }

            let start = n
                .line
                .saturating_sub(width / 3)
                .min(n.lines.saturating_sub(width) + 1)
                .max(1);
            out.push(Candidate {
                side: SourceSide::Head,
                path: n.path.clone(),
                start,
                end: start.saturating_add(width - 1).min(n.lines),
                priority: Priority::Supporting,
                reason: n.reason.clone(),
                completeness: Completeness::Partial,
                evidence: None,
                link: n
                    .link
                    .map(|line| (seed.clone(), line, Relation::ReferencedBy, n.line)),
            });
        }
    }
}

/// Cross changed files on the way to unchanged code, but never resubmit a
/// changed file as a neighbour. Stop at cycles, high fan-out and the policy depth.
fn collect(
    model: &Model,
    graph: &[Vec<Edge<'_>>],
    changed: &Changes<'_>,
    root: FileId,
    depth: u32,
    out: &mut Vec<Neighbour>,
) {
    let mut seen = BTreeSet::from([root]);
    let mut queue = VecDeque::from([(root, 1)]);
    while let Some((id, distance)) = queue.pop_front() {
        for edge in &graph[id.index()] {
            if out.len() >= MAX_RELATED || seen.len() >= MAX_VISITS {
                return;
            }

            if !seen.insert(edge.to) {
                continue;
            }

            let target = &model.files[edge.to.index()];
            if distance < depth {
                queue.push_back((edge.to, distance + 1));
            }

            if changed.contains_key(target.path.as_str()) {
                continue;
            }

            let Ok(path) = target.path.parse::<RepoPath>() else {
                continue;
            };
            if out.iter().any(|n| n.path == path) {
                continue;
            }

            let action = if edge.incoming { "use" } else { "definition" };
            let via = &model.files[id.index()].path;
            out.push(Neighbour {
                path,
                line: edge.line,
                lines: u32::try_from(target.lines).unwrap_or(u32::MAX),
                reason: format!("SCIP {action} of `{}` related to {via}", edge.symbol),
                link: edge
                    .at
                    .filter(|_| edge.incoming && distance == 1)
                    .map(|(line, _)| line),
            });
        }
    }
}
