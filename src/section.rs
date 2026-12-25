//! The output of one check in each format, with its findings and its gates.
//!
//! A single command writes one section. `check` joins the sections of the
//! checks that ran into one report.

use std::collections::BTreeMap;
use std::io;

use fallow_report_protocol::GateOutcome;
use fallow_report_protocol::exit_code::{EXIT_GATE_FAILED, EXIT_OK};
use serde_json::{Value, json};

use crate::cli::Format;
use crate::error::{CliError, ErrorCode};
use std::fmt::Write as _;

use crate::finding::{Category, Draft, Finding, Impact, Location, Severity, codeclimate};
use crate::gates::RustGateName;
use crate::render;
use crate::suppress::{STALE_RULE, Stale};

/// The facts of a check that only that check has.
#[derive(Debug, Clone, Default)]
pub enum Detail {
    /// A check with no extra facts.
    #[default]
    None,
    /// The extra facts of `complexity`.
    Complexity {
        /// The CRAP limit when the run has coverage data.
        crap_limit: Option<f64>,
        /// The highest cyclomatic complexity among the findings.
        worst_cyclomatic: Option<u32>,
        /// The highest cognitive complexity among the findings.
        worst_cognitive: Option<u32>,
    },
    /// The extra facts of `dupes`.
    Dupes {
        /// The duplicated lines as a percentage of all lines.
        duplication_percentage: f64,
    },
    /// The extra facts of `mutants`.
    Mutants {
        /// The mutation score, or `None` when no mutant decided the score.
        score: Option<f64>,
        /// The killed mutants.
        killed: usize,
        /// The surviving mutants.
        survived: usize,
        /// The mutants with no coverage.
        no_coverage: usize,
        /// The mutants that timed out.
        timeout: usize,
        /// The mutants that did not run.
        pending: usize,
    },
}

/// The facts of a check that code outside the check reads.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// The `kind` of the JSON report. `parse` for the parse gate.
    pub kind: &'static str,
    /// The `total_issues` of the JSON report.
    pub total_issues: usize,
    /// The packages that the check did not judge.
    pub skipped_packages: Vec<String>,
    /// The facts that belong to one check.
    pub detail: Detail,
}

impl Facts {
    /// The facts that each check has.
    pub const fn new(kind: &'static str, total_issues: usize) -> Self {
        Self {
            kind,
            total_issues,
            skipped_packages: Vec::new(),
            detail: Detail::None,
        }
    }
}

/// The output of one check.
#[derive(Debug, Clone)]
pub struct Section {
    /// The text for a person.
    pub human: String,
    /// The JSON report of the check.
    pub json: Value,
    /// The SARIF log of the check.
    pub sarif: Value,
    /// The findings in the shared shape.
    pub findings: Vec<Finding>,
    /// The facts of the check.
    pub facts: Facts,
    /// The gate outcomes of the check.
    pub gates: BTreeMap<RustGateName, GateOutcome>,
}

impl Section {
    /// True when an enforced gate of the check failed.
    pub fn fails(&self) -> bool {
        self.gates.values().any(GateOutcome::fails_run)
    }

    /// The text of the section in `format`.
    pub fn render(&self, format: Format) -> Result<String, CliError> {
        match format {
            Format::Human => Ok(self.human.clone()),
            Format::Json => pretty(&self.json),
            Format::Sarif => pretty(&self.sarif),
            Format::Codeclimate => pretty(&codeclimate(&self.findings)),
            Format::Compact => Ok(render::compact::lines(&self.findings)),
            Format::GithubAnnotations => Ok(render::github::annotations(
                &self.sarif,
                render::github::path_prefix(),
            )),
            Format::GithubSummary => Ok(render::github::summary(
                &render::github::Summary {
                    kind: self.facts.kind,
                    total_issues: self.facts.total_issues,
                    exit_code: self.exit_code(),
                    mutants_line: render::github::mutants_line(&self.facts.detail),
                    gates: &self.gates,
                    sarif: &self.sarif,
                },
                render::github::path_prefix(),
            )),
            Format::Markdown => {
                let command = self.facts.kind;
                Ok(render::markdown::render(&render::markdown::Document {
                    command,
                    notes: Vec::new(),
                    gates: &self.gates,
                    groups: vec![render::markdown::Group {
                        check: command,
                        findings: &self.findings,
                    }],
                }))
            }
            Format::Badge => Err(CliError::new(
                ErrorCode::InvalidArgument,
                "`--format badge` needs the health score of `cargo fallow check`",
            )
            .with_help("Run `cargo fallow check --format badge`.")),
        }
    }

    /// Writes the section to stdout and returns the exit code.
    pub fn write(&self, format: Format) -> Result<u8, CliError> {
        let text = self.render(format)?;
        render::write_report(text.trim_end()).map_err(|err| CliError::output(&err))?;
        Ok(self.exit_code())
    }

    /// The exit code of the section: 1 when an enforced gate failed.
    pub fn exit_code(&self) -> u8 {
        if self.fails() {
            EXIT_GATE_FAILED
        } else {
            EXIT_OK
        }
    }
}

impl Section {
    /// Adds a `stale-suppression` warning for each comment in `stale`: to the
    /// shared findings, the JSON report (`stale_suppressions`), the human
    /// text and the SARIF log. The gates do not count them.
    pub fn add_stale_suppressions(&mut self, check: &'static str, stale: &[Stale]) {
        if stale.is_empty() {
            return;
        }
        let mut lines = String::new();
        let mut rows = Vec::new();
        for entry in stale {
            let kinds = entry.kinds.join(", ");
            let line = entry.line.to_string();
            let finding = Finding::new(Draft {
                check,
                rule: STALE_RULE,
                severity: Severity::Warning,
                message: format!("The suppression of `{kinds}` hides no finding."),
                location: Location::at(entry.path.clone(), entry.line, 1),
                identity: &[&entry.path, &kinds, &line],
                category: Category::Clarity,
                impact: Impact::Minor,
            })
            .with_actions(vec![crate::finding::Action::new(
                "remove-suppression",
                false,
                "Remove the suppression comment",
            )]);
            let _ = writeln!(
                lines,
                "  {STALE_RULE}: {}:{} ({kinds})",
                entry.path, entry.line
            );
            rows.push(json!({ "path": entry.path, "line": entry.line, "kinds": entry.kinds }));
            if let Some(results) = self.sarif["runs"][0]["results"].as_array_mut() {
                results.push(json!({
                    "ruleId": STALE_RULE,
                    "level": finding.severity.sarif_level(),
                    "message": { "text": finding.message },
                    "locations": [{
                        "physicalLocation": {
                            "artifactLocation": { "uri": entry.path },
                            "region": { "startLine": entry.line, "startColumn": 1 },
                        }
                    }],
                }));
            }
            self.findings.push(finding);
        }
        if let Value::Object(map) = &mut self.json {
            map.insert("stale_suppressions".to_owned(), Value::Array(rows));
        }
        if let Some(rules) = self.sarif["runs"][0]["tool"]["driver"]["rules"].as_array_mut()
            && !rules.iter().any(|rule| rule["id"] == STALE_RULE)
        {
            rules.push(json!({
                "id": STALE_RULE,
                "shortDescription": { "text": "A suppression comment hides no finding." },
            }));
        }
        // The lines go above the gate block of the text.
        let at = if self.human.starts_with("Gates:") {
            Some(0)
        } else {
            self.human.find("\nGates:").map(|at| at + 1)
        };
        match at {
            Some(at) => self.human.insert_str(at, &lines),
            None => {
                if !self.human.is_empty() && !self.human.ends_with('\n') {
                    self.human.push('\n');
                }
                self.human.push_str(&lines);
            }
        }
    }
}

/// A value as pretty JSON.
pub fn pretty(value: &impl serde::Serialize) -> Result<String, CliError> {
    serde_json::to_string_pretty(value).map_err(|err| CliError::output(&io::Error::other(err)))
}

/// A value as a JSON tree.
pub fn to_value(value: &impl serde::Serialize) -> Result<Value, CliError> {
    serde_json::to_value(value).map_err(|err| CliError::output(&io::Error::other(err)))
}

#[cfg(test)]
mod tests {
    use fallow_report_protocol::GateStatus;

    use super::*;

    fn section(gates: &[(RustGateName, GateStatus, bool)]) -> Section {
        Section {
            human: String::new(),
            json: Value::Null,
            sarif: Value::Null,
            findings: Vec::new(),
            facts: Facts::default(),
            gates: gates
                .iter()
                .map(|(name, status, enforced)| (*name, GateOutcome::new(*status, *enforced)))
                .collect(),
        }
    }

    #[test]
    fn only_an_enforced_failure_fails_the_section() {
        assert!(!section(&[]).fails());
        assert!(!section(&[(RustGateName::FileGrowth, GateStatus::Fail, false)]).fails());
        assert!(!section(&[(RustGateName::FileGrowth, GateStatus::Pass, true)]).fails());
        assert!(
            section(&[
                (RustGateName::FileGrowth, GateStatus::Pass, true),
                (RustGateName::HealthFindings, GateStatus::Fail, true),
            ])
            .fails()
        );
    }

    #[test]
    fn codeclimate_of_a_section_without_findings_is_an_empty_array() {
        let text = section(&[]).render(Format::Codeclimate).unwrap_or_default();
        assert_eq!(text, "[]");
    }
}
