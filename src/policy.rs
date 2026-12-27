//! Post-analysis policy for `check` and each single command.
//!
//! One pass applies stale suppressions, rule levels, `--explain` metadata, and
//! baseline accounting across the sections of a run.

use fallow_report_protocol::GateOutcome;
use serde_json::Value;

use crate::baseline;
use crate::diff::ChangedFiles;
use crate::error::CliError;
use crate::finding::{Action, Category, Draft, Finding, Impact, Location, Severity};
use crate::rules::Rules;
use crate::scope::Scope;
use crate::section::{Facts, Section};
use crate::suppress::{STALE_RULE, Stale};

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
            for entry in &stale {
                section.findings.push(stale_finding(check, entry));
            }
            (suppressed, stale)
        }
        None => (None, Vec::new()),
    };
    if !scope.rules().is_empty() {
        scope.rules().apply(&mut section.findings);
    }
    CheckPolicy { suppressed, stale }
}

/// Builds the shared finding for a stale suppression comment.
fn stale_finding(check: &'static str, entry: &Stale) -> Finding {
    let kinds = entry.kinds.join(", ");
    let line = entry.line.to_string();
    Finding::new(Draft {
        check,
        rule: STALE_RULE,
        severity: Severity::Warning,
        message: format!("The suppression of `{kinds}` hides no finding."),
        location: Location::at(entry.path.clone(), entry.line, 1),
        identity: &[&entry.path, &kinds, &line],
        category: Category::Clarity,
        impact: Impact::Minor,
    })
    .with_actions(vec![Action::new(
        "remove-suppression",
        false,
        "Remove the suppression comment",
    )])
}
