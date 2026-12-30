//! Post-analysis policy for `check` and each single command.
//!
//! One pass applies stale suppressions, rule levels, `--explain` metadata, and
//! baseline accounting across the sections of a run.

use fallow_report_protocol::{GateOutcome, GateStatus};
use serde_json::Value;

use crate::baseline;
use crate::diff::ChangedFiles;
use crate::error::CliError;
use crate::finding::{Action, Category, Draft, Finding, Ids, Impact, Location, Severity};
use crate::report::RustGateName;
use crate::rules::Rules;
use crate::scope::Scope;
use crate::section::{Facts, Section};
use crate::suppress::{STALE_RULE, Stale};

/// How a run enforces its gates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GatePolicy {
    /// Enforce error-severity findings and configured thresholds (default).
    #[default]
    Default,
    /// Promote warnings to fail gates and fail on any clone group.
    FailOnFindings,
    /// Keep default findings gates advisory while leaving explicit gates
    /// (`--threshold`, `--fail-on-parse-error`, `--fail-on-stale-baseline`)
    /// enforced.
    NoFindingsGate,
    /// Keep every gate advisory so findings exit 0.
    ReportOnly,
}

impl GatePolicy {
    /// Resolves the gate policy from CLI flags.
    pub const fn from_flags(
        report_only: bool,
        no_findings_gate: bool,
        fail_on_findings: bool,
        ci: bool,
    ) -> Self {
        if report_only {
            Self::ReportOnly
        } else if no_findings_gate {
            Self::NoFindingsGate
        } else if fail_on_findings || ci {
            Self::FailOnFindings
        } else {
            Self::Default
        }
    }

    /// True when default findings gates fail the run on error findings.
    pub const fn enforces_findings(self) -> bool {
        matches!(self, Self::Default | Self::FailOnFindings)
    }

    /// True when explicit gates (`--threshold`, `--fail-on-parse-error`,
    /// `--fail-on-stale-baseline`) fail the run.
    pub const fn enforces_explicit(self) -> bool {
        !matches!(self, Self::ReportOnly)
    }

    /// True when `--fail-on-findings` or `--ci` promotes warnings to gate
    /// failures.
    pub const fn promotes_warnings(self) -> bool {
        matches!(self, Self::FailOnFindings)
    }
}

/// The suppression policy results of one check section.
#[derive(Debug, Clone, Default)]
pub struct CheckPolicy {
    /// The number of findings hidden by suppression comments, when the check
    /// supports suppressions.
    pub suppressed: Option<usize>,
    /// The suppression comments that hid no finding.
    pub stale: Vec<Stale>,
}

/// The run-wide policy results computed across all sections of a command.
#[derive(Debug, Clone, Default)]
pub struct RunPolicy {
    /// The `_meta` JSON object for `--explain`, when requested.
    pub meta: Option<Value>,
    /// The changed files of `--changed-since`, when active.
    pub changed_since: Option<ChangedFiles>,
    /// The sorted member names of `--package`, when active.
    pub packages: Option<Vec<String>>,
    /// The baseline summary and `stale-baseline` gate outcome, when active.
    pub baseline: Option<(baseline::Summary, GateOutcome)>,
    /// True when `--save-baseline` wrote the baseline file.
    pub saved: bool,
    /// Configured rule severity levels for rendering SARIF.
    pub levels: Rules,
}

/// Applies the policy of a run across `sections`: records stale suppressions
/// and rule levels on each section's findings, builds `_meta`, evaluates the
/// baseline, and writes `--save-baseline` when active.
pub fn apply<'a>(
    scope: &Scope,
    command: &str,
    sections: impl IntoIterator<Item = &'a mut Section>,
) -> Result<(RunPolicy, Vec<CheckPolicy>), CliError> {
    let mut sections: Vec<&mut Section> = sections.into_iter().collect();
    let checks: Vec<CheckPolicy> = sections
        .iter_mut()
        .map(|section| check_policy(scope, section))
        .collect();
    let mut meta = scope.meta(sections.iter().flat_map(|section| section.findings.iter()))?;
    if crate::work::enabled() {
        let counts = crate::work::snapshot();
        let work = serde_json::json!({
            "files_read": counts.files_read,
            "parses": crate::parse::parse_count(),
            "graph_builds": counts.graph_builds,
            "refs": counts.refs,
            "items": counts.items,
            "imports": counts.imports,
            "cargo_spawns": counts.cargo_spawns,
            "git_spawns": counts.git_spawns,
        });
        match &mut meta {
            Some(Value::Object(map)) => {
                map.insert("work".to_owned(), work);
            }
            _ => {
                meta = Some(serde_json::json!({ "work": work }));
            }
        }
    }
    let facts: Vec<&Facts> = sections.iter().map(|section| &section.facts).collect();
    let baseline = scope.baseline_summary(&facts).map(|summary| {
        let gate = scope.stale_gate(&summary);
        (summary, gate)
    });
    let saved = scope.saves();
    if saved {
        scope.save(command)?;
    }
    let run = RunPolicy {
        meta,
        changed_since: scope.changed.clone(),
        packages: scope
            .packages
            .as_ref()
            .map(|packages| packages.names.clone()),
        baseline,
        saved,
        levels: scope.rules().clone(),
    };
    Ok((run, checks))
}

/// Computes suppression results and applies rule levels to `section.findings`.
fn check_policy(scope: &Scope, section: &mut Section) -> CheckPolicy {
    if section.facts.kind == "parse" {
        return CheckPolicy::default();
    }
    let (suppressed, stale) = match crate::suppress::check_name(section.facts.kind) {
        Some(check) => {
            let suppressed = Some(scope.hidden(check));
            let stale = scope.stale_suppressions(check, section);
            let mut ids = Ids::default();
            let findings = stale.iter().map(|entry| stale_finding(check, entry));
            let findings = findings.map(|finding| ids.unique(finding));
            section.findings.extend(findings);
            (suppressed, stale)
        }
        None => (None, Vec::new()),
    };
    if !scope.rules().is_empty() {
        scope.rules().apply(&mut section.findings);
    }
    apply_stale_gate(scope, section, stale.len());
    CheckPolicy { suppressed, stale }
}

/// Counts stale suppression findings toward the section's findings gate when
/// `--fail-on-findings` / `--ci` promotes warnings or `stale-suppression` is
/// configured at `error` severity.
fn apply_stale_gate(scope: &Scope, section: &mut Section, stale_count: usize) {
    if stale_count == 0 || !scope.counts_for_gate(&[STALE_RULE], false) {
        return;
    }
    let Some(gate_name) = findings_gate_for(section.facts.kind) else {
        return;
    };
    let added = stale_count as f64;
    if let Some(outcome) = section.gates.get_mut(&gate_name) {
        let next = outcome.observed.unwrap_or(0.0) + added;
        outcome.observed = Some(next);
        if next > outcome.threshold.unwrap_or(0.0) {
            outcome.status = GateStatus::Fail;
        }
    } else {
        section.gates.insert(
            gate_name,
            crate::gates::count_gate(stale_count, scope.enforces(true)),
        );
    }
}

fn findings_gate_for(kind: &str) -> Option<RustGateName> {
    match kind {
        "deps" => Some(RustGateName::ErrorSeverityFindings),
        "files" => Some(RustGateName::UnusedFiles),
        "visibility" => Some(RustGateName::VisibilityFindings),
        "boundaries" => Some(RustGateName::BoundaryViolations),
        "complexity" | "size" => Some(RustGateName::HealthFindings),
        "duplication" => Some(RustGateName::DuplicationFindings),
        "security" => Some(RustGateName::SecurityFindings),
        "flags" => Some(RustGateName::FlagFindings),
        "test-integrity" => Some(RustGateName::TestIntegrityFindings),
        "coverage-gaps" => Some(RustGateName::HealthCoverageGaps),
        _ => None,
    }
}

/// Builds the shared finding for a stale suppression comment.
fn stale_finding(check: &'static str, entry: &Stale) -> Finding {
    let kinds = entry.kinds.join(", ");
    Finding::new(Draft {
        check,
        rule: STALE_RULE,
        severity: Severity::Warn,
        message: format!("The suppression of `{kinds}` hides no finding."),
        location: Location::at(entry.path.clone(), entry.line, 1),
        identity: &[&entry.path, &kinds],
        category: Category::Clarity,
        impact: Impact::Minor,
    })
    .with_anchor(&[&entry.code])
    .with_actions(vec![Action::new(
        "remove-suppression",
        false,
        "Remove the suppression comment",
    )])
}
