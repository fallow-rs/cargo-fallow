//! Post-analysis policy for `check` and each single command.
//!
//! One pass applies stale suppressions, rule levels, `--explain` metadata, and
//! baseline accounting across the sections of a run.

use std::fmt::Write as _;

use fallow_report_protocol::GateOutcome;
use serde_json::{Value, json};

use crate::baseline;
use crate::diff::ChangedFiles;
use crate::error::CliError;
use crate::finding::{Action, Category, Draft, Finding, Impact, Location, Severity};
use crate::gates::RustGateName;
use crate::render;
use crate::rules::Level;
use crate::scope::Scope;
use crate::section::{Section, to_value};
use crate::suppress::{STALE_RULE, Stale};

/// The suppression policy results of one check section.
#[derive(Debug, Clone)]
pub struct CheckPolicy {
    /// The number of findings hidden by suppression comments, when the check
    /// supports suppressions.
    pub suppressed: Option<usize>,
    /// The suppression comments that hid no finding.
    pub stale: Vec<Stale>,
}

/// The run-wide policy results computed across all sections of a command.
#[derive(Debug, Clone)]
pub struct RunPolicy {
    /// One policy result per section, in section order.
    pub checks: Vec<CheckPolicy>,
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
}

/// Applies the policy of a run across `sections`: records stale suppressions
/// and rule levels on each section's findings, builds `_meta`, evaluates the
/// baseline, and writes `--save-baseline` when active.
pub fn apply<'a>(
    scope: &Scope,
    command: &str,
    sections: impl IntoIterator<Item = &'a mut Section>,
) -> Result<RunPolicy, CliError> {
    let mut sections: Vec<&mut Section> = sections.into_iter().collect();
    let checks: Vec<CheckPolicy> = sections
        .iter_mut()
        .map(|section| check_policy(scope, section))
        .collect();
    let meta = scope.meta(sections.iter().flat_map(|section| section.findings.iter()))?;
    let check_names: Vec<&str> = sections.iter().map(|section| section.facts.kind).collect();
    let baseline = scope.baseline_summary(&check_names).map(|summary| {
        let gate = scope.stale_gate(&summary);
        (summary, gate)
    });
    let saved = scope.saves();
    if saved {
        scope.save(command)?;
    }
    Ok(RunPolicy {
        checks,
        meta,
        changed_since: scope.changed.clone(),
        packages: scope
            .packages
            .as_ref()
            .map(|packages| packages.names.clone()),
        baseline,
        saved,
    })
}

/// Applies policy to a single command's section and writes the results into
/// its JSON, human, and SARIF outputs.
pub fn single(scope: &Scope, mut section: Section) -> Result<Section, CliError> {
    let command = section.facts.kind;
    let policy = apply(scope, command, [&mut section])?;
    write_single(scope, &mut section, &policy)?;
    Ok(section)
}

/// Writes the per-section policy results into `section`: suppression counts,
/// stale-suppression warnings, and configured SARIF levels.
pub fn write_part(scope: &Scope, section: &mut Section, policy: &CheckPolicy) {
    if section.facts.kind == "parse" {
        return;
    }
    write_suppressions(section, policy);
    write_levels(scope, section);
}

/// Writes the run-wide and per-section policy results of a single command into
/// `section`, keeping the JSON key order `_meta`, `suppressed`,
/// `stale_suppressions`, `changed_since`, `packages`, `baseline`.
pub fn write_single(
    scope: &Scope,
    section: &mut Section,
    policy: &RunPolicy,
) -> Result<(), CliError> {
    if let Some(meta) = &policy.meta {
        insert(&mut section.json, "_meta", meta.clone());
    }
    if let Some(check_policy) = policy.checks.first() {
        write_part(scope, section, check_policy);
    }
    let mut lines = String::new();
    if let Some(changed) = &policy.changed_since {
        insert(&mut section.json, "changed_since", to_value(changed)?);
        let line = crate::scope::changed_line(changed);
        section.facts.notes.push(line.trim_end().to_owned());
        lines.push_str(&line);
    }
    if let Some(packages) = &policy.packages {
        insert(&mut section.json, "packages", to_value(packages)?);
        let line = crate::scope::packages_line(packages);
        section.facts.notes.push(line.trim_end().to_owned());
        lines.push_str(&line);
    }
    if let Some((summary, gate)) = &policy.baseline {
        write_baseline(section, summary, gate, &mut lines)?;
    }
    section.human.insert_str(0, &lines);
    Ok(())
}

/// Computes suppression results and applies rule levels to `section.findings`.
fn check_policy(scope: &Scope, section: &mut Section) -> CheckPolicy {
    if section.facts.kind == "parse" {
        return CheckPolicy {
            suppressed: None,
            stale: Vec::new(),
        };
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

/// Writes `suppressed` and `stale_suppressions` into a section's JSON, human,
/// and SARIF outputs.
fn write_suppressions(section: &mut Section, policy: &CheckPolicy) {
    if let Some(hidden) = policy.suppressed {
        insert(&mut section.json, "suppressed", Value::from(hidden));
    }
    if policy.stale.is_empty() {
        return;
    }
    let mut lines = String::new();
    let mut rows = Vec::new();
    for entry in &policy.stale {
        let kinds = entry.kinds.join(", ");
        let message = format!("The suppression of `{kinds}` hides no finding.");
        let _ = writeln!(
            lines,
            "  {STALE_RULE}: {}:{} ({kinds})",
            entry.path, entry.line
        );
        rows.push(json!({ "path": entry.path, "line": entry.line, "kinds": entry.kinds }));
        if let Some(results) = section.sarif["runs"][0]["results"].as_array_mut() {
            results.push(json!({
                "ruleId": STALE_RULE,
                "level": Severity::Warning.sarif_level(),
                "message": { "text": message },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": entry.path },
                        "region": { "startLine": entry.line, "startColumn": 1 },
                    }
                }],
            }));
        }
    }
    insert(&mut section.json, "stale_suppressions", Value::Array(rows));
    if let Some(rules) = section.sarif["runs"][0]["tool"]["driver"]["rules"].as_array_mut()
        && !rules.iter().any(|rule| rule["id"] == STALE_RULE)
    {
        rules.push(json!({
            "id": STALE_RULE,
            "shortDescription": { "text": "A suppression comment hides no finding." },
        }));
    }
    insert_before_gates(&mut section.human, &lines);
}

/// Inserts `lines` right above the `Gates:` block of human output, or appends
/// them when no gate block exists.
fn insert_before_gates(human: &mut String, lines: &str) {
    let at = if human.starts_with("Gates:") {
        Some(0)
    } else {
        human.find("\nGates:").map(|at| at + 1)
    };
    match at {
        Some(at) => human.insert_str(at, lines),
        None => {
            if !human.is_empty() && !human.ends_with('\n') {
                human.push('\n');
            }
            human.push_str(lines);
        }
    }
}

/// Updates the SARIF `level` of each result whose rule has a configured level.
fn write_levels(scope: &Scope, section: &mut Section) {
    if scope.rules().is_empty() {
        return;
    }
    let Some(runs) = section.sarif["runs"].as_array_mut() else {
        return;
    };
    for result in runs
        .iter_mut()
        .filter_map(|run| run["results"].as_array_mut())
        .flatten()
    {
        let level = result["ruleId"]
            .as_str()
            .and_then(|rule| scope.rules().level(&[rule]));
        let text = match level {
            Some(Level::Error) => "error",
            Some(Level::Warn) => "warning",
            _ => continue,
        };
        result["level"] = Value::from(text);
    }
}

/// Writes the baseline summary and `stale-baseline` gate into a single
/// command's section.
fn write_baseline(
    section: &mut Section,
    summary: &baseline::Summary,
    gate: &GateOutcome,
    lines: &mut String,
) -> Result<(), CliError> {
    if let Some(map) = section
        .json
        .get_mut("gate_outcomes")
        .and_then(Value::as_object_mut)
    {
        map.insert(
            RustGateName::StaleBaseline.as_str().to_owned(),
            to_value(gate)?,
        );
    }
    let line = crate::scope::baseline_line(summary);
    section.facts.notes.push(line.trim_end().to_owned());
    lines.push_str(&line);
    if gate.fails_run() {
        lines.push_str(
            "The `stale-baseline` gate fails: remove the stale entries with `--save-baseline`.\n",
        );
    }
    section.human = format!(
        "{}{}\n",
        section.human.trim_end(),
        render::gate_block_line(RustGateName::StaleBaseline, gate)
    );
    if let Some(note) = render::gate_notification(RustGateName::StaleBaseline, gate) {
        add_notification(&mut section.sarif, note);
    }
    section
        .gates
        .insert(RustGateName::StaleBaseline, gate.clone());
    insert(&mut section.json, "baseline", to_value(summary)?);
    Ok(())
}

/// Adds a gate notification to the first run of a SARIF log.
fn add_notification(sarif: &mut Value, note: Value) {
    let Some(invocation) = sarif
        .pointer_mut("/runs/0/invocations/0")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    match invocation.get_mut("toolExecutionNotifications") {
        Some(Value::Array(notes)) => notes.push(note),
        _ => {
            invocation.insert(
                "toolExecutionNotifications".to_owned(),
                Value::Array(vec![note]),
            );
        }
    }
}

/// Adds a member to a JSON object. A value that is not an object stays.
fn insert(json: &mut Value, key: &str, value: Value) {
    if let Value::Object(map) = json {
        map.insert(key.to_owned(), value);
    }
}
