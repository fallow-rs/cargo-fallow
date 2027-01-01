//! The `doctor` command: validate workspace setup and CI/script invocations.
//!
//! `doctor` validates `[workspace.metadata.fallow]` using the same config
//! loaders as `check`, checks the configured baseline file, inspects installed
//! hook or agent files, and scans workspace CI workflows, scripts, Makefiles,
//! justfiles, `hk.pkl` and git hooks. It warns when one execution path in a
//! job, script, target or hook runs multiple compatible `cargo fallow`
//! analysis commands in sequence instead of one single-pass `cargo fallow check`.

mod scan;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;
use fallow_report_protocol::exit_code::EXIT_OK;
use serde::Serialize;
use toml_edit::{DocumentMut, Item};

use crate::console::{self, Progress, printable};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::hooks::install as hooks_install;
use crate::report::TOOL_VERSION;
use crate::section::report_text;
use crate::workspace::Workspace;

/// Exit code when `--fail-on-warnings` is set and `doctor` reports a warning.
const EXIT_WARNINGS: u8 = 1;

/// Known top-level keys under `[workspace.metadata.fallow]`.
const KNOWN_FALLOW_KEYS: [&str; 9] = [
    "baseline",
    "rules",
    "deps",
    "files",
    "visibility",
    "boundaries",
    "health",
    "duplication",
    "watch",
];

/// The flags of `doctor`.
#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    /// Exit 1 when `doctor` reports a warning.
    #[arg(long)]
    pub fail_on_warnings: bool,
}

/// Resolved options for running `doctor`.
#[derive(Debug, Clone)]
pub struct DoctorOptions {
    /// Path to the Cargo.toml of the workspace.
    pub manifest_path: Option<PathBuf>,
    /// The output format (`human` or `json`).
    pub format: Format,
    /// Hide the progress lines on stderr.
    pub quiet: bool,
    /// Exit 1 when `doctor` reports a warning.
    pub fail_on_warnings: bool,
}

/// The status of one doctor check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DoctorCheckStatus {
    /// The check passed.
    Ok,
    /// The check reported a warning.
    Warn,
    /// Informational note (for example, an optional feature is not configured).
    Info,
}

impl DoctorCheckStatus {
    const fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Info => "info",
        }
    }
}

/// Structured remediation command for a doctor check or warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DoctorRemediation {
    /// Suggested command to inspect or fix the issue.
    pub command: String,
    /// True when the command writes files on disk.
    pub mutating: bool,
}

impl DoctorRemediation {
    fn read_only(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            mutating: false,
        }
    }

    fn mutating(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            mutating: true,
        }
    }
}

/// One summary check in the doctor report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DoctorCheck {
    /// The check name: `manifest`, `hooks`, `agent` or `sequential-invocations`.
    pub name: &'static str,
    /// `ok`, `warn` or `info`.
    pub status: DoctorCheckStatus,
    /// A short summary of the check result.
    pub message: String,
    /// Structured remediation command for this check, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<DoctorRemediation>,
}

/// One actionable warning in the doctor report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DoctorWarning {
    /// Machine-readable warning code.
    pub code: &'static str,
    /// File path relative to the repository or workspace root, with `/` separators.
    pub path: String,
    /// 1-based line number of the issue, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Enclosing scope such as `job: lint`, `target: check` or `hook: pre-commit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Sequential `cargo fallow` commands found in the scope, when applicable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// What `doctor` found.
    pub message: String,
    /// Recommended fix.
    pub suggestion: String,
    /// Structured remediation command for this warning, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<DoctorRemediation>,
}

/// The report of `doctor`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DoctorReport {
    /// The version of the document shape.
    pub schema_version: u32,
    /// Always `doctor`.
    pub kind: &'static str,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// True when no warning was reported.
    pub healthy: bool,
    /// Summary of each check.
    pub checks: Vec<DoctorCheck>,
    /// Detailed warnings.
    pub warnings: Vec<DoctorWarning>,
}

/// Runs `doctor` and returns the process exit code.
pub fn run(args: &DoctorOptions) -> Result<u8, CliError> {
    let progress = Progress::new(args.quiet);
    progress.step("Inspecting workspace setup and CI scripts");
    let workspace =
        crate::workspace::load(args.manifest_path.as_deref(), &["--offline".to_owned()])?;
    let root = hooks_install::install_root(args.manifest_path.as_deref())?;
    let manifest_rel = if root.manifest.is_empty() {
        "Cargo.toml".to_owned()
    } else {
        root.manifest.clone()
    };
    let manifest_path = root.root.join(&manifest_rel);
    let workspace_root = workspace.root.as_std_path();

    let mut checks = Vec::new();
    let mut warnings = Vec::new();

    check_manifest(
        &workspace,
        &manifest_path,
        &manifest_rel,
        &mut checks,
        &mut warnings,
    )?;
    let agent_status = crate::agent::status_report(&root.root);
    if let Some(gate) = &agent_status.gate {
        check_hooks_status(gate, &mut checks, &mut warnings);
    }
    check_agent_status(&agent_status, &mut checks, &mut warnings);
    scan::check_sequential_invocations(&root.root, workspace_root, &mut checks, &mut warnings);

    let report = DoctorReport {
        schema_version: 1,
        kind: "doctor",
        version: TOOL_VERSION,
        healthy: warnings.is_empty(),
        checks,
        warnings,
    };

    let text = match args.format {
        Format::Json => report_text(&report)?,
        _ => render_human(&report),
    };
    console::write_report(text.trim_end()).map_err(|err| CliError::output(&err))?;

    if args.fail_on_warnings && !report.healthy {
        Ok(EXIT_WARNINGS)
    } else {
        Ok(EXIT_OK)
    }
}

/// Validates `[workspace.metadata.fallow]` using the same config loaders as `check`.
fn check_manifest(
    workspace: &Workspace,
    manifest_path: &Path,
    manifest_rel: &str,
    checks: &mut Vec<DoctorCheck>,
    warnings: &mut Vec<DoctorWarning>,
) -> Result<(), CliError> {
    let text = fs::read_to_string(manifest_path).map_err(|err| {
        CliError::new(
            ErrorCode::ManifestNotFound,
            format!("cannot read `{manifest_rel}`: {err}"),
        )
    })?;
    let doc: DocumentMut = text.parse().map_err(|err| {
        CliError::new(
            ErrorCode::InvalidConfig,
            format!("`{manifest_rel}` does not parse: {err}"),
        )
    })?;
    let Some(fallow) = doc
        .get("workspace")
        .and_then(|item| item.get("metadata"))
        .and_then(|item| item.get("fallow"))
    else {
        checks.push(DoctorCheck {
            name: "manifest",
            status: DoctorCheckStatus::Info,
            message: format!(
                "no [workspace.metadata.fallow] table in {manifest_rel} (using defaults)"
            ),
            remediation: Some(DoctorRemediation::mutating("cargo fallow init --write")),
        });
        return Ok(());
    };
    let Some(table) = fallow.as_table_like() else {
        warnings.push(simple_warning(
            "invalid-config",
            manifest_rel.to_owned(),
            None,
            "`[workspace.metadata.fallow]` is not a table".to_owned(),
            "Define `[workspace.metadata.fallow]` as a TOML table.".to_owned(),
            Some(DoctorRemediation::read_only(
                "cargo fallow config show --resolved --format json --quiet",
            )),
        ));
        checks.push(DoctorCheck {
            name: "manifest",
            status: DoctorCheckStatus::Warn,
            message: format!("invalid [workspace.metadata.fallow] in {manifest_rel}"),
            remediation: Some(DoctorRemediation::read_only(
                "cargo fallow config show --resolved --format json --quiet",
            )),
        });
        return Ok(());
    };

    let before = warnings.len();
    check_unknown_fallow_keys(table, manifest_rel, warnings);
    check_manifest_baseline(
        workspace.root.as_std_path(),
        manifest_rel,
        table.get("baseline"),
        warnings,
    );
    validate_workspace_sections(workspace, manifest_rel, warnings);

    let ok = warnings.len() == before;
    let remediation = if ok {
        None
    } else if warnings.len() == before + 1 && warnings[before].code == "missing-baseline" {
        warnings[before].remediation.clone()
    } else {
        Some(DoctorRemediation::read_only(
            "cargo fallow config show --resolved --format json --quiet",
        ))
    };
    checks.push(DoctorCheck {
        name: "manifest",
        status: if ok {
            DoctorCheckStatus::Ok
        } else {
            DoctorCheckStatus::Warn
        },
        message: if ok {
            format!("[workspace.metadata.fallow] in {manifest_rel} is valid")
        } else {
            format!("[workspace.metadata.fallow] in {manifest_rel} has configuration warnings")
        },
        remediation,
    });
    Ok(())
}

fn check_unknown_fallow_keys(
    table: &dyn toml_edit::TableLike,
    manifest_rel: &str,
    warnings: &mut Vec<DoctorWarning>,
) {
    for (key, _) in table.iter() {
        if !KNOWN_FALLOW_KEYS.contains(&key) {
            warnings.push(simple_warning(
                "invalid-config",
                manifest_rel.to_owned(),
                None,
                format!("unknown key `{key}` in `[workspace.metadata.fallow]`"),
                format!(
                    "Remove `{key}` or use a supported key: {}.",
                    KNOWN_FALLOW_KEYS.join(", ")
                ),
                Some(DoctorRemediation::read_only(
                    "cargo fallow config show --resolved --format json --quiet",
                )),
            ));
        }
    }
}

/// Runs the same config loaders that `cargo fallow check` runs, converting
/// errors into `invalid-config` warnings.
fn validate_workspace_sections(
    workspace: &Workspace,
    manifest_rel: &str,
    warnings: &mut Vec<DoctorWarning>,
) {
    if let Err(err) = crate::structure::boundaries::settings(workspace) {
        push_config_error(manifest_rel, &err, warnings);
    }
    if let Err(err) =
        crate::scope::Scope::load(workspace, &crate::scope::ScopeArgs::default(), false)
    {
        push_config_error(manifest_rel, &err, warnings);
    }
    if let Err(err) = crate::visibility::config::resolve(
        workspace,
        &crate::visibility::config::VisibilityOptions::table_only(),
    ) {
        push_config_error(manifest_rel, &err, warnings);
    }
    if let Err(err) = crate::structure::config::health_section(workspace) {
        push_config_error(manifest_rel, &err, warnings);
    }
    if let Err(err) = crate::structure::config::duplication_section(workspace) {
        push_config_error(manifest_rel, &err, warnings);
    }
    if let Err(err) = crate::watch::inputs::ignore_patterns(workspace) {
        push_config_error(manifest_rel, &err, warnings);
    }
}

fn push_config_error(manifest_rel: &str, err: &CliError, warnings: &mut Vec<DoctorWarning>) {
    let suggestion = err.help.clone().unwrap_or_else(|| {
        "Fix the `[workspace.metadata.fallow]` configuration in Cargo.toml.".to_owned()
    });
    warnings.push(simple_warning(
        "invalid-config",
        manifest_rel.to_owned(),
        None,
        err.message.clone(),
        suggestion,
        Some(DoctorRemediation::read_only(
            "cargo fallow config show --resolved --format json --quiet",
        )),
    ));
}

/// Validates the optional `baseline` key under `[workspace.metadata.fallow]`.
fn check_manifest_baseline(
    workspace_root: &Path,
    manifest_rel: &str,
    baseline: Option<&Item>,
    warnings: &mut Vec<DoctorWarning>,
) {
    let Some(item) = baseline else {
        return;
    };
    let Some(path) = item.as_str() else {
        warnings.push(simple_warning(
            "invalid-config",
            manifest_rel.to_owned(),
            None,
            "`workspace.metadata.fallow.baseline` is not a string".to_owned(),
            "Set `baseline` to a relative path such as `\"fallow-baseline.json\"`.".to_owned(),
            Some(DoctorRemediation::read_only(
                "cargo fallow config show --resolved --format json --quiet",
            )),
        ));
        return;
    };
    let resolved = match crate::scope::resolve_baseline_key(workspace_root, path) {
        Ok(resolved) => resolved,
        Err(err) => {
            push_config_error(manifest_rel, &err, warnings);
            return;
        }
    };
    match resolved
        .metadata()
        .and_then(|meta| crate::fsio::check_regular_file(&meta))
    {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let quoted = shell_quote(path);
            warnings.push(simple_warning(
                "missing-baseline",
                path.replace('\\', "/"),
                None,
                format!("configured baseline `{path}` does not exist"),
                format!(
                    "Run `cargo fallow --save-baseline {quoted}` or `cargo fallow init --write`."
                ),
                Some(DoctorRemediation::mutating(format!(
                    "cargo fallow --save-baseline {quoted}"
                ))),
            ));
        }
        Err(err) => warnings.push(simple_warning(
            "invalid-config",
            path.replace('\\', "/"),
            None,
            format!("cannot use the configured baseline `{path}`: {err}"),
            "Set `baseline` to a regular file inside the workspace.".to_owned(),
            Some(DoctorRemediation::read_only(
                "cargo fallow config show --resolved --format json --quiet",
            )),
        )),
    }
}

/// Checks installed hook surfaces for partial installs.
fn check_hooks_status(
    gate: &crate::hooks::install::HooksStatus,
    checks: &mut Vec<DoctorCheck>,
    warnings: &mut Vec<DoctorWarning>,
) {
    let mut warned = false;
    let mut partial_target: Option<&'static str> = None;
    let mut any_installed = false;
    let mut any_other = false;
    for surface in &gate.surfaces {
        match surface.state {
            "installed" => any_installed = true,
            "absent" => {}
            "partial" => {
                warned = true;
                let target = if surface.surface == "git" {
                    "git"
                } else {
                    "agent"
                };
                if partial_target.is_none() {
                    partial_target = Some(target);
                }
                let path = surface
                    .script
                    .clone()
                    .unwrap_or_else(|| surface.surface.to_owned());
                warnings.push(simple_warning(
                    "partial-hook",
                    path,
                    Some(format!("surface: {}", surface.surface)),
                    format!(
                        "hook surface `{}` is partially installed (handler or script is missing)",
                        surface.surface
                    ),
                    format!("Run `cargo fallow setup hooks install --target {target}`."),
                    Some(DoctorRemediation::mutating(format!(
                        "cargo fallow setup hooks install --target {target}"
                    ))),
                ));
            }
            _ => any_other = true,
        }
    }
    let (status, message, remediation) = if warned {
        let target = partial_target.unwrap_or("agent");
        (
            DoctorCheckStatus::Warn,
            "one or more hook surfaces are partially installed",
            Some(DoctorRemediation::read_only(format!(
                "cargo fallow setup hooks install --target {target} --dry-run --format json --quiet"
            ))),
        )
    } else if any_installed {
        (
            DoctorCheckStatus::Ok,
            "installed hook surfaces are healthy",
            None,
        )
    } else if any_other {
        (
            DoctorCheckStatus::Info,
            "git hooks are managed or customized outside cargo-fallow",
            None,
        )
    } else {
        (
            DoctorCheckStatus::Info,
            "no cargo-fallow hooks installed",
            None,
        )
    };
    checks.push(DoctorCheck {
        name: "hooks",
        status,
        message: message.to_owned(),
        remediation,
    });
}

/// Checks installed agent guide and skill files for outdated generated content.
fn check_agent_status(
    status: &crate::agent::AgentStatus,
    checks: &mut Vec<DoctorCheck>,
    warnings: &mut Vec<DoctorWarning>,
) {
    let agent_preview = DoctorRemediation::read_only(
        "cargo fallow setup agent install --dry-run --format json --quiet",
    );
    let mut warned = false;
    let mut any_current = status
        .guide
        .as_ref()
        .is_some_and(|guide| guide.state == "current");
    let mut any_edited = status
        .guide
        .as_ref()
        .is_some_and(|guide| guide.state == "edited");
    if let Some(guide) = &status.guide
        && guide.state == "outdated"
    {
        warned = true;
        warnings.push(simple_warning(
            "outdated-agent",
            guide.path.to_owned(),
            None,
            format!("managed cargo-fallow block in `{}` is outdated", guide.path),
            "Run `cargo fallow setup agent install` to refresh the guide block.".to_owned(),
            Some(agent_preview.clone()),
        ));
    }
    for skill in &status.skills {
        match skill.state {
            "current" => any_current = true,
            "edited" => any_edited = true,
            "outdated" => {
                warned = true;
                warnings.push(simple_warning(
                    "outdated-agent",
                    skill.path.clone(),
                    Some(format!("harness: {}", skill.harness)),
                    format!("installed skill `{}` is outdated", skill.path),
                    "Run `cargo fallow setup agent install` to refresh the skill.".to_owned(),
                    Some(agent_preview.clone()),
                ));
            }
            _ => {}
        }
    }
    for entry in &status.mcp {
        match entry.state {
            "current" => any_current = true,
            "edited" => any_edited = true,
            "outdated" => {
                warned = true;
                warnings.push(simple_warning(
                    "outdated-agent",
                    entry.path.clone(),
                    Some(format!("harness: {}", entry.harness)),
                    format!("installed MCP entry in `{}` is outdated", entry.path),
                    "Run `cargo fallow setup agent install` to refresh the MCP entry.".to_owned(),
                    Some(agent_preview.clone()),
                ));
            }
            _ => {}
        }
    }
    let (check_status, message, remediation) = if warned {
        (
            DoctorCheckStatus::Warn,
            "one or more agent guide, skill, or MCP files are outdated",
            Some(agent_preview),
        )
    } else if any_current {
        (
            DoctorCheckStatus::Ok,
            "installed agent guide, skill, and MCP files are up to date",
            None,
        )
    } else if any_edited {
        (
            DoctorCheckStatus::Info,
            "agent guide, skill, or MCP files are customized",
            None,
        )
    } else {
        (
            DoctorCheckStatus::Info,
            "no agent guide, skill, or MCP files installed",
            Some(agent_preview),
        )
    };
    checks.push(DoctorCheck {
        name: "agent",
        status: check_status,
        message: message.to_owned(),
        remediation,
    });
}

fn shell_quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b':' | b'@')
        });
    if safe {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

fn simple_warning(
    code: &'static str,
    path: String,
    scope: Option<String>,
    message: String,
    suggestion: String,
    remediation: Option<DoctorRemediation>,
) -> DoctorWarning {
    DoctorWarning {
        code,
        path,
        line: None,
        scope,
        commands: Vec::new(),
        message,
        suggestion,
        remediation,
    }
}

fn render_human(report: &DoctorReport) -> String {
    let mut out = String::new();
    let summary = if report.healthy {
        "healthy (no warnings)"
    } else {
        "warnings found"
    };
    let _ = writeln!(out, "cargo fallow doctor: {summary}\n");
    for check in &report.checks {
        let _ = writeln!(
            out,
            "  [{:<4}] {}: {}",
            check.status.label(),
            check.name,
            printable(&check.message)
        );
    }
    if !report.warnings.is_empty() {
        out.push_str("\nWarnings:\n");
        for warning in &report.warnings {
            let location = match warning.line {
                Some(line) => format!("{}:{line}", printable(&warning.path)),
                None => printable(&warning.path),
            };
            let _ = writeln!(
                out,
                "  {} ({location}): {}",
                warning.code,
                printable(&warning.message)
            );
            let _ = writeln!(out, "    fix: {}", printable(&warning.suggestion));
        }
    }
    out
}
