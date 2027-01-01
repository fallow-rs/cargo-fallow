//! Multi-hop syntactic symbol caller and callee chains.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use ra_ap_syntax::ast::{self, AstNode, HasLoopBody, HasName};
use ra_ap_syntax::{SyntaxNode, TextRange, TextSize};
use serde::Serialize;

use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::graph::extract::{ItemKind, Origin, path_segments};
use crate::graph::refs::RefForm;
use crate::graph::resolve::Resolver;
use crate::graph::{self, Graph, ItemId};
use crate::parse::with_parsed;
use crate::workspace::Workspace;

/// Maximum number of hops recorded per direction to bound huge graphs.
const MAX_HOPS: usize = 500;

/// Multi-hop caller and callee trace for one workspace symbol.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct SymbolChainTrace {
    /// Always `trace-chain`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Canonical target symbol name.
    pub target: String,
    /// Maximum traversal depth requested.
    pub depth: u32,
    /// Multi-hop callers of the target symbol.
    pub callers: Vec<ChainHop>,
    /// Potential callers that cannot be resolved as direct function-to-function edges.
    pub unresolved_callers: Vec<UnresolvedCall>,
    /// Multi-hop resolved workspace callees of the target symbol.
    pub callees: Vec<ChainHop>,
    /// Calls inside visited bodies that cannot resolve to a unique workspace item.
    pub unresolved_callees: Vec<UnresolvedCall>,
    /// True when more callers or callees exist beyond `depth` or the output cap.
    pub truncated: bool,
}

/// One resolved caller or callee hop.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ChainHop {
    /// Canonical symbol path (`crate::path::item`).
    pub symbol: String,
    /// File containing the call site or symbol declaration, relative to workspace root.
    pub file: String,
    /// One-based line of the call site.
    pub line: u32,
    /// Hop distance from the target symbol.
    pub depth: u32,
    /// Adjacent symbol at `depth - 1`.
    pub via: String,
}

/// One unresolved call site or non-function caller site.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct UnresolvedCall {
    /// Written callee expression, method name, or enclosing non-function owner.
    pub name: String,
    /// File containing the site, relative to workspace root.
    pub file: String,
    /// One-based line of the site.
    pub line: u32,
    /// Reason the edge is unresolved.
    #[schemars(extend("enum" = [
        "method-call",
        "macro-call",
        "macro-token",
        "external-call",
        "dynamic-call",
        "unresolved-call",
        "non-function-owner"
    ]))]
    pub reason: &'static str,
}

impl SymbolChainTrace {
    /// Concise human-readable summary of callers, callees, and unresolved calls.
    pub fn human(&self) -> String {
        let mut text = format!(
            "Call chain for {} (depth {})\n",
            printable(&self.target),
            self.depth
        );
        write_hops(&mut text, "Callers", &self.callers);
        write_unresolved(&mut text, "Unresolved callers", &self.unresolved_callers);
        write_hops(&mut text, "Callees", &self.callees);
        write_unresolved(&mut text, "Unresolved callees", &self.unresolved_callees);
        if self.truncated {
            let _ = writeln!(text, "\nTruncated at depth {}.", self.depth);
        }
        text
    }
}

fn write_hops(text: &mut String, heading: &str, hops: &[ChainHop]) {
    if hops.is_empty() {
        return;
    }
    let _ = writeln!(text, "\n{heading} ({}):", hops.len());
    for hop in hops {
        let _ = writeln!(
            text,
            "  [{}] {} at {}:{} via {}",
            hop.depth,
            printable(&hop.symbol),
            printable(&hop.file),
            hop.line,
            printable(&hop.via)
        );
    }
}

fn write_unresolved(text: &mut String, heading: &str, calls: &[UnresolvedCall]) {
    if calls.is_empty() {
        return;
    }
    let _ = writeln!(text, "\n{heading} ({}):", calls.len());
    for call in calls {
        let _ = writeln!(
            text,
            "  {} at {}:{} ({})",
            printable(&call.name),
            printable(&call.file),
            call.line,
            call.reason
        );
    }
}

/// Options for [`run`].
pub struct ChainRequest<'a> {
    pub target: &'a str,
    pub callers: bool,
    pub callees: bool,
    pub depth: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CallEdge {
    target: ItemId,
    file: String,
    line: u32,
    single_segment: Option<String>,
}

type Adjacency = BTreeMap<ItemId, Vec<CallEdge>>;

struct CallIndex {
    callers: Adjacency,
    callees: Adjacency,
    resolved_sites: BTreeSet<(ItemId, u32, String)>,
    non_fn_callers: BTreeMap<ItemId, Vec<UnresolvedCall>>,
    macro_token_callers: BTreeMap<ItemId, Vec<UnresolvedCall>>,
    method_call_sites: BTreeMap<String, Vec<(Option<ItemId>, String, u32)>>,
}

/// Runs multi-hop caller and callee traversal for `request.target`.
pub fn run(
    workspace: &Workspace,
    request: &ChainRequest<'_>,
) -> Result<SymbolChainTrace, CliError> {
    let graph = graph::build(workspace, &graph::Production::default());
    let root = workspace.root.as_std_path();
    let targets = super::matching_items(&graph, root, request.target)?;
    let target_label = unique_target_label(&graph, request.target, &targets)?;
    let index = build_call_index(&graph);
    let mut shadows = ShadowCache::new(root, &graph);

    let mut truncated = false;
    let (callers, unresolved_callers) = if request.callers {
        let (hops, cut, visited) = walk_hops(
            &graph,
            &targets,
            &index.callers,
            request.depth,
            &mut shadows,
        );
        truncated |= cut;
        let unresolved = collect_unresolved_callers(&graph, &visited, &index);
        (hops, unresolved)
    } else {
        (Vec::new(), Vec::new())
    };

    let (callees, unresolved_callees) = if request.callees {
        let (hops, cut, visited) = walk_hops(
            &graph,
            &targets,
            &index.callees,
            request.depth,
            &mut shadows,
        );
        truncated |= cut;
        let unresolved = collect_unresolved_callees(root, &graph, &visited, &index);
        (hops, unresolved)
    } else {
        (Vec::new(), Vec::new())
    };

    Ok(SymbolChainTrace {
        kind: "trace-chain",
        language: "rust",
        schema_version: super::SCHEMA_VERSION,
        version: crate::report::TOOL_VERSION,
        target: target_label,
        depth: request.depth,
        callers,
        unresolved_callers,
        callees,
        unresolved_callees,
        truncated,
    })
}

fn unique_target_label(graph: &Graph, raw: &str, targets: &[ItemId]) -> Result<String, CliError> {
    let distinct: BTreeSet<String> = targets.iter().map(|&id| symbol_name(graph, id)).collect();
    if distinct.len() > 1 {
        let names = distinct.into_iter().collect::<Vec<_>>().join(", ");
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("Ambiguous symbol `{raw}` matches multiple items: {names}"),
        )
        .with_help("Give a qualified symbol name such as `crate::Type::method`."));
    }
    Ok(distinct
        .into_iter()
        .next()
        .unwrap_or_else(|| raw.to_owned()))
}

fn symbol_name(graph: &Graph, id: ItemId) -> String {
    let item = &graph.items[id];
    format!("{}::{}", graph.crates[item.krate].name, graph.item_path(id))
}

const fn is_callable(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Function | ItemKind::Method)
}

fn build_call_index(graph: &Graph) -> CallIndex {
    let resolver = Resolver::new(graph);
    let mut index = CallIndex {
        callers: BTreeMap::new(),
        callees: BTreeMap::new(),
        resolved_sites: BTreeSet::new(),
        non_fn_callers: BTreeMap::new(),
        macro_token_callers: BTreeMap::new(),
        method_call_sites: BTreeMap::new(),
    };
    for reference in graph.refs() {
        index_reference(graph, &resolver, reference, &mut index);
    }
    for edges in index.callers.values_mut().chain(index.callees.values_mut()) {
        edges.sort();
        edges.dedup();
    }
    index
}

fn index_reference(
    graph: &Graph,
    resolver: &Resolver<'_>,
    reference: crate::graph::refs::RefView<'_>,
    index: &mut CallIndex,
) {
    let file = graph
        .paths
        .get(reference.file as usize)
        .map_or("", String::as_str);
    if reference.form() == RefForm::Method
        && let Some(name) = reference.member_name()
    {
        index
            .method_call_sites
            .entry(name.to_owned())
            .or_default()
            .push((reference.owner, file.to_owned(), reference.line));
        return;
    }
    if !matches!(
        reference.origin,
        Origin::Body | Origin::Signature | Origin::Macro | Origin::PublicMacro
    ) {
        return;
    }
    let Some(path) = reference.path() else {
        return;
    };
    let resolved = resolver.resolve_ref_path(reference.krate, reference.module, path);
    if !resolved.exact || resolved.guessed {
        return;
    }
    let segments: Vec<&str> = path.names().collect();
    let written = segments.join("::");
    let single = (segments.len() == 1).then(|| written.clone());
    record_resolved_items(
        graph,
        reference,
        &written,
        single.as_deref(),
        &resolved.items,
        index,
    );
}

fn record_resolved_items(
    graph: &Graph,
    reference: crate::graph::refs::RefView<'_>,
    written: &str,
    single: Option<&str>,
    items: &[ItemId],
    index: &mut CallIndex,
) {
    let file = graph
        .paths
        .get(reference.file as usize)
        .map_or("", String::as_str);
    let line = reference.line;
    let is_macro_origin = matches!(reference.origin, Origin::Macro | Origin::PublicMacro);
    let owner_is_macro = reference
        .owner
        .is_some_and(|id| graph.items[id].kind == ItemKind::Macro);

    for &callee in items {
        let kind = graph.items[callee].kind;
        if let Some(owner) = reference.owner
            && (is_callable(kind) || matches!(kind, ItemKind::Struct | ItemKind::Variant))
        {
            record_resolved_site(graph, owner, line, written, index);
        }
        if is_macro_origin && (owner_is_macro || reference.owner.is_none()) {
            let name = reference
                .owner
                .map_or_else(|| written.to_owned(), |id| symbol_name(graph, id));
            index
                .macro_token_callers
                .entry(callee)
                .or_default()
                .push(UnresolvedCall {
                    name,
                    file: file.to_owned(),
                    line,
                    reason: "macro-token",
                });
            continue;
        }
        record_owner_edge(
            graph,
            reference.owner,
            callee,
            file,
            line,
            single,
            written,
            index,
        );
    }
}

fn record_resolved_site(
    graph: &Graph,
    owner: ItemId,
    line: u32,
    written: &str,
    index: &mut CallIndex,
) {
    index
        .resolved_sites
        .insert((owner, line, written.to_owned()));
    if let Some(parent) = graph.items[owner].parent
        && let Some(self_ty) = &graph.items[parent].impl_self
    {
        let prefix = format!("{}::", self_ty.join("::"));
        if let Some(rest) = written.strip_prefix(&prefix) {
            index
                .resolved_sites
                .insert((owner, line, format!("Self::{rest}")));
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "edge recording passes graph, owner, callee, site metadata, and index"
)]
fn record_owner_edge(
    graph: &Graph,
    owner: Option<ItemId>,
    callee: ItemId,
    file: &str,
    line: u32,
    single: Option<&str>,
    written: &str,
    index: &mut CallIndex,
) {
    let Some(owner) = owner else {
        index
            .non_fn_callers
            .entry(callee)
            .or_default()
            .push(UnresolvedCall {
                name: written.to_owned(),
                file: file.to_owned(),
                line,
                reason: "non-function-owner",
            });
        return;
    };
    if callee == owner {
        return;
    }
    if !is_callable(graph.items[owner].kind) {
        index
            .non_fn_callers
            .entry(callee)
            .or_default()
            .push(UnresolvedCall {
                name: symbol_name(graph, owner),
                file: file.to_owned(),
                line,
                reason: "non-function-owner",
            });
        return;
    }
    let single_segment = single.map(str::to_owned);
    index.callers.entry(callee).or_default().push(CallEdge {
        target: owner,
        file: file.to_owned(),
        line,
        single_segment: single_segment.clone(),
    });
    if is_callable(graph.items[callee].kind) {
        index.callees.entry(owner).or_default().push(CallEdge {
            target: callee,
            file: file.to_owned(),
            line,
            single_segment,
        });
    }
}

struct ShadowCache<'a> {
    root: &'a Path,
    graph: &'a Graph,
    files: BTreeMap<String, BTreeSet<(u32, String)>>,
}

impl<'a> ShadowCache<'a> {
    fn new(root: &'a Path, graph: &'a Graph) -> Self {
        Self {
            root,
            graph,
            files: BTreeMap::new(),
        }
    }

    fn is_shadowed(&mut self, file: &str, line: u32, name: &str) -> bool {
        if !self.files.contains_key(file) {
            let set = compute_shadowed_calls(self.root, self.graph, file);
            self.files.insert(file.to_owned(), set);
        }
        self.files
            .get(file)
            .is_some_and(|set| set.contains(&(line, name.to_owned())))
    }
}

fn compute_shadowed_calls(root: &Path, graph: &Graph, file: &str) -> BTreeSet<(u32, String)> {
    let Ok(source) = fs::read_to_string(root.join(file)) else {
        return BTreeSet::new();
    };
    let edition = graph
        .file_modules
        .iter()
        .find(|&&(fid, _, _)| graph.paths.get(fid as usize).is_some_and(|p| p == file))
        .map_or(crate::parse::Edition::Edition2021, |&(_, krate, _)| {
            graph.crates[krate].edition
        });
    with_parsed(&source, edition, |parsed, text| {
        let starts = line_starts(text);
        let bindings = collect_local_bindings(parsed.syntax());
        let mut shadowed = BTreeSet::new();
        for node in parsed.syntax().descendants() {
            let Some(call) = ast::CallExpr::cast(node) else {
                continue;
            };
            let Some(ast::Expr::PathExpr(path_expr)) = call.expr() else {
                continue;
            };
            let Some(path) = path_expr.path() else {
                continue;
            };
            let (segments, global) = path_segments(&path);
            if segments.len() == 1 && !global {
                let offset = path_expr.syntax().text_range().start();
                if is_bound_at(&bindings, &segments[0], offset) {
                    let line = line_col_at(&starts, text, usize::from(offset)).0;
                    shadowed.insert((line, segments[0].clone()));
                }
            }
        }
        shadowed
    })
    .unwrap_or_default()
}

struct WalkState {
    seen: BTreeSet<ItemId>,
    queue: VecDeque<(ItemId, u32)>,
    expanded: Vec<ItemId>,
    hops: Vec<ChainHop>,
    max_depth: u32,
    truncated: bool,
}

fn walk_hops(
    graph: &Graph,
    starts: &[ItemId],
    adjacency: &Adjacency,
    max_depth: u32,
    shadows: &mut ShadowCache<'_>,
) -> (Vec<ChainHop>, bool, Vec<ItemId>) {
    let mut state = WalkState {
        seen: starts.iter().copied().collect(),
        queue: starts.iter().map(|&id| (id, 0)).collect(),
        expanded: starts.to_vec(),
        hops: Vec::new(),
        max_depth,
        truncated: false,
    };

    while let Some((current, depth)) = state.queue.pop_front() {
        let Some(neighbors) = adjacency.get(&current) else {
            continue;
        };
        if depth >= state.max_depth {
            state.truncated |= neighbors
                .iter()
                .any(|edge| !state.seen.contains(&edge.target) && !edge_is_shadowed(edge, shadows));
            continue;
        }
        expand_neighbors(graph, current, depth, neighbors, shadows, &mut state);
    }

    state.hops.sort_by(|a, b| {
        (a.depth, &a.symbol, &a.file, a.line).cmp(&(b.depth, &b.symbol, &b.file, b.line))
    });
    (state.hops, state.truncated, state.expanded)
}

fn edge_is_shadowed(edge: &CallEdge, shadows: &mut ShadowCache<'_>) -> bool {
    edge.single_segment
        .as_deref()
        .is_some_and(|name| shadows.is_shadowed(&edge.file, edge.line, name))
}

fn expand_neighbors(
    graph: &Graph,
    current: ItemId,
    depth: u32,
    neighbors: &[CallEdge],
    shadows: &mut ShadowCache<'_>,
    state: &mut WalkState,
) {
    let via = symbol_name(graph, current);
    for edge in neighbors {
        if edge_is_shadowed(edge, shadows) || !state.seen.insert(edge.target) {
            continue;
        }
        if state.hops.len() >= MAX_HOPS {
            state.truncated = true;
            break;
        }
        state.hops.push(ChainHop {
            symbol: symbol_name(graph, edge.target),
            file: edge.file.clone(),
            line: edge.line,
            depth: depth + 1,
            via: via.clone(),
        });
        if depth + 1 < state.max_depth {
            state.expanded.push(edge.target);
        }
        state.queue.push_back((edge.target, depth + 1));
    }
}

fn collect_unresolved_callers(
    graph: &Graph,
    visited: &[ItemId],
    index: &CallIndex,
) -> Vec<UnresolvedCall> {
    let mut found = Vec::new();
    for &id in visited {
        if let Some(entries) = index.non_fn_callers.get(&id) {
            found.extend(entries.iter().cloned());
        }
        if let Some(entries) = index.macro_token_callers.get(&id) {
            found.extend(entries.iter().cloned());
        }
        let item = &graph.items[id];
        if item.kind == ItemKind::Method
            && let Some(sites) = index.method_call_sites.get(&item.name)
        {
            for (owner, file, line) in sites {
                if *owner != Some(id) {
                    found.push(UnresolvedCall {
                        name: item.name.clone(),
                        file: file.clone(),
                        line: *line,
                        reason: "method-call",
                    });
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn collect_unresolved_callees(
    root: &Path,
    graph: &Graph,
    visited_bodies: &[ItemId],
    index: &CallIndex,
) -> Vec<UnresolvedCall> {
    let mut by_file: BTreeMap<&str, Vec<ItemId>> = BTreeMap::new();
    for &id in visited_bodies {
        let item = &graph.items[id];
        if is_callable(item.kind) {
            by_file.entry(graph.item_file(item)).or_default().push(id);
        }
    }

    let mut found = Vec::new();
    for (file, item_ids) in by_file {
        collect_file_unresolved(root, graph, file, &item_ids, index, &mut found);
    }
    found.sort();
    found.dedup();
    found
}

#[derive(Clone, Copy)]
struct ItemSpan {
    id: ItemId,
    start: (u32, u32),
    end: (u32, u32),
}

fn collect_file_unresolved(
    root: &Path,
    graph: &Graph,
    file: &str,
    item_ids: &[ItemId],
    index: &CallIndex,
    found: &mut Vec<UnresolvedCall>,
) {
    let Ok(source) = fs::read_to_string(root.join(file)) else {
        return;
    };
    let edition = graph.crates[graph.items[item_ids[0]].krate].edition;
    let spans: Vec<ItemSpan> = item_ids
        .iter()
        .map(|&id| {
            let item = &graph.items[id];
            ItemSpan {
                id,
                start: (item.line, item.column),
                end: (item.end_line, item.end_column),
            }
        })
        .collect();
    let Ok(calls) = with_parsed(&source, edition, |parsed, text| {
        scan_file_calls(parsed, text, &spans)
    }) else {
        return;
    };
    for (owner, name, line, kind) in calls {
        if let Some(entry) = classify_unresolved_call(owner, name, file, line, kind, index) {
            found.push(entry);
        }
    }
}

fn classify_unresolved_call(
    owner: ItemId,
    name: String,
    file: &str,
    line: u32,
    kind: RawCallKind,
    index: &CallIndex,
) -> Option<UnresolvedCall> {
    let reason = match kind {
        RawCallKind::Method => "method-call",
        RawCallKind::Macro => "macro-call",
        RawCallKind::Dynamic => "dynamic-call",
        RawCallKind::Path { qualified } => {
            if index.resolved_sites.contains(&(owner, line, name.clone())) {
                return None;
            }
            if qualified {
                "external-call"
            } else {
                "unresolved-call"
            }
        }
    };
    Some(UnresolvedCall {
        name,
        file: file.to_owned(),
        line,
        reason,
    })
}

#[derive(Clone, Copy)]
enum RawCallKind {
    Method,
    Macro,
    Dynamic,
    Path { qualified: bool },
}

fn scan_file_calls(
    parsed: &ra_ap_syntax::SourceFile,
    text: &str,
    spans: &[ItemSpan],
) -> Vec<(ItemId, String, u32, RawCallKind)> {
    let starts = line_starts(text);
    let bindings = collect_local_bindings(parsed.syntax());
    let mut out = Vec::new();
    for node in parsed.syntax().descendants() {
        let offset = node.text_range().start();
        let pos = line_col_at(&starts, text, usize::from(offset));
        let Some(owner) = enclosing_item(spans, pos) else {
            continue;
        };
        if let Some(entry) = extract_node_call(node, owner, pos.0, &starts, text, &bindings) {
            out.push(entry);
        }
    }
    out
}

fn extract_node_call(
    node: SyntaxNode,
    owner: ItemId,
    line: u32,
    starts: &[usize],
    text: &str,
    bindings: &[(String, TextRange)],
) -> Option<(ItemId, String, u32, RawCallKind)> {
    if let Some(call) = ast::MethodCallExpr::cast(node.clone()) {
        let name = call.name_ref()?;
        let name_line = line_col_at(
            starts,
            text,
            usize::from(name.syntax().text_range().start()),
        )
        .0;
        return Some((
            owner,
            name.text().to_string(),
            name_line,
            RawCallKind::Method,
        ));
    }
    if let Some(mac) = ast::MacroCall::cast(node.clone()) {
        let (segments, _) = path_segments(&mac.path()?);
        let last = segments.last()?;
        return Some((owner, format!("{last}!"), line, RawCallKind::Macro));
    }
    let call = ast::CallExpr::cast(node)?;
    extract_call_expr(call.expr()?, owner, line, bindings)
}

fn extract_call_expr(
    expr: ast::Expr,
    owner: ItemId,
    line: u32,
    bindings: &[(String, TextRange)],
) -> Option<(ItemId, String, u32, RawCallKind)> {
    if let ast::Expr::PathExpr(path_expr) = expr {
        let (segments, global) = path_segments(&path_expr.path()?);
        if segments.is_empty() {
            return None;
        }
        let written = segments.join("::");
        if segments.len() == 1
            && !global
            && is_bound_at(bindings, &written, path_expr.syntax().text_range().start())
        {
            return Some((owner, written, line, RawCallKind::Dynamic));
        }
        return Some((
            owner,
            written,
            line,
            RawCallKind::Path {
                qualified: segments.len() > 1,
            },
        ));
    }
    let label = expr.syntax().text().to_string();
    let compact = label.split_whitespace().collect::<Vec<_>>().join(" ");
    Some((owner, compact, line, RawCallKind::Dynamic))
}

fn collect_local_bindings(root: &SyntaxNode) -> Vec<(String, TextRange)> {
    let mut out = Vec::new();
    for node in root.descendants() {
        collect_node_bindings(&node, &mut out);
    }
    out
}

fn collect_node_bindings(node: &SyntaxNode, out: &mut Vec<(String, TextRange)>) {
    if let Some((pat, scope)) =
        direct_scoped_binding(node).or_else(|| trailing_scoped_binding(node))
    {
        push_pat_idents(&pat, scope, out);
    }
}

fn direct_scoped_binding(node: &SyntaxNode) -> Option<(SyntaxNode, TextRange)> {
    if let Some(func) = ast::Fn::cast(node.clone()) {
        return Some((
            func.param_list()?.syntax().clone(),
            func.body()?.syntax().text_range(),
        ));
    }
    if let Some(closure) = ast::ClosureExpr::cast(node.clone()) {
        return Some((
            closure.param_list()?.syntax().clone(),
            closure.body()?.syntax().text_range(),
        ));
    }
    if let Some(for_expr) = ast::ForExpr::cast(node.clone()) {
        return Some((
            for_expr.pat()?.syntax().clone(),
            for_expr.loop_body()?.syntax().text_range(),
        ));
    }
    let arm = ast::MatchArm::cast(node.clone())?;
    Some((
        arm.pat()?.syntax().clone(),
        arm.expr()?.syntax().text_range(),
    ))
}

fn trailing_scoped_binding(node: &SyntaxNode) -> Option<(SyntaxNode, TextRange)> {
    let (pat, start) = if let Some(stmt) = ast::LetStmt::cast(node.clone()) {
        (
            stmt.pat()?.syntax().clone(),
            stmt.syntax().text_range().end(),
        )
    } else {
        let let_expr = ast::LetExpr::cast(node.clone())?;
        (
            let_expr.pat()?.syntax().clone(),
            let_expr.syntax().text_range().end(),
        )
    };
    let end = node.parent()?.text_range().end();
    (start <= end).then(|| (pat, TextRange::new(start, end)))
}

fn push_pat_idents(node: &SyntaxNode, scope: TextRange, out: &mut Vec<(String, TextRange)>) {
    for desc in node.descendants() {
        if let Some(ident) = ast::IdentPat::cast(desc)
            && let Some(name) = ident.name()
        {
            let text = name.text();
            let plain = text.strip_prefix("r#").unwrap_or(text);
            if plain != "_" {
                out.push((plain.to_owned(), scope));
            }
        }
    }
}

fn is_bound_at(bindings: &[(String, TextRange)], name: &str, offset: TextSize) -> bool {
    bindings
        .iter()
        .any(|(bound, range)| bound == name && range.contains(offset))
}

fn enclosing_item(spans: &[ItemSpan], pos: (u32, u32)) -> Option<ItemId> {
    spans
        .iter()
        .filter(|span| pos >= span.start && pos <= span.end)
        .min_by_key(|span| {
            (
                span.end.0.saturating_sub(span.start.0),
                span.end.1.saturating_sub(span.start.1),
            )
        })
        .map(|span| span.id)
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn line_col_at(starts: &[usize], text: &str, offset: usize) -> (u32, u32) {
    let idx = starts
        .partition_point(|&start| start <= offset)
        .saturating_sub(1);
    let line_start = starts[idx];
    let col = text.get(line_start..offset).map_or(1, |slice| {
        u32::try_from(slice.chars().count()).unwrap_or(u32::MAX) + 1
    });
    (u32::try_from(idx + 1).unwrap_or(u32::MAX), col)
}
