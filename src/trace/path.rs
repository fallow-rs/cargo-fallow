//! Shortest directed routes over resolved Rust imports and paths.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

use serde::Serialize;

use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::graph::extract::Origin;
use crate::graph::resolve::{PathResolution, Resolver};
use crate::graph::{self, FileId, Graph, ModuleId};
use crate::workspace::Workspace;

/// The shortest import route, in source order along the route.
#[derive(Serialize, schemars::JsonSchema)]
pub struct PathTrace {
    kind: &'static str,
    language: &'static str,
    version: &'static str,
    from: String,
    to: String,
    reachable: bool,
    hops: usize,
    path: Vec<ImportHop>,
    reason: &'static str,
}

/// One resolved import or reference.
#[derive(Serialize, schemars::JsonSchema)]
struct ImportHop {
    from: String,
    to: String,
    file: String,
    line: u32,
}

impl PathTrace {
    /// The route with one source location per hop.
    pub fn human(&self) -> String {
        let mut text = format!(
            "{} -> {}: {} ({} hops)\n",
            printable(&self.from),
            printable(&self.to),
            self.reason,
            self.hops
        );
        for hop in &self.path {
            let _ = writeln!(
                text,
                "  {} -> {} at {}:{}",
                printable(&hop.from),
                printable(&hop.to),
                printable(&hop.file),
                hop.line
            );
        }
        text
    }
}

/// View granularity for directed import edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Files,
    Crates,
    Modules,
}

/// One directed resolved import or path edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectedEdge {
    pub from: String,
    pub to: String,
    pub file: String,
    pub line: u32,
}

/// Files can share a module under different cfg conditions. Conversely,
/// inline modules share a file. Use the source location for a file query.
struct Nodes<'g> {
    graph: &'g Graph,
    view: View,
    labels: Vec<String>,
    module_ids: Vec<usize>,
    file_ids: Vec<usize>,
    files: Vec<Vec<FileId>>,
}

impl<'g> Nodes<'g> {
    fn new(graph: &'g Graph, view: View) -> Self {
        let count = graph.modules.len();
        let mut modules: Vec<_> = (0..count).collect();
        let (mut labels, files) = super::module_labels_and_files(graph);
        for (id, module) in graph.modules.iter().enumerate() {
            if let Some(parent) = module.parent
                && matches!(view, View::Crates)
            {
                modules[id] = modules[parent];
            }
        }
        let mut by_path = BTreeMap::new();
        let file_ids = graph
            .paths
            .iter()
            .enumerate()
            .map(|(index, path)| *by_path.entry(path).or_insert(index))
            .collect();
        if matches!(view, View::Files) {
            labels.clone_from(&graph.paths);
        }
        Self {
            graph,
            view,
            labels,
            module_ids: modules,
            file_ids,
            files,
        }
    }

    fn id(&self, module: ModuleId, file: FileId) -> usize {
        match self.view {
            View::Files => self.file_ids[file as usize],
            View::Modules | View::Crates => self.module_ids[module],
        }
    }

    fn endpoints(&self, name: &str) -> Result<BTreeSet<usize>, CliError> {
        let mut ids = BTreeSet::new();
        if matches!(self.view, View::Files) {
            for (index, path) in self.graph.paths.iter().enumerate() {
                if path == name {
                    ids.insert(self.file_ids[index]);
                }
            }
        } else {
            for (index, &id) in self.module_ids.iter().enumerate() {
                if self.labels[id] == name
                    || self.files[index]
                        .iter()
                        .any(|&file| self.graph.paths[file as usize] == name)
                {
                    ids.insert(id);
                }
            }
        }
        if ids.is_empty() {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("No workspace file, module or crate matches `{name}`"),
            ));
        }
        Ok(ids)
    }

    fn targets(&self, resolved: PathResolution, mut add: impl FnMut(usize)) {
        if let Some(index) = resolved.via {
            let import = &self.graph.imports[index];
            add(self.id(import.module, import.file));
            return;
        }
        let mut modules = resolved.modules;
        for id in resolved.items {
            let item = &self.graph.items[id];
            if let Some(child) = item.child_module {
                modules.push(child);
            } else {
                add(self.id(item.module, item.file));
            }
        }
        for module in modules {
            for &file in &self.files[module] {
                add(self.id(module, file));
            }
        }
    }
}

type Site = (String, u32);
type Edges = Vec<BTreeMap<usize, Site>>;

fn add_edges(
    graph: &Graph,
    nodes: &Nodes<'_>,
    edges: &mut Edges,
    source: (ModuleId, FileId, u32),
    resolved: PathResolution,
) {
    if !resolved.exact || resolved.guessed {
        return;
    }
    let (module, file, line) = source;
    let from = nodes.id(module, file);
    nodes.targets(resolved, |to| {
        if from != to {
            let site = (graph.paths[file as usize].clone(), line);
            edges[from]
                .entry(to)
                .and_modify(|prev| {
                    if *prev > site {
                        prev.clone_from(&site);
                    }
                })
                .or_insert(site);
        }
    });
}

fn imports(graph: &Graph, nodes: &Nodes<'_>) -> Edges {
    let resolver = Resolver::new(graph);
    let mut edges = vec![BTreeMap::new(); nodes.labels.len()];
    for (index, import) in graph.imports.iter().enumerate() {
        add_edges(
            graph,
            nodes,
            &mut edges,
            (import.module, import.file, import.line),
            resolver.resolve_import(index),
        );
    }
    for reference in graph.refs() {
        let Some(path) = reference.path() else {
            continue;
        };
        if !matches!(
            reference.origin,
            Origin::Body | Origin::Signature | Origin::Macro
        ) || !path.qualified()
        {
            continue;
        }
        let resolved = resolver.resolve_ref_path(reference.krate, reference.module, path);
        add_edges(
            graph,
            nodes,
            &mut edges,
            (reference.module, reference.file, reference.line),
            resolved,
        );
    }
    edges
}

/// All directed resolved import and path edges in `view`, sorted deterministically.
pub fn directed_edges(graph: &Graph, view: View) -> Vec<DirectedEdge> {
    let nodes = Nodes::new(graph, view);
    let mut out = Vec::new();
    for (from, targets) in imports(graph, &nodes).into_iter().enumerate() {
        for (to, (file, line)) in targets {
            out.push(DirectedEdge {
                from: nodes.labels[from].clone(),
                to: nodes.labels[to].clone(),
                file,
                line,
            });
        }
    }
    out.sort_by(|a, b| (&a.from, &a.to, &a.file, a.line).cmp(&(&b.from, &b.to, &b.file, b.line)));
    out.dedup();
    out
}

/// The files that each file imports from or names in a qualified path, with
/// the first line of the reference.
pub fn file_imports(graph: &Graph) -> BTreeMap<String, BTreeMap<String, u32>> {
    let nodes = Nodes::new(graph, View::Files);
    let mut files: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    for (from, targets) in imports(graph, &nodes).into_iter().enumerate() {
        for (to, (_, line)) in targets {
            files
                .entry(nodes.labels[from].clone())
                .or_default()
                .insert(nodes.labels[to].clone(), line);
        }
    }
    files
}

fn shortest(
    nodes: &Nodes<'_>,
    edges: &Edges,
    starts: BTreeSet<usize>,
    ends: &BTreeSet<usize>,
) -> Option<Vec<ImportHop>> {
    let mut queue: VecDeque<_> = starts.iter().copied().collect();
    let mut seen = starts;
    let mut previous: BTreeMap<usize, (usize, Site)> = BTreeMap::new();
    while let Some(mut id) = queue.pop_front() {
        if ends.contains(&id) {
            let mut path = Vec::new();
            while let Some(&(parent, (ref file, line))) = previous.get(&id) {
                path.push(ImportHop {
                    from: nodes.labels[parent].clone(),
                    to: nodes.labels[id].clone(),
                    file: file.clone(),
                    line,
                });
                id = parent;
            }
            path.reverse();
            return Some(path);
        }
        for (&next, site) in &edges[id] {
            if seen.insert(next) {
                previous.insert(next, (id, site.clone()));
                queue.push_back(next);
            }
        }
    }
    None
}

fn endpoint(workspace: &Workspace, name: &str) -> Result<String, CliError> {
    if crate::modules::is_rust_file(name) || name.contains(['/', '\\']) {
        return super::relative(workspace.root.as_std_path(), name);
    }
    Ok(graph::crate_name(name))
}

/// Searches from all matching targets in the workspace.
pub fn find(workspace: &Workspace, from: &str, to: &str) -> Result<PathTrace, CliError> {
    let from = endpoint(workspace, from)?;
    let to = endpoint(workspace, to)?;
    let graph = graph::build(workspace, &graph::Production::default());
    let view = if [from.as_str(), to.as_str()]
        .iter()
        .all(|s| graph.paths.iter().any(|p| p == s))
    {
        View::Files
    } else if [from.as_str(), to.as_str()]
        .iter()
        .all(|s| graph.crates.iter().any(|c| c.name == *s))
    {
        View::Crates
    } else {
        View::Modules
    };
    let nodes = Nodes::new(&graph, view);
    let starts = nodes.endpoints(&from)?;
    let ends = nodes.endpoints(&to)?;
    let route = shortest(&nodes, &imports(&graph, &nodes), starts, &ends);
    let reason = match &route {
        None => "No import path connects the targets.",
        Some(path) if path.is_empty() => "The targets share a node.",
        Some(_) => "A shortest import path connects the targets.",
    };
    let reachable = route.is_some();
    let path = route.unwrap_or_default();
    Ok(PathTrace {
        kind: "path-trace",
        version: crate::report::TOOL_VERSION,
        language: "rust",
        from,
        to,
        reachable,
        hops: path.len(),
        path,
        reason,
    })
}

/// Modules and their direct import targets in the same graph as a path trace.
pub fn dependencies(workspace: &Workspace) -> Vec<serde_json::Value> {
    let graph = graph::build(workspace, &graph::Production::default());
    let nodes = Nodes::new(&graph, View::Modules);
    imports(&graph, &nodes).into_iter().enumerate().map(|(id, targets)| {
        let paths: Vec<_> = nodes.files[id].iter().map(|&file| &graph.paths[file as usize]).collect();
        serde_json::json!({"name": nodes.labels[id], "paths": paths, "imports": targets.keys().collect::<Vec<_>>()})
    }).collect()
}
