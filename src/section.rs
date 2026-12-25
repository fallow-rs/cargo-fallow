//! The findings, facts, and gate outcomes of one check.
//!
//! A single command writes one section. `check` joins the sections of the
//! checks that ran into one report.

use std::collections::BTreeMap;
use std::io;

use fallow_report_protocol::GateOutcome;
use serde_json::Value;

use crate::error::CliError;
use crate::finding::Finding;
use crate::gates::RustGateName;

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

/// Pre-rendered text, JSON, and SARIF for checks that have not moved to typed
/// rendering yet.
#[derive(Debug, Clone)]
pub struct Legacy {
    /// The text for a person.
    pub human: String,
    /// The JSON report of the check.
    pub json: Value,
    /// The SARIF log of the check.
    pub sarif: Value,
}

/// The shared analysis output of one check.
#[derive(Debug, Clone)]
pub struct Section {
    /// The findings in the shared shape.
    pub findings: Vec<Finding>,
    /// The facts of the check.
    pub facts: Facts,
    /// The gate outcomes of the check.
    pub gates: BTreeMap<RustGateName, GateOutcome>,
}

/// The typed report of one check paired with its shared [`Section`].
#[derive(Debug, Clone)]
pub struct Checked<R> {
    /// The check-specific report payload.
    pub report: R,
    /// The shared findings, facts, and gates.
    pub section: Section,
}

impl<R> Checked<R> {
    /// Converts the report payload into [`crate::part::Body`].
    pub fn into_body(self) -> Checked<crate::part::Body>
    where
        R: Into<crate::part::Body>,
    {
        Checked {
            report: self.report.into(),
            section: self.section,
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
