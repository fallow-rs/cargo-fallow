//! Item locations and references from the visibility analysis.

use std::path::Path;

use serde::Serialize;

use super::{TracedUse, matching_items, uses_of};
use crate::error::{CliError, ErrorCode};
use crate::graph::Graph;
use crate::graph::extract::ItemKind;
use crate::scope::Scope;
use crate::visibility::config::VisibilityOptions;
use crate::visibility::{self, report};
use crate::workspace::Workspace;

/// The target of an inspection.
#[derive(Debug, Clone)]
pub enum Target {
    /// A workspace source file.
    File(String),
    /// A Rust path or a file and an item name.
    Symbol(String),
}

/// The named items of one file.
pub struct Selection {
    pub file: String,
    pub items: Vec<InspectedItem>,
}

/// A declaration and each reference that the visibility check credits to it.
#[derive(Serialize, schemars::JsonSchema)]
pub struct InspectedItem {
    #[serde(rename = "crate")]
    pub krate: String,
    pub path: String,
    pub item_kind: &'static str,
    pub visibility: String,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
    pub uses: Vec<TracedUse>,
}

impl InspectedItem {
    /// A range overlaps the item, or a point lies inside the item.
    pub fn overlaps(&self, line: u32, column: Option<u32>, end: Option<u32>) -> bool {
        if line > self.end_line || end.unwrap_or(line) < self.line {
            return false;
        }
        let Some(col) = column else { return true };
        if line == self.end_line && col >= self.end_column {
            return false;
        }
        line != self.line || col >= self.column || end.is_some_and(|last| last > line)
    }
}

fn select(graph: &Graph, root: &Path, target: &Target) -> Result<(String, Vec<usize>), CliError> {
    match target {
        Target::File(path) => {
            let file = crate::trace::relative(root, path)?;
            if !(graph.paths.contains(&file)
                || crate::modules::is_rust_file(&file) && root.join(&file).is_file())
            {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("No Rust source file matches `{path}`"),
                ));
            }
            let ids = graph
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.kind != ItemKind::Impl && graph.item_file(item) == file)
                .map(|(id, _)| id)
                .collect();
            Ok((file, ids))
        }
        Target::Symbol(symbol) => {
            let ids = matching_items(graph, root, symbol)?;
            let file = graph.item_file(&graph.items[ids[0]]);
            if ids
                .iter()
                .any(|&id| graph.item_file(&graph.items[id]) != file)
            {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("Several files declare `{symbol}`"),
                )
                .with_help("Use `--symbol FILE:SYMBOL` to select one file."));
            }
            Ok((file.to_owned(), ids))
        }
    }
}

/// Shares the resolution pass with the regular report. The report applies
/// the baseline, suppression comments and severity settings separately.
pub fn inspect(
    graph: &Graph,
    options: &VisibilityOptions,
    workspace: &Workspace,
    scope: &Scope,
    target: &Target,
) -> Result<(report::VisibilityReport, Selection), CliError> {
    let (file, ids) = select(graph, workspace.root.as_std_path(), target)?;
    let check = visibility::check_options(options, workspace.root.clone().into_std_path_buf());
    let (analysis, credits, _) = visibility::analyze_with_context(graph, &check);
    let mut items: Vec<_> = ids
        .into_iter()
        .map(|id| {
            let item = &graph.items[id];
            InspectedItem {
                krate: graph.crates[item.krate].name.clone(),
                path: graph.item_path(id),
                item_kind: item.kind.label(),
                visibility: report::written(&item.vis, item.kind),
                line: item.line,
                column: item.column,
                end_line: item.end_line,
                end_column: item.end_column,
                uses: uses_of(graph, &credits.for_item(id), id),
            }
        })
        .collect();
    items.sort_by_key(|item| (item.line, item.column));
    Ok((
        report::fast(graph, options, scope, analysis),
        Selection { file, items },
    ))
}
