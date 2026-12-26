//! The `check` command: the static checks of the workspace in one run.
//!
//! The [`runner`] module runs the checks. Each check gives the same
//! section as its own command, with its own gates. [`report`] joins the
//! sections.
//!
//! `mutants` and `visibility --precise` are not part of the run: they build
//! and run the tests or rust-analyzer, and take minutes.

pub mod hotspots;
pub mod report;

use std::collections::BTreeSet;
use std::path::PathBuf;

use fallow_report_protocol::exit_code::EXIT_INVALID_INPUT;

use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::health::{self, Health, Metrics, ScopedHealth};
use crate::report::RustGateName;
use crate::runner::spec::{Growth, HealthCounts, RunSpec, Staleness};
use crate::runner::{self, CheckName};
use crate::scope::Scope;

/// The options of one `check` run.
#[derive(Debug, Clone)]
pub struct Options {
    /// The `Cargo.toml` of the workspace, when the user gave one.
    pub manifest_path: Option<PathBuf>,
    /// The output format.
    pub format: Format,
    /// True when progress lines stay hidden.
    pub quiet: bool,
    /// The checks to run. Empty means each check.
    pub only: Vec<CheckName>,
    /// The checks to leave out.
    pub skip: Vec<CheckName>,
    /// True when the gate of each check that ran is enforced.
    pub fail_on_issues: bool,
    /// True when the `parse-error` gate is enforced.
    pub fail_on_parse_error: bool,
    /// The ref of `--base` for the file-growth gate of `size`.
    pub base: Option<String>,
    /// True with `--staged`: the file-growth gate compares the index with HEAD.
    pub staged: bool,
    /// The flags for the `cargo metadata` call of `deps`.
    pub cargo_flags: Vec<String>,
    /// The scope flags: `--changed-since` and the baseline flags.
    pub scope: crate::scope::ScopeArgs,
    /// The flags of the file scores, the hotspots and the trend.
    pub health: crate::hotspots::HealthArgs,
    /// The LCOV flags of the CRAP score.
    pub coverage: crate::structure::crap::CoverageArgs,
}

impl Options {
    /// The checks that run, in report order.
    pub fn selected(&self) -> Vec<CheckName> {
        CheckName::ALL
            .into_iter()
            .filter(|name| self.only.is_empty() || self.only.contains(name))
            .filter(|name| !self.skip.contains(name))
            .collect()
    }

    /// The run of these options.
    fn spec(&self, preview: bool) -> Result<RunSpec, CliError> {
        let checks = selected_checks(self, preview)?;
        let mut enforced = BTreeSet::new();
        if self.fail_on_issues {
            enforced.extend(checks.iter().flat_map(|check| check.gates()).copied());
        }
        if self.fail_on_parse_error {
            enforced.insert(RustGateName::ParseError);
        }
        let growth = Growth {
            base: self.base.clone(),
            staged: self.staged,
        };
        Ok(RunSpec {
            manifest_path: self.manifest_path.clone(),
            cargo_flags: self.cargo_flags.clone(),
            quiet: self.quiet,
            scope: self.scope.clone(),
            // A growth finding depends on the old version of the run, so the
            // run does not judge stale baseline entries, the same as `size`.
            staleness: Staleness::unless(growth.compares()),
            enforced,
            growth,
            coverage: self.coverage.clone(),
            health: if self.health.hotspots {
                HealthCounts::Hotspots {
                    since: self
                        .health
                        .since
                        .clone()
                        .unwrap_or_else(|| crate::hotspots::DEFAULT_SINCE.to_owned()),
                }
            } else if self.health.needs_functions() {
                HealthCounts::Files
            } else {
                HealthCounts::Score
            },
            preview: preview || self.only.contains(&CheckName::TestIntegrity),
            ..RunSpec::new("check", checks)
        })
    }
}

/// Runs `check` with optional preview rules and returns the process exit code.
pub fn run_with_preview(options: &Options, preview: bool) -> u8 {
    execute_with_options(options, true, preview)
        .and_then(|report| report.write(options.format))
        .unwrap_or_else(|err| {
            crate::render::error::emit(&err, options.format);
            EXIT_INVALID_INPUT
        })
}

/// Runs the selected checks and joins their sections.
pub fn execute(options: &Options) -> Result<report::CheckReport, CliError> {
    execute_with_options(options, true, false)
}

/// Runs the selected checks without reading a configured baseline from
/// `[workspace.metadata.fallow]`.
pub fn execute_without_config_baseline(options: &Options) -> Result<report::CheckReport, CliError> {
    execute_with_options(options, false, false)
}

/// Runs the selected checks and joins their sections.
fn execute_with_options(
    options: &Options,
    reads_baseline: bool,
    preview: bool,
) -> Result<report::CheckReport, CliError> {
    let mut spec = options.spec(preview)?;
    spec.reads_baseline = reads_baseline;
    let run = runner::run(&spec)?;
    let root = run.workspace.root.clone().into_std_path_buf();
    let health = scoped_health(run.metrics, &run.scope);
    let report =
        report::CheckReport::new(run.workspace, run.parts, health)?.with_policy(run.policy);
    hotspots::attach(report, &root, &options.health, run.scores, run.churn)
}

/// The checks that run, or an input error when the flags leave none or when
/// a health flag needs a check that does not run.
fn selected_checks(options: &Options, preview: bool) -> Result<Vec<CheckName>, CliError> {
    let selected = options.selected();
    let only_inactive_preview = selected.as_slice() == [CheckName::TestIntegrity]
        && !preview
        && !options.only.contains(&CheckName::TestIntegrity);
    if selected.is_empty() || only_inactive_preview {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--only` and `--skip` leave no check to run",
        )
        .with_help("Remove a value from `--skip`, or add one to `--only`."));
    }
    options
        .health
        .validate(selected.contains(&CheckName::Complexity))?;
    Ok(selected)
}

/// The health part of the report. The penalties count the whole workspace, so
/// a scoped run gives no score.
fn scoped_health(metrics: Metrics, scope: &Scope) -> Option<Health> {
    health::score(metrics).map(|health| {
        if let Some(filter) = scope.filter() {
            Health::Scoped(ScopedHealth::filtered(filter))
        } else if scope.has_baseline() {
            Health::Scoped(ScopedHealth::baseline())
        } else {
            Health::Score(Box::new(health))
        }
    })
}
