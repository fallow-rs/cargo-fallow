//! One check part and one single-command run ready for rendering.

use std::collections::BTreeMap;

use fallow_report_protocol::GateOutcome;
use fallow_report_protocol::exit_code::{EXIT_GATE_FAILED, EXIT_OK};
use serde_json::{Value, json};

use crate::api;
use crate::coverage_gaps;
use crate::deps::report::DepsReport;
use crate::error::CliError;
use crate::files;
use crate::flags;
use crate::mutation;
use crate::policy::{self, CheckPolicy, RunPolicy};
use crate::report::RustGateName;
use crate::scope::Scope;
use crate::section::{Checked, Section, to_value, with_header};
use crate::security;
use crate::structure::boundaries;
use crate::structure::complexity;
use crate::structure::dupes;
use crate::structure::report::Report;
use crate::structure::size;
use crate::test_integrity;
use crate::visibility::report::VisibilityReport;

/// The typed report body of one check part.
#[derive(Debug, Clone)]
pub enum Body {
    /// The parse gate. It has no JSON report of its own.
    Parse,
    /// The report of `deps`.
    Deps(DepsReport),
    /// The report of `visibility`.
    Visibility(Box<VisibilityReport>),
    /// The report of `mutants`.
    Mutants(Box<mutation::report::Report>),
    /// The report of `files`.
    Files(Report<files::Summary, files::Finding>),
    /// The report of `api`.
    Api(Report<api::Summary, api::Finding>),
    /// The report of `size`.
    Size(Report<size::Summary, size::Finding>),
    /// The report of `complexity`.
    Complexity(Report<complexity::Summary, complexity::Finding>),
    /// The report of `dupes`.
    Dupes(Box<Report<dupes::Summary, dupes::CloneGroup>>),
    /// The report of `boundaries`.
    Boundaries(Report<boundaries::Summary, boundaries::Finding>),
    /// The report of `test-integrity`.
    TestIntegrity(Report<test_integrity::Summary, test_integrity::Finding>),
    /// The report of `coverage-gaps`.
    CoverageGaps(Report<coverage_gaps::Summary, coverage_gaps::Finding>),
    /// The report of `security`.
    Security(Report<security::Summary, security::Finding>),
    /// The report of `flags`.
    Flags(Report<flags::Summary, flags::Finding>),
}

impl From<DepsReport> for Body {
    fn from(report: DepsReport) -> Self {
        Self::Deps(report)
    }
}

impl From<VisibilityReport> for Body {
    fn from(report: VisibilityReport) -> Self {
        Self::Visibility(Box::new(report))
    }
}

impl From<mutation::report::Report> for Body {
    fn from(report: mutation::report::Report) -> Self {
        Self::Mutants(Box::new(report))
    }
}

impl From<Report<files::Summary, files::Finding>> for Body {
    fn from(report: Report<files::Summary, files::Finding>) -> Self {
        Self::Files(report)
    }
}

impl From<Report<api::Summary, api::Finding>> for Body {
    fn from(report: Report<api::Summary, api::Finding>) -> Self {
        Self::Api(report)
    }
}

impl From<Report<size::Summary, size::Finding>> for Body {
    fn from(report: Report<size::Summary, size::Finding>) -> Self {
        Self::Size(report)
    }
}

impl From<Report<complexity::Summary, complexity::Finding>> for Body {
    fn from(report: Report<complexity::Summary, complexity::Finding>) -> Self {
        Self::Complexity(report)
    }
}

impl From<Report<dupes::Summary, dupes::CloneGroup>> for Body {
    fn from(report: Report<dupes::Summary, dupes::CloneGroup>) -> Self {
        Self::Dupes(Box::new(report))
    }
}

impl From<Report<boundaries::Summary, boundaries::Finding>> for Body {
    fn from(report: Report<boundaries::Summary, boundaries::Finding>) -> Self {
        Self::Boundaries(report)
    }
}

impl From<Report<coverage_gaps::Summary, coverage_gaps::Finding>> for Body {
    fn from(report: Report<coverage_gaps::Summary, coverage_gaps::Finding>) -> Self {
        Self::CoverageGaps(report)
    }
}

impl From<Report<test_integrity::Summary, test_integrity::Finding>> for Body {
    fn from(report: Report<test_integrity::Summary, test_integrity::Finding>) -> Self {
        Self::TestIntegrity(report)
    }
}

impl From<Report<security::Summary, security::Finding>> for Body {
    fn from(report: Report<security::Summary, security::Finding>) -> Self {
        Self::Security(report)
    }
}

impl From<Report<flags::Summary, flags::Finding>> for Body {
    fn from(report: Report<flags::Summary, flags::Finding>) -> Self {
        Self::Flags(report)
    }
}

/// One check part with its shared section and per-check policy.
#[derive(Debug, Clone)]
pub struct Part {
    /// The typed report body.
    pub body: Body,
    /// The findings, facts, and gates of the check.
    pub section: Section,
    /// The suppression policy results of the check.
    pub policy: CheckPolicy,
}

impl Part {
    /// Builds a part from a checked report and its policy.
    pub fn new(checked: Checked<impl Into<Body>>, policy: CheckPolicy) -> Self {
        Self {
            body: checked.report.into(),
            section: checked.section,
            policy,
        }
    }

    /// The JSON report of this check part, with optional `_meta` and
    /// suppression policy fields in wire key order.
    pub fn json(&self, meta: Option<&Value>) -> Result<Value, CliError> {
        let mut value = match &self.body {
            Body::Parse => return Ok(Value::Null),
            Body::Deps(report) => to_value(report)?,
            Body::Visibility(report) => to_value(report.as_ref())?,
            Body::Mutants(report) => to_value(report.as_ref())?,
            Body::Files(report) => to_value(report)?,
            Body::Api(report) => to_value(report)?,
            Body::Size(report) => to_value(report)?,
            Body::Complexity(report) => to_value(report)?,
            Body::Dupes(report) => to_value(report.as_ref())?,
            Body::Boundaries(report) => to_value(report)?,
            Body::TestIntegrity(report) => to_value(report)?,
            Body::CoverageGaps(report) => to_value(report)?,
            Body::Security(report) => to_value(report)?,
            Body::Flags(report) => to_value(report)?,
        };
        if !self.section.gates.is_empty() {
            insert(&mut value, "gate_outcomes", to_value(&self.section.gates)?);
        }
        if let Some(meta) = meta {
            insert(&mut value, "_meta", meta.clone());
        }
        if let Some(hidden) = self.policy.suppressed {
            insert(&mut value, "suppressed", Value::from(hidden));
        }
        if !self.policy.stale.is_empty() {
            let rows = self
                .policy
                .stale
                .iter()
                .map(
                    |entry| json!({ "path": entry.path, "line": entry.line, "kinds": entry.kinds }),
                )
                .collect();
            insert(&mut value, "stale_suppressions", Value::Array(rows));
        }
        with_header(value)
    }
}

/// One single-command run with its check part and run-wide policy.
#[derive(Debug, Clone)]
pub struct Single {
    /// The check part of the command.
    pub part: Part,
    /// The run-wide policy results.
    pub policy: RunPolicy,
}

impl Single {
    /// Applies policy to a single command's checked report.
    pub fn new(scope: &Scope, checked: Checked<impl Into<Body>>) -> Result<Self, CliError> {
        let body = checked.report.into();
        let mut section = checked.section;
        let command = section.facts.kind;
        let (run_policy, mut checks) = policy::apply(scope, command, [&mut section])?;
        let check_policy = checks.pop().unwrap_or_default();
        Ok(Self {
            part: Part {
                body,
                section,
                policy: check_policy,
            },
            policy: run_policy,
        })
    }

    /// Wraps a checked report with no scope or baseline policy.
    pub fn plain(checked: Checked<impl Into<Body>>) -> Self {
        Self {
            part: Part::new(checked, CheckPolicy::default()),
            policy: RunPolicy::default(),
        }
    }

    /// The gate outcomes of the run, including `stale-baseline` when active.
    pub fn gates(&self) -> BTreeMap<RustGateName, GateOutcome> {
        let mut gates = self.part.section.gates.clone();
        if let Some((_, gate)) = &self.policy.baseline {
            gates.insert(RustGateName::StaleBaseline, gate.clone());
        }
        gates
    }

    /// True when an enforced gate of the run failed.
    pub fn fails(&self) -> bool {
        self.gates().values().any(GateOutcome::fails_run)
    }

    /// The exit code of the run: 1 when an enforced gate failed.
    pub fn exit_code(&self) -> u8 {
        if self.fails() {
            EXIT_GATE_FAILED
        } else {
            EXIT_OK
        }
    }

    /// The JSON report of the single command, preserving wire key order:
    /// `_meta`, `suppressed`, `stale_suppressions`, `changed_since`,
    /// `packages`, `baseline`, with `stale-baseline` last in `gate_outcomes`.
    pub fn json(&self) -> Result<Value, CliError> {
        let mut value = self.part.json(self.policy.meta.as_ref())?;
        if let Some(changed) = &self.policy.changed_since {
            insert(&mut value, "changed_since", to_value(changed)?);
        }
        if let Some(packages) = &self.policy.packages {
            insert(&mut value, "packages", to_value(packages)?);
        }
        if let Some((summary, gate)) = &self.policy.baseline {
            if let Some(map) = value
                .get_mut("gate_outcomes")
                .and_then(Value::as_object_mut)
            {
                map.insert(
                    RustGateName::StaleBaseline.as_str().to_owned(),
                    to_value(gate)?,
                );
            }
            insert(&mut value, "baseline", to_value(summary)?);
        }
        Ok(value)
    }
}

/// Adds a member to a JSON object. A value that is not an object stays.
fn insert(json: &mut Value, key: &str, value: Value) {
    if let Value::Object(map) = json {
        map.insert(key.to_owned(), value);
    }
}

#[cfg(test)]
mod tests {
    use fallow_report_protocol::GateStatus;

    use super::*;
    use crate::section::Facts;

    fn single(gates: &[(RustGateName, GateStatus, bool)]) -> Single {
        let section = Section {
            findings: Vec::new(),
            facts: Facts::default(),
            gates: gates
                .iter()
                .map(|(name, status, enforced)| (*name, GateOutcome::new(*status, *enforced)))
                .collect(),
        };
        Single::plain(Checked {
            report: Body::Parse,
            section,
        })
    }

    #[test]
    fn only_an_enforced_failure_fails_the_section() {
        assert!(!single(&[]).fails());
        assert!(!single(&[(RustGateName::FileGrowth, GateStatus::Fail, false)]).fails());
        assert!(!single(&[(RustGateName::FileGrowth, GateStatus::Pass, true)]).fails());
        assert!(
            single(&[
                (RustGateName::FileGrowth, GateStatus::Pass, true),
                (RustGateName::HealthFindings, GateStatus::Fail, true),
            ])
            .fails()
        );
    }
}
