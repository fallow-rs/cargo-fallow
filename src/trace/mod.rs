//! The shared parts of `--trace` on `visibility`, `deps` and `dupes`.
//!
//! A trace shows why the check keeps or reports one item: each place in code
//! that uses it, and each fact that keeps it. A trace is not a report. It has
//! no gate, so the run exits 0 when the item exists.

pub mod chain;
pub mod error;
pub mod impact;
pub mod path;
pub mod query;

use std::collections::BTreeMap;

use fallow_report_protocol::exit_code::EXIT_OK;

use crate::console;
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::graph::extract::ItemKind;
use crate::graph::{FileId, Graph, ItemId, crate_name};

/// The version of the shape of each trace document. A change that removes a
/// member or changes its type increments it.
pub const SCHEMA_VERSION: u32 = 1;

/// Stops a trace in a format other than human text and JSON. `command` is
/// the name of the command, for the message.
pub fn check_format(format: Format, command: &str) -> Result<(), CliError> {
    if matches!(format, Format::Human | Format::Json) {
        return Ok(());
    }
    Err(CliError::new(
        ErrorCode::InvalidArgument,
        format!("`{command} --trace` has only human and JSON output"),
    )
    .with_help("Use `--format human` or `--format json`."))
}

/// Writes a trace document in `format`: `human` for a person, or the JSON of
/// `document`. Returns the exit code.
pub fn write(
    format: Format,
    human: &str,
    document: &impl serde::Serialize,
) -> Result<u8, CliError> {
    let text = match format {
        Format::Json => crate::section::report_text(document)?,
        _ => human.to_owned(),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

/// The text of a one-based line, or `?` when the line is not known.
pub fn line_text(line: Option<u32>) -> String {
    line.map_or_else(|| "?".to_owned(), |line| line.to_string())
}

/// Accepts relative paths and absolute paths below the workspace root.
/// A candidate file does not have to exist.
pub fn relative(root: &std::path::Path, value: &str) -> Result<String, CliError> {
    let path = std::path::Path::new(value);
    let path = path.strip_prefix(root).unwrap_or(path);
    crate::modules::normalize(path)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("Expected a file inside the workspace, got `{value}`"),
            )
        })
}

/// The items that `target` names (`CRATE::PATH` or `FILE:SYMBOL`), or an input
/// error when it names none.
pub fn matching_items(
    graph: &Graph,
    root: &std::path::Path,
    target: &str,
) -> Result<Vec<ItemId>, CliError> {
    let not_found = || {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{target}` names no item of the workspace"),
        )
        .with_help(
            "Give the crate name, `::` and the item path, for example \
             `my_crate::module::Type::method`. The `crate` and `item` fields of a \
             finding give them.",
        )
    };
    let (file, krate, path) = if let Some((base, name)) = target.split_once(".rs:") {
        (Some(relative(root, &format!("{base}.rs"))?), None, name)
    } else if let Some((krate, path)) = target.split_once("::") {
        (None, Some(crate_name(krate)), path)
    } else {
        return Err(not_found());
    };
    let items: Vec<ItemId> = (0..graph.items.len())
        .filter(|&item| {
            let entry = &graph.items[item];
            if entry.kind == ItemKind::Impl {
                return false;
            }
            if let Some(file) = &file {
                if graph.item_file(entry) != file {
                    return false;
                }
                let full = graph.item_path(item);
                return full == path || full.strip_suffix(path).is_some_and(|p| p.ends_with("::"));
            }
            Some(&graph.crates[entry.krate].name) == krate.as_ref() && graph.item_path(item) == path
        })
        .collect();
    if items.is_empty() {
        return Err(not_found());
    }
    Ok(items)
}

/// Maps each workspace-relative source file path to its owning package name.
pub fn file_packages(graph: &Graph) -> BTreeMap<String, String> {
    let mut packages = BTreeMap::new();
    for &(file, krate, _) in &graph.file_modules {
        if let Some(path) = graph.paths.get(file as usize) {
            packages
                .entry(path.clone())
                .or_insert_with(|| graph.crates[krate].package.clone());
        }
    }
    packages
}

/// Full module path label (`crate::a::b`) and source files for each module.
pub fn module_labels_and_files(graph: &Graph) -> (Vec<String>, Vec<Vec<FileId>>) {
    let count = graph.modules.len();
    let mut labels = vec![String::new(); count];
    let mut files = vec![Vec::new(); count];
    for &(file, _, module) in &graph.file_modules {
        files[module].push(file);
    }
    for krate in &graph.crates {
        labels[krate.root_module].clone_from(&krate.name);
    }
    for (id, module) in graph.modules.iter().enumerate() {
        if let Some(parent) = module.parent {
            if files[id].is_empty() {
                let file = module.item.map(|item| graph.items[item].file);
                files[id] = file.map_or_else(|| files[parent].clone(), |file| vec![file]);
            }
            labels[id] = format!(
                "{}::{}",
                labels[parent],
                module.path.last().map_or("", String::as_str)
            );
        }
    }
    (labels, files)
}
