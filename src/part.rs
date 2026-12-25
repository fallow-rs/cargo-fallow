//! One check part and one single-command run ready for rendering.

use std::collections::BTreeMap;

use fallow_report_protocol::GateOutcome;
use fallow_report_protocol::exit_code::{EXIT_GATE_FAILED, EXIT_OK};
use serde_json::Value;

use crate::error::CliError;
use crate::gates::RustGateName;
use crate::policy::{self, CheckPolicy, RunPolicy};
use crate::scope::Scope;
use crate::section::{Checked, Legacy, Section};

/// The typed report body of one check part.
#[derive(Debug, Clone)]
pub enum Body {
    /// The parse gate. It has no JSON report of its own.
    Parse,
    /// A pre-rendered check report not yet converted to a typed variant.
    Legacy(Legacy),
}

impl From<Legacy> for Body {
    fn from(legacy: Legacy) -> Self {
        Self::Legacy(legacy)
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
    #[expect(dead_code, reason = "typed renderers read suppression policy")]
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

    /// The JSON report of this check part.
    pub fn json(&self) -> Value {
        match &self.body {
            Body::Parse => Value::Null,
            Body::Legacy(legacy) => legacy.json.clone(),
        }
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
        let mut body = checked.report.into();
        let mut section = checked.section;
        let command = section.facts.kind;
        let (run_policy, mut checks) = policy::apply(scope, command, [&mut section])?;
        let check_policy = checks.pop().unwrap_or_default();
        if let Body::Legacy(legacy) = &mut body {
            policy::write_single(scope, &section, legacy, &check_policy, &run_policy)?;
        }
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

    /// The JSON report of the single command.
    pub fn json(&self) -> Value {
        self.part.json()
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
