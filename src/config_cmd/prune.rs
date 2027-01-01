//! `cargo fallow config baselines prune`: remove stale entries from a baseline file.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use fallow_report_protocol::exit_code::EXIT_OK;
use serde::Serialize;

use crate::baseline::{Entry, File as BaselineFile, IDENTITY, MAX_BASELINE_BYTES, SCHEMA_VERSION};
use crate::check;
use crate::console::{self, Progress, printable};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::fsio;
use crate::parse::with_parsed;
use crate::part::Part;
use crate::report::TOOL_VERSION;
use crate::runner::spec::GatePolicy;
use crate::runner::{self, CheckName};
use crate::scope::ScopeArgs;
use crate::section::report_text;
use crate::workspace::{self, Workspace};

use super::Options;

/// Options specific to `config baselines prune`.
#[derive(Debug, Clone)]
pub struct BaselinePruneOptions {
    /// Explicit baseline path from `--baseline`, overriding manifest config.
    pub baseline: Option<PathBuf>,
    /// Preview changes without writing to disk.
    pub dry_run: bool,
    /// Confirm writing the pruned baseline to disk.
    pub yes: bool,
}

/// Output document for `cargo fallow config baselines prune`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct BaselinePruneReport {
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `baseline-prune`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Baseline file path relative to the workspace root.
    pub path: String,
    /// True when the baseline file on disk was not modified.
    pub dry_run: bool,
    /// Number of baseline entries retained.
    pub kept: usize,
    /// Number of stale baseline entries removed or planned for removal.
    pub pruned: usize,
    /// Stale entries removed or planned for removal.
    pub pruned_entries: Vec<Entry>,
}

/// Runs `cargo fallow config baselines prune`.
pub fn run(options: &Options, prune: &BaselinePruneOptions) -> Result<u8, CliError> {
    let progress = Progress::new(options.quiet);
    let phase = progress.phase("Loading the workspace");
    let workspace = workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
    drop(phase);

    let (display_path, target_path) =
        resolve_target_baseline(&workspace, prune.baseline.as_deref())?;
    let baseline_file = read_baseline_file(&target_path, &display_path)?;

    let mut check_options = check::Options::combined();
    check_options
        .manifest_path
        .clone_from(&options.manifest_path);
    check_options.quiet = options.quiet;
    check_options.cargo_flags.clone_from(&options.cargo_flags);
    check_options.gate_policy = GatePolicy::ReportOnly;
    check_options.scope = ScopeArgs {
        baseline: Some(target_path.clone()),
        ..ScopeArgs::default()
    };

    let mut spec = check_options.spec()?;
    spec.reads_baseline = true;
    let run_result = runner::run(&spec)?;
    ensure_complete_analysis(&workspace, &run_result.parts)?;

    let stale = run_result
        .policy
        .baseline
        .map_or_default(|(summary, _)| summary.stale);
    let rules = run_result.scope.rules();
    let stale_keys: BTreeSet<(String, String, String)> = stale
        .into_iter()
        .filter(|entry| !is_rule_off(rules, entry))
        .map(|entry| (entry.check, entry.rule, entry.id))
        .collect();

    let mut kept_entries = Vec::with_capacity(baseline_file.findings.len());
    let mut pruned_entries = Vec::new();
    for entry in baseline_file.findings {
        let key = (entry.check.clone(), entry.rule.clone(), entry.id.clone());
        if stale_keys.contains(&key) {
            pruned_entries.push(entry);
        } else {
            kept_entries.push(entry);
        }
    }

    let write_changes = prune.yes && !prune.dry_run;
    if write_changes && !pruned_entries.is_empty() {
        ensure_not_symlink(&target_path, &display_path)?;
        let updated = BaselineFile {
            findings: kept_entries.clone(),
            ..baseline_file
        };
        let mut text = serde_json::to_string_pretty(&updated)
            .map_err(|err| CliError::output(&std::io::Error::other(err)))?;
        text.push('\n');
        fsio::write_atomic(&target_path, text.as_bytes()).map_err(|err| {
            CliError::new(
                ErrorCode::OutputFailed,
                format!("cannot write baseline `{display_path}`: {err}"),
            )
        })?;
    }

    let report = BaselinePruneReport {
        schema_version: 1,
        version: TOOL_VERSION,
        kind: "baseline-prune",
        language: "rust",
        path: display_path,
        dry_run: !write_changes,
        kept: kept_entries.len(),
        pruned: pruned_entries.len(),
        pruned_entries,
    };

    let text = match options.format {
        Format::Json => report_text(&report)?,
        _ => prune_human(&report),
    };
    console::write_report(&text).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

/// Resolves the baseline path inside the workspace and refuses symlinks and
/// workspace escapes.
fn resolve_target_baseline(
    workspace: &Workspace,
    explicit: Option<&Path>,
) -> Result<(String, PathBuf), CliError> {
    let root = workspace.root.as_std_path();
    let canonical_root = fsio::canonical(root).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidConfig,
            format!("cannot resolve workspace root: {err}"),
        )
    })?;

    let (raw_path, from_cli) = select_baseline_path(workspace, explicit)?;
    let display = raw_path.to_string_lossy().replace('\\', "/");
    let candidate = resolve_candidate_path(root, &raw_path, from_cli, &display)?;

    ensure_not_symlink(&candidate, &display)?;
    let canonical_target = fsio::canonical(&candidate).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read baseline `{display}`: {err}"),
        )
        .with_help("Pass an existing baseline file written by `--save-baseline`.")
    })?;

    let relative = canonical_target
        .strip_prefix(&canonical_root)
        .map_err(|_| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("baseline `{display}` leaves the workspace root"),
            )
            .with_help("Keep baseline files inside the workspace root.")
        })?;

    check_no_ancestor_symlinks(&canonical_root, relative, &display)?;
    let rel_display = relative.to_string_lossy().replace('\\', "/");
    Ok((rel_display, canonical_target))
}

fn ensure_complete_analysis(
    workspace: &Workspace,
    parts: &[(CheckName, Part)],
) -> Result<(), CliError> {
    for (check, part) in parts {
        if *check == CheckName::Parse && !part.section.findings.is_empty() {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                "cannot prune baseline: one or more workspace files failed to parse",
            )
            .with_help("Fix syntax errors before pruning the baseline."));
        }
        if !part.section.facts.skipped_packages.is_empty() {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "cannot prune baseline: `{}` skipped package(s): {}",
                    check.as_str(),
                    part.section.facts.skipped_packages.join(", ")
                ),
            )
            .with_help("Resolve skipped packages or parse errors before pruning the baseline."));
        }
    }
    let root = workspace.root.as_std_path();
    for (rel_path, edition) in crate::modules::target_files(root, workspace) {
        let Ok(text) = fsio::read_bounded(&root.join(&rel_path), MAX_BASELINE_BYTES) else {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot prune baseline: cannot read `{rel_path}`"),
            )
            .with_help("Ensure all workspace source files are readable before pruning."));
        };
        if with_parsed(&text, workspace::parse_edition(&edition), |_, _| ()).is_err() {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot prune baseline: `{rel_path}` failed to parse"),
            )
            .with_help("Fix syntax errors before pruning the baseline."));
        }
    }
    Ok(())
}

fn is_rule_off(rules: &crate::rules::Rules, entry: &Entry) -> bool {
    if entry.check == "boundaries" {
        rules.is_off(&[entry.rule.as_str(), "boundaries"])
    } else {
        rules.is_off(&[entry.rule.as_str()])
    }
}

fn select_baseline_path(
    workspace: &Workspace,
    explicit: Option<&Path>,
) -> Result<(PathBuf, bool), CliError> {
    if let Some(path) = explicit {
        return Ok((path.to_path_buf(), true));
    }
    let Some(configured) = workspace
        .metadata
        .get("fallow")
        .and_then(|table| table.get("baseline"))
    else {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "no baseline file configured or given",
        )
        .with_help(
            "Pass `--baseline <PATH>`, or set `baseline` in `[workspace.metadata.fallow]`.",
        ));
    };
    let Some(text) = configured.as_str() else {
        return Err(CliError::new(
            ErrorCode::InvalidConfig,
            "`baseline` in `[workspace.metadata.fallow]` is not a string",
        )
        .with_help("Set `baseline = \"fallow-baseline.json\"` in the root Cargo.toml."));
    };
    Ok((PathBuf::from(text), false))
}

fn resolve_candidate_path(
    root: &Path,
    raw_path: &Path,
    from_cli: bool,
    display: &str,
) -> Result<PathBuf, CliError> {
    if raw_path.is_absolute() {
        return Ok(raw_path.to_path_buf());
    }
    if from_cli {
        let cwd = std::env::current_dir().map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot read current directory: {err}"),
            )
        })?;
        return Ok(cwd.join(raw_path));
    }
    if raw_path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("baseline `{display}` must stay inside the workspace root"),
        )
        .with_help("Use a workspace-relative path with no `..` component."));
    }
    Ok(root.join(raw_path))
}

fn check_no_ancestor_symlinks(
    canonical_root: &Path,
    relative: &Path,
    display: &str,
) -> Result<(), CliError> {
    let mut walk = canonical_root.to_path_buf();
    for component in relative.components() {
        if let Component::Normal(part) = component {
            walk.push(part);
            if walk
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_symlink())
            {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("refusing to prune baseline through symbolic link `{display}`"),
                )
                .with_help("Use a regular baseline file inside the workspace."));
            }
        }
    }
    Ok(())
}

fn ensure_not_symlink(path: &Path, display: &str) -> Result<(), CliError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("refusing to prune baseline through symbolic link `{display}`"),
        )
        .with_help("Use a regular baseline file inside the workspace.")),
        Ok(meta) => fsio::check_regular_file(&meta).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot use baseline `{display}`: {err}"),
            )
            .with_help("Use a regular baseline file inside the workspace.")
        }),
        Err(err) => Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read baseline `{display}`: {err}"),
        )
        .with_help("Pass an existing baseline file written by `--save-baseline`.")),
    }
}

fn read_baseline_file(path: &Path, display: &str) -> Result<BaselineFile, CliError> {
    let text = fsio::read_bounded(path, MAX_BASELINE_BYTES).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read baseline `{display}`: {err}"),
        )
        .with_help("Give the path of a file written by `--save-baseline`.")
    })?;
    let file: BaselineFile = serde_json::from_str(&text).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("baseline `{display}` is not a cargo-fallow baseline: {err}"),
        )
        .with_help("Write the file again with `--save-baseline`.")
    })?;
    if file.schema_version != SCHEMA_VERSION || file.identity != IDENTITY {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "baseline `{display}` has version {} and key scheme `{}`",
                file.schema_version, file.identity
            ),
        )
        .with_help("Write the file again with `--save-baseline`."));
    }
    Ok(file)
}

fn prune_human(report: &BaselinePruneReport) -> String {
    let mode = if report.dry_run { "dry-run" } else { "written" };
    let mut text = format!(
        "cargo fallow config baselines prune ({}, {mode}): {} kept, {} pruned\n",
        printable(&report.path),
        report.kept,
        report.pruned,
    );
    for entry in &report.pruned_entries {
        let _ = writeln!(text, "  - {} / {} ({})", entry.check, entry.rule, entry.id);
    }
    if report.dry_run && report.pruned > 0 {
        text.push_str("\nRun again with `--yes` to write the pruned baseline.\n");
    }
    text
}
