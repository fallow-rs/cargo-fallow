//! Structured read-only queries against the workspace module graph.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::graph::extract::{ItemKind, Vis};
use crate::graph::{self, Graph};
use crate::trace::path::{self, View};
use crate::workspace::Workspace;

/// Supported read-only graph query operations.
const SUPPORTED_OPS: [&str; 6] = [
    "graph.packages",
    "graph.modules",
    "graph.edges",
    "graph.importers",
    "graph.imports",
    "graph.items",
];

/// Output document for `cargo fallow inspect --query`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GraphQueryReport {
    /// Always `graph-query`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// One result entry per requested query operation, in input order.
    pub results: Vec<GraphQueryResult>,
}

/// Output of one graph query operation.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GraphQueryResult {
    /// Operation name, such as `graph.modules`.
    pub op: String,
    /// Number of returned records.
    pub count: usize,
    /// Structured query records.
    pub data: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QuerySpec {
    op: String,
    #[serde(default = "empty_params")]
    params: Value,
}

fn empty_params() -> Value {
    Value::Object(Map::new())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModulesParams {
    package: Option<String>,
    prefix: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum EdgeView {
    Files,
    Modules,
    Crates,
}

impl From<EdgeView> for View {
    fn from(view: EdgeView) -> Self {
        match view {
            EdgeView::Files => Self::Files,
            EdgeView::Modules => Self::Modules,
            EdgeView::Crates => Self::Crates,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EdgesParams {
    view: Option<EdgeView>,
    from: Option<String>,
    to: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileParams {
    file: String,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ItemKindFilter {
    Module,
    Function,
    Method,
    AssociatedConst,
    AssociatedType,
    Struct,
    Enum,
    Union,
    Trait,
    TypeAlias,
    Const,
    Static,
    Field,
    Variant,
    Reexport,
    Macro,
}

impl ItemKindFilter {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Function => "function",
            Self::Method => "method",
            Self::AssociatedConst => "associated_const",
            Self::AssociatedType => "associated_type",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Union => "union",
            Self::Trait => "trait",
            Self::TypeAlias => "type_alias",
            Self::Const => "const",
            Self::Static => "static",
            Self::Field => "field",
            Self::Variant => "variant",
            Self::Reexport => "reexport",
            Self::Macro => "macro",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemsParams {
    file: Option<String>,
    package: Option<String>,
    kind: Option<ItemKindFilter>,
    visibility: Option<String>,
}

impl GraphQueryReport {
    /// Concise human-readable output for one or more query results.
    pub fn human(&self) -> String {
        let mut text = String::new();
        for result in &self.results {
            let _ = writeln!(text, "{} ({} results)", printable(&result.op), result.count);
            if let Some(rows) = result.data.as_array() {
                for row in rows {
                    let _ = writeln!(text, "  {}", printable(&format_row(row)));
                }
            }
        }
        text
    }
}

fn format_row(row: &Value) -> String {
    let Some(map) = row.as_object() else {
        return row.to_string();
    };
    map.iter()
        .map(|(k, v)| match v {
            Value::String(s) => format!("{k}={s}"),
            other => format!("{k}={other}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses `--query` input and runs every requested query against `workspace`.
pub fn run(workspace: &Workspace, raw: &str) -> Result<GraphQueryReport, CliError> {
    let specs = parse_queries(raw)?;
    let graph = graph::build(workspace, &graph::Production::default());
    execute(workspace, &graph, &specs)
}

fn parse_queries(raw: &str) -> Result<Vec<QuerySpec>, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "Query input cannot be empty.",
        ));
    }
    if trimmed.starts_with('[') {
        let list: Vec<QuerySpec> = serde_json::from_str(trimmed).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("Invalid query JSON array: {err}"),
            )
        })?;
        if list.is_empty() {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                "Query array must contain at least one query object.",
            ));
        }
        return Ok(list);
    }
    if trimmed.starts_with('{') {
        let single: QuerySpec = serde_json::from_str(trimmed).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("Invalid query JSON object: {err}"),
            )
        })?;
        return Ok(vec![single]);
    }
    Ok(vec![QuerySpec {
        op: trimmed.to_owned(),
        params: empty_params(),
    }])
}

fn parse_params<T: DeserializeOwned>(op: &str, params: &Value) -> Result<T, CliError> {
    if !params.is_object() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{op}` requires `params` to be a JSON object."),
        ));
    }
    serde_json::from_value(params.clone()).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("Invalid parameters for `{op}`: {err}"),
        )
    })
}

fn ensure_empty_params(op: &str, params: &Value) -> Result<(), CliError> {
    let Some(map) = params.as_object() else {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{op}` requires `params` to be a JSON object."),
        ));
    };
    if !map.is_empty() {
        let keys = map.keys().cloned().collect::<Vec<_>>().join(", ");
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{op}` accepts no parameters, got: {keys}"),
        ));
    }
    Ok(())
}

fn execute(
    workspace: &Workspace,
    graph: &Graph,
    specs: &[QuerySpec],
) -> Result<GraphQueryReport, CliError> {
    let mut results = Vec::with_capacity(specs.len());
    for spec in specs {
        let rows = match spec.op.as_str() {
            "graph.packages" => {
                ensure_empty_params("graph.packages", &spec.params)?;
                query_packages(workspace, graph)
            }
            "graph.modules" => {
                let params: ModulesParams = parse_params("graph.modules", &spec.params)?;
                query_modules(graph, &params)
            }
            "graph.edges" => {
                let params: EdgesParams = parse_params("graph.edges", &spec.params)?;
                query_edges(graph, &params)
            }
            "graph.importers" => {
                let params: FileParams = parse_params("graph.importers", &spec.params)?;
                query_importers(workspace, graph, &params)?
            }
            "graph.imports" => {
                let params: FileParams = parse_params("graph.imports", &spec.params)?;
                query_imports(workspace, graph, &params)?
            }
            "graph.items" => {
                let params: ItemsParams = parse_params("graph.items", &spec.params)?;
                query_items(workspace, graph, &params)?
            }
            other => {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!(
                        "Unknown graph query operation `{other}`. Supported operations: {}",
                        SUPPORTED_OPS.join(", ")
                    ),
                ));
            }
        };
        let count = rows.len();
        results.push(GraphQueryResult {
            op: spec.op.clone(),
            count,
            data: Value::Array(rows),
        });
    }
    Ok(GraphQueryReport {
        kind: "graph-query",
        language: "rust",
        schema_version: super::SCHEMA_VERSION,
        version: crate::report::TOOL_VERSION,
        results,
    })
}

fn query_packages(workspace: &Workspace, graph: &Graph) -> Vec<Value> {
    let mut files_by_pkg: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for &(file, krate, _) in &graph.file_modules {
        if let Some(path) = graph.paths.get(file as usize) {
            files_by_pkg
                .entry(graph.crates[krate].package.as_str())
                .or_default()
                .insert(path.as_str());
        }
    }
    let module_crates = module_crate_ids(graph);
    let mut modules_by_pkg: BTreeMap<&str, usize> = BTreeMap::new();
    for krate in module_crates {
        *modules_by_pkg
            .entry(graph.crates[krate].package.as_str())
            .or_insert(0) += 1;
    }

    workspace
        .members
        .iter()
        .map(|member| {
            let root = Path::new(&member.manifest_path)
                .parent()
                .and_then(|p| {
                    let s = p.to_string_lossy().replace('\\', "/");
                    (!s.is_empty()).then_some(s)
                })
                .unwrap_or_else(|| ".".to_owned());
            let edition = member
                .targets
                .first()
                .map_or("", |target| target.edition.as_str());
            let file_count = files_by_pkg
                .get(member.name.as_str())
                .map_or(0, BTreeSet::len);
            let module_count = modules_by_pkg
                .get(member.name.as_str())
                .copied()
                .unwrap_or(0);
            json!({
                "name": member.name,
                "root": root,
                "edition": edition,
                "file_count": file_count,
                "module_count": module_count,
            })
        })
        .collect()
}

fn module_crate_ids(graph: &Graph) -> Vec<usize> {
    let mut crates = vec![0usize; graph.modules.len()];
    for (id, krate) in graph.crates.iter().enumerate() {
        crates[krate.root_module] = id;
    }
    for (id, module) in graph.modules.iter().enumerate() {
        if let Some(parent) = module.parent {
            crates[id] = crates[parent];
        }
    }
    crates
}

fn query_modules(graph: &Graph, params: &ModulesParams) -> Vec<Value> {
    let (labels, files) = super::module_labels_and_files(graph);
    let module_crates = module_crate_ids(graph);

    let mut item_counts = vec![0usize; graph.modules.len()];
    for item in &graph.items {
        if item.kind != ItemKind::Impl {
            item_counts[item.module] += 1;
        }
    }

    let mut rows: Vec<(String, String, String, usize)> = Vec::new();
    for (id, label) in labels.into_iter().enumerate() {
        let krate = &graph.crates[module_crates[id]];
        if params
            .package
            .as_deref()
            .is_some_and(|pkg| krate.package != pkg)
        {
            continue;
        }
        if params
            .prefix
            .as_deref()
            .is_some_and(|prefix| !label.starts_with(prefix))
        {
            continue;
        }
        let file = files[id]
            .first()
            .and_then(|&fid| graph.paths.get(fid as usize))
            .cloned()
            .unwrap_or_default();
        rows.push((krate.name.clone(), label, file, item_counts[id]));
    }
    rows.sort_by(|a, b| (&a.1, &a.2).cmp(&(&b.1, &b.2)));
    rows.into_iter()
        .map(|(krate, path, file, item_count)| {
            json!({
                "crate": krate,
                "path": path,
                "file": file,
                "item_count": item_count,
            })
        })
        .collect()
}

fn query_edges(graph: &Graph, params: &EdgesParams) -> Vec<Value> {
    let view: View = params.view.map_or(View::Files, View::from);
    let mut rows: Vec<Value> = path::directed_edges(graph, view)
        .into_iter()
        .filter(|edge| params.from.as_deref().is_none_or(|f| edge.from == f))
        .filter(|edge| params.to.as_deref().is_none_or(|t| edge.to == t))
        .map(|edge| {
            json!({
                "from": edge.from,
                "to": edge.to,
                "file": edge.file,
                "line": edge.line,
            })
        })
        .collect();
    if let Some(max) = params.limit {
        rows.truncate(max);
    }
    rows
}

fn require_workspace_file(
    workspace: &Workspace,
    graph: &Graph,
    raw: &str,
) -> Result<String, CliError> {
    let file = super::relative(workspace.root.as_std_path(), raw)?;
    if !graph.paths.iter().any(|path| path == &file) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("File `{file}` is not in the workspace module graph"),
        ));
    }
    Ok(file)
}

fn query_importers(
    workspace: &Workspace,
    graph: &Graph,
    params: &FileParams,
) -> Result<Vec<Value>, CliError> {
    let target = require_workspace_file(workspace, graph, &params.file)?;
    let packages = super::file_packages(graph);
    let mut rows: Vec<(String, String, u32)> = path::file_imports(graph)
        .into_iter()
        .filter_map(|(from, targets)| {
            let line = targets.get(&target).copied()?;
            let pkg = packages.get(&from).cloned().unwrap_or_default();
            Some((from, pkg, line))
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows
        .into_iter()
        .map(|(file, package, line)| json!({ "file": file, "package": package, "line": line }))
        .collect())
}

fn query_imports(
    workspace: &Workspace,
    graph: &Graph,
    params: &FileParams,
) -> Result<Vec<Value>, CliError> {
    let target = require_workspace_file(workspace, graph, &params.file)?;
    let packages = super::file_packages(graph);
    let imports = path::file_imports(graph);
    let mut rows: Vec<(String, String, u32)> = imports
        .get(&target)
        .into_iter()
        .flat_map(|targets| targets.iter())
        .map(|(to, &line)| {
            let pkg = packages.get(to).cloned().unwrap_or_default();
            (to.clone(), pkg, line)
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows
        .into_iter()
        .map(|(file, package, line)| json!({ "file": file, "package": package, "line": line }))
        .collect())
}

fn validate_visibility(vis: &str) -> Result<(), CliError> {
    let valid = matches!(vis, "private" | "pub" | "pub(crate)" | "pub(super)")
        || vis
            .strip_prefix("pub(in ")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|path| !path.trim().is_empty());
    if valid {
        return Ok(());
    }
    Err(CliError::new(
        ErrorCode::InvalidArgument,
        format!(
            "Invalid visibility filter `{vis}`. Expected `private`, `pub`, `pub(crate)`, \
             `pub(super)`, or `pub(in <path>)`."
        ),
    ))
}

fn query_items(
    workspace: &Workspace,
    graph: &Graph,
    params: &ItemsParams,
) -> Result<Vec<Value>, CliError> {
    let file_filter = params
        .file
        .as_deref()
        .map(|raw| require_workspace_file(workspace, graph, raw))
        .transpose()?;
    if let Some(vis) = params.visibility.as_deref() {
        validate_visibility(vis)?;
    }
    let kind_filter = params.kind.map(ItemKindFilter::as_str);
    let (module_labels, _) = super::module_labels_and_files(graph);

    let mut rows: Vec<(String, u32, String, &'static str, String, String)> = Vec::new();
    for item in &graph.items {
        if item.kind == ItemKind::Impl {
            continue;
        }
        let file = graph.item_file(item);
        if file_filter.as_deref().is_some_and(|f| f != file) {
            continue;
        }
        let krate = &graph.crates[item.krate];
        if params
            .package
            .as_deref()
            .is_some_and(|pkg| krate.package != pkg)
        {
            continue;
        }
        let kind = item.kind.label();
        if kind_filter.is_some_and(|k| k != kind) {
            continue;
        }
        let vis = format_vis(&item.vis);
        if params.visibility.as_deref().is_some_and(|v| v != vis) {
            continue;
        }
        rows.push((
            file.to_owned(),
            item.line,
            item.name.clone(),
            kind,
            vis,
            module_labels[item.module].clone(),
        ));
    }
    rows.sort_by(|a, b| (&a.0, a.1, &a.2).cmp(&(&b.0, b.1, &b.2)));
    Ok(rows
        .into_iter()
        .map(|(file, line, name, kind, visibility, module)| {
            json!({
                "name": name,
                "kind": kind,
                "visibility": visibility,
                "file": file,
                "line": line,
                "module": module,
            })
        })
        .collect())
}

fn format_vis(vis: &Vis) -> String {
    match vis {
        Vis::Private => "private".to_owned(),
        Vis::Public => "pub".to_owned(),
        Vis::Crate => "pub(crate)".to_owned(),
        Vis::Super => "pub(super)".to_owned(),
        Vis::In(path) => format!("pub(in {})", path.join("::")),
    }
}
