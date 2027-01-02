//! The parse gate, count gate helper and gate file messages.

use std::collections::BTreeMap;

use fallow_report_protocol::{GateFile, GateFileReason, GateOutcome, GateStatus};

use crate::parse::{Edition, ParseOutcome};
use crate::report::RustGateName;
use crate::source_set::Failure;
use crate::workspace::Workspace;

/// The gate outcomes of a run and the target root files that no gate judged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Evaluation {
    /// The gate outcomes, keyed by gate name.
    pub outcomes: BTreeMap<RustGateName, GateOutcome>,
    /// The target root files that could not be read, sorted by path.
    pub unreadable: Vec<UnreadableFile>,
}

/// A target root file that could not be read as UTF-8 text.
///
/// The `parse-error` gate does not judge such a file. The gate contract has
/// no reason for it, and fallow reports the same case as a
/// `source-read-failure` diagnostic, not as a gate file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableFile {
    /// The file path, relative to the workspace root, with `/` separators.
    pub path: String,
    /// The I/O or UTF-8 error.
    pub error: String,
}

/// Computes the `parse-error` gate for the workspace. `enforced` is true when
/// a target root file that does not parse fails the run. `read` returns the
/// parse outcome for each `(path, edition)` key.
pub fn evaluate(
    workspace: &Workspace,
    enforced: bool,
    read: &dyn Fn(&str, Edition) -> Result<ParseOutcome, Failure>,
) -> Evaluation {
    let (parse_outcome, unreadable) = parse_error(workspace, enforced, read);
    Evaluation {
        outcomes: BTreeMap::from([(RustGateName::ParseError, parse_outcome)]),
        unreadable,
    }
}

/// Parses the root file of each target.
fn parse_error(
    workspace: &Workspace,
    enforced: bool,
    read: &dyn Fn(&str, Edition) -> Result<ParseOutcome, Failure>,
) -> (GateOutcome, Vec<UnreadableFile>) {
    let mut roots: Vec<(&str, &str)> = workspace
        .members
        .iter()
        .flat_map(|member| {
            member
                .targets
                .iter()
                .map(|target| (target.src_path.as_str(), target.edition.as_str()))
        })
        .collect();
    roots.sort_unstable();
    roots.dedup_by_key(|root| root.0);
    let mut files = Vec::new();
    let mut unreadable = Vec::new();
    for (path, edition) in roots {
        match read(path, crate::workspace::parse_edition(edition)) {
            Ok(outcome) | Err(Failure::Parse(outcome)) => {
                files.extend(gate_file(path, outcome));
            }
            Err(Failure::Read(error)) => unreadable.push(UnreadableFile {
                path: path.to_owned(),
                error: error.to_string(),
            }),
        }
    }
    let status = if files.is_empty() {
        GateStatus::Pass
    } else {
        GateStatus::Fail
    };
    (GateOutcome::with_files(status, enforced, files), unreadable)
}

/// The outcome of a gate that counts findings and fails on one or more.
pub fn count_gate(count: usize, enforced: bool) -> GateOutcome {
    let status = if count == 0 {
        GateStatus::Pass
    } else {
        GateStatus::Fail
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "a finding count never approaches the f64 integer limit"
    )]
    let observed = count as f64;
    GateOutcome::measured(status, enforced, observed, 0.0)
}

/// The message of a file that does not parse.
pub const fn parse_message(file: &GateFile) -> &'static str {
    file_message(RustGateName::ParseError, file)
}

/// The message of one gate file for `name`.
pub const fn file_message(name: RustGateName, file: &GateFile) -> &'static str {
    match (name, file.reason) {
        (RustGateName::ParseError, Some(GateFileReason::NestingTooDeep)) => {
            "The file nests too deep to parse."
        }
        (RustGateName::ParseError, None) => "The file does not parse.",
        (RustGateName::ErrorSeverityFindings, _) => {
            "The file has a finding with the error severity."
        }
        (RustGateName::SurvivingMutants, _) => "The file has a mutant that no test detects.",
        (RustGateName::TimedOutMutants, _) => {
            "The file has a mutant whose tests did not finish in the time limit."
        }
        (RustGateName::UncoveredMutants, _) => "The file has a mutant that no test executes.",
        (RustGateName::VisibilityFindings, _) => {
            "The file has an item whose visibility can be smaller."
        }
        // The structure gates count findings and list no gate files.
        (
            RustGateName::ApiRemovals
            | RustGateName::AuditVerdict
            | RustGateName::BoundaryViolations
            | RustGateName::DuplicationFindings
            | RustGateName::DuplicationThreshold
            | RustGateName::FileGrowth
            | RustGateName::FlagFindings
            | RustGateName::SecurityFindings
            | RustGateName::StaleBaseline
            | RustGateName::HealthCoverageGaps
            | RustGateName::HealthFindings
            | RustGateName::MutationRegression
            | RustGateName::TestIntegrityFindings
            | RustGateName::UnusedFiles
            | RustGateName::WeakeningSignals,
            _,
        ) => "The file has a finding of the gate.",
    }
}

/// The `parse-error` gate item of one file, or `None` when the gate does not
/// count the file.
fn gate_file(path: &str, parsed: ParseOutcome) -> Option<GateFile> {
    match parsed {
        ParseOutcome::Parsed => None,
        // The parser recovers from an error and reads the whole file.
        ParseOutcome::Failed { error_count } => Some(GateFile {
            path: path.to_owned(),
            error_count,
            panicked: false,
            reason: None,
        }),
        ParseOutcome::Panicked => Some(GateFile {
            path: path.to_owned(),
            error_count: 1,
            panicked: true,
            reason: None,
        }),
        // The contract sets the count and the parser outcome to placeholders
        // when `reason` is set.
        ParseOutcome::TooDeep => Some(GateFile {
            path: path.to_owned(),
            error_count: 1,
            panicked: true,
            reason: Some(GateFileReason::NestingTooDeep),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_error_severity_gate_names_the_check_that_it_counts() {
        let text = RustGateName::ErrorSeverityFindings.description();
        assert!(text.contains("`deps`"), "{text}");
    }

    #[test]
    fn gate_file_follows_the_contract_for_each_parse_result() {
        assert_eq!(gate_file("a.rs", ParseOutcome::Parsed), None);
        assert_eq!(
            gate_file("a.rs", ParseOutcome::Failed { error_count: 2 }),
            Some(GateFile {
                path: "a.rs".to_owned(),
                error_count: 2,
                panicked: false,
                reason: None,
            })
        );
        assert_eq!(
            gate_file("a.rs", ParseOutcome::Panicked),
            Some(GateFile {
                path: "a.rs".to_owned(),
                error_count: 1,
                panicked: true,
                reason: None,
            })
        );
        assert_eq!(
            gate_file("a.rs", ParseOutcome::TooDeep),
            Some(GateFile {
                path: "a.rs".to_owned(),
                error_count: 1,
                panicked: true,
                reason: Some(GateFileReason::NestingTooDeep),
            })
        );
    }

    #[test]
    fn parse_error_message_names_the_reason() {
        let mut file = GateFile {
            path: "a.rs".to_owned(),
            error_count: 1,
            panicked: true,
            reason: None,
        };
        assert_eq!(
            file_message(RustGateName::ParseError, &file),
            "The file does not parse."
        );
        file.reason = Some(GateFileReason::NestingTooDeep);
        assert_eq!(
            file_message(RustGateName::ParseError, &file),
            "The file nests too deep to parse."
        );
    }
}
