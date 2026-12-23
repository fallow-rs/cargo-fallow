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
//! is excluded by `--exclude`. When the run knows the tests of a mutant that ran
//! (a timeout, a runtime error, a flaky result), or the tests that the coverage
//! map selects for an excluded mutant, only those tests are in doubt: they are
//! `inconclusive` and give no candidate (`undecided.rs`). Otherwise the
//! matrix is `incomplete` and gives no candidate, as after a partial run
//! (`--file`, `--in-diff`, one tier, or `--test-workspace`) or an early stop,
//! which can also miss a unique kill, and a run with `--no-retry`, which skips
//! the second check of each kill.
//!
//! The removal proposal picks one set of tests to remove together (`proposal/`),
//! by kills or by kills per millisecond of each test's baseline time.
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

use serde::{Deserialize, Serialize};

use crate::mutation::coverage::CoverageMap;
use crate::mutation::files::CrateFile;
use crate::mutation::plan::lines_of;
use crate::mutation::report::{MutantRow, StopReason};
use crate::mutation::run::TierChoice;
use crate::mutation::status::Status;

pub mod proposal;
pub mod replay;
mod undecided;

use proposal::{Proposal, Weight};
#[cfg(test)]
use undecided::UNDECIDED;
use undecided::noun;
pub use undecided::{PER_TEST, covering, passing_doctests};

/// Whether the matrix has the evidence for candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatrixStatus {
    /// The matrix has complete evidence for each test that is not in `inconclusive`.
    Complete,
    /// Some scope limit or mutant with unknown tests withholds candidates and the
    /// proposal.
    Incomplete,
}

/// The kills of one test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MatrixTest {
    /// The test, as `killed_by` names it.
    pub test: String,
    /// The ids of the mutants that the test kills.
    pub kills: Vec<String>,
    /// The ids of the mutants that only this test kills.
    pub unique_kills: Vec<String>,
    /// The time of the test in the nextest run with no mutant, in milliseconds.
    /// Absent for a doctest, and in a report of a run before the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
}

/// The kill matrix of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
    /// The tests with kills and no unique kill, sorted by name, the inconclusive
    /// tests left out. Empty when the matrix is incomplete.
    pub candidates: Vec<String>,
    /// The mutants with no complete list of killers whose tests the run knows, in
    /// words. Their tests are `inconclusive`. Empty when the matrix is incomplete.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undecided: Vec<String>,
    /// The tests selected for an `undecided` mutant, sorted by name. None is a
    /// candidate, and the proposal keeps each one with kills. Empty when the
    /// matrix is incomplete.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inconclusive: Vec<String>,
    /// The own lines of each mapped test, named as in `killed_by`. Each count is
    /// the lines that only this test executes, outside test code. Empty when the
    /// run has no coverage map. A run with `--file` or `--in-diff` counts only
    /// its files.
    #[serde(default)]
    pub own_lines: BTreeMap<String, u32>,
    /// The tests to keep and the tests to remove together. Absent when the matrix is
    /// incomplete, or when `--weight time` refuses a weighed test with no time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
}

impl KillMatrix {
    /// The matrix with its removal proposal by `weight`, the tests that `pins`
    /// names and the inconclusive tests kept. An incomplete matrix gets no proposal.
    ///
    /// # Errors
    ///
    /// The words of the problem when `weight` is `time` and a weighed test has no
    /// time.
    pub fn with_proposal(self, pins: &[String], weight: Weight) -> Result<Self, String> {
        let proposal = if self.status == MatrixStatus::Complete {
            Some(proposal::of(&self.tests, pins, &self.inconclusive, weight)?)
        } else {
            None
        };
        Ok(Self { proposal, ..self })
    }

    /// The matrix with the baseline time of each test, from the times of the
    /// nextest run with no mutant, which names a test `binary$test`. A doctest has
    /// no time there.
    #[must_use]
    pub fn with_times(mut self, times: &BTreeMap<String, u64>) -> Self {
        let times: BTreeMap<String, u64> = times
            .iter()
            .map(|(name, ms)| (name.replace('$', " "), *ms))
            .collect();
        for test in &mut self.tests {
            test.time_ms = times.get(&test.test).copied();
        }
        self
    }
}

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
            TierChoice::Schema => {
                reasons.push("the run held only the mutants of `--tier schema`".to_owned());
            }
            TierChoice::Rebuild => {
                reasons.push("the run held only the mutants of `--tier rebuild`".to_owned());
            }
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
    let doubt = undecided::of(rows);
    reasons.extend(doubt.reasons);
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
            time_ms: None,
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
    let complete = status == MatrixStatus::Complete;
    let candidates = if complete {
        tests
            .iter()
            .filter(|test| test.unique_kills.is_empty() && !doubt.tests.contains(&test.test))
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
        undecided: if complete { doubt.bounded } else { Vec::new() },
        inconclusive: if complete {
            doubt.tests.into_iter().collect()
        } else {
            Vec::new()
        },
        own_lines: BTreeMap::new(),
        proposal: None,
    }
}

/// The own lines of each test of `map`, by the name that `killed_by` gives. Only
/// the passed `files` count, and their test code does not count.
pub fn own_lines<'a>(
    map: &CoverageMap,
    files: impl IntoIterator<Item = &'a CrateFile>,
) -> BTreeMap<String, u32> {
    let test_code = files
        .into_iter()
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

#[cfg(test)]
mod tests;
