//! The kill matrix of a `--kill-matrix` run. It maps each test to the mutants
//! that it kills and finds redundant test candidates.
//!
//! With `--kill-matrix`, each selected test of a mutant runs to its end. Each
//! killed mutant then names every test that kills it. A kill is unique when no
//! other test kills that mutant. A test with kills and no unique kill is a
//! redundant test candidate.
//!
//! A candidate requires complete evidence. A mutant has no complete list of
//! killers when it times out, hits a runtime error, is flaky, stays pending, or
//! is excluded by `--exclude`. A partial run (`--file`, `--in-diff`, one tier,
//! or `--test-workspace`) or an early stop can also miss a unique kill. A run
//! with `--no-retry` skips the second check of each kill. In all these cases,
//! the matrix is `incomplete` and gives no candidate.
//!
//! A missed killer (a test at its time limit, or a test that the baseline
//! excluded) can only remove a candidate, never add one. Equal kill sets make
//! both tests candidates, so examine each candidate before removal.
//!
//! Doctests run only for a mutant that no nextest test kills. Their kills
//! include only those mutants.
//!
//! The own lines of a test are the lines that it executes and no other test of the
//! coverage map executes. A candidate with own lines executes code that no other
//! test executes, so its removal leaves that code with no test. Test code does not
//! count: a test in an inline `#[cfg(test)]` module executes its own body.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::mutation::coverage::CoverageMap;
use crate::mutation::files::CrateFile;
use crate::mutation::plan::lines_of;
use crate::mutation::report::{MutantRow, StopReason};
use crate::mutation::run::TierChoice;
use crate::mutation::status::Status;

/// Whether the matrix has the evidence for candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatrixStatus {
    /// Each mutant that ran has a complete list of killers.
    Complete,
    /// Some mutant has no complete list of killers, so the matrix gives no
    /// candidate.
    Incomplete,
}

/// The kills of one test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct MatrixTest {
    /// The test, as `killed_by` names it.
    pub test: String,
    /// The ids of the mutants that the test kills.
    pub kills: Vec<String>,
    /// The ids of the mutants that only this test kills.
    pub unique_kills: Vec<String>,
}

/// The kill matrix of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct KillMatrix {
    /// Whether the matrix has the evidence for candidates.
    pub status: MatrixStatus,
    /// Why the matrix is incomplete. Empty when it is complete.
    pub reasons: Vec<String>,
    /// Each test that kills a mutant, sorted by name.
    pub tests: Vec<MatrixTest>,
    /// The tests with coverage data in the map and no kill, sorted by name. No kill
    /// does not prove that a test has no assert.
    pub coverage_without_kills: Vec<String>,
    /// The tests with kills and no unique kill, sorted by name. Empty when the
    /// matrix is incomplete.
    pub candidates: Vec<String>,
    /// The own lines of each test with coverage data, as `killed_by` names it: the
    /// lines that the test executes and no other test executes, in the files with
    /// mutants, outside test code. Empty when the run has no coverage map. A run of
    /// part of the package (`--file`, `--in-diff`) counts only the lines of its files.
    pub own_lines: BTreeMap<String, u32>,
}

/// The statuses with no complete list of killers, with singular and plural
/// reason text.
const UNDECIDED: [(Status, &str, &str); 5] = [
    (Status::Timeout, "timed out", "timed out"),
    (
        Status::RuntimeError,
        "had a runtime error",
        "had a runtime error",
    ),
    (Status::Flaky, "was flaky", "were flaky"),
    (Status::Pending, "did not run", "did not run"),
    (Status::Excluded, "was excluded", "were excluded"),
];

/// What the run held, as far as the matrix needs it.
#[derive(Debug, Clone, Copy)]
pub struct Scope {
    /// True with `--file`.
    pub files: bool,
    /// True with `--in-diff`.
    pub in_diff: bool,
    /// The tiers of the run.
    pub tier: TierChoice,
    /// Why the run stopped before its last mutant.
    pub stopped_by: Option<StopReason>,
    /// False with `--no-retry`.
    pub retry: bool,
    /// True with `--test-workspace`.
    pub test_workspace: bool,
}

impl Scope {
    /// Why the run cannot give complete evidence, whatever its rows say.
    fn reasons(self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.files {
            reasons.push("the run held only the mutants of `--file`".to_owned());
        }
        if self.in_diff {
            reasons.push("the run held only the mutants of `--in-diff`".to_owned());
        }
        match self.tier {
            TierChoice::Schema => reasons.push("the run held only the schema tier".to_owned()),
            TierChoice::Rebuild => reasons.push("the run held only the rebuild tier".to_owned()),
            TierChoice::All => {}
        }
        match self.stopped_by {
            Some(StopReason::TimeBudget) => {
                reasons.push("the run stopped at its time budget".to_owned());
            }
            Some(StopReason::LowMemory) => {
                reasons.push("the run stopped on low memory".to_owned());
            }
            None => {}
        }
        if !self.retry {
            reasons.push("the kills got no second look (`--no-retry`)".to_owned());
        }
        if self.test_workspace {
            reasons.push(
                "the workspace tests ran only on mutants that survived the package tests"
                    .to_owned(),
            );
        }
        reasons
    }
}

/// The kill matrix of `rows`. `mapped` holds the tests of the coverage map, with
/// `$` between the binary and the test as the map writes them.
pub fn of(rows: &[MutantRow], mapped: &[String], scope: Scope) -> KillMatrix {
    let mut reasons = scope.reasons();
    for (status, singular, plural) in UNDECIDED {
        let count = rows.iter().filter(|row| row.status == status).count();
        if count > 0 {
            let words = if count == 1 { singular } else { plural };
            reasons.push(format!("{count} {} {words}", noun(count)));
        }
    }
    let unnamed = rows
        .iter()
        .filter(|row| row.status == Status::Killed && row.killers.is_empty())
        .count();
    if unnamed > 0 {
        reasons.push(format!(
            "{unnamed} {} killed with no test named",
            noun(unnamed)
        ));
    }
    let mut kills: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut killers_of: BTreeMap<&str, usize> = BTreeMap::new();
    for row in rows.iter().filter(|row| row.status == Status::Killed) {
        let named: BTreeSet<&str> = row.killers.iter().map(String::as_str).collect();
        for test in &named {
            kills.entry(test).or_default().insert(&row.id);
        }
        killers_of.insert(&row.id, named.len());
    }
    let tests: Vec<MatrixTest> = kills
        .iter()
        .map(|(test, ids)| MatrixTest {
            test: (*test).to_owned(),
            kills: ids.iter().map(|id| (*id).to_owned()).collect(),
            unique_kills: ids
                .iter()
                .filter(|id| killers_of.get(**id) == Some(&1))
                .map(|id| (*id).to_owned())
                .collect(),
        })
        .collect();
    let coverage_without_kills: BTreeSet<String> = mapped
        .iter()
        .map(|name| name.replace('$', " "))
        .filter(|name| !kills.contains_key(name.as_str()))
        .collect();
    let status = if reasons.is_empty() {
        MatrixStatus::Complete
    } else {
        MatrixStatus::Incomplete
    };
    let candidates = if status == MatrixStatus::Complete {
        tests
            .iter()
            .filter(|test| test.unique_kills.is_empty())
            .map(|test| test.test.clone())
            .collect()
    } else {
        Vec::new()
    };
    KillMatrix {
        status,
        reasons,
        tests,
        coverage_without_kills: coverage_without_kills.into_iter().collect(),
        candidates,
        own_lines: BTreeMap::new(),
    }
}

/// The own lines of each test of `map`, by the name that `killed_by` gives. The
/// test code of `files` does not count.
pub fn own_lines(map: &CoverageMap, files: &[CrateFile]) -> BTreeMap<String, u32> {
    let test_code = files
        .iter()
        .map(|file| {
            let ranges = file
                .found
                .test_code
                .iter()
                .map(|range| lines_of(&file.original, range))
                .collect();
            (file.path.clone(), ranges)
        })
        .collect();
    map.tests
        .iter()
        .zip(map.own_lines(&test_code))
        .map(|(name, count)| (name.replace('$', " "), count))
        .collect()
}

const fn noun(count: usize) -> &'static str {
    if count == 1 { "mutant" } else { "mutants" }
}

#[cfg(test)]
mod tests;
