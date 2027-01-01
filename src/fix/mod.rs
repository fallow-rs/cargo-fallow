//! The `fix` command: applies the `auto_fixable` actions of the findings.
//!
//! The command runs the `deps` and the `visibility` checks, or the checks
//! that `--only` and `--skip` select. It edits each
//! `Cargo.toml` with an error finding: it removes an unused entry, or moves a
//! misplaced entry to `[dev-dependencies]`. It narrows the visibility keyword
//! of each `visibility` finding. A warning stays. `--dry-run` writes nothing.
//!
//! After the edits, the command loads the workspace with `cargo metadata`
//! again. With a visibility edit or a guarded dependency edit, it also runs
//! `cargo check --workspace --all-targets`, before and after the edits. When
//! a step after the edits fails, the command writes back the old bytes of
//! each file and exits 2. A file that another process changed during the run
//! stays as it is. After a failure, the error names it.

pub mod check;
pub mod deps;
mod guard;
pub mod plan;
pub mod visibility;

use std::fmt::Write as _;
use std::fs;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};

use clap::Args;
use fallow_report_protocol::exit_code::EXIT_OK;
use rustc_hash::FxHashMap;
use serde::Serialize;

use crate::console::{self, Progress, printable, printable_lines};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::report::{PROTOCOL_VERSION, TOOL_VERSION};
use crate::runner::spec::RunSpec;
use crate::runner::{self, CheckName, ResolvedRun};
use crate::scope::{Scope, ScopeArgs};
use crate::section::report_text;
use crate::visibility::config::VisibilityOptions;
use crate::workspace::{self, Workspace};

/// The version of the report shape of `fix`.
pub const SCHEMA_VERSION: u32 = 1;

/// The flags of `fix`.
#[derive(Debug, Clone, Args)]
pub struct FixArgs {
    /// Show the edits and write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Confirm the edits. A process without a terminal on stdin needs this
    /// flag. In a terminal, the command applies the edits also without it.
    #[arg(long, alias = "force")]
    pub yes: bool,
    /// Apply only the edits of these fix groups (`deps`, `visibility`). The
    /// flag takes a list with commas and can repeat.
    #[arg(
        long = "only-rules",
        value_enum,
        value_name = "GROUP",
        value_delimiter = ',',
        conflicts_with = "skip_rules"
    )]
    pub only_rules: Vec<FixCheck>,
    /// Apply no edits of these fix groups (`deps`, `visibility`). The flag
    /// takes a list with commas and can repeat.
    #[arg(
        long = "skip-rules",
        value_enum,
        value_name = "GROUP",
        value_delimiter = ','
    )]
    pub skip_rules: Vec<FixCheck>,
    /// Apply a verified fix plan from `fix --dry-run --format json`.
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with_all = ["dry_run", "only_rules", "skip_rules"]
    )]
    pub plan: Option<PathBuf>,
}

/// Resolved options for running `fix`.
#[derive(Debug, Clone)]
pub struct FixOptions {
    /// Path to the Cargo.toml of the workspace.
    pub manifest_path: Option<PathBuf>,
    /// The output format (`human` or `json`).
    pub format: Format,
    /// Hide progress lines on stderr.
    pub quiet: bool,
    /// Show the edits and write nothing.
    pub dry_run: bool,
    /// Confirm the edits.
    pub yes: bool,
    /// Pass `--locked` to the initial metadata load.
    pub locked: bool,
    /// Pass `--offline` to each cargo call.
    pub offline: bool,
    /// Pass `--frozen` to the initial metadata load.
    pub frozen: bool,
    /// Workspace members to fix.
    pub packages: Vec<String>,
    /// Only apply edits for these fix groups.
    pub only_rules: Vec<FixCheck>,
    /// Skip edits for these fix groups.
    pub skip_rules: Vec<FixCheck>,
    /// Apply a saved fix plan instead of running analysis.
    pub plan: Option<PathBuf>,
}

/// A check that has edits: the values of `--only-rules` and `--skip-rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum FixCheck {
    /// The `Cargo.toml` edits of the `deps` check.
    Deps,
    /// The visibility keyword edits of the `visibility` check.
    Visibility,
}

impl FixOptions {
    /// The output format.
    pub const fn format(&self) -> Format {
        self.format
    }

    /// The cargo flags. `locked` is false for a call after the edits: the
    /// edits change `Cargo.lock`, so `--locked` and `--frozen` cannot hold.
    fn cargo_flags(&self, locked: bool) -> Vec<String> {
        [
            (locked && self.locked, "--locked"),
            (self.offline || self.frozen, "--offline"),
            (locked && self.frozen, "--frozen"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, flag)| flag.to_owned())
        .collect()
    }

    /// True when `--only-rules` and `--skip-rules` select the check.
    pub fn selects(&self, check: FixCheck) -> bool {
        (self.only_rules.is_empty() || self.only_rules.contains(&check))
            && !self.skip_rules.contains(&check)
    }

    /// The values that `fix` wants from the runner. `checks` tells which tables
    /// the run reads.
    fn spec(&self) -> RunSpec {
        let checks = [
            (FixCheck::Deps, CheckName::Deps),
            (FixCheck::Visibility, CheckName::Visibility),
        ]
        .into_iter()
        .filter(|(check, _)| self.selects(*check))
        .map(|(_, name)| name)
        .collect();
        RunSpec {
            manifest_path: self.manifest_path.clone(),
            cargo_flags: self.cargo_flags(true),
            quiet: self.quiet,
            resolves: true,
            reads_baseline: false,
            scope: ScopeArgs {
                packages: self.packages.clone(),
                ..ScopeArgs::default()
            },
            ..RunSpec::new("fix", checks)
        }
    }
}

/// One edit of the report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(rename = "FixEntry")]
pub enum Fix {
    /// An edit of a `Cargo.toml`.
    Dependency(deps::Edit),
    /// An edit of a visibility keyword.
    Visibility(visibility::Edit),
}

impl Fix {
    const fn applied(&self) -> bool {
        match self {
            Self::Dependency(edit) => edit.applied,
            Self::Visibility(edit) => edit.applied,
        }
    }

    const fn mark_applied(&mut self) {
        match self {
            Self::Dependency(edit) => edit.applied = true,
            Self::Visibility(edit) => edit.applied = true,
        }
    }
}

/// The report of a `fix` run. The field order is the wire order.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct FixReport {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the report shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `fix`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// True when `--dry-run` was given and no file changed.
    pub dry_run: bool,
    /// The edits, applied or planned: the `Cargo.toml` edits first, then the
    /// visibility edits.
    pub fixes: Vec<Fix>,
    /// The number of edits with `applied: true`.
    pub total_fixed: usize,
    /// The findings that `fix` does not change, for example a warning. A check
    /// that `--only` or `--skip` leaves out adds nothing.
    pub skipped: usize,
    /// The packages that the `deps` check did not judge, so `fix` has no edit
    /// for them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_packages: Vec<crate::deps::report::SkippedPackage>,
    /// The xxh3-128 hex digest of `plan`, present on `--dry-run`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_digest: Option<String>,
    /// The self-contained fix plan for `fix --plan <PATH>`, present on `--dry-run`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<plan::FixPlan>,
}

/// The planned edits of one run.
struct Plan {
    deps: Vec<deps::Edit>,
    visibility: Vec<visibility::Edit>,
    /// The manifests of the consumer workspaces. The guard checks them too.
    consumers: Vec<PathBuf>,
    skipped: usize,
    skipped_packages: Vec<crate::deps::report::SkippedPackage>,
}

/// Runs `fix` and returns the process exit code.
pub fn run(args: &FixOptions) -> Result<u8, CliError> {
    if let Some(plan_path) = &args.plan {
        return run_plan(args, plan_path);
    }
    if !args.selects(FixCheck::Deps) && !args.selects(FixCheck::Visibility) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--skip` leaves out each check of `fix`, so no edit is possible",
        )
        .with_help("Remove a value from `--skip`. The values are `deps` and `visibility`."));
    }
    if !args.dry_run && !args.yes && !std::io::stdin().is_terminal() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`fix` needs `--yes` in a process without a terminal",
        )
        .with_help(
            "Run `cargo fallow fix --dry-run` to see the edits. Then run it again with `--yes`.",
        ));
    }
    let progress = Progress::new(args.quiet);
    let spec = args.spec();
    let run = runner::resolve(&spec, progress)?;
    let planned = plan(args, &run, progress)?;
    let mut fixes: Vec<Fix> = planned
        .deps
        .iter()
        .cloned()
        .map(Fix::Dependency)
        .chain(planned.visibility.iter().cloned().map(Fix::Visibility))
        .collect();
    let mut skipped = planned.skipped;
    let (plan_digest, fix_plan) = if args.dry_run {
        let built = plan::build(
            run.workspace.root.as_std_path(),
            &planned.deps,
            &planned.visibility,
            planned.skipped,
            &planned.skipped_packages,
        )?;
        let digest = built.digest.clone();
        (Some(digest), Some(built))
    } else {
        if !fixes.is_empty() {
            let applied = apply_all(args, &run.workspace, &planned, progress)?;
            mark(&mut fixes, &applied);
            skipped += planned.visibility.len() - applied.kept.len();
            skipped += planned.deps.len() - applied.deps_kept.len();
        }
        (None, None)
    };
    let report = build_report(
        args.dry_run,
        fixes,
        skipped,
        planned.skipped_packages,
        plan_digest,
        fix_plan,
    );
    emit_report(&report, args.format)
}

/// Applies a verified fix plan from `--plan <PATH>` without re-running analysis.
fn run_plan(args: &FixOptions, plan_path: &Path) -> Result<u8, CliError> {
    if !args.packages.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--plan` cannot be used with `--package` because the plan pins the exact scope",
        )
        .with_help("Remove `--package`, or create a new plan with `--dry-run --package`."));
    }
    let progress = Progress::new(args.quiet);
    let workspace = if args.locked || args.frozen {
        workspace::load_resolved(args.manifest_path.as_deref(), &args.cargo_flags(true))?.0
    } else {
        workspace::load(args.manifest_path.as_deref(), &args.cargo_flags(true))?
    };
    let replay = plan::load_and_verify(plan_path, workspace.root.as_std_path())?;
    let consumers = if replay.visibility.is_empty() {
        Vec::new()
    } else {
        let vis_options =
            crate::visibility::config::resolve(&workspace, &VisibilityOptions::table_only())?;
        crate::visibility::consumers::extend(&workspace, &vis_options)?
            .map_or_default(|ext| ext.manifests)
    };
    let planned = Plan {
        deps: replay.deps,
        visibility: replay.visibility,
        consumers,
        skipped: replay.skipped,
        skipped_packages: replay.skipped_packages,
    };
    let mut fixes: Vec<Fix> = planned
        .deps
        .iter()
        .cloned()
        .map(Fix::Dependency)
        .chain(planned.visibility.iter().cloned().map(Fix::Visibility))
        .collect();
    let mut skipped = planned.skipped;
    if !fixes.is_empty() {
        let applied = apply_all(args, &workspace, &planned, progress)?;
        mark(&mut fixes, &applied);
        skipped += planned.visibility.len() - applied.kept.len();
        skipped += planned.deps.len() - applied.deps_kept.len();
    }
    let report = build_report(false, fixes, skipped, planned.skipped_packages, None, None);
    emit_report(&report, args.format)
}

fn build_report(
    dry_run: bool,
    fixes: Vec<Fix>,
    skipped: usize,
    skipped_packages: Vec<crate::deps::report::SkippedPackage>,
    plan_digest: Option<String>,
    plan: Option<plan::FixPlan>,
) -> FixReport {
    let total_fixed = fixes.iter().filter(|fix| fix.applied()).count();
    FixReport {
        protocol_version: PROTOCOL_VERSION,
        schema_version: SCHEMA_VERSION,
        version: TOOL_VERSION,
        kind: "fix",
        language: "rust",
        dry_run,
        fixes,
        total_fixed,
        skipped,
        skipped_packages,
        plan_digest,
        plan,
    }
}

fn emit_report(report: &FixReport, format: Format) -> Result<u8, CliError> {
    let text = match format {
        Format::Json => report_text(report)?,
        _ => human(report),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

/// Marks each written edit as applied, and gives each left-out edit its
/// reason.
fn mark(fixes: &mut [Fix], applied: &Applied) {
    for fix in fixes {
        let written = match fix {
            Fix::Dependency(edit) => {
                if let Some(other) = applied
                    .deps_left
                    .iter()
                    .find(|other| deps::same_entry(edit, other))
                {
                    edit.skip_reason = other.skip_reason;
                    edit.diagnostic.clone_from(&other.diagnostic);
                }
                applied
                    .deps_kept
                    .iter()
                    .any(|other| deps::same_entry(edit, other))
            }
            Fix::Visibility(edit) => {
                if let Some(other) = applied
                    .left_out
                    .iter()
                    .find(|other| visibility::same_place(edit, other))
                {
                    edit.skip_reason = other.skip_reason;
                    edit.diagnostic.clone_from(&other.diagnostic);
                }
                applied
                    .kept
                    .iter()
                    .any(|other| visibility::same_place(edit, other))
            }
        };
        if written {
            fix.mark_applied();
        }
    }
}

/// Runs the selected checks on the graphs of one session and plans their
/// edits.
fn plan(args: &FixOptions, run: &ResolvedRun<'_>, progress: Progress) -> Result<Plan, CliError> {
    let ResolvedRun {
        workspace,
        scope,
        visibility: options,
        ..
    } = run;
    let session = run.session();
    let mut planned = Plan {
        deps: Vec::new(),
        visibility: Vec::new(),
        consumers: Vec::new(),
        skipped: 0,
        skipped_packages: Vec::new(),
    };
    if let Some(metadata) = &run.metadata
        && run.runs(CheckName::Deps)
    {
        let module_graph = session.graph();
        progress.step("Checking the dependencies");
        let report = crate::deps::report(workspace, metadata, module_graph, false, scope);
        planned.deps = deps::plan(&report);
        planned.skipped += report.findings.len().saturating_sub(planned.deps.len());
        // A package outside `--package` gets no edit, so its skip is no news.
        planned.skipped_packages = report
            .skipped
            .into_iter()
            .filter(|skipped| args.packages.is_empty() || args.packages.contains(&skipped.package))
            .collect();
    }
    if run.runs(CheckName::Visibility) {
        let visibility_graph = session.visibility_graph()?;
        let (edits, skipped) =
            plan_visibility(workspace, &visibility_graph.graph, options, scope, progress);
        planned.consumers = visibility_graph.consumers;
        planned.visibility = edits;
        planned.skipped += skipped;
    }
    Ok(planned)
}

/// Runs the visibility check and plans its edits. Returns the edits and the
/// number of findings without an edit.
fn plan_visibility(
    workspace: &Workspace,
    module_graph: &crate::graph::Graph,
    options: &VisibilityOptions,
    scope: &Scope,
    progress: Progress,
) -> (Vec<visibility::Edit>, usize) {
    progress.step("Checking the visibility");
    let visibility_report = crate::visibility::fast_report(module_graph, options, workspace, scope);
    let visibility_edits = visibility::plan(&visibility_report);
    let fixable_rows = visibility_report
        .findings
        .iter()
        .filter(|row| row.actions.iter().any(|action| action.auto_fixable))
        .count();
    let skipped = visibility_report
        .findings
        .len()
        .saturating_sub(fixable_rows);
    (visibility_edits, skipped)
}

/// The edits after the check: the written edits, and the edits that the
/// compiler messages or a failed build before the edits left out, with their
/// reason.
struct Applied {
    kept: Vec<visibility::Edit>,
    left_out: Vec<visibility::Edit>,
    deps_kept: Vec<deps::Edit>,
    deps_left: Vec<deps::Edit>,
}

/// Writes the edits and checks the workspace. On a failure after the first
/// write, writes back the old bytes of each file.
fn apply_all(
    args: &FixOptions,
    workspace: &Workspace,
    plan: &Plan,
    progress: Progress,
) -> Result<Applied, CliError> {
    let root = workspace.root.as_std_path();
    let manifest = args.manifest_path.as_deref();
    let flags = args.cargo_flags(false);
    let mut deps_kept = plan.deps.clone();
    let mut deps_left = Vec::new();
    // `cargo check` can write `Cargo.lock`, so a failed or unwinding run writes
    // back its old bytes too.
    let mut lock = Locks::read(root, &plan.consumers);
    let (all_features, known, consumers) =
        check_before(args, plan, root, &mut deps_kept, &mut deps_left, progress)?;
    let formatted = formatted_files(workspace, &plan.visibility);
    let mut kept = plan.visibility.clone();
    let mut left_out = Vec::new();
    for round in 1..=CHECK_ROUNDS {
        // When the compiler messages left out each edit, the run ends with no
        // edit, and the files keep their old bytes.
        if kept.is_empty() && deps_kept.is_empty() {
            lock.restore();
            lock.disarm();
            return Ok(Applied {
                kept,
                left_out,
                deps_kept,
                deps_left,
            });
        }
        let planned = planned_files(root, &deps_kept, &kept)?;
        progress.step("Writing the edits");
        let mut compiler = None;
        let mut load_error = None;
        let mut warned: Vec<crate::workspace::Diagnostic> = Vec::new();
        let outcome = write_and_check(&planned, || {
            if !deps_kept.is_empty() {
                workspace::load_resolved(manifest, &flags).map_err(|err| {
                    let text = format!(
                        "the workspace does not load after the edits: {}",
                        err.message
                    );
                    load_error = Some(text.clone());
                    text
                })?;
            }
            if let Some(all_features) = all_features {
                progress.step("Checking that the workspace builds after the edits");
                let checked = check_all(manifest, &consumers, root, &flags, all_features);
                judge(checked, &known, &mut compiler, &mut warned)?;
            }
            Ok(())
        });
        let error = match outcome {
            Ok(()) => {
                format_files(workspace, &planned, &formatted);
                lock.disarm();
                return Ok(Applied {
                    kept,
                    left_out,
                    deps_kept,
                    deps_left,
                });
            }
            // A file with other bytes gives wrong old bytes to the next round. A
            // failed write names no edit to leave out. So the run stops.
            Err(Failed::Stuck(error)) => {
                return Err(error);
            }
            Err(Failed::Restored(error)) => error,
        };
        // The compiler names the items that the edits broke. Each round
        // leaves out the edits of those items, and the next round starts from
        // the old bytes again.
        let (left, deps) = if round < CHECK_ROUNDS {
            leave_out_round(
                &mut kept,
                &mut deps_kept,
                Messages {
                    errors: compiler.as_deref(),
                    load_error: load_error.as_deref(),
                    warned: &warned,
                },
                &workspace.members,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        if left.is_empty() && deps.is_empty() {
            lock.restore();
            return Err(error);
        }
        left_out.extend(left);
        deps_left.extend(deps);
        // The check after the edits wrote `Cargo.lock` without the crates of
        // the edits. A kept entry would then resolve to the newest version,
        // so the next round starts from the old lock file too.
        lock.restore();
        progress.step("Leaving out the edits that the compiler names, and checking again");
    }
    lock.restore();
    Err(failed("the workspace does not build after the edits"))
}

/// The check before the edits: `Some(true)` for an all-features build, or
/// `None` without a check, the warnings, and the consumer workspaces that
/// build.
type Before = (
    Option<bool>,
    Vec<crate::workspace::Diagnostic>,
    Vec<PathBuf>,
);

/// Runs the check before the edits when a visibility edit or a guarded
/// dependency edit needs it. Without a visibility edit, a failed build leaves
/// out only the guarded edits, and the other edits apply without a check.
fn check_before(
    args: &FixOptions,
    plan: &Plan,
    root: &Path,
    deps_kept: &mut Vec<deps::Edit>,
    deps_left: &mut Vec<deps::Edit>,
    progress: Progress,
) -> Result<Before, CliError> {
    if plan.visibility.is_empty() && !deps_kept.iter().any(|edit| edit.guarded) {
        return Ok((None, Vec::new(), Vec::new()));
    }
    progress.step("Checking that the workspace builds before the edits");
    match baseline(
        args.manifest_path.as_deref(),
        &plan.consumers,
        root,
        &args.cargo_flags(true),
        &args.cargo_flags(false),
    ) {
        Ok((true, warnings, consumers)) => Ok((Some(true), warnings, consumers)),
        // A build without all features does not compile the code under a
        // feature, which can call the macro, so the guard cannot judge the
        // guarded edits.
        Ok((false, warnings, consumers)) => {
            *deps_left = guard::all(
                deps_kept,
                guard::ALL_FEATURES_FAIL_BEFORE,
                "`cargo check --workspace --all-targets --all-features` fails before the edits",
            );
            if !deps_left.is_empty() {
                crate::console::warn(
                    "the workspace does not build with `--all-features` before the edits, so \
                     the guarded dependency edits stay for a person.",
                );
            }
            if plan.visibility.is_empty() {
                return Ok((None, Vec::new(), Vec::new()));
            }
            Ok((Some(false), warnings, consumers))
        }
        Err(error) if plan.visibility.is_empty() => {
            crate::console::warn(&format!(
                "{}\nThe guarded dependency edits stay for a person. The other edits apply \
                 without a check.",
                error.message
            ));
            *deps_left = guard::all(deps_kept, guard::BUILD_FAILS_BEFORE, &error.message);
            Ok((None, Vec::new(), Vec::new()))
        }
        Err(error) => Err(error),
    }
}

/// The bytes of each file after the edits of one round.
fn planned_files(
    root: &Path,
    deps: &[deps::Edit],
    kept: &[visibility::Edit],
) -> Result<Vec<Planned>, CliError> {
    let mut planned = Vec::new();
    for (path, edits) in deps::by_manifest(deps) {
        planned.push(edited(root, path, |text| deps::apply(text, &edits))?);
    }
    for (path, edits) in visibility::by_file(kept) {
        planned.push(edited(root, path, |text| visibility::apply(text, &edits))?);
    }
    Ok(planned)
}

/// Judges the check after the edits of one round. A failed build keeps its
/// compiler errors in `compiler`, and new warnings stay in `warned`, so
/// [`leave_out_round`] can read them. Either one fails the round.
fn judge(
    checked: Result<Vec<crate::workspace::Diagnostic>, String>,
    known: &[crate::workspace::Diagnostic],
    compiler: &mut Option<String>,
    warned: &mut Vec<crate::workspace::Diagnostic>,
) -> Result<(), String> {
    let after = checked.map_err(|message| {
        let text = format!(
            "the workspace does not build after the edits: {}",
            first_lines(&message)
        );
        *compiler = Some(message);
        text
    })?;
    *warned = check::new_warnings(known, &after)
        .into_iter()
        .cloned()
        .collect();
    if warned.is_empty() {
        return Ok(());
    }
    let lines: Vec<String> = warned
        .iter()
        .map(crate::workspace::Diagnostic::line)
        .collect();
    Err(format!(
        "the edits add compiler warnings: {}",
        first_lines(&lines.join("\n"))
    ))
}

/// The `skip_reason` of an edit that a compiler error left out.
const COMPILER_ERROR: &str = "compiler_error";
/// The `skip_reason` of an edit that a new compiler warning left out.
const COMPILER_WARNING: &str = "compiler_warning";

/// The messages of one failed round.
#[derive(Clone, Copy)]
struct Messages<'a> {
    /// The compiler errors, one for each line.
    errors: Option<&'a str>,
    /// The error of the `cargo metadata` call after the edits.
    load_error: Option<&'a str>,
    /// The new compiler warnings.
    warned: &'a [crate::workspace::Diagnostic],
}

/// Leaves out the visibility edits and the guarded dependency edits that the
/// compiler errors or the new warnings name, and returns them with their
/// reason. A guarded dependency edit is named by the crate of the entry. When
/// no message names an edit, each edit in a file of a message goes, and each
/// guarded edit of the package of such a file goes. When neither step leaves
/// out an edit, each guarded edit goes. One bad edit then does not stop the
/// run.
fn leave_out_round(
    kept: &mut Vec<visibility::Edit>,
    deps: &mut Vec<deps::Edit>,
    messages: Messages<'_>,
    members: &[workspace::Member],
) -> (Vec<visibility::Edit>, Vec<deps::Edit>) {
    let Messages {
        errors,
        load_error,
        warned,
    } = messages;
    // A load error names no item, so only the guarded edits can go.
    if let Some(message) = load_error {
        return (
            Vec::new(),
            guard::all(deps, guard::LOAD_ERROR, &first_lines(message)),
        );
    }
    let error_lines: Vec<&str> = errors.map_or_default(|text| text.lines().collect());
    let mut left = leave_out_named(kept, &error_lines, warned);
    let mut deps_left = guard::named(deps, &error_lines, members);
    if left.is_empty() && deps_left.is_empty() {
        left = leave_out_by_file(kept, &error_lines, warned);
        deps_left = guard::by_package(deps, &error_lines, warned, members);
    }
    if left.is_empty() && deps_left.is_empty() {
        let lines: Vec<String> = warned
            .iter()
            .map(crate::workspace::Diagnostic::line)
            .collect();
        let message = errors.map_or_else(|| lines.join("\n"), str::to_owned);
        let reason = if errors.is_some() {
            COMPILER_ERROR
        } else {
            COMPILER_WARNING
        };
        deps_left = guard::all(deps, reason, &first_lines(&message));
    }
    (left, deps_left)
}

/// Leaves out the visibility edits that the compiler errors or the new
/// warnings name, and returns them with their reason. When no message names
/// an edit, each edit in a file of a message goes.
#[cfg(test)]
fn leave_out(
    kept: &mut Vec<visibility::Edit>,
    errors: Option<&str>,
    warned: &[crate::workspace::Diagnostic],
) -> Vec<visibility::Edit> {
    let error_lines: Vec<&str> = errors.map_or_default(|text| text.lines().collect());
    let left = leave_out_named(kept, &error_lines, warned);
    if !left.is_empty() {
        return left;
    }
    leave_out_by_file(kept, &error_lines, warned)
}

/// Leaves out the visibility edits that the compiler errors or the new
/// warnings name. A message names an edit by the item name in backticks, or
/// by a span at the line of the edit. A warning names an item of its own
/// file. A `private_interfaces` or `private_bounds` warning names the type of
/// another file too.
fn leave_out_named(
    kept: &mut Vec<visibility::Edit>,
    error_lines: &[&str],
    warned: &[crate::workspace::Diagnostic],
) -> Vec<visibility::Edit> {
    let mut left = Vec::new();
    for line in error_lines {
        let names = visibility::named_items(line);
        let place = error_place(line);
        take(kept, &mut left, COMPILER_ERROR, line, |edit| {
            names.contains(visibility::last_segment(&edit.item))
                || place.is_some_and(|(file, at)| edit.path == file && u64::from(edit.line) == at)
        });
    }
    for warning in warned {
        let names = visibility::named_items(&warning.message);
        let any_file = warning.code.starts_with("private_");
        let by_name = |edit: &visibility::Edit| {
            names.contains(visibility::last_segment(&edit.item))
                && (any_file || edit.path == warning.file)
        };
        let by_span = |edit: &visibility::Edit| {
            warning.spans.iter().any(|(file, first, last)| {
                edit.path == *file && (*first..=*last).contains(&u64::from(edit.line))
            })
        };
        // Two items of one file can have one name, for example `new`. A span
        // at one of them picks it. A `private_` warning names the type of
        // another file, so its spans do not pick.
        let both = !any_file && kept.iter().any(|edit| by_name(edit) && by_span(edit));
        take(kept, &mut left, COMPILER_WARNING, &warning.line(), |edit| {
            if both {
                by_name(edit) && by_span(edit)
            } else {
                by_name(edit) || by_span(edit)
            }
        });
    }
    left
}

/// Leaves out each visibility edit in a file of a compiler error or a new
/// warning.
fn leave_out_by_file(
    kept: &mut Vec<visibility::Edit>,
    error_lines: &[&str],
    warned: &[crate::workspace::Diagnostic],
) -> Vec<visibility::Edit> {
    let mut left = Vec::new();
    for line in error_lines {
        if let Some((file, _)) = error_place(line) {
            take(kept, &mut left, COMPILER_ERROR, line, |edit| {
                edit.path == file
            });
        }
    }
    for warning in warned {
        take(kept, &mut left, COMPILER_WARNING, &warning.line(), |edit| {
            edit.path == warning.file || warning.spans.iter().any(|(file, _, _)| edit.path == *file)
        });
    }
    left
}

/// Moves each edit that `hit` matches from `kept` to `left`, with the reason
/// and the compiler message.
fn take(
    kept: &mut Vec<visibility::Edit>,
    left: &mut Vec<visibility::Edit>,
    reason: &'static str,
    diagnostic: &str,
    hit: impl Fn(&visibility::Edit) -> bool,
) {
    let (out, stay): (Vec<_>, Vec<_>) = kept.drain(..).partition(|edit| hit(edit));
    *kept = stay;
    left.extend(out.into_iter().map(|mut edit| {
        edit.skip_reason = Some(reason);
        edit.diagnostic = Some(diagnostic.to_owned());
        edit
    }));
}

/// The file and the line of a compiler message line in the short format
/// `file:line:column: error...`.
fn error_place(line: &str) -> Option<(&str, u64)> {
    let mut parts = line.splitn(4, ':');
    let file = parts.next()?;
    let at = parts.next()?.parse().ok()?;
    parts.next()?.parse::<u64>().ok()?;
    (!file.is_empty()).then_some((file, at))
}

/// The most write and check rounds. A round after a failed `cargo check`
/// leaves out the edits of the items that the compiler errors name.
const CHECK_ROUNDS: usize = 5;

/// The most compiler error lines in an error message.
const MESSAGE_LINES: usize = 10;

/// The first lines of a compiler message.
fn first_lines(message: &str) -> String {
    message
        .lines()
        .take(MESSAGE_LINES)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Runs `cargo check` on the workspace and on each consumer workspace, and
/// joins their messages.
fn check_all(
    manifest: Option<&Path>,
    consumers: &[PathBuf],
    root: &Path,
    flags: &[String],
    all_features: bool,
) -> Result<Vec<crate::workspace::Diagnostic>, String> {
    let mut all = workspace::cargo_check(manifest, root, flags, all_features)?;
    for consumer in consumers {
        let found = workspace::cargo_check(Some(consumer), root, flags, false)?;
        all.extend(rebased(found, consumer, root));
    }
    Ok(all)
}

/// The messages of a consumer check with paths relative to the workspace
/// root. rustc writes them relative to the consumer root, for example
/// `../core/src/lib.rs` for a file of the workspace.
fn rebased(
    found: Vec<crate::workspace::Diagnostic>,
    consumer: &Path,
    root: &Path,
) -> Vec<crate::workspace::Diagnostic> {
    let folder = consumer.parent().unwrap_or(root);
    let rebase = |file: &str| {
        if file.is_empty() {
            return String::new();
        }
        let mut parts: Vec<String> = Vec::new();
        for part in folder.join(file).components() {
            match part {
                std::path::Component::ParentDir => {
                    parts.pop();
                }
                std::path::Component::CurDir => {}
                other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
            }
        }
        let full: PathBuf = parts.iter().collect();
        full.strip_prefix(root).map_or_else(
            |_| file.to_owned(),
            |relative| relative.to_string_lossy().replace('\\', "/"),
        )
    };
    found
        .into_iter()
        .map(|mut diagnostic| {
            diagnostic.file = rebase(&diagnostic.file);
            for span in &mut diagnostic.spans {
                span.0 = rebase(&span.0);
            }
            diagnostic
        })
        .collect()
}

/// The consumer workspaces that build before the edits, and their warnings.
/// The guard cannot judge a consumer that does not build, so it leaves it
/// out with a warning. A consumer often has no committed lock file, so its
/// check gets no `--locked`.
fn consumer_baseline(
    consumers: &[PathBuf],
    root: &Path,
    flags: &[String],
) -> (Vec<crate::workspace::Diagnostic>, Vec<PathBuf>) {
    let mut warnings = Vec::new();
    let mut kept = Vec::new();
    for consumer in consumers {
        match workspace::cargo_check(Some(consumer), root, flags, false) {
            Ok(found) => {
                warnings.extend(rebased(found, consumer, root));
                kept.push(consumer.clone());
            }
            Err(message) => crate::console::warn(&format!(
                "the consumer workspace `{}` does not build before the edits, so `fix` does \
                 not check it: {}",
                consumer.display(),
                first_lines(&message)
            )),
        }
    }
    (warnings, kept)
}

/// The result of the check before the edits: true for an all-features
/// build, the warnings, and the consumer workspaces that build.
type Baseline = (bool, Vec<crate::workspace::Diagnostic>, Vec<PathBuf>);

/// Checks that the workspace builds before the edits, with all features when
/// it can, as the analysis reads it. Checks each consumer workspace too.
fn baseline(
    manifest: Option<&Path>,
    consumers: &[PathBuf],
    root: &Path,
    flags: &[String],
    consumer_flags: &[String],
) -> Result<Baseline, CliError> {
    let (consumer_warnings, kept) = consumer_baseline(consumers, root, consumer_flags);
    let with_consumers = |all: bool, mut warnings: Vec<crate::workspace::Diagnostic>| {
        warnings.extend(consumer_warnings.iter().cloned());
        (all, warnings, kept.clone())
    };
    if let Ok(warnings) = workspace::cargo_check(manifest, root, flags, true) {
        return Ok(with_consumers(true, warnings));
    }
    workspace::cargo_check(manifest, root, flags, false)
        .map(|warnings| with_consumers(false, warnings))
        .map_err(|message| {
            failed(&format!(
                "the workspace does not build before the edits, so `fix` cannot judge them: \
                 {}",
                first_lines(&message)
            ))
            .with_help(
                "No file changed. Make `cargo check --workspace --all-targets` pass, or run \
                 `cargo fallow fix --dry-run` and make the edits by hand.",
            )
        })
}

/// The edition of the package for `rustfmt`.
fn edition_of(workspace: &Workspace, package: &str) -> String {
    workspace
        .members
        .iter()
        .find(|member| member.name == package)
        .and_then(|member| member.targets.first())
        .map_or_else(|| "2021".to_owned(), |target| target.edition.clone())
}

/// The files of the visibility edits that `rustfmt` formats to the same text
/// before the edits, with their edition. Only these files get formatted after
/// the edits, so `fix` does not format a file that the workspace keeps
/// unformatted.
fn formatted_files(
    workspace: &Workspace,
    edits: &[visibility::Edit],
) -> FxHashMap<PathBuf, String> {
    let root = workspace.root.as_std_path();
    let mut files = FxHashMap::default();
    for (path, edits) in visibility::by_file(edits) {
        let full = root.join(path);
        let Ok(text) = fs::read_to_string(&full) else {
            continue;
        };
        let edition = edits.first().map_or_else(
            || "2021".to_owned(),
            |edit| edition_of(workspace, &edit.package),
        );
        let folder = full.parent().unwrap_or(root);
        if workspace::rustfmt(&text, &edition, folder).is_some_and(|out| out == text) {
            files.insert(full, edition);
        }
    }
    files
}

/// Formats each written file that `rustfmt` formatted before the edits. A
/// failure keeps the edited text. A file that another process changed after
/// the edits stays as it is.
fn format_files(
    workspace: &Workspace,
    planned: &[Planned],
    formatted: &FxHashMap<PathBuf, String>,
) {
    let root = workspace.root.as_std_path();
    for (path, _, new) in planned {
        let Some(edition) = formatted.get(path) else {
            continue;
        };
        let folder = path.parent().unwrap_or(root);
        if let Some(out) = workspace::rustfmt(new, edition, folder)
            && out != *new
            && has_bytes(path, new.as_bytes())
        {
            let _ = replace(path, out.as_bytes());
        }
    }
}

/// The `Cargo.lock` of the workspace and of each consumer workspace before
/// the run. Restores automatically on drop unless disarmed after a verified run.
struct Locks {
    files: Vec<LockFile>,
    armed: bool,
}

impl Locks {
    fn read(root: &Path, consumers: &[PathBuf]) -> Self {
        let folders = std::iter::once(root).chain(consumers.iter().filter_map(|c| c.parent()));
        Self {
            files: folders.map(LockFile::read).collect(),
            armed: true,
        }
    }

    fn restore(&self) {
        for lock in &self.files {
            lock.restore();
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Locks {
    fn drop(&mut self) {
        if self.armed {
            self.restore();
        }
    }
}

/// The `Cargo.lock` of one workspace before the run.
struct LockFile {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl LockFile {
    fn read(root: &Path) -> Self {
        let path = root.join("Cargo.lock");
        let bytes = fs::read(&path).ok();
        Self { path, bytes }
    }

    /// Writes back the old bytes, or removes a new lock file. A failure here
    /// leaves a lock file that the next cargo run corrects.
    fn restore(&self) {
        let _ = match &self.bytes {
            Some(bytes) => replace(&self.path, bytes),
            None => fs::remove_file(&self.path),
        };
    }
}

/// The path, the old bytes and the new text of one file.
type Planned = (PathBuf, Vec<u8>, String);

/// Reads one file and applies its edits in memory.
fn edited(
    root: &Path,
    path: &str,
    apply: impl FnOnce(&str) -> Result<String, String>,
) -> Result<Planned, CliError> {
    let full = root.join(path);
    let old = fs::read(&full).map_err(|err| unchanged(&format!("cannot read `{path}`: {err}")))?;
    let text =
        String::from_utf8(old.clone()).map_err(|_| unchanged(&format!("`{path}` is not UTF-8")))?;
    let new = apply(&text).map_err(|reason| unchanged(&format!("`{path}`: {reason}")))?;
    Ok((full, old, new))
}

/// A failed write or check.
enum Failed {
    /// The check failed, and each file got its old bytes again. A next round can
    /// start.
    Restored(CliError),
    /// The run must stop: a write failed, or a file did not get its old bytes
    /// again.
    Stuck(CliError),
}

/// True when the file has exactly these bytes.
fn has_bytes(path: &Path, bytes: &[u8]) -> bool {
    fs::read(path).is_ok_and(|now| now == bytes)
}

/// True when both paths lead to one file, also through a symbolic link.
fn same_file(one: &Path, other: &Path) -> bool {
    one == other
        || fs::canonicalize(one)
            .ok()
            .zip(fs::canonicalize(other).ok())
            .is_some_and(|(one, other)| one == other)
}

/// True when the file has a text that this run wrote to it, also through another
/// link to the same file.
fn has_written_text(path: &Path, written: &[&Planned]) -> bool {
    fs::read(path).is_ok_and(|now| {
        written
            .iter()
            .any(|(other, _, new)| now == new.as_bytes() && same_file(path, other))
    })
}

/// Writes back the old bytes of each file with a text of this run. Any other text
/// is the work of another process, so that file stays as it is. `partial` is a link
/// whose failed write can leave a part of the new text in its target. Returns the
/// help that names each file without its old bytes.
fn write_back(written: &[&Planned], partial: Option<&Path>) -> Option<String> {
    let mut stuck = Vec::new();
    let mut changed = Vec::new();
    for (path, old, _) in written {
        if has_bytes(path, old) {
            continue;
        }
        if partial.is_some_and(|partial| same_file(path, partial))
            || has_written_text(path, written)
        {
            if replace(path, old).is_err() {
                stuck.push(path.display().to_string());
            }
        } else {
            changed.push(path.display().to_string());
        }
    }
    let mut help = Vec::new();
    if !stuck.is_empty() {
        help.push(format!(
            "The command cannot write back the old bytes of {}. Undo the edits of these files by \
             hand.",
            stuck.join(", ")
        ));
    }
    if !changed.is_empty() {
        help.push(format!(
            "Another process changed these files after the edits, so the command did not write \
             them back: {}. Undo the edits of the command in these files by hand.",
            changed.join(", ")
        ));
    }
    (!help.is_empty()).then(|| help.join(" "))
}

/// RAII guard that writes back pending file edits if `check` unwinds.
struct WriteGuard<'a> {
    written: Vec<&'a Planned>,
    partial: Option<&'a Path>,
    armed: bool,
}

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = write_back(&self.written, self.partial);
        }
    }
}

/// Writes the files and runs `check`. On a failure or panic, writes back the
/// old bytes of each file that still has the new text.
fn write_and_check(
    planned: &[Planned],
    check: impl FnOnce() -> Result<(), String>,
) -> Result<(), Failed> {
    let mut guard = WriteGuard {
        written: Vec::new(),
        partial: None,
        armed: true,
    };
    let mut outcome = Ok(());
    for file in planned {
        let (path, old, new) = file;
        if !has_bytes(path, old) && !has_written_text(path, &guard.written) {
            outcome = Err(format!(
                "another process changed `{}` before the edit",
                path.display()
            ));
            break;
        }
        // The list holds the file before the write, so a failed write is
        // restored too.
        guard.written.push(file);
        if let Err(err) = replace(path, new.as_bytes()) {
            outcome = Err(format!("cannot write `{}`: {err}", path.display()));
            // A write through a link changes the target in place, so a failed
            // one can leave a part of the new text.
            let is_link = fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink());
            guard.partial = is_link.then_some(path.as_path());
            break;
        }
    }
    let wrote_all = outcome.is_ok();
    if wrote_all {
        outcome = check();
    }
    guard.armed = false;
    let Err(message) = outcome else {
        return Ok(());
    };
    let error = failed(&message);
    Err(match write_back(&guard.written, guard.partial) {
        // Only the check can name the edits that a next round leaves out.
        None if wrote_all => Failed::Restored(error.with_help(RESTORED_HELP)),
        None if guard.written.is_empty() => Failed::Stuck(error.with_help("No file changed.")),
        None => Failed::Stuck(error.with_help(PARTIAL_RESTORED_HELP)),
        Some(help) => Failed::Stuck(error.with_help(help)),
    })
}

/// The help of a failed run after each file got its old bytes again.
const RESTORED_HELP: &str = "The command wrote back the old bytes of each file. Run \
                             `cargo fallow fix --dry-run` to see the edits.";

/// The help of a run that stopped during the writes, after each file that it
/// edited got its old bytes again.
const PARTIAL_RESTORED_HELP: &str = "The command wrote back the old bytes of each file that it \
                                     edited. Run `cargo fallow fix --dry-run` to see the edits.";

/// Replaces `path` with `bytes` through a temporary file and a rename.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    crate::fsio::write_atomic(path, bytes)
}

fn failed(message: &str) -> CliError {
    CliError::new(ErrorCode::FixFailed, message)
}

/// An error before the first write.
fn unchanged(message: &str) -> CliError {
    failed(message).with_help("No file changed.")
}

fn human(report: &FixReport) -> String {
    let (count, verb) = if report.dry_run {
        (report.fixes.len(), "planned")
    } else {
        (report.total_fixed, "applied")
    };
    let mut text = format!(
        "cargo fallow fix: {count} {} {verb}, {} {} left for a person\n",
        if count == 1 { "edit" } else { "edits" },
        report.skipped,
        if report.skipped == 1 {
            "finding"
        } else {
            "findings"
        },
    );
    if report.fixes.is_empty() {
        text.push_str("No edits\n");
    }
    for fix in &report.fixes {
        let _ = writeln!(text, "  {}", line(fix));
    }
    text
}

/// The human line of one edit.
fn line(fix: &Fix) -> String {
    match fix {
        Fix::Dependency(fix) => {
            let table = fix.platform.as_ref().map_or_else(
                || format!("[{}]", fix.section),
                |platform| format!("[target.'{}'.{}]", printable(platform), fix.section),
            );
            let manifest = printable(&fix.manifest_path);
            let place = fix
                .line
                .map_or_else(|| manifest.clone(), |line| format!("{manifest}:{line}"));
            let reason = fix.diagnostic.as_ref().map_or_else(
                || {
                    if fix.guarded {
                        ", guarded by `cargo check`".to_owned()
                    } else {
                        String::new()
                    }
                },
                |diagnostic| format!(", left out: {}", printable_lines(&first_lines(diagnostic))),
            );
            format!(
                "{}: `{}` in {table} ({place}){reason}",
                fix.kind,
                printable(&fix.dependency)
            )
        }
        Fix::Visibility(fix) => {
            let to = if fix.to.is_empty() {
                "private".to_owned()
            } else {
                printable(&fix.to)
            };
            let reason = fix
                .diagnostic
                .as_ref()
                .map_or_else(String::new, |diagnostic| {
                    format!(", left out: {}", printable_lines(diagnostic))
                });
            format!(
                "{}: `{}` from `{}` to `{to}` ({}:{}){reason}",
                fix.kind,
                printable(&fix.item),
                printable(&fix.from),
                printable(&fix.path),
                fix.line
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::visibility::report::{CHANGE_ACTION, Range};

    fn edit(item: &str, path: &str) -> visibility::Edit {
        visibility::Edit {
            kind: CHANGE_ACTION,
            rule: "unnecessary-public",
            package: "app".to_owned(),
            item: item.to_owned(),
            path: path.to_owned(),
            line: 1,
            column: 1,
            from: "pub".to_owned(),
            to: "pub(crate)".to_owned(),
            item_kind: "function",
            applied: false,
            skip_reason: None,
            diagnostic: None,
            range: Range {
                line: 1,
                column: 1,
                end_line: 1,
                end_column: 4,
            },
        }
    }

    fn warning(code: &str, message: &str, file: &str) -> crate::workspace::Diagnostic {
        crate::workspace::Diagnostic {
            error: false,
            code: code.to_owned(),
            message: message.to_owned(),
            file: file.to_owned(),
            line: 1,
            column: 1,
            spans: Vec::new(),
        }
    }

    fn dep_edit(key: &str, guarded: bool) -> deps::Edit {
        deps::Edit {
            kind: "remove-dependency",
            rule: crate::deps::report::Rule::UnusedDependency,
            package: Some("app".to_owned()),
            manifest_path: "app/Cargo.toml".to_owned(),
            section: "dependencies".to_owned(),
            platform: None,
            dependency: key.to_owned(),
            line: None,
            applied: false,
            guarded,
            skip_reason: None,
            diagnostic: None,
            code_name: guarded.then(|| key.to_owned()),
        }
    }

    #[test]
    fn the_human_header_counts_a_left_out_edit_only_as_left_for_a_person() {
        let mut applied = edit("a::x", "src/a.rs");
        applied.applied = true;
        let mut left_out = edit("a::y", "src/a.rs");
        left_out.skip_reason = Some(COMPILER_WARNING);
        let mut report = FixReport {
            protocol_version: PROTOCOL_VERSION,
            schema_version: SCHEMA_VERSION,
            version: TOOL_VERSION,
            kind: "fix",
            language: "rust",
            dry_run: false,
            fixes: vec![Fix::Visibility(applied), Fix::Visibility(left_out)],
            total_fixed: 1,
            skipped: 1,
            skipped_packages: Vec::new(),
            plan_digest: None,
            plan: None,
        };
        let header = |report: &FixReport| human(report).lines().next().map(str::to_owned);
        assert_eq!(
            header(&report).as_deref(),
            Some("cargo fallow fix: 1 edit applied, 1 finding left for a person")
        );
        report.dry_run = true;
        report.total_fixed = 0;
        report.skipped = 0;
        assert_eq!(
            header(&report).as_deref(),
            Some("cargo fallow fix: 2 edits planned, 0 findings left for a person")
        );
    }

    #[test]
    fn a_load_error_leaves_out_the_guarded_edits_with_its_message() {
        let mut kept = vec![edit("a::x", "src/a.rs")];
        let mut deps = vec![dep_edit("plain", false), dep_edit("guarded", true)];
        let message = "the workspace does not load after the edits: no entry";
        let messages = Messages {
            errors: None,
            load_error: Some(message),
            warned: &[],
        };
        let (left, deps_left) = leave_out_round(&mut kept, &mut deps, messages, &[]);
        assert!(left.is_empty());
        assert_eq!(kept.len(), 1);
        assert_eq!(deps_left.len(), 1);
        assert_eq!(deps_left[0].dependency, "guarded");
        assert_eq!(deps_left[0].skip_reason, Some(guard::LOAD_ERROR));
        assert_eq!(deps_left[0].diagnostic.as_deref(), Some(message));
        assert_eq!(deps.len(), 1);
    }

    #[test]
    fn a_consumer_message_gets_a_path_from_the_workspace_root() {
        let root = Path::new("/w");
        let mut found = warning("dead_code", "m", "../core/src/lib.rs");
        found.spans = vec![("fuzz_targets/a.rs".to_owned(), 1, 1)];
        let out = rebased(vec![found], Path::new("/w/fuzz/Cargo.toml"), root);
        assert_eq!(out[0].file, "core/src/lib.rs");
        assert_eq!(out[0].spans[0].0, "fuzz/fuzz_targets/a.rs");
    }

    #[test]
    fn a_span_picks_the_edit_among_the_edits_of_one_name() {
        let mut first = edit("a::A::new", "src/a.rs");
        first.line = 2;
        let mut second = edit("a::B::new", "src/a.rs");
        second.line = 7;
        let mut kept = vec![first, second];
        let mut dead = warning(
            "dead_code",
            "associated function `new` is never used",
            "src/a.rs",
        );
        dead.spans = vec![("src/a.rs".to_owned(), 7, 7)];
        let left = leave_out(&mut kept, None, &[dead]);
        let items: Vec<&str> = left.iter().map(|edit| edit.item.as_str()).collect();
        assert_eq!(items, ["a::B::new"]);
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn a_warning_leaves_out_only_the_edits_of_its_file_or_of_a_private_type() {
        let mut kept = vec![
            edit("a::x", "src/a.rs"),
            edit("b::x", "src/b.rs"),
            edit("c::Data", "src/c.rs"),
            edit("c::other", "src/c.rs"),
        ];
        let warned = [
            warning("unused_variables", "unused variable: `x`", "src/a.rs"),
            warning(
                "private_interfaces",
                "type `Data` is more private than the item `run`",
                "src/a.rs",
            ),
        ];
        let left = leave_out(&mut kept, None, &warned);
        assert_eq!(left.len(), 2);
        assert!(
            left.iter()
                .all(|edit| edit.skip_reason == Some(COMPILER_WARNING))
        );
        let items: Vec<&str> = kept.iter().map(|edit| edit.item.as_str()).collect();
        assert_eq!(items, ["b::x", "c::other"]);
    }

    #[test]
    fn a_file_that_another_process_changed_stays_as_it_is() {
        let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let (a, b) = (dir.path().join("a.rs"), dir.path().join("b.rs"));
        let write = |path: &Path, text: &str| {
            fs::write(path, text).unwrap_or_else(|err| panic!("{err}"));
        };
        let read = |path: &Path| fs::read_to_string(path).unwrap_or_default();
        let planned = [(&a, "new a\n"), (&b, "new b\n")].map(|(path, new)| {
            write(path, "old\n");
            (path.clone(), b"old\n".to_vec(), new.to_owned())
        });

        // Without a second writer, each file gets its old bytes again.
        let outcome = write_and_check(&planned, || Err("no".to_owned()));
        assert!(matches!(outcome, Err(Failed::Restored(_))));
        assert_eq!([read(&a), read(&b)], ["old\n", "old\n"]);

        let outcome = write_and_check(&planned, || {
            write(&a, "new a\nmine\n");
            Err("no".to_owned())
        });
        let Err(Failed::Stuck(error)) = outcome else {
            panic!("the run goes on after a changed file");
        };
        let help = error.help.unwrap_or_default();
        assert!(help.contains("a.rs") && !help.contains("b.rs"), "{help}");
        assert_eq!([read(&a), read(&b)], ["new a\nmine\n", "old\n"]);

        // The new text of `a` in `b` is the work of another process too.
        write(&a, "old\n");
        let outcome = write_and_check(&planned, || {
            write(&b, "new a\n");
            Err("no".to_owned())
        });
        assert!(matches!(outcome, Err(Failed::Stuck(_))));
        assert_eq!([read(&a), read(&b)], ["old\n", "new a\n"]);

        // A file that changed before its edit gets no edit, and the run stops.
        write(&b, "mine\n");
        let outcome = write_and_check(&planned, || Ok(()));
        let Err(Failed::Stuck(error)) = outcome else {
            panic!("the run goes on after a file changed before its edit");
        };
        assert!(
            error
                .help
                .as_deref()
                .is_some_and(|help| help.contains("each file that it edited"))
        );
        assert_eq!([read(&a), read(&b)], ["old\n", "mine\n"]);
    }

    /// Two members can each link to one file. The text of the first write is then
    /// not the work of another process.
    ///
    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn two_links_to_one_file_get_the_old_bytes_again() {
        let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let target = dir.path().join("shared.rs");
        fs::write(&target, "old\n").unwrap_or_else(|err| panic!("{err}"));
        let planned = ["a.rs", "b.rs"].map(|name| {
            let link = dir.path().join(name);
            std::os::unix::fs::symlink(&target, &link).unwrap_or_else(|err| panic!("{err}"));
            (link, b"old\n".to_vec(), format!("new {name}\n"))
        });
        let mut checked = String::new();
        let outcome = write_and_check(&planned, || {
            checked = fs::read_to_string(&target).unwrap_or_default();
            Err("no".to_owned())
        });
        assert!(matches!(outcome, Err(Failed::Restored(_))));
        assert_eq!(checked, "new b.rs\n");
        assert_eq!(fs::read_to_string(&target).ok().as_deref(), Some("old\n"));
    }

    #[test]
    fn panic_during_check_restores_written_files_and_lockfile() {
        let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let root = dir.path();
        let file_a = root.join("a.rs");
        let lock_path = root.join("Cargo.lock");
        fs::write(&file_a, "old a\n").unwrap_or_else(|err| panic!("{err}"));
        fs::write(&lock_path, "old lock\n").unwrap_or_else(|err| panic!("{err}"));

        let planned = vec![(file_a.clone(), b"old a\n".to_vec(), "new a\n".to_owned())];
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _locks = Locks::read(root, &[]);
            let _ = write_and_check(&planned, || {
                fs::write(&lock_path, "mutated lock\n").unwrap_or_else(|err| panic!("{err}"));
                panic!("simulated panic during post-write check")
            });
        }));
        assert!(caught.is_err(), "expected panic to unwind");
        assert_eq!(
            fs::read_to_string(&file_a).ok().as_deref(),
            Some("old a\n"),
            "WriteGuard must restore modified files on unwind"
        );
        assert_eq!(
            fs::read_to_string(&lock_path).ok().as_deref(),
            Some("old lock\n"),
            "Locks must restore Cargo.lock on unwind"
        );
    }
}
