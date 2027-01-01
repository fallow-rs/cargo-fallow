//! Pre-edit impact closure over resolved workspace file import edges.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

use serde::Serialize;

use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::graph::{self, Graph};
use crate::trace::path;
use crate::workspace::Workspace;

/// Direct and transitive importers of one workspace source file.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ImpactClosureReport {
    /// Always `impact-closure`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Target source file relative to the workspace root.
    pub target: String,
    /// Workspace package that owns the target file.
    pub package: String,
    /// Files that import the target directly (depth 1).
    pub direct_importers: Vec<ImpactEntry>,
    /// Files that reach the target through one or more intermediate files (depth > 1).
    pub transitive_importers: Vec<ImpactEntry>,
    /// Sorted unique packages of all affected files.
    pub affected_packages: Vec<String>,
    /// Total number of direct and transitive affected files.
    pub total_affected_files: usize,
    /// Maximum hop depth reached in the reverse import graph.
    pub max_depth: usize,
}

/// One file affected by edits to the target file.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ImpactEntry {
    /// Affected file path relative to the workspace root.
    pub file: String,
    /// Package that owns the affected file.
    pub package: String,
    /// Shortest reverse-import hop distance from the target (1 for direct).
    pub depth: usize,
    /// File at `depth - 1` that this file directly imports.
    pub via: String,
}

impl ImpactClosureReport {
    /// Concise human-readable impact summary grouped by hop depth.
    pub fn human(&self) -> String {
        let mut text = format!(
            "Impact closure for {} ({})\n",
            printable(&self.target),
            printable(&self.package)
        );
        let _ = writeln!(
            text,
            "  Direct importers: {} | Transitive: {} | Total affected: {} | Max depth: {}",
            self.direct_importers.len(),
            self.transitive_importers.len(),
            self.total_affected_files,
            self.max_depth
        );
        if !self.affected_packages.is_empty() {
            let _ = writeln!(
                text,
                "  Affected packages: {}",
                printable(&self.affected_packages.join(", "))
            );
        }
        let mut by_depth: BTreeMap<usize, Vec<&ImpactEntry>> = BTreeMap::new();
        for entry in self
            .direct_importers
            .iter()
            .chain(&self.transitive_importers)
        {
            by_depth.entry(entry.depth).or_default().push(entry);
        }
        for (depth, entries) in by_depth {
            let _ = writeln!(text, "\n  Depth {depth}:");
            for entry in entries {
                let _ = writeln!(
                    text,
                    "    {} ({}) via {}",
                    printable(&entry.file),
                    printable(&entry.package),
                    printable(&entry.via)
                );
            }
        }
        text
    }
}

/// Computes the reverse-import impact closure of `file` in `workspace`.
pub fn run(workspace: &Workspace, file: &str) -> Result<ImpactClosureReport, CliError> {
    let target = super::relative(workspace.root.as_std_path(), file)?;
    let graph = graph::build(workspace, &graph::Production::default());
    compute(&graph, &target)
}

/// Computes the reverse-import impact closure of `target` on an existing `graph`.
pub fn compute(graph: &Graph, target: &str) -> Result<ImpactClosureReport, CliError> {
    if !graph.paths.iter().any(|path| path == target) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("File `{target}` is not in the workspace module graph"),
        ));
    }
    let packages = super::file_packages(graph);
    let target_package = packages.get(target).cloned().unwrap_or_default();
    let reverse = reverse_file_edges(graph);

    let mut state = ClosureState::new(target);
    let mut queue = VecDeque::from([(target.to_owned(), 0usize)]);

    while let Some((current, depth)) = queue.pop_front() {
        let Some(importers) = reverse.get(&current) else {
            continue;
        };
        expand_importers(
            &current,
            depth + 1,
            importers,
            &packages,
            &mut state,
            &mut queue,
        );
    }

    state
        .direct
        .sort_by(|a, b| (a.depth, &a.file).cmp(&(b.depth, &b.file)));
    state
        .transitive
        .sort_by(|a, b| (a.depth, &a.file).cmp(&(b.depth, &b.file)));
    let total_affected_files = state.direct.len() + state.transitive.len();

    Ok(ImpactClosureReport {
        kind: "impact-closure",
        language: "rust",
        schema_version: super::SCHEMA_VERSION,
        version: crate::report::TOOL_VERSION,
        target: target.to_owned(),
        package: target_package,
        direct_importers: state.direct,
        transitive_importers: state.transitive,
        affected_packages: state.affected_packages.into_iter().collect(),
        total_affected_files,
        max_depth: state.max_depth,
    })
}

struct ClosureState {
    visited: BTreeSet<String>,
    direct: Vec<ImpactEntry>,
    transitive: Vec<ImpactEntry>,
    affected_packages: BTreeSet<String>,
    max_depth: usize,
}

impl ClosureState {
    fn new(target: &str) -> Self {
        let mut visited = BTreeSet::new();
        visited.insert(target.to_owned());
        Self {
            visited,
            direct: Vec::new(),
            transitive: Vec::new(),
            affected_packages: BTreeSet::new(),
            max_depth: 0,
        }
    }
}

fn expand_importers(
    via: &str,
    next_depth: usize,
    importers: &BTreeSet<String>,
    packages: &BTreeMap<String, String>,
    state: &mut ClosureState,
    queue: &mut VecDeque<(String, usize)>,
) {
    for importer in importers {
        if !state.visited.insert(importer.clone()) {
            continue;
        }
        let package = packages.get(importer).cloned().unwrap_or_default();
        if !package.is_empty() {
            state.affected_packages.insert(package.clone());
        }
        state.max_depth = state.max_depth.max(next_depth);
        let entry = ImpactEntry {
            file: importer.clone(),
            package,
            depth: next_depth,
            via: via.to_owned(),
        };
        if next_depth == 1 {
            state.direct.push(entry);
        } else {
            state.transitive.push(entry);
        }
        queue.push_back((importer.clone(), next_depth));
    }
}

fn reverse_file_edges(graph: &Graph) -> BTreeMap<String, BTreeSet<String>> {
    let mut reverse: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (from, targets) in path::file_imports(graph) {
        for to in targets.into_keys() {
            reverse.entry(to).or_default().insert(from.clone());
        }
    }
    reverse
}
