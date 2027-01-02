//! The versions and gate names that each report writes.
//!
//! [`RustGateName`] holds the name of each gate of each command. The gate names
//! use the same spelling as `GateName` in fallow. The two lists stay equal by
//! convention until the protocol crate owns the names. There are two
//! exceptions: the JavaScript tool has no gate on mutation results
//! (`surviving-mutants`), and it counts an unused file in
//! `error-severity-findings`, not in its own gate (`unused-files`).
//!
//! Each check has its own gate. `error-severity-findings` is the gate of
//! `deps`: it counts the `error` findings of `deps` only. An `error` finding
//! of another check counts for the gate of that check, for example
//! `duplication-findings` of `dupes`.

use serde::Serialize;

/// The version of the report protocol that cargo-fallow shares with fallow.
/// fallow refuses a report with another version, or with none.
pub const PROTOCOL_VERSION: u32 = fallow_report_protocol::REPORT_PROTOCOL_VERSION;

/// The version of the report shape of `mutants`, and of each report with no
/// version of its own. A change that removes a member or changes its type
/// increments it.
pub const SCHEMA_VERSION: u32 = 1;

/// The package version, written to the report.
pub const TOOL_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The name of a gate, as it appears in `gate_outcomes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[repr(usize)]
#[serde(rename_all = "kebab-case")]
pub enum RustGateName {
    /// `api --base`: a published library removed an item, a crate or a
    /// feature, and the breaking part of its version did not change.
    ApiRemovals,
    /// `audit`: a finding that counts for the verdict has the `error` severity.
    AuditVerdict,
    /// `boundaries`: a rule found a violation.
    BoundaryViolations,
    /// `dupes`: the run found a clone group.
    DuplicationFindings,
    /// `dupes --threshold`: the duplicated lines are over the percentage.
    DuplicationThreshold,
    /// `deps`: a finding with the `error` severity. The `error` findings of
    /// the other checks count for the gate of their check.
    ErrorSeverityFindings,
    /// `flags`: a flag that is undeclared, unused, always on or dead.
    FlagFindings,
    /// `size --base` or `size --staged`: a file over the line limit grew.
    FileGrowth,
    /// `health --coverage-gaps`: a coverage gap with the error severity.
    HealthCoverageGaps,
    /// `complexity`: a function is over a limit.
    HealthFindings,
    /// `mutation compare`: new survivors or a score drop beyond the limit.
    MutationRegression,
    /// Fails when a target root file does not parse.
    ParseError,
    /// `security`: a candidate for a security defect.
    SecurityFindings,
    /// `--baseline`: the baseline has an entry with no finding in the run.
    StaleBaseline,
    /// Fails when a mutant survived the tests of a `mutants` run.
    SurvivingMutants,
    /// `test-integrity`: a preview test-integrity rule with error severity found a problem.
    TestIntegrityFindings,
    /// `--fail-on-timeout`: the tests with a mutant did not finish in the time limit.
    TimedOutMutants,
    /// `--fail-on-no-coverage`: a mutant that no test executes.
    UncoveredMutants,
    /// `files`: a `.rs` file that no target compiles.
    UnusedFiles,
    /// Fails when a `visibility` run has a finding.
    VisibilityFindings,
    /// `audit --fail-on-weakening`: a change weakens tests, thresholds,
    /// suppressions, policy, or CI security checks.
    WeakeningSignals,
}

impl RustGateName {
    /// Every gate name, in wire order.
    pub const ALL: [Self; 21] = [
        Self::ApiRemovals,
        Self::AuditVerdict,
        Self::BoundaryViolations,
        Self::DuplicationFindings,
        Self::DuplicationThreshold,
        Self::ErrorSeverityFindings,
        Self::FileGrowth,
        Self::FlagFindings,
        Self::HealthCoverageGaps,
        Self::HealthFindings,
        Self::MutationRegression,
        Self::ParseError,
        Self::SecurityFindings,
        Self::StaleBaseline,
        Self::SurvivingMutants,
        Self::TestIntegrityFindings,
        Self::TimedOutMutants,
        Self::UncoveredMutants,
        Self::UnusedFiles,
        Self::VisibilityFindings,
        Self::WeakeningSignals,
    ];

    /// Wire name and one-sentence description of each gate, in variant order.
    const METADATA: [(&'static str, &'static str); 21] = [
        (
            "api-removals",
            "A published library removed an item, a crate or a feature with no breaking version bump.",
        ),
        (
            "audit-verdict",
            "The change has a finding that fails the audit.",
        ),
        ("boundary-violations", "A boundary rule found a violation."),
        ("duplication-findings", "The run found a clone group."),
        (
            "duplication-threshold",
            "The duplicated lines are over the percentage of all lines.",
        ),
        (
            "error-severity-findings",
            "A `deps` finding has the error severity.",
        ),
        (
            "flag-findings",
            "A flag is undeclared, unused, always on or dead.",
        ),
        ("file-growth", "A file over the line limit grew."),
        (
            "health-coverage-gaps",
            "A file or a public function with no test has the error severity.",
        ),
        ("health-findings", "A function is over a complexity limit."),
        (
            "mutation-regression",
            "Mutation comparison found a new surviving mutant or a score regression.",
        ),
        ("parse-error", "A target root file does not parse."),
        ("security-findings", "The code can have a security defect."),
        (
            "stale-baseline",
            "The baseline has an entry with no finding in the run.",
        ),
        (
            "surviving-mutants",
            "A mutant survived: each test passed with the change.",
        ),
        (
            "test-integrity-findings",
            "A test-integrity rule with error severity found a problem.",
        ),
        (
            "timed-out-mutants",
            "A mutant timed out: the tests did not finish in the time limit.",
        ),
        ("uncovered-mutants", "No test executes a mutant."),
        (
            "unused-files",
            "A `.rs` file in a target folder is not part of a target.",
        ),
        (
            "visibility-findings",
            "An item has a larger visibility than its uses need.",
        ),
        (
            "weakening-signals",
            "The change weakens tests, thresholds, suppressions, policy or security checks.",
        ),
    ];

    /// The wire spelling of the name.
    pub const fn as_str(self) -> &'static str {
        Self::METADATA[self as usize].0
    }

    /// One sentence that tells what a failure of the gate means.
    pub const fn description(self) -> &'static str {
        Self::METADATA[self as usize].1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_match_serde_and_keep_the_wire_order() {
        for name in RustGateName::ALL {
            let wire = serde_json::to_value(name).unwrap_or_default();
            assert_eq!(wire, name.as_str());
        }
        let names: Vec<&str> = RustGateName::ALL.iter().map(|name| name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names, sorted);
    }
}
