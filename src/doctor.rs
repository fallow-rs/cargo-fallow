//! The `doctor` command: validate workspace setup and CI/script invocations.
//!
//! `doctor` checks the `[workspace.metadata.fallow]` table in the root
//! `Cargo.toml`, the configured baseline file, any installed hook or agent
//! files, and workspace CI workflows, scripts, Makefiles, justfiles, `hk.pkl`,
//! git hooks and `.cargo/config.toml`. It warns when one job, script, target
//! or hook runs multiple `cargo fallow` analysis commands in sequence instead
//! of one single-pass `cargo fallow check`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;
use fallow_report_protocol::exit_code::EXIT_OK;
use serde::Serialize;
use toml_edit::{DocumentMut, Item};

use crate::console::{self, Progress, printable};
use crate::diff::git;
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::hooks::install::{self as hooks_install, display};
use crate::report::TOOL_VERSION;
use crate::section::pretty;

/// Exit code when `--fail-on-warnings` is set and `doctor` reports a warning.
const EXIT_WARNINGS: u8 = 1;

/// Static analysis subcommands that `cargo fallow check` runs in one pass.
const MERGEABLE_SUBCOMMANDS: [&str; 8] = [
    "check",
    "deps",
    "files",
    "visibility",
    "boundaries",
    "size",
    "complexity",
    "dupes",
];

/// Flags whose value is the next shell token, not a positional subcommand.
const VALUE_FLAGS: [&str; 17] = [
    "--manifest-path",
    "--format",
    "--only",
    "--skip",
    "--changed-since",
    "--base",
    "--baseline",
    "--save-baseline",
    "--save-snapshot",
    "--compare-snapshot",
    "--package",
    "-p",
    "--kind",
    "--mode",
    "--min-tokens",
    "--min-lines",
    "--threshold",
];

/// The flags of `doctor`.
#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,
    /// The output format: `human` or `json`.
    #[arg(long, default_value = "human", value_parser = crate::format::human_or_json())]
    pub format: Format,
    /// Hide the progress lines on stderr. Warnings stay, and the report on stdout does not change.
    #[arg(long)]
    pub quiet: bool,
    /// Exit 1 when `doctor` reports a warning.
    #[arg(long)]
    pub fail_on_warnings: bool,
}

impl DoctorArgs {
    /// The output format.
    pub const fn format(&self) -> Format {
        self.format
    }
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

/// One summary check in the doctor report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DoctorCheck {
    /// The check name: `manifest`, `hooks`, `agent` or `sequential-invocations`.
    pub name: &'static str,
    /// `ok`, `warn` or `info`.
    pub status: DoctorCheckStatus,
    /// A short summary of the check result.
    pub message: String,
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

/// One mergeable `cargo fallow` invocation found in a scanned file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Invocation {
    line: usize,
    command: String,
}

/// Runs `doctor` and returns the process exit code.
pub fn run(args: &DoctorArgs) -> Result<u8, CliError> {
    let progress = Progress::new(args.quiet);
    progress.step("Inspecting workspace setup and CI scripts");
    let root = hooks_install::install_root(args.manifest_path.as_deref())?;
    let manifest_rel = if root.manifest.is_empty() {
        "Cargo.toml".to_owned()
    } else {
        root.manifest.clone()
    };
    let manifest_path = root.root.join(&manifest_rel);
    let workspace_root = manifest_path.parent().unwrap_or(&root.root);

    let mut checks = Vec::new();
    let mut warnings = Vec::new();

    check_manifest(
        workspace_root,
        &manifest_path,
        &manifest_rel,
        &mut checks,
        &mut warnings,
    )?;
    let agent_status = crate::agent::status_report(&root.root);
    check_hooks_status(&agent_status.gate, &mut checks, &mut warnings);
    check_agent_status(&agent_status, &mut checks, &mut warnings);
    check_sequential_invocations(&root.root, &mut checks, &mut warnings);

    let report = DoctorReport {
        schema_version: 1,
        kind: "doctor",
        version: TOOL_VERSION,
        healthy: warnings.is_empty(),
        checks,
        warnings,
    };

    let text = match args.format {
        Format::Json => pretty(&report)?,
        _ => render_human(&report),
    };
    console::write_report(text.trim_end()).map_err(|err| CliError::output(&err))?;

    if args.fail_on_warnings && !report.healthy {
        Ok(EXIT_WARNINGS)
    } else {
        Ok(EXIT_OK)
    }
}

/// Validates `[workspace.metadata.fallow]` and any configured baseline file.
fn check_manifest(
    workspace_root: &Path,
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
        ));
        checks.push(DoctorCheck {
            name: "manifest",
            status: DoctorCheckStatus::Warn,
            message: format!("invalid [workspace.metadata.fallow] in {manifest_rel}"),
        });
        return Ok(());
    };
    let before = warnings.len();
    check_manifest_baseline(
        workspace_root,
        manifest_rel,
        table.get("baseline"),
        warnings,
    );
    let ok = warnings.len() == before;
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
    });
    Ok(())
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
        ));
        return;
    };
    if let Err(err) = crate::scope::check_baseline_key(path) {
        warnings.push(simple_warning(
            "invalid-config",
            manifest_rel.to_owned(),
            None,
            format!("invalid baseline path `{path}`: {}", err.message),
            "Use a relative path inside the workspace root.".to_owned(),
        ));
        return;
    }
    if !workspace_root.join(path).is_file() {
        warnings.push(simple_warning(
            "missing-baseline",
            path.replace('\\', "/"),
            None,
            format!("configured baseline `{path}` does not exist"),
            format!(
                "Run `cargo fallow check --save-baseline {path}` or `cargo fallow init --write`."
            ),
        ));
    }
}

/// Checks installed hook surfaces for partial installs.
fn check_hooks_status(
    gate: &crate::hooks::install::HooksStatus,
    checks: &mut Vec<DoctorCheck>,
    warnings: &mut Vec<DoctorWarning>,
) {
    let mut warned = false;
    let mut any_present = false;
    for surface in &gate.surfaces {
        any_present |= surface.state != "absent";
        if surface.state != "partial" {
            continue;
        }
        warned = true;
        let target = if surface.surface == "git" {
            "git"
        } else {
            "agent"
        };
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
            format!("Run `cargo fallow hooks install --target {target}`."),
        ));
    }
    let (status, message) = summary_state(
        warned,
        any_present,
        "one or more hook surfaces are partially installed",
        "installed hook surfaces are healthy",
        "no cargo-fallow hooks installed",
    );
    checks.push(DoctorCheck {
        name: "hooks",
        status,
        message: message.to_owned(),
    });
}

/// Checks installed agent guide and skill files for outdated generated content.
fn check_agent_status(
    status: &crate::agent::AgentStatus,
    checks: &mut Vec<DoctorCheck>,
    warnings: &mut Vec<DoctorWarning>,
) {
    let mut warned = false;
    let mut any_present = status.guide.state != "absent";
    if status.guide.state == "outdated" {
        warned = true;
        warnings.push(simple_warning(
            "outdated-agent",
            status.guide.path.to_owned(),
            None,
            format!(
                "managed cargo-fallow block in `{}` is outdated",
                status.guide.path
            ),
            "Run `cargo fallow agent install` to refresh the guide block.".to_owned(),
        ));
    }
    for skill in &status.skills {
        any_present |= skill.state != "absent";
        if skill.state != "outdated" {
            continue;
        }
        warned = true;
        warnings.push(simple_warning(
            "outdated-agent",
            skill.path.clone(),
            Some(format!("harness: {}", skill.harness)),
            format!("installed skill `{}` is outdated", skill.path),
            "Run `cargo fallow agent install` to refresh the skill.".to_owned(),
        ));
    }
    let (check_status, message) = summary_state(
        warned,
        any_present,
        "one or more agent guide or skill files are outdated",
        "installed agent guide and skill files are up to date",
        "no agent guide or skill files installed",
    );
    checks.push(DoctorCheck {
        name: "agent",
        status: check_status,
        message: message.to_owned(),
    });
}

fn summary_state<'a>(
    warned: bool,
    any_present: bool,
    warn_msg: &'a str,
    ok_msg: &'a str,
    info_msg: &'a str,
) -> (DoctorCheckStatus, &'a str) {
    if warned {
        (DoctorCheckStatus::Warn, warn_msg)
    } else if any_present {
        (DoctorCheckStatus::Ok, ok_msg)
    } else {
        (DoctorCheckStatus::Info, info_msg)
    }
}

fn simple_warning(
    code: &'static str,
    path: String,
    scope: Option<String>,
    message: String,
    suggestion: String,
) -> DoctorWarning {
    DoctorWarning {
        code,
        path,
        line: None,
        scope,
        commands: Vec::new(),
        message,
        suggestion,
    }
}

/// Scans CI workflows, scripts, build files and hooks for repeated sequential
/// `cargo fallow` analysis invocations.
fn check_sequential_invocations(
    root: &Path,
    checks: &mut Vec<DoctorCheck>,
    warnings: &mut Vec<DoctorWarning>,
) {
    let before = warnings.len();
    let mut scanned = 0usize;

    scan_paths(
        root,
        &workflow_files(root),
        scan_github_workflow,
        &mut scanned,
        warnings,
    );
    scan_paths(
        root,
        &script_files(root),
        scan_shell_script,
        &mut scanned,
        warnings,
    );
    scan_named_files(
        root,
        &["Makefile", "makefile", "GNUmakefile"],
        scan_makefile,
        &mut scanned,
        warnings,
    );
    scan_named_files(
        root,
        &["justfile", "Justfile", ".justfile"],
        scan_justfile,
        &mut scanned,
        warnings,
    );
    scan_named_files(root, &["hk.pkl"], scan_hk_pkl, &mut scanned, warnings);
    scan_paths(
        root,
        &git_hook_files(root),
        scan_shell_script,
        &mut scanned,
        warnings,
    );
    scan_named_files(
        root,
        &[".cargo/config.toml", ".cargo/config"],
        scan_cargo_config,
        &mut scanned,
        warnings,
    );

    let found = warnings.len() - before;
    checks.push(DoctorCheck {
        name: "sequential-invocations",
        status: if found > 0 {
            DoctorCheckStatus::Warn
        } else {
            DoctorCheckStatus::Ok
        },
        message: if found > 0 {
            format!(
                "found {found} sequential cargo-fallow invocation group(s) across {scanned} file(s)"
            )
        } else {
            format!("no sequential cargo-fallow invocations found across {scanned} scanned file(s)")
        },
    });
}

fn scan_paths(
    root: &Path,
    paths: &[PathBuf],
    scanner: fn(&str, &str, &mut Vec<DoctorWarning>),
    scanned: &mut usize,
    warnings: &mut Vec<DoctorWarning>,
) {
    for path in paths {
        if let Ok(text) = fs::read_to_string(path) {
            *scanned += 1;
            scanner(&display(root, path), &text, warnings);
        }
    }
}

fn scan_named_files(
    root: &Path,
    names: &[&str],
    scanner: fn(&str, &str, &mut Vec<DoctorWarning>),
    scanned: &mut usize,
    warnings: &mut Vec<DoctorWarning>,
) {
    for &name in names {
        let path = root.join(name);
        if path.is_file()
            && let Ok(text) = fs::read_to_string(&path)
        {
            *scanned += 1;
            scanner(name, &text, warnings);
        }
    }
}

/// Lists `.github/workflows/*.{yml,yaml}` in sorted order.
fn workflow_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join(".github").join("workflows");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|ft| !ft.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("yml" | "yaml")
            )
        })
        .collect();
    files.sort();
    files
}

/// Lists shell scripts under `scripts/` in sorted order.
fn script_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join("scripts");
    let mut files = Vec::new();
    collect_scripts(&dir, &mut files);
    files.sort();
    files
}

fn collect_scripts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            let name = entry.file_name();
            if name != ".git" && name != "node_modules" {
                collect_scripts(&path, out);
            }
        } else if is_shell_script(&path) {
            out.push(path);
        }
    }
}

/// True when `path` has a shell extension or a shell shebang.
fn is_shell_script(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        return matches!(ext, "sh" | "bash" | "zsh");
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let first_line = bytes.split(|&b| b == b'\n').next().unwrap_or_default();
    let Ok(line) = std::str::from_utf8(first_line) else {
        return false;
    };
    line.starts_with("#!") && (line.contains("sh") || line.contains("bash") || line.contains("zsh"))
}

/// Lists non-sample files in the git hooks directory.
fn git_hook_files(root: &Path) -> Vec<PathBuf> {
    let hooks_dir = git(root, &["rev-parse", "--git-path", "hooks"])
        .ok()
        .map_or_else(
            || root.join(".git").join("hooks"),
            |out| {
                let path = PathBuf::from(String::from_utf8_lossy(&out).trim());
                if path.is_absolute() {
                    path
                } else {
                    root.join(path)
                }
            },
        );
    let Ok(entries) = fs::read_dir(hooks_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|ft| !ft.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) != Some("sample"))
        .collect();
    files.sort();
    files
}

/// Emits a `sequential-invocations` warning when `invocations` has 2 or more entries.
fn emit_sequential_warning(
    path: &str,
    scope: Option<String>,
    invocations: &[Invocation],
    warnings: &mut Vec<DoctorWarning>,
) {
    if invocations.len() < 2 {
        return;
    }
    let commands: Vec<String> = invocations.iter().map(|inv| inv.command.clone()).collect();
    let line = invocations.first().map(|inv| inv.line);
    let where_text = scope
        .as_deref()
        .map_or_else(|| format!("`{path}`"), |s| format!("`{path}` ({s})"));
    warnings.push(DoctorWarning {
        code: "sequential-invocations",
        path: path.to_owned(),
        line,
        scope,
        message: format!(
            "{where_text} runs {} `cargo fallow` analysis commands in sequence ({})",
            commands.len(),
            commands.join(", ")
        ),
        commands,
        suggestion:
            "Replace sequential subcommands with one `cargo fallow check --fail-on-issues` \
                     (or `cargo fallow check --changed-since <ref> --fail-on-issues` for pull \
                     requests) so workspace metadata and source files are parsed once."
                .to_owned(),
    });
}

/// Pending `uses: fallow-rs/cargo-fallow@...` step while reading its `with:` block.
struct ActionStep {
    line: usize,
    step_indent: usize,
    in_with: bool,
    with_indent: usize,
    command: Option<String>,
    args: Option<String>,
}

impl ActionStep {
    fn into_invocation(self) -> Option<Invocation> {
        let cmd = self.command.as_deref().unwrap_or("check").trim();
        let mut tokens = vec!["cargo".to_owned(), "fallow".to_owned(), cmd.to_owned()];
        if let Some(args) = self.args {
            tokens.extend(tokenize_shell_simple(&args));
        }
        classify_tokens(&tokens).map(|label| Invocation {
            line: self.line,
            command: label,
        })
    }
}

/// Stateful line scanner for a GitHub Actions workflow YAML file.
struct WorkflowScanner<'a> {
    path: &'a str,
    in_jobs: bool,
    job_indent: Option<usize>,
    current_job: Option<String>,
    invocations: Vec<Invocation>,
    pending_action: Option<ActionStep>,
}

impl<'a> WorkflowScanner<'a> {
    fn new(path: &'a str) -> Self {
        Self {
            path,
            in_jobs: false,
            job_indent: None,
            current_job: None,
            invocations: Vec::new(),
            pending_action: None,
        }
    }

    fn flush_action(&mut self) {
        if let Some(done) = self.pending_action.take()
            && let Some(inv) = done.into_invocation()
        {
            self.invocations.push(inv);
        }
    }

    fn flush_job(&mut self, warnings: &mut Vec<DoctorWarning>) {
        self.flush_action();
        if let Some(job) = self.current_job.take() {
            emit_sequential_warning(
                self.path,
                Some(format!("job: {job}")),
                &self.invocations,
                warnings,
            );
        }
        self.invocations.clear();
    }

    fn handle_top_level(&mut self, trimmed: &str, warnings: &mut Vec<DoctorWarning>) {
        self.flush_job(warnings);
        self.in_jobs = trimmed == "jobs:" || trimmed.starts_with("jobs: ");
        self.job_indent = None;
    }

    fn handle_job_header(
        &mut self,
        indent: usize,
        trimmed: &str,
        warnings: &mut Vec<DoctorWarning>,
    ) {
        if let Some(name) = yaml_mapping_key(trimmed) {
            self.flush_job(warnings);
            self.job_indent = Some(indent);
            self.current_job = Some(name.to_owned());
        }
    }

    fn handle_step_line(&mut self, lines: &[&str], idx: &mut usize, indent: usize, trimmed: &str) {
        let after_dash = trimmed.strip_prefix("- ").map(str::trim_start);
        let content = after_dash.unwrap_or(trimmed);
        let key_indent = if after_dash.is_some() {
            indent + 2
        } else {
            indent
        };

        if let Some(uses_val) = yaml_scalar_value(content, "uses") {
            if is_cargo_fallow_action(unquote_yaml(uses_val)) {
                self.pending_action = Some(ActionStep {
                    line: *idx + 1,
                    step_indent: indent,
                    in_with: false,
                    with_indent: 0,
                    command: None,
                    args: None,
                });
            }
            *idx += 1;
            return;
        }
        if let Some(run_val) = yaml_scalar_value(content, "run") {
            self.consume_run(lines, idx, key_indent, run_val.trim());
            return;
        }
        *idx += 1;
    }

    fn consume_run(&mut self, lines: &[&str], idx: &mut usize, key_indent: usize, run_val: &str) {
        if !is_yaml_block_scalar(run_val) {
            scan_shell_lines(unquote_yaml(run_val), *idx + 1, &mut self.invocations);
            *idx += 1;
            return;
        }
        let mut block = String::new();
        let start_line = *idx + 2;
        *idx += 1;
        while *idx < lines.len() {
            let next = lines[*idx];
            if !next.trim().is_empty() && leading_spaces(next) <= key_indent {
                break;
            }
            block.push_str(next);
            block.push('\n');
            *idx += 1;
        }
        scan_shell_lines(&block, start_line, &mut self.invocations);
    }
}

/// Scans a GitHub Actions workflow YAML file, grouping invocations by job.
fn scan_github_workflow(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut scanner = WorkflowScanner::new(path);
    let mut idx = 0;

    while idx < lines.len() {
        let raw = lines[idx];
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            idx += 1;
            continue;
        }
        let indent = leading_spaces(raw);

        if let Some(action) = scanner.pending_action.as_mut()
            && !feed_action_line(action, indent, trimmed)
        {
            scanner.flush_action();
        }

        if indent == 0 {
            scanner.handle_top_level(trimmed, warnings);
            idx += 1;
        } else if !scanner.in_jobs {
            idx += 1;
        } else if scanner.job_indent.is_none() || Some(indent) == scanner.job_indent {
            scanner.handle_job_header(indent, trimmed, warnings);
            idx += 1;
        } else if scanner.current_job.is_some() {
            scanner.handle_step_line(&lines, &mut idx, indent, trimmed);
        } else {
            idx += 1;
        }
    }

    scanner.flush_job(warnings);
}

/// Feeds one non-blank YAML line into a pending `uses: fallow-rs/cargo-fallow` step.
/// Returns `true` if the line belongs to the same step.
fn feed_action_line(action: &mut ActionStep, indent: usize, trimmed: &str) -> bool {
    if indent < action.step_indent || (indent == action.step_indent && trimmed.starts_with("- ")) {
        return false;
    }
    if trimmed == "with:" {
        action.in_with = true;
        action.with_indent = indent;
        return true;
    }
    if action.in_with {
        if indent <= action.with_indent {
            action.in_with = false;
        } else if let Some(val) = yaml_scalar_value(trimmed, "command") {
            action.command = Some(unquote_yaml(val).to_owned());
        } else if let Some(val) = yaml_scalar_value(trimmed, "args") {
            action.args = Some(unquote_yaml(val).to_owned());
        }
    }
    true
}

fn is_cargo_fallow_action(uses: &str) -> bool {
    let name = uses.split('@').next().unwrap_or(uses);
    name.eq_ignore_ascii_case("fallow-rs/cargo-fallow")
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn yaml_mapping_key(trimmed: &str) -> Option<&str> {
    let key = trimmed.strip_suffix(':')?;
    if !key.is_empty()
        && !key.contains(' ')
        && !key.starts_with('-')
        && !key.starts_with('\'')
        && !key.starts_with('"')
    {
        Some(key)
    } else {
        None
    }
}

fn yaml_scalar_value<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let rest = content.strip_prefix(key)?;
    let rest = rest.strip_prefix(':')?;
    if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
        Some(rest.trim())
    } else {
        None
    }
}

fn is_yaml_block_scalar(value: &str) -> bool {
    matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+")
}

fn unquote_yaml(value: &str) -> &str {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"')))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

/// Scans a standalone shell script or git hook as one scope.
fn scan_shell_script(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let mut invocations = Vec::new();
    scan_shell_lines(text, 1, &mut invocations);
    emit_sequential_warning(path, None, &invocations, warnings);
}

fn flush_scoped(
    path: &str,
    prefix: &str,
    current: &mut Option<String>,
    invocations: &mut Vec<Invocation>,
    warnings: &mut Vec<DoctorWarning>,
) {
    if let Some(prev) = current.take() {
        emit_sequential_warning(
            path,
            Some(format!("{prefix}: {prev}")),
            invocations,
            warnings,
        );
    }
    invocations.clear();
}

/// Scans a Makefile, grouping invocations by target.
fn scan_makefile(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let mut current: Option<String> = None;
    let mut invocations: Vec<Invocation> = Vec::new();
    let mut pending: Option<(usize, String)> = None;

    for (idx, raw) in text.lines().enumerate() {
        if let Some(recipe) = raw.strip_prefix('\t') {
            if current.is_some() {
                let cleaned = recipe.trim_start_matches(['@', '-', '+', ' ', '\t']);
                push_continued_line(&mut pending, idx + 1, cleaned, &mut invocations);
            }
            continue;
        }
        flush_continued_line(&mut pending, &mut invocations);
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(target) = makefile_target(raw) {
            flush_scoped(path, "target", &mut current, &mut invocations, warnings);
            current = Some(target.to_owned());
        } else if !raw.starts_with(' ') {
            flush_scoped(path, "target", &mut current, &mut invocations, warnings);
        }
    }
    flush_continued_line(&mut pending, &mut invocations);
    flush_scoped(path, "target", &mut current, &mut invocations, warnings);
}

fn makefile_target(line: &str) -> Option<&str> {
    if line.starts_with([' ', '\t', '#', '.']) {
        return None;
    }
    let colon = line.find(':')?;
    let before = line[..colon].trim();
    let after = &line[colon + 1..];
    if before.is_empty() || before.contains('=') || after.starts_with('=') {
        return None;
    }
    Some(before)
}

/// Scans a justfile, grouping invocations by recipe.
fn scan_justfile(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let mut current: Option<String> = None;
    let mut invocations: Vec<Invocation> = Vec::new();
    let mut pending: Option<(usize, String)> = None;

    for (idx, raw) in text.lines().enumerate() {
        if raw.starts_with([' ', '\t']) {
            if current.is_some() {
                let cleaned = raw.trim_start().trim_start_matches(['@', '-']).trim_start();
                push_continued_line(&mut pending, idx + 1, cleaned, &mut invocations);
            }
            continue;
        }
        flush_continued_line(&mut pending, &mut invocations);
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            continue;
        }
        flush_scoped(path, "recipe", &mut current, &mut invocations, warnings);
        current = justfile_recipe(trimmed).map(str::to_owned);
    }
    flush_continued_line(&mut pending, &mut invocations);
    flush_scoped(path, "recipe", &mut current, &mut invocations, warnings);
}

fn justfile_recipe(trimmed: &str) -> Option<&str> {
    if trimmed.contains(":=")
        || trimmed.starts_with("alias ")
        || trimmed.starts_with("set ")
        || trimmed.starts_with("export ")
        || trimmed.starts_with("import ")
        || trimmed.starts_with("mod ")
    {
        return None;
    }
    let colon = trimmed.find(':')?;
    let head = trimmed[..colon].trim().trim_start_matches('@');
    let name = head.split_whitespace().next()?;
    if name.is_empty() { None } else { Some(name) }
}

/// Stateful line scanner for `hk.pkl`.
struct PklScanner<'a> {
    path: &'a str,
    brace_depth: usize,
    hooks_depth: Option<usize>,
    current_hook: Option<(String, usize)>,
    invocations: Vec<Invocation>,
}

impl<'a> PklScanner<'a> {
    fn new(path: &'a str) -> Self {
        Self {
            path,
            brace_depth: 0,
            hooks_depth: None,
            current_hook: None,
            invocations: Vec::new(),
        }
    }

    fn flush_hook(&mut self, warnings: &mut Vec<DoctorWarning>) {
        if let Some((prev, _)) = self.current_hook.take() {
            emit_sequential_warning(
                self.path,
                Some(format!("hook: {prev}")),
                &self.invocations,
                warnings,
            );
            self.invocations.clear();
        }
    }

    fn open_scope(&mut self, trimmed: &str, warnings: &mut Vec<DoctorWarning>) {
        if self.hooks_depth.is_none() && (trimmed == "hooks {" || trimmed.starts_with("hooks {")) {
            self.hooks_depth = Some(self.brace_depth + 1);
        } else if self.hooks_depth == Some(self.brace_depth)
            && let Some(hook_name) = pkl_bracket_key(trimmed)
        {
            self.flush_hook(warnings);
            self.current_hook = Some((hook_name.to_owned(), self.brace_depth + 1));
        }
    }

    fn close_scopes(&mut self, warnings: &mut Vec<DoctorWarning>) {
        if let Some((_, depth)) = self.current_hook
            && self.brace_depth < depth
        {
            self.flush_hook(warnings);
        }
        if let Some(depth) = self.hooks_depth
            && self.brace_depth < depth
        {
            self.hooks_depth = None;
        }
    }
}

/// Scans `hk.pkl`, grouping invocations by hook block (such as `pre-commit`,
/// `pre-push`).
fn scan_hk_pkl(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let cleaned = strip_pkl_comments(text);
    let mut scanner = PklScanner::new(path);

    for (idx, line) in cleaned.lines().enumerate() {
        let trimmed = line.trim();
        scanner.open_scope(trimmed, warnings);
        if scanner.current_hook.is_some()
            && let Some(cmd) = pkl_check_string(trimmed)
        {
            scan_shell_lines(&cmd, idx + 1, &mut scanner.invocations);
        }
        update_pkl_braces(line, &mut scanner.brace_depth);
        scanner.close_scopes(warnings);
    }
    scanner.flush_hook(warnings);
}

/// Strips `//` and `/* ... */` comments from Pkl text while keeping line
/// numbers and string contents intact.
fn strip_pkl_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i = skip_to_newline(bytes, i + 2);
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_block_comment(bytes, i + 2, &mut out);
        } else if bytes[i] == b'"' {
            i = copy_pkl_string(text, i, &mut out);
        } else {
            let ch = text[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn skip_to_newline(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize, out: &mut String) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            return i + 2;
        }
        if bytes[i] == b'\n' {
            out.push('\n');
        }
        i += 1;
    }
    i
}

fn copy_pkl_string(text: &str, mut i: usize, out: &mut String) -> usize {
    out.push('"');
    i += 1;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
        if ch == '\\' && i < text.len() {
            let next = text[i..].chars().next().unwrap_or('\0');
            out.push(next);
            i += next.len_utf8();
        } else if ch == '"' {
            break;
        }
    }
    i
}

fn pkl_bracket_key(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("[\"")?;
    let end = rest.find("\"]")?;
    let after = rest[end + 2..].trim();
    if after.starts_with('{') {
        Some(&rest[..end])
    } else {
        None
    }
}

fn pkl_check_string(trimmed: &str) -> Option<String> {
    let bytes = trimmed.as_bytes();
    let mut start = 0;
    while let Some(offset) = trimmed[start..].find("check") {
        let pos = start + offset;
        let after = &trimmed[pos + "check".len()..];
        if is_pkl_ident_boundary(bytes, pos)
            && let Some(rhs) = after.trim_start().strip_prefix('=')
            && let Some(rest) = rhs.trim_start().strip_prefix('"')
        {
            return read_double_quoted(rest);
        }
        start = pos + "check".len();
    }
    None
}

fn is_pkl_ident_boundary(bytes: &[u8], pos: usize) -> bool {
    pos == 0 || (!bytes[pos - 1].is_ascii_alphanumeric() && !matches!(bytes[pos - 1], b'_' | b'-'))
}

fn read_double_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    other => other,
                });
            }
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn update_pkl_braces(line: &str, depth: &mut usize) {
    let mut in_string = false;
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if in_string {
            if ch == '\\' {
                let _ = chars.next();
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => *depth += 1,
            '}' => *depth = depth.saturating_sub(1),
            _ => {}
        }
    }
}

/// Scans `[alias]` entries in `.cargo/config.toml`.
fn scan_cargo_config(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let Ok(doc) = text.parse::<DocumentMut>() else {
        return;
    };
    let Some(alias) = doc.get("alias").and_then(Item::as_table_like) else {
        return;
    };
    for (name, item) in alias.iter() {
        let command = if let Some(val) = item.as_str() {
            val.to_owned()
        } else if let Some(arr) = item.as_array() {
            arr.iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            continue;
        };
        let mut invocations = Vec::new();
        scan_shell_lines(&command, 1, &mut invocations);
        emit_sequential_warning(path, Some(format!("alias: {name}")), &invocations, warnings);
    }
}

/// Scans shell text starting at `start_line`, handling comments, continuations
/// and heredocs.
fn scan_shell_lines(text: &str, start_line: usize, out: &mut Vec<Invocation>) {
    let mut heredoc_end: Option<String> = None;
    let mut pending: Option<(usize, String)> = None;

    for (offset, raw) in text.lines().enumerate() {
        let line_no = start_line + offset;
        if let Some(delim) = &heredoc_end {
            if raw.trim() == delim {
                heredoc_end = None;
            }
            continue;
        }
        let trimmed = raw.trim();
        if pending.is_none() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        if let Some(delim) = detect_heredoc_delimiter(trimmed) {
            heredoc_end = Some(delim);
        }
        push_continued_line(&mut pending, line_no, trimmed, out);
    }
    flush_continued_line(&mut pending, out);
}

fn push_continued_line(
    pending: &mut Option<(usize, String)>,
    line_no: usize,
    trimmed: &str,
    out: &mut Vec<Invocation>,
) {
    if let Some((start, mut buf)) = pending.take() {
        buf.push(' ');
        if let Some(rest) = trimmed.strip_suffix('\\') {
            buf.push_str(rest.trim_end());
            *pending = Some((start, buf));
        } else {
            buf.push_str(trimmed);
            scan_shell_statement(start, &buf, out);
        }
        return;
    }
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return;
    }
    if let Some(rest) = trimmed.strip_suffix('\\') {
        *pending = Some((line_no, rest.trim_end().to_owned()));
    } else {
        scan_shell_statement(line_no, trimmed, out);
    }
}

fn flush_continued_line(pending: &mut Option<(usize, String)>, out: &mut Vec<Invocation>) {
    if let Some((start, buf)) = pending.take() {
        scan_shell_statement(start, &buf, out);
    }
}

fn detect_heredoc_delimiter(line: &str) -> Option<String> {
    let pos = line.find("<<")?;
    let rest = &line[pos + 2..];
    if rest.starts_with('<') {
        return None;
    }
    let rest = rest.strip_prefix('-').unwrap_or(rest).trim_start();
    let delim: String = rest
        .trim_start_matches(['\'', '"'])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if delim.is_empty() { None } else { Some(delim) }
}

/// Splits one shell line into simple commands and records any mergeable
/// `cargo fallow` invocations.
fn scan_shell_statement(line_no: usize, statement: &str, out: &mut Vec<Invocation>) {
    for tokens in split_shell_commands(statement) {
        if let Some(label) = classify_tokens(&tokens) {
            out.push(Invocation {
                line: line_no,
                command: label,
            });
        }
    }
}

/// Splits a shell line into simple command token lists on unquoted `&&`, `||`,
/// `;`, `|`, `&`, stopping at an unquoted `#` comment.
fn split_shell_commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut current_cmd: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' => read_quoted_token(&mut chars, ch, &mut token),
            '#' if token.is_empty() => break,
            ';' | '|' | '&' => {
                if matches!(ch, '|' | '&') && chars.peek() == Some(&ch) {
                    let _ = chars.next();
                }
                finish_command(&mut commands, &mut current_cmd, &mut token);
            }
            c if c.is_whitespace() => {
                if !token.is_empty() {
                    current_cmd.push(std::mem::take(&mut token));
                }
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    token.push(next);
                }
            }
            _ => token.push(ch),
        }
    }
    finish_command(&mut commands, &mut current_cmd, &mut token);
    commands
}

fn finish_command(
    commands: &mut Vec<Vec<String>>,
    current_cmd: &mut Vec<String>,
    token: &mut String,
) {
    if !token.is_empty() {
        current_cmd.push(std::mem::take(token));
    }
    if !current_cmd.is_empty() {
        commands.push(std::mem::take(current_cmd));
    }
}

fn read_quoted_token(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    quote: char,
    out: &mut String,
) {
    while let Some(ch) = chars.next() {
        if ch == quote {
            return;
        }
        if quote == '"'
            && ch == '\\'
            && let Some(next) = chars.next()
        {
            out.push(next);
        } else {
            out.push(ch);
        }
    }
}

fn tokenize_shell_simple(text: &str) -> Vec<String> {
    split_shell_commands(text).into_iter().flatten().collect()
}

/// Returns the mergeable command label if `tokens` invokes `cargo fallow` or
/// `cargo-fallow` with an analysis subcommand that `check` can run in one pass.
fn classify_tokens(tokens: &[String]) -> Option<String> {
    let mut idx = skip_shell_prefixes(tokens);
    let head = tokens.get(idx)?.as_str();

    if head == "cargo" {
        idx += 1;
        if tokens.get(idx).is_some_and(|t| t.starts_with('+')) {
            idx += 1;
        }
        if tokens.get(idx).map(String::as_str) != Some("fallow") {
            return None;
        }
        idx += 1;
    } else if is_cargo_fallow_bin(head) {
        idx += 1;
        if tokens.get(idx).map(String::as_str) == Some("fallow") {
            idx += 1;
        }
    } else {
        return None;
    }

    classify_fallow_args(&tokens[idx..])
}

fn skip_shell_prefixes(tokens: &[String]) -> usize {
    let mut idx = 0;
    while let Some(tok) = tokens.get(idx) {
        if is_env_assignment(tok)
            || matches!(
                tok.as_str(),
                "if" | "then"
                    | "elif"
                    | "else"
                    | "do"
                    | "!"
                    | "nice"
                    | "env"
                    | "time"
                    | "command"
                    | "exec"
            )
        {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

fn is_cargo_fallow_bin(token: &str) -> bool {
    if token.contains('$') {
        return false;
    }
    let name = token.rsplit(['/', '\\']).next().unwrap_or(token);
    name == "cargo-fallow" || name == "cargo-fallow.exe"
}

fn is_non_mergeable_flag(arg: &str) -> bool {
    matches!(
        arg,
        "--help" | "-h" | "--version" | "-V" | "--trace" | "--precise"
    ) || arg.starts_with("--trace=")
}

/// Classifies the arguments after `cargo fallow` / `cargo-fallow`.
fn classify_fallow_args(args: &[String]) -> Option<String> {
    if args.iter().any(|arg| is_non_mergeable_flag(arg)) {
        return None;
    }
    let mut subcommand: Option<&str> = None;
    let mut only_val: Option<&str> = None;
    let mut pos = 0;

    while pos < args.len() {
        let arg = args[pos].as_str();
        if let Some(rest) = arg.strip_prefix("--only=") {
            only_val = Some(rest);
        } else if arg == "--only" {
            only_val = args.get(pos + 1).map(String::as_str);
            pos += 1;
        } else if VALUE_FLAGS.contains(&arg) {
            pos += 1;
        } else if !arg.starts_with('-') && subcommand.is_none() {
            subcommand = Some(arg);
        }
        pos += 1;
    }

    let sub = subcommand.unwrap_or("check");
    if !MERGEABLE_SUBCOMMANDS.contains(&sub) {
        return None;
    }
    if sub == "check"
        && let Some(only) = only_val
    {
        return Some(format!("check --only {only}"));
    }
    Some(sub.to_owned())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_mergeable_and_non_mergeable_commands() {
        let parse = |line: &str| {
            let cmds = split_shell_commands(line);
            cmds.iter()
                .filter_map(|t| classify_tokens(t))
                .collect::<Vec<_>>()
        };
        assert_eq!(parse("cargo fallow"), vec!["check"]);
        assert_eq!(parse("cargo fallow check --fail-on-issues"), vec!["check"]);
        assert_eq!(
            parse("cargo fallow check --only deps,files"),
            vec!["check --only deps,files"]
        );
        assert_eq!(
            parse("cargo fallow deps && cargo fallow visibility && cargo fallow dupes"),
            vec!["deps", "visibility", "dupes"]
        );
        assert_eq!(
            parse("RUSTFLAGS=-Dwarnings nice cargo fallow boundaries"),
            vec!["boundaries"]
        );
        assert_eq!(parse("cargo-fallow fallow files"), vec!["files"]);
        assert!(parse("cargo fallow explain unused-dependency").is_empty());
        assert!(parse("cargo fallow fix --dry-run").is_empty());
        assert!(parse("cargo fallow init --write").is_empty());
        assert!(parse("cargo fallow hooks status").is_empty());
        assert!(parse("cargo fallow mutants --in-diff main").is_empty());
        assert!(parse("cargo fallow tests select").is_empty());
        assert!(parse("cargo fallow visibility --precise").is_empty());
        assert!(parse("cargo fallow deps --trace serde").is_empty());
        assert!(parse("cargo fallow --version").is_empty());
        assert!(parse("echo \"cargo fallow deps\"").is_empty());
        assert!(parse("# cargo fallow deps && cargo fallow files").is_empty());
    }

    #[test]
    fn workflow_scanner_scopes_by_job_and_supports_action_steps() {
        let yaml = "\
name: CI
on: [push]
jobs:
  first:
    runs-on: ubuntu-latest
    steps:
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: deps
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: visibility
  second:
    runs-on: ubuntu-latest
    steps:
      - run: cargo fallow check --fail-on-issues
  third:
    runs-on: ubuntu-latest
    steps:
      - run: cargo fallow check --changed-since origin/main
";
        let mut warnings = Vec::new();
        scan_github_workflow(".github/workflows/ci.yml", yaml, &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].scope.as_deref(), Some("job: first"));
        assert_eq!(warnings[0].commands, vec!["deps", "visibility"]);
    }

    #[test]
    fn makefile_and_justfile_scope_by_target_or_recipe() {
        let makefile = "\
lint:
\tcargo fallow deps
\tcargo fallow files

check:
\tcargo fallow check --fail-on-issues
";
        let mut warnings = Vec::new();
        scan_makefile("Makefile", makefile, &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].scope.as_deref(), Some("target: lint"));

        let justfile = "\
lint:
    cargo fallow check --only deps
    cargo fallow check --only dupes

check:
    cargo fallow check
";
        let mut just_warnings = Vec::new();
        scan_justfile("justfile", justfile, &mut just_warnings);
        assert_eq!(just_warnings.len(), 1, "{just_warnings:?}");
        assert_eq!(just_warnings[0].scope.as_deref(), Some("recipe: lint"));
    }

    #[test]
    fn hk_pkl_ignores_comments_and_scopes_by_hook() {
        let pkl = r#"
// cargo fallow deps && cargo fallow files
hooks {
  ["pre-commit"] {
    steps {
      ["a"] { check = "cargo fallow deps" }
      ["b"] { check = "cargo fallow visibility" }
    }
  }
  ["pre-push"] {
    steps {
      ["c"] { check = "cargo fallow check --fail-on-issues" }
    }
  }
}
"#;
        let mut warnings = Vec::new();
        scan_hk_pkl("hk.pkl", pkl, &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].scope.as_deref(), Some("hook: pre-commit"));
        assert_eq!(warnings[0].commands, vec!["deps", "visibility"]);
    }
}
