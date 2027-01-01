//! Fail-closed inspection of saved `similar-code` discovery snapshots.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use fallow_report_protocol::exit_code::EXIT_OK;
use ra_ap_syntax::ast::{self, HasName as _};
use ra_ap_syntax::{AstNode as _, NodeOrToken, SyntaxKind, SyntaxNode, WalkEvent};
use serde::{Deserialize, Serialize};

use crate::console::{self, Progress, printable};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::fsio;
use crate::parse::{Edition, with_parsed};
use crate::report::{PROTOCOL_VERSION, TOOL_VERSION};
use crate::structure::source::{LineIndex, is_space_or_comment};
use crate::workspace::{self, Workspace};

use super::{Candidate, Place, SCHEMA_VERSION, Snapshot, compute_snapshot_digest, hash_bytes};

/// Largest candidate snapshot JSON or inspected source file, in bytes (16 MiB).
const MAX_INSPECT_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of direct callers listed per inspected function.
const MAX_CALLERS_PER_FUNCTION: usize = 20;
/// Discovery-only disclaimer emitted in every inspect report.
const DISCOVERY_NOTE: &str = "Discovery only. Structural and name similarity does not prove behavioral equivalence or refactor safety.";

/// Options for `cargo fallow similar-code inspect`.
#[derive(Debug, Clone)]
pub struct Options {
    /// Path to the workspace `Cargo.toml`, when given.
    pub manifest_path: Option<PathBuf>,
    /// Output format (`human` or `json`).
    pub format: Format,
    /// Hide progress lines on stderr.
    pub quiet: bool,
    /// Cargo flags forwarded to `cargo metadata`.
    pub cargo_flags: Vec<String>,
    /// Path to the JSON report written by `cargo fallow similar-code --format json`.
    pub candidates: PathBuf,
    /// Optional candidate pair ID to inspect.
    pub id: Option<String>,
}

/// One direct caller of an inspected function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeCaller")]
pub struct InspectedCaller {
    /// Workspace-relative file path of the caller.
    pub path: String,
    /// Enclosing function name, or `<module>` when outside a function.
    pub function: String,
    /// One-based line number of the call site.
    pub line: u32,
}

/// Full inspected details of one function in a candidate pair.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeInspectedFunction")]
pub struct InspectedFunction {
    /// Package name.
    pub package: String,
    /// Function name, with its type or trait prefix when applicable.
    pub name: String,
    /// Workspace-relative file path.
    pub path: String,
    /// One-based line of the function name.
    pub line: u32,
    /// One-based last line of the function.
    pub end_line: u32,
    /// Function signature header up to the opening brace.
    pub signature: String,
    /// Non-whitespace, non-comment token count of the function body.
    pub tokens: u32,
    /// Full source text of the function.
    pub source: String,
    /// Name-based direct caller candidates found in workspace source files.
    pub direct_callers: Vec<InspectedCaller>,
    /// True when more than 20 direct caller candidates matched and the list was truncated.
    pub direct_callers_truncated: bool,
}

/// One inspected candidate pair with source excerpts and caller context.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeInspectedPair")]
pub struct InspectedPair {
    /// Stable candidate pair ID.
    pub id: String,
    /// Combined similarity score, from 0 to 1.
    pub score: f64,
    /// Control-flow and operation similarity score, from 0 to 1.
    pub shape: f64,
    /// Shared-name similarity score, from 0 to 1.
    pub names: f64,
    /// Rarest names used by both functions.
    pub shared_names: Vec<String>,
    /// The two inspected functions.
    pub functions: [InspectedFunction; 2],
}

/// Output document for `cargo fallow similar-code inspect`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeInspectReport")]
pub struct InspectReport {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `similar-code-inspect`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Verified snapshot digest from the candidate report.
    pub snapshot_digest: String,
    /// Always true: inspection provides context for human review only.
    pub discovery_only: bool,
    /// Discovery-only disclaimer.
    pub note: &'static str,
    /// Inspected candidate pairs.
    pub pairs: Vec<InspectedPair>,
}

/// Deserialized subset of a saved `similar-code` JSON report.
#[derive(Debug, Deserialize)]
struct SavedReport {
    kind: String,
    snapshot: Snapshot,
    candidates: Vec<Candidate>,
}

/// Runs `cargo fallow similar-code inspect` and writes the report to stdout.
pub fn run(options: &Options) -> Result<u8, CliError> {
    let progress = Progress::new(options.quiet);
    let phase = progress.phase("Loading the workspace");
    let workspace = workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
    drop(phase);

    let saved = read_saved_report(&options.candidates)?;
    verify_snapshot_digest(&saved)?;
    let verified_sources = verify_snapshot_files(workspace.root.as_std_path(), &saved)?;

    let selected: Vec<&Candidate> = if let Some(target_id) = &options.id {
        let Some(found) = saved.candidates.iter().find(|pair| &pair.id == target_id) else {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("candidate `{target_id}` was not found in the snapshot"),
            )
            .with_help("Use a candidate ID from `cargo fallow similar-code --format json`."));
        };
        vec![found]
    } else {
        saved.candidates.iter().collect()
    };

    let editions: BTreeMap<String, Edition> =
        crate::modules::target_files(workspace.root.as_std_path(), &workspace)
            .into_iter()
            .map(|(path, edition)| (path, workspace::parse_edition(&edition)))
            .collect();
    let caller_index = build_caller_index(&workspace, &selected);
    let mut pairs = Vec::with_capacity(selected.len());
    for pair in selected {
        let first = inspect_function(
            &pair.functions[0],
            &verified_sources,
            &editions,
            &caller_index,
        )?;
        let second = inspect_function(
            &pair.functions[1],
            &verified_sources,
            &editions,
            &caller_index,
        )?;
        pairs.push(InspectedPair {
            id: pair.id.clone(),
            score: pair.score,
            shape: pair.shape,
            names: pair.names,
            shared_names: pair.shared_names.clone(),
            functions: [first, second],
        });
    }

    let report = InspectReport {
        protocol_version: PROTOCOL_VERSION,
        schema_version: SCHEMA_VERSION,
        version: TOOL_VERSION,
        kind: "similar-code-inspect",
        language: "rust",
        snapshot_digest: saved.snapshot.digest,
        discovery_only: true,
        note: DISCOVERY_NOTE,
        pairs,
    };

    let text = match options.format {
        Format::Json => crate::section::report_text(&report)?,
        _ => render_human(&report),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn read_saved_report(path: &Path) -> Result<SavedReport, CliError> {
    let text = fsio::read_bounded(path, MAX_INSPECT_BYTES).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read candidates file `{}`: {err}", path.display()),
        )
        .with_help("Pass the JSON file written by `cargo fallow similar-code --format json`.")
    })?;
    let saved: SavedReport = serde_json::from_str(&text).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "candidates file `{}` is not a valid similar-code JSON report: {err}",
                path.display()
            ),
        )
        .with_help("Generate the file with `cargo fallow similar-code --format json`.")
    })?;
    if saved.kind != "similar-code" {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "expected a `similar-code` report, found kind `{}`",
                saved.kind
            ),
        )
        .with_help("Generate the file with `cargo fallow similar-code --format json`."));
    }
    if saved.snapshot.schema_version != SCHEMA_VERSION {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "unsupported snapshot schema version {}",
                saved.snapshot.schema_version
            ),
        )
        .with_help("Regenerate the candidate snapshot with this version of cargo-fallow."));
    }
    Ok(saved)
}

fn verify_snapshot_digest(saved: &SavedReport) -> Result<(), CliError> {
    let expected = compute_snapshot_digest(
        saved.snapshot.schema_version,
        &saved.snapshot.files,
        &saved.candidates,
    );
    if saved.snapshot.digest != expected {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "similar-code snapshot digest mismatch: the candidates file is corrupt or modified",
        )
        .with_help(
            "Run `cargo fallow similar-code --format json` again to create a fresh snapshot.",
        ));
    }
    Ok(())
}

/// Validates that every file referenced by the snapshot stays inside the
/// workspace root without symlink escapes and matches its recorded hash.
fn verify_snapshot_files(
    workspace_root: &Path,
    saved: &SavedReport,
) -> Result<BTreeMap<String, String>, CliError> {
    let canonical_root = fsio::canonical(workspace_root).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidConfig,
            format!("cannot resolve workspace root: {err}"),
        )
    })?;

    for pair in &saved.candidates {
        for place in &pair.functions {
            if !saved.snapshot.files.contains_key(&place.path) {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!(
                        "snapshot is missing file hash for candidate path `{}`",
                        place.path
                    ),
                )
                .with_help("Run `cargo fallow similar-code --format json` again."));
            }
        }
    }

    let mut verified = BTreeMap::new();
    for (rel_path, expected_hash) in &saved.snapshot.files {
        let full = validate_workspace_relative_file(workspace_root, &canonical_root, rel_path)?;
        let text = fsio::read_bounded(&full, MAX_INSPECT_BYTES).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot read snapshot file `{rel_path}`: {err}"),
            )
            .with_help("Run `cargo fallow similar-code --format json` again.")
        })?;
        let actual_hash = hash_bytes(text.as_bytes());
        if &actual_hash != expected_hash {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "source file `{rel_path}` changed since snapshot discovery (expected {expected_hash}, found {actual_hash})"
                ),
            )
            .with_help("Run `cargo fallow similar-code --format json` again to refresh the snapshot."));
        }
        verified.insert(rel_path.clone(), text);
    }
    Ok(verified)
}

fn validate_workspace_relative_file(
    workspace_root: &Path,
    canonical_root: &Path,
    rel_path: &str,
) -> Result<PathBuf, CliError> {
    let path = Path::new(rel_path);
    if rel_path.is_empty()
        || path.is_absolute()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("snapshot path `{rel_path}` escapes or is outside the workspace root"),
        )
        .with_help("Snapshot paths must be relative paths inside the workspace root."));
    }

    let mut walk = workspace_root.to_path_buf();
    for component in path.components() {
        walk.push(component);
        let meta = fs::symlink_metadata(&walk).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("snapshot file `{rel_path}` cannot be read: {err}"),
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("snapshot path `{rel_path}` crosses a symbolic link"),
            )
            .with_help("Refusing to inspect files through symbolic links."));
        }
    }

    let canonical = fsio::canonical(&walk).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot resolve snapshot file `{rel_path}`: {err}"),
        )
    })?;
    if !canonical.starts_with(canonical_root) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("snapshot path `{rel_path}` leaves the workspace root"),
        ));
    }
    Ok(canonical)
}

fn inspect_function(
    place: &Place,
    sources: &BTreeMap<String, String>,
    editions: &BTreeMap<String, Edition>,
    caller_index: &BTreeMap<String, Vec<InspectedCaller>>,
) -> Result<InspectedFunction, CliError> {
    let text = sources.get(&place.path).ok_or_else(|| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("missing verified source for `{}`", place.path),
        )
    })?;
    let edition = editions
        .get(&place.path)
        .copied()
        .unwrap_or(Edition::Edition2021);
    let (signature, tokens, source) = extract_function_details(text, edition, place)?;
    let short_name = short_fn_name(&place.name);
    let mut direct_callers: Vec<InspectedCaller> = caller_index
        .get(short_name)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|caller| {
            !(caller.path == place.path && (place.line..=place.end_line).contains(&caller.line))
        })
        .collect();
    let direct_callers_truncated = direct_callers.len() > MAX_CALLERS_PER_FUNCTION;
    direct_callers.truncate(MAX_CALLERS_PER_FUNCTION);

    Ok(InspectedFunction {
        package: place.package.clone(),
        name: place.name.clone(),
        path: place.path.clone(),
        line: place.line,
        end_line: place.end_line,
        signature,
        tokens,
        source,
        direct_callers,
        direct_callers_truncated,
    })
}

fn short_fn_name(name: &str) -> &str {
    name.rsplit_once("::").map_or(name, |(_, tail)| tail)
}

fn extract_function_details(
    text: &str,
    edition: Edition,
    place: &Place,
) -> Result<(String, u32, String), CliError> {
    let parsed = with_parsed(text, edition, |file, normalized| {
        let index = LineIndex::new(normalized);
        for node in file.syntax().descendants() {
            let Some(function) = ast::Fn::cast(node) else {
                continue;
            };
            let Some(name) = function.name() else {
                continue;
            };
            let name_line = index.position(name.syntax().text_range().start()).0;
            if name_line != place.line || name.text() != short_fn_name(&place.name) {
                continue;
            }
            let full_source = function.syntax().text().to_string();
            let signature = function.body().map_or_else(
                || {
                    full_source
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_owned()
                },
                |body| {
                    let start = usize::from(function.syntax().text_range().start());
                    let body_start = usize::from(body.syntax().text_range().start());
                    normalized
                        .get(start..body_start)
                        .unwrap_or_default()
                        .trim()
                        .to_owned()
                },
            );
            let tokens = function.body().map_or(0, |body| {
                let count = body
                    .syntax()
                    .descendants_with_tokens()
                    .filter_map(NodeOrToken::into_token)
                    .filter(|token| !is_space_or_comment(token.kind()))
                    .count();
                u32::try_from(count).unwrap_or(u32::MAX)
            });
            return Some((signature, tokens, full_source));
        }
        None
    });

    match parsed {
        Ok(Some(details)) => Ok(details),
        Ok(None) => Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "function `{}` was not found at `{}:{}`",
                place.name, place.path, place.line
            ),
        )
        .with_help("Run `cargo fallow similar-code --format json` again to refresh the snapshot.")),
        Err(outcome) => Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "cannot parse `{}` while inspecting `{}`: {outcome:?}",
                place.path, place.name
            ),
        )
        .with_help("Fix syntax errors and regenerate the candidate snapshot.")),
    }
}

/// Scans workspace source files for direct call sites of the selected candidate
/// function names.
fn build_caller_index(
    workspace: &Workspace,
    selected: &[&Candidate],
) -> BTreeMap<String, Vec<InspectedCaller>> {
    let mut targets: BTreeMap<String, Vec<InspectedCaller>> = BTreeMap::new();
    for pair in selected {
        for place in &pair.functions {
            targets
                .entry(short_fn_name(&place.name).to_owned())
                .or_default();
        }
    }
    if targets.is_empty() {
        return targets;
    }

    let root = workspace.root.as_std_path();
    let files = crate::modules::target_files(root, workspace);
    for (rel_path, edition) in files {
        let Ok(text) = fsio::read_bounded(&root.join(&rel_path), MAX_INSPECT_BYTES) else {
            continue;
        };
        let parsed_edition = workspace::parse_edition(&edition);
        let _ = with_parsed(&text, parsed_edition, |file, normalized| {
            let index = LineIndex::new(normalized);
            collect_callers(&rel_path, file.syntax(), &index, &mut targets);
        });
    }
    targets
}

fn collect_callers(
    rel_path: &str,
    root: &SyntaxNode,
    index: &LineIndex<'_>,
    targets: &mut BTreeMap<String, Vec<InspectedCaller>>,
) {
    let mut fn_stack: Vec<String> = Vec::new();
    for event in root.preorder() {
        match event {
            WalkEvent::Enter(node) => {
                if let Some(name) = named_fn(&node) {
                    fn_stack.push(name);
                }
                record_caller(rel_path, &node, index, &fn_stack, targets);
            }
            WalkEvent::Leave(node) => {
                if named_fn(&node).is_some() {
                    fn_stack.pop();
                }
            }
        }
    }
}

fn named_fn(node: &SyntaxNode) -> Option<String> {
    ast::Fn::cast(node.clone())
        .and_then(|function| function.name())
        .map(|name| name.text().to_string())
}

fn record_caller(
    rel_path: &str,
    node: &SyntaxNode,
    index: &LineIndex<'_>,
    fn_stack: &[String],
    targets: &mut BTreeMap<String, Vec<InspectedCaller>>,
) {
    let Some((callee, range)) = call_target(node) else {
        return;
    };
    let Some(list) = targets.get_mut(&callee) else {
        return;
    };
    let entry = InspectedCaller {
        path: rel_path.to_owned(),
        function: fn_stack
            .last()
            .cloned()
            .unwrap_or_else(|| "<module>".to_owned()),
        line: index.position(range.start()).0,
    };
    if !list.contains(&entry) {
        list.push(entry);
    }
}

fn call_target(node: &SyntaxNode) -> Option<(String, ra_ap_syntax::TextRange)> {
    match node.kind() {
        SyntaxKind::CALL_EXPR => {
            let call = ast::CallExpr::cast(node.clone())?;
            let ast::Expr::PathExpr(path_expr) = call.expr()? else {
                return None;
            };
            let name = path_expr.path()?.segment()?.name_ref()?;
            Some((name.text().to_string(), name.syntax().text_range()))
        }
        SyntaxKind::METHOD_CALL_EXPR => {
            let call = ast::MethodCallExpr::cast(node.clone())?;
            let name = call.name_ref()?;
            Some((name.text().to_string(), name.syntax().text_range()))
        }
        _ => None,
    }
}

fn render_human(report: &InspectReport) -> String {
    let mut text = format!(
        "cargo fallow similar-code inspect ({}, {} pair(s))\n{}\n",
        report.snapshot_digest,
        report.pairs.len(),
        report.note,
    );
    for pair in &report.pairs {
        let _ = writeln!(
            text,
            "\n{} score {:.2} (shape {:.2}, names {:.2})",
            pair.id, pair.score, pair.shape, pair.names,
        );
        for func in &pair.functions {
            let _ = writeln!(
                text,
                "  {}:{}-{} {} [{}] ({} tokens, {} direct caller(s))",
                printable(&func.path),
                func.line,
                func.end_line,
                printable(&func.name),
                printable(&func.package),
                func.tokens,
                func.direct_callers.len(),
            );
            let _ = writeln!(text, "    signature: {}", printable(&func.signature));
        }
    }
    text
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

    #[test]
    fn verify_snapshot_files_rejects_path_traversal_with_valid_digest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut files = BTreeMap::new();
        files.insert("../escape.rs".to_owned(), "0000000000000000".to_owned());
        let digest = compute_snapshot_digest(SCHEMA_VERSION, &files, &[]);
        let saved = SavedReport {
            kind: "similar-code".to_owned(),
            snapshot: Snapshot {
                schema_version: SCHEMA_VERSION,
                digest,
                files,
            },
            candidates: Vec::new(),
        };
        verify_snapshot_digest(&saved).expect("digest matches");
        let err = verify_snapshot_files(dir.path(), &saved).expect_err("path traversal refused");
        assert!(
            err.message
                .contains("escapes or is outside the workspace root"),
            "{}",
            err.message
        );
    }

    #[test]
    fn snapshot_digest_changes_when_score_or_shared_names_change() {
        let files = BTreeMap::new();
        let place = Place {
            package: "a".to_owned(),
            name: "f".to_owned(),
            path: "a/src/lib.rs".to_owned(),
            line: 1,
            end_line: 10,
        };
        let base = Candidate {
            id: "sc_0000000000000001".to_owned(),
            score: 0.85,
            shape: 0.80,
            names: 0.90,
            shared_names: vec!["alpha".to_owned()],
            functions: [place.clone(), place],
        };
        let mut changed_score = base.clone();
        changed_score.score = 0.99;
        let mut changed_names = base.clone();
        changed_names.shared_names.push("beta".to_owned());

        let d_base = compute_snapshot_digest(SCHEMA_VERSION, &files, &[base]);
        let d_score = compute_snapshot_digest(SCHEMA_VERSION, &files, &[changed_score]);
        let d_names = compute_snapshot_digest(SCHEMA_VERSION, &files, &[changed_names]);
        assert_ne!(d_base, d_score);
        assert_ne!(d_base, d_names);
    }

    #[test]
    fn extract_function_details_parses_rust_2021_gen_and_fails_closed_when_missing() {
        let src = "pub fn gen() -> usize {\n    42\n}\n";
        let place = Place {
            package: "legacy".to_owned(),
            name: "gen".to_owned(),
            path: "legacy/src/lib.rs".to_owned(),
            line: 1,
            end_line: 3,
        };
        let (sig, tokens, body) =
            extract_function_details(src, Edition::Edition2021, &place).expect("parses 2021 gen");
        assert_eq!(sig, "pub fn gen() -> usize");
        assert!(tokens > 0);
        assert!(body.contains("42"));

        let missing = Place { line: 99, ..place };
        let err = extract_function_details(src, Edition::Edition2021, &missing)
            .expect_err("missing fn fails closed");
        assert!(err.message.contains("was not found"), "{}", err.message);
    }
}
