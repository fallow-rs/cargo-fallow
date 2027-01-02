//! Combined, `dead-code`, and `health` multi-section static runs.
//!
//! The [`runner`] module runs the checks. Each check gives the same
//! section as its own check module, with its own gates. [`report`] joins the
//! sections.

pub mod hotspots;
pub mod lookup;
pub mod report;
pub mod viz;

use std::path::PathBuf;

use fallow_report_protocol::exit_code::EXIT_INVALID_INPUT;

use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::health::{self, Health, Metrics, ScopedHealth};
use crate::rules::{RuleSelection, RuleSurface};
use crate::runner::spec::{
    CloneSearch, GatePolicy, Growth, HealthCounts, Limits, RuleFilter, RunSpec, Staleness,
};
use crate::runner::{self, AnalysisKind, CheckName};
use crate::scope::Scope;
use crate::visibility::config::VisibilityOptions;

/// The options of a combined, `dead-code`, or `health` run.
#[derive(Debug, Clone)]
pub struct Options {
    /// Report kind: `"combined"`, `"dead-code"`, `"health"`, or `"audit"` for
    /// the runs that `audit` compares.
    pub kind: &'static str,
    /// The `Cargo.toml` of the workspace, when the user gave one.
    pub manifest_path: Option<PathBuf>,
    /// The output format.
    pub format: Format,
    /// True when progress lines stay hidden.
    pub quiet: bool,
    /// Analyses to run on bare `cargo fallow`. Empty means all default analyses.
    pub only_analyses: Vec<AnalysisKind>,
    /// Analyses to skip on bare `cargo fallow`.
    pub skip_analyses: Vec<AnalysisKind>,
    /// Optional `--only-rules` / `--skip-rules` filter for `dead-code` or `health`.
    pub rule_filter: Option<RuleFilter>,
    /// Gate enforcement policy.
    pub gate_policy: GatePolicy,
    /// True when the `parse-error` gate is enforced.
    pub fail_on_parse_error: bool,
    /// The ref for the file-growth gate of `size`, when applicable.
    pub base: Option<String>,
    /// True with `--staged`: the file-growth gate compares the index with HEAD.
    pub staged: bool,
    /// Optional `(git_root, tree_oid)` when `audit --staged` checks file growth
    /// against a materialized staged tree.
    pub staged_tree: Option<(PathBuf, String)>,
    /// The flags for `cargo metadata` calls.
    pub cargo_flags: Vec<String>,
    /// The scope flags: `--changed-since` and the baseline flags.
    pub scope: crate::scope::ScopeArgs,
    /// The flags of the file scores, the hotspots and the trend.
    pub health: crate::hotspots::HealthArgs,
    /// Optional complexity and size threshold overrides (`health`).
    pub limits: Limits,
    /// The LCOV flags of the CRAP score.
    pub coverage: crate::structure::crap::CoverageArgs,
    /// True with `--coverage-gaps` (`health`).
    pub coverage_gaps: bool,
    /// Optional Rust visibility options (`dead-code`).
    pub visibility: VisibilityOptions,
    /// Optional `--production` / `--no-production` override for duplication.
    pub production: Option<bool>,
    /// True when `--preview` is active.
    pub preview: bool,
}

impl Options {
    /// Default options for a combined bare run.
    pub fn combined() -> Self {
        Self {
            kind: "combined",
            manifest_path: None,
            format: Format::Human,
            quiet: false,
            only_analyses: Vec::new(),
            skip_analyses: Vec::new(),
            rule_filter: None,
            gate_policy: GatePolicy::Default,
            fail_on_parse_error: false,
            base: None,
            staged: false,
            staged_tree: None,
            cargo_flags: Vec::new(),
            scope: crate::scope::ScopeArgs::default(),
            health: crate::hotspots::HealthArgs::default(),
            limits: Limits::default(),
            coverage: crate::structure::crap::CoverageArgs::default(),
            coverage_gaps: false,
            visibility: VisibilityOptions::table_only(),
            production: None,
            preview: false,
        }
    }

    /// The checks that run, in report order.
    pub fn selected_checks(&self) -> Result<Vec<CheckName>, CliError> {
        match self.kind {
            "dead-code" => self.dead_code_checks(),
            "health" => self.health_checks(),
            _ => self.combined_checks(),
        }
    }

    fn combined_checks(&self) -> Result<Vec<CheckName>, CliError> {
        let mut active_analyses = Vec::new();
        for analysis in AnalysisKind::ALL {
            if !self.only_analyses.is_empty() && !self.only_analyses.contains(&analysis) {
                continue;
            }
            if self.skip_analyses.contains(&analysis) {
                continue;
            }
            active_analyses.push(analysis);
        }
        let only_inactive_preview = active_analyses.as_slice() == [AnalysisKind::TestIntegrity]
            && !self.preview
            && !self.only_analyses.contains(&AnalysisKind::TestIntegrity);
        if active_analyses.is_empty() || only_inactive_preview {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                "`--only-analyses` and `--skip-analyses` leave no analysis to run",
            )
            .with_help("Remove a value from `--skip-analyses`, or add one to `--only-analyses`."));
        }
        let mut checks = vec![CheckName::Parse];
        for check in CheckName::ALL {
            if check == CheckName::Parse {
                continue;
            }
            if active_analyses
                .iter()
                .any(|analysis| analysis.checks().contains(&check))
            {
                checks.push(check);
            }
        }
        self.health
            .validate(checks.contains(&CheckName::Complexity))?;
        Ok(checks)
    }

    fn dead_code_checks(&self) -> Result<Vec<CheckName>, CliError> {
        let selection = match &self.rule_filter {
            Some(filter) => {
                RuleSelection::resolve(RuleSurface::DeadCode, &filter.only, &filter.skip, &[])?
            }
            None => RuleSelection::All,
        };
        let mut checks = Vec::new();
        if self.fail_on_parse_error {
            checks.push(CheckName::Parse);
        }
        for check in [CheckName::Deps, CheckName::Files, CheckName::Visibility] {
            if selection.needs_check(check.as_str())
                || (check == CheckName::Visibility && self.visibility.precise.is_some())
            {
                checks.push(check);
            }
        }
        if checks.is_empty() {
            // An empty `--only-rules ""` selects nothing and succeeds with 0 findings.
            checks.push(CheckName::Files);
        }
        Ok(checks)
    }

    fn health_checks(&self) -> Result<Vec<CheckName>, CliError> {
        let selection = match &self.rule_filter {
            Some(filter) => {
                RuleSelection::resolve(RuleSurface::Health, &filter.only, &filter.skip, &[])?
            }
            None => RuleSelection::All,
        };
        let mut checks = Vec::new();
        if self.fail_on_parse_error {
            checks.push(CheckName::Parse);
        }
        let needs_size = selection.needs_check(CheckName::Size.as_str())
            || self.staged
            || self.limits.file_lines.is_some();
        let needs_complexity = selection.needs_check(CheckName::Complexity.as_str())
            || self.health.needs_functions()
            || self.coverage.path.is_some()
            || self.limits.cyclomatic.is_some()
            || self.limits.cognitive.is_some()
            || self.limits.crap.is_some();
        if needs_size {
            checks.push(CheckName::Size);
        }
        if needs_complexity {
            checks.push(CheckName::Complexity);
        }
        if self.coverage_gaps || selection.names_rule_of(CheckName::CoverageGaps.as_str()) {
            checks.push(CheckName::CoverageGaps);
        }
        if checks.is_empty() {
            checks.push(CheckName::Complexity);
        }
        self.health
            .validate(checks.contains(&CheckName::Complexity))?;
        Ok(checks)
    }

    /// The run of these options.
    pub fn spec(&self) -> Result<RunSpec, CliError> {
        let checks = self.selected_checks()?;
        let enforced = RunSpec::enforced_gates(&checks, self.gate_policy, self.fail_on_parse_error);
        let audits = self.kind == "audit";
        let growth = Growth {
            base: checks
                .contains(&CheckName::Size)
                .then(|| self.base.clone())
                .flatten(),
            staged: self.staged,
            work_tree: audits,
            staged_tree: checks
                .contains(&CheckName::Size)
                .then(|| self.staged_tree.clone())
                .flatten(),
        };
        let counts_health = !audits
            && self.kind != "dead-code"
            && (checks.contains(&CheckName::Complexity)
                || checks.contains(&CheckName::Size)
                || self.kind == "combined");
        let health = if !counts_health {
            HealthCounts::Off
        } else if self.health.hotspots {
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
        };
        let clones = CloneSearch {
            production: self.production,
            ..CloneSearch::default()
        };
        // The base run of an audit has no growth gate. Both runs judge stale
        // suppressions, so that the comparison sees them on each side.
        let narrowed =
            (growth.compares() && !audits) || self.limits.has_override() || clones.narrows();
        Ok(RunSpec {
            manifest_path: self.manifest_path.clone(),
            cargo_flags: self.cargo_flags.clone(),
            quiet: self.quiet,
            scope: self.scope.clone(),
            rule_filter: self.rule_filter.clone(),
            gate_policy: self.gate_policy,
            staleness: Staleness::unless(narrowed),
            enforced,
            growth,
            coverage: self.coverage.clone(),
            limits: self.limits,
            clones,
            visibility: self.visibility.clone(),
            health,
            preview: self.preview || self.only_analyses.contains(&AnalysisKind::TestIntegrity),
            ..RunSpec::new(self.kind, checks)
        })
    }
}

/// Runs a combined, `dead-code`, or `health` command and returns the exit code.
pub fn run(options: &Options, output: &crate::render::output::Output) -> u8 {
    execute_with_options(options, true)
        .and_then(|(_, report)| report.write(options.format, output))
        .unwrap_or_else(|err| {
            crate::render::error::emit(&err, options.format);
            EXIT_INVALID_INPUT
        })
}

/// Runs the selected checks and joins their sections.
pub fn execute(options: &Options) -> Result<report::CheckReport, CliError> {
    execute_with_root(options).map(|(_, report)| report)
}

/// The same as [`execute`], with the workspace root of the paths in the report.
pub fn execute_with_root(options: &Options) -> Result<(PathBuf, report::CheckReport), CliError> {
    execute_with_options(options, true)
}

/// Runs the selected checks without reading a configured baseline from
/// `[workspace.metadata.fallow]`.
pub fn execute_without_config_baseline(options: &Options) -> Result<report::CheckReport, CliError> {
    execute_with_options(options, false).map(|(_, report)| report)
}

/// Runs the selected checks and joins their sections.
fn execute_with_options(
    options: &Options,
    reads_baseline: bool,
) -> Result<(PathBuf, report::CheckReport), CliError> {
    let mut spec = options.spec()?;
    spec.reads_baseline = reads_baseline;
    let run = runner::run(&spec)?;
    let root = run.workspace.root.clone().into_std_path_buf();
    let health = if spec.health.counts() {
        scoped_health(run.metrics, &run.scope)
    } else {
        None
    };
    let report = report::CheckReport::new(options.kind, run.workspace, run.parts, health)?
        .with_policy(run.policy);
    let report = hotspots::attach(report, &root, &options.health, run.scores, run.churn)?;
    Ok((root, report))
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
