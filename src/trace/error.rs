//! Rust panic backtrace and compiler diagnostic frame resolver.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use serde::Serialize;

use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::graph::extract::ItemKind;
use crate::graph::{self, Graph};
use crate::trace::path;
use crate::workspace::Workspace;

/// Maximum bytes read from a trace file or stdin (256 KiB).
const MAX_INPUT_BYTES: u64 = 256 * 1024;

/// Output document for `cargo fallow trace --error`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ErrorTrace {
    /// Always `trace-error`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Input path or `stdin`.
    pub source: String,
    /// Aggregate frame resolution counts.
    pub summary: ErrorTraceSummary,
    /// Extracted frames in trace order.
    pub frames: Vec<ResolvedFrame>,
}

/// Counts of resolved, external, and unresolved frames.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[expect(
    clippy::struct_field_names,
    reason = "JSON wire schema names each count with `_frames`"
)]
pub struct ErrorTraceSummary {
    /// Total extracted frames.
    pub total_frames: usize,
    /// Frames mapped to a workspace source file in the module graph.
    pub resolved_frames: usize,
    /// Frames pointing to stdlib, rustc, cargo registry, or paths outside the workspace.
    pub external_frames: usize,
    /// Workspace-relative frames not found in the module graph.
    pub unresolved_frames: usize,
}

/// One extracted stack or diagnostic frame.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ResolvedFrame {
    /// One-based frame position in the extracted list.
    pub index: usize,
    /// File path as written in the trace text.
    pub raw_path: String,
    /// Workspace-relative path when resolved.
    pub file: Option<String>,
    /// One-based line number.
    pub line: u32,
    /// One-based column number when present.
    pub column: Option<u32>,
    /// Resolution outcome: `resolved`, `external`, or `unresolved`.
    #[schemars(extend("enum" = ["resolved", "external", "unresolved"]))]
    pub status: &'static str,
    /// Owning workspace package when resolved.
    pub package: Option<String>,
    /// Full Rust module path when resolved.
    pub module: Option<String>,
    /// Enclosing function or method when resolved and found.
    pub function: Option<String>,
    /// Files that directly import the resolved file.
    pub direct_importers: Vec<String>,
}

impl ErrorTrace {
    /// Concise human-readable frame summary.
    pub fn human(&self) -> String {
        let mut text = format!(
            "Error trace from {} ({} total: {} resolved, {} external, {} unresolved)\n",
            printable(&self.source),
            self.summary.total_frames,
            self.summary.resolved_frames,
            self.summary.external_frames,
            self.summary.unresolved_frames
        );
        for frame in &self.frames {
            let loc = match frame.column {
                Some(col) => format!("{}:{}:{}", printable(&frame.raw_path), frame.line, col),
                None => format!("{}:{}", printable(&frame.raw_path), frame.line),
            };
            let _ = write!(text, "  #{} [{}] {loc}", frame.index, frame.status);
            if let Some(func) = &frame.function {
                let _ = write!(text, " in {}", printable(func));
            }
            if let Some(pkg) = &frame.package {
                let _ = write!(text, " ({})", printable(pkg));
            }
            text.push('\n');
            if !frame.direct_importers.is_empty() {
                let _ = writeln!(
                    text,
                    "      importers: {}",
                    printable(&frame.direct_importers.join(", "))
                );
            }
        }
        text
    }
}

/// Reads an error log from `source` (`-` for stdin) and resolves its frames.
pub fn run(workspace: &Workspace, source: &str) -> Result<ErrorTrace, CliError> {
    let root = workspace.root.as_std_path();
    let (text, label) = read_input(root, source)?;
    let graph = graph::build(workspace, &graph::Production::default());
    Ok(resolve_text(root, &graph, &text, label))
}

fn read_input(root: &Path, source: &str) -> Result<(String, String), CliError> {
    let mut buffer = Vec::new();
    let label = if source == "-" {
        std::io::stdin()
            .take(MAX_INPUT_BYTES + 1)
            .read_to_end(&mut buffer)
            .map_err(|err| {
                CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("Cannot read error trace from stdin: {err}"),
                )
            })?;
        "stdin".to_owned()
    } else {
        let candidate = Path::new(source);
        let full = if candidate.is_absolute() || candidate.exists() {
            candidate.to_path_buf()
        } else {
            let under_root = root.join(candidate);
            if under_root.exists() {
                under_root
            } else {
                candidate.to_path_buf()
            }
        };
        let file = File::open(&full).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("Cannot open error trace `{source}`: {err}"),
            )
        })?;
        file.take(MAX_INPUT_BYTES + 1)
            .read_to_end(&mut buffer)
            .map_err(|err| {
                CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("Cannot read error trace `{source}`: {err}"),
                )
            })?;
        source.to_owned()
    };

    if buffer.len() as u64 > MAX_INPUT_BYTES {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("Error trace `{label}` exceeds the {MAX_INPUT_BYTES}-byte limit."),
        )
        .with_help("Keep the top frames of the trace and trim the rest."));
    }
    let text = String::from_utf8(buffer).map_err(|_| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("Error trace `{label}` is not valid UTF-8."),
        )
    })?;
    Ok((text, label))
}

#[derive(Debug, PartialEq, Eq)]
struct RawFrame {
    raw_path: String,
    line: u32,
    column: Option<u32>,
}

/// Resolves all parsed Rust panic and rustc diagnostic frames in `text`.
pub fn resolve_text(root: &Path, graph: &Graph, text: &str, source: String) -> ErrorTrace {
    let raw_frames = parse_frames(text);
    let packages = super::file_packages(graph);
    let (module_labels, _) = super::module_labels_and_files(graph);
    let file_modules = primary_file_modules(graph, &module_labels);
    let importers = reverse_file_importers(graph);
    let known_files: BTreeSet<&str> = graph.paths.iter().map(String::as_str).collect();

    let mut resolved_frames = 0usize;
    let mut external_frames = 0usize;
    let mut unresolved_frames = 0usize;
    let mut frames = Vec::with_capacity(raw_frames.len());

    for (idx, raw) in raw_frames.into_iter().enumerate() {
        let classification = classify_path(root, &raw.raw_path);
        match classification {
            PathClass::External => {
                external_frames += 1;
                frames.push(ResolvedFrame {
                    index: idx + 1,
                    raw_path: raw.raw_path,
                    file: None,
                    line: raw.line,
                    column: raw.column,
                    status: "external",
                    package: None,
                    module: None,
                    function: None,
                    direct_importers: Vec::new(),
                });
            }
            PathClass::Workspace(rel) if known_files.contains(rel.as_str()) => {
                resolved_frames += 1;
                let package = packages.get(&rel).cloned();
                let module = file_modules.get(&rel).cloned();
                let function = enclosing_function(graph, &rel, raw.line);
                let direct_importers = importers
                    .get(&rel)
                    .map_or_default(|set| set.iter().cloned().collect());
                frames.push(ResolvedFrame {
                    index: idx + 1,
                    raw_path: raw.raw_path,
                    file: Some(rel),
                    line: raw.line,
                    column: raw.column,
                    status: "resolved",
                    package,
                    module,
                    function,
                    direct_importers,
                });
            }
            PathClass::Workspace(_) => {
                unresolved_frames += 1;
                frames.push(ResolvedFrame {
                    index: idx + 1,
                    raw_path: raw.raw_path,
                    file: None,
                    line: raw.line,
                    column: raw.column,
                    status: "unresolved",
                    package: None,
                    module: None,
                    function: None,
                    direct_importers: Vec::new(),
                });
            }
        }
    }

    ErrorTrace {
        kind: "trace-error",
        language: "rust",
        schema_version: super::SCHEMA_VERSION,
        version: crate::report::TOOL_VERSION,
        source,
        summary: ErrorTraceSummary {
            total_frames: frames.len(),
            resolved_frames,
            external_frames,
            unresolved_frames,
        },
        frames,
    }
}

enum PathClass {
    Workspace(String),
    External,
}

fn classify_path(root: &Path, raw: &str) -> PathClass {
    let normalized_slashes = raw.replace('\\', "/");
    if is_external_marker(&normalized_slashes) {
        return PathClass::External;
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        if let Ok(stripped) = path.strip_prefix(root)
            && let Some(rel) = crate::modules::normalize(stripped)
            && !rel.is_empty()
        {
            return PathClass::Workspace(rel);
        }
        if let Ok(canonical) = std::fs::canonicalize(path)
            && let Ok(stripped) = canonical.strip_prefix(root)
            && let Some(rel) = crate::modules::normalize(stripped)
            && !rel.is_empty()
        {
            return PathClass::Workspace(rel);
        }
        return PathClass::External;
    }
    if is_windows_absolute(&normalized_slashes) {
        return PathClass::External;
    }
    let trimmed = normalized_slashes
        .strip_prefix("./")
        .unwrap_or(&normalized_slashes);
    match crate::modules::normalize(Path::new(trimmed)) {
        Some(rel) if !rel.is_empty() => PathClass::Workspace(rel),
        _ => PathClass::External,
    }
}

fn is_windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/')
        || path.starts_with("//")
}

fn is_external_marker(path: &str) -> bool {
    path.starts_with("/rustc/")
        || path.contains("/.cargo/registry/")
        || path.contains("/.cargo/git/")
        || path.contains("/rustlib/src/rust/")
        || path.starts_with("library/std/")
        || path.starts_with("library/core/")
        || path.starts_with("library/alloc/")
}

fn primary_file_modules(graph: &Graph, labels: &[String]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for &(file, _, module) in &graph.file_modules {
        if let Some(path) = graph.paths.get(file as usize) {
            map.entry(path.clone())
                .or_insert_with(|| labels[module].clone());
        }
    }
    map
}

fn reverse_file_importers(graph: &Graph) -> BTreeMap<String, BTreeSet<String>> {
    let mut reverse: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (from, targets) in path::file_imports(graph) {
        for to in targets.into_keys() {
            reverse.entry(to).or_default().insert(from.clone());
        }
    }
    reverse
}

fn enclosing_function(graph: &Graph, file: &str, line: u32) -> Option<String> {
    graph
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            matches!(item.kind, ItemKind::Function | ItemKind::Method)
                && graph.item_file(item) == file
                && line >= item.line
                && line <= item.end_line
        })
        .min_by_key(|(_, item)| item.end_line.saturating_sub(item.line))
        .map(|(id, item)| format!("{}::{}", graph.crates[item.krate].name, graph.item_path(id)))
}

fn parse_frames(text: &str) -> Vec<RawFrame> {
    let mut frames = Vec::new();
    for line in text.lines() {
        if let Some(frame) = parse_line(line) {
            frames.push(frame);
        }
    }
    frames
}

fn parse_line(line: &str) -> Option<RawFrame> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("-->") {
        return parse_location(rest.trim());
    }
    if let Some(rest) = trimmed.strip_prefix("at ") {
        return parse_location(rest.trim());
    }
    if let Some(idx) = trimmed.find("panicked at ") {
        let after = &trimmed[idx + "panicked at ".len()..];
        let loc_part = after.rsplit_once(", ").map_or(after, |(_, right)| right);
        return parse_location(loc_part.trim().trim_end_matches(':'));
    }
    None
}

fn parse_location(spec: &str) -> Option<RawFrame> {
    let trimmed = spec.trim();
    let rs_pos = trimmed.find(".rs:")?;
    let path_end = rs_pos + 3;
    let raw_path = trimmed[..path_end].trim();
    if raw_path.is_empty() {
        return None;
    }
    let after_rs = &trimmed[path_end + 1..];
    let loc_token = after_rs.split_whitespace().next()?.trim_end_matches(':');
    let (line_str, col_str) = match loc_token.split_once(':') {
        Some((l, c)) => (l, Some(c)),
        None => (loc_token, None),
    };
    let line = line_str.parse::<u32>().ok()?;
    let column = col_str.and_then(|c| c.parse::<u32>().ok());
    Some(RawFrame {
        raw_path: raw_path.to_owned(),
        line,
        column,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_backtrace_panic_and_rustc_frames() {
        let sample = "\
thread 'main' panicked at crates/app/src/main.rs:42:5:
index out of bounds
stack backtrace:
   0: app::run
             at ./crates/app/src/lib.rs:18:9
   1: core::panicking::panic
             at /rustc/123456/library/core/src/panicking.rs:99:5
error[E0308]: mismatched types
 --> crates/core/src/lib.rs:10:13
";
        let frames = parse_frames(sample);
        assert_eq!(
            frames,
            vec![
                RawFrame {
                    raw_path: "crates/app/src/main.rs".to_owned(),
                    line: 42,
                    column: Some(5),
                },
                RawFrame {
                    raw_path: "./crates/app/src/lib.rs".to_owned(),
                    line: 18,
                    column: Some(9),
                },
                RawFrame {
                    raw_path: "/rustc/123456/library/core/src/panicking.rs".to_owned(),
                    line: 99,
                    column: Some(5),
                },
                RawFrame {
                    raw_path: "crates/core/src/lib.rs".to_owned(),
                    line: 10,
                    column: Some(13),
                },
            ]
        );
    }
}
