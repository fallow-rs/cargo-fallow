//! The `--typecheck` stage: `cargo check` of one schema mutant alone.
//!
//! The schema holds the original code next to each mutant, so the types of the
//! original can make a mutant compile that does not compile alone. For example, a
//! deleted arm can hold the only use that gives a `Vec` its element type. Such a
//! survivor is no missing test. A rebuild mutant compiled alone, so it needs no
//! check.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::{Engine, Job, RunState, TierRun, apply_verdict, finish_command, first_error};
use crate::console;
use crate::mutation::guard::Scope;
use crate::mutation::journal::Journal;
use crate::mutation::process::{Exit, cargo, run_to_files};
use crate::mutation::removal::parse_build;
use crate::mutation::report::{MutantRow, StopReason, TypecheckInfo};
use crate::mutation::rewrites::apply;
use crate::mutation::run::TypecheckMode;
use crate::mutation::status::{Status, Tier, Verdict};
use crate::mutation::testrun::TestTree;

/// The time limit of the first check, which also checks each dependency.
const BASE_LIMIT: Duration = Duration::from_hours(1);

/// The profile of the ordinary build. `cargo check --profile test` puts each target in
/// test mode, so this profile takes the settings of `test` under another name.
const PLAIN_PROFILE: &str = "fallow-check";

/// The packages of a check. A feature of another member can add code to the package or
/// remove code from it, so an answer for one selection says nothing about the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Selection {
    /// The package alone.
    Package,
    /// Each workspace member, with `--test-workspace`.
    Workspace,
}

/// The start of the `reason` of a mutant that the stage rejects.
const TYPE_ERROR: &str = "does not compile without the schema";

fn is_type_error(row: &MutantRow) -> bool {
    let reason = row.reason.as_deref().unwrap_or_default();
    row.status == Status::CompileError && reason.starts_with(TYPE_ERROR)
}

/// The state of the stage over a run.
pub(super) struct TypeCheck {
    info: TypecheckInfo,
    /// The checks with an answer.
    judged: BTreeSet<(Selection, u64)>,
    /// The checks whose last run gave no answer.
    unanswered: BTreeSet<(Selection, u64)>,
    /// The result of each check with no mutant.
    base: BTreeMap<Selection, bool>,
    /// The check has its own target folder, so it never removes a result of a build.
    target: PathBuf,
}

/// The state of the stage. Only one thread checks, so no lock waits.
pub(super) fn lock(check: &Mutex<TypeCheck>) -> MutexGuard<'_, TypeCheck> {
    check.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The report part of the stage. The compile errors come from the rows, because the
/// journal can have some of them from an earlier run.
pub(super) fn info_of(check: &Mutex<TypeCheck>, rows: &[MutantRow]) -> TypecheckInfo {
    let check = lock(check);
    let ids = |checks: &BTreeSet<(Selection, u64)>| -> BTreeSet<u64> {
        checks.iter().map(|(_, id)| *id).collect()
    };
    let unanswered = ids(&check.unanswered);
    let failed: Vec<&MutantRow> = rows.iter().filter(|row| is_type_error(row)).collect();
    let mut judged = ids(&check.judged);
    judged.extend(
        failed
            .iter()
            .filter_map(|row| u64::from_str_radix(&row.id, 16).ok()),
    );
    let before_tests = failed.iter().filter(|row| row.tests_run == 0).count();
    TypecheckInfo {
        checked: judged.difference(&unanswered).count(),
        compile_errors: failed.len(),
        compile_errors_before_tests: match check.info.mode {
            TypecheckMode::All => before_tests,
            TypecheckMode::Survivors => 0,
        },
        unchecked: unanswered.len(),
        ..check.info
    }
}

impl TypeCheck {
    /// Ends the stage. A stopped run did not find each survivor.
    pub(super) fn finish(&mut self, stopped: bool) {
        self.info.completed = !stopped && self.unanswered.is_empty();
    }

    fn has_no_answer(&mut self, selection: Selection, jobs: &[&Job]) {
        let checks = jobs.iter().map(|job| (selection, job.planned.id));
        self.unanswered.extend(checks);
    }

    /// Records an answer. A mutant that does not compile in one selection needs no
    /// answer for the other one.
    fn has_answer(&mut self, selection: Selection, id: u64, fails: bool) {
        self.judged.insert((selection, id));
        self.unanswered
            .retain(|&(other, unanswered)| unanswered != id || (!fails && other != selection));
    }
}

/// The result of one check.
enum Outcome {
    Compiles,
    Fails(String),
    /// The check ended with no answer: a time limit, the guard, or an error of cargo.
    Unknown,
}

impl Engine<'_> {
    /// The stage, when the flag asks for it.
    pub(super) fn typecheck(&self) -> Option<Mutex<TypeCheck>> {
        let new = |mode| TypeCheck {
            info: TypecheckInfo::new(mode),
            judged: BTreeSet::new(),
            unanswered: BTreeSet::new(),
            base: BTreeMap::new(),
            target: self.dirs.root.join("check-target"),
        };
        self.options.typecheck.map(|mode| Mutex::new(new(mode)))
    }

    /// With `--typecheck=all`: checks each schema mutant that a test can see, before
    /// its tests, and returns the jobs that compile. A job with no answer stays, so its
    /// tests decide it.
    pub(super) fn check_before_tests(
        &self,
        jobs: Vec<Job>,
        setup: &TierRun<'_>,
        trees: &[(Selection, TestTree<'_>)],
        state: RunState<'_>,
        rows: &mut [MutantRow],
    ) -> io::Result<(Vec<Job>, Option<StopReason>)> {
        let Some(check) = state.typecheck else {
            return Ok((jobs, None));
        };
        let mut check = lock(check);
        if check.info.mode != TypecheckMode::All {
            return Ok((jobs, None));
        }
        let seen: Vec<Job> = jobs
            .iter()
            .filter(|job| setup.doctests || !self.pick(state, setup, job).empty)
            .cloned()
            .collect();
        let mut stopped = None;
        for &tree in trees {
            if stopped.is_none() {
                stopped = self.check_jobs(&mut check, &seen, tree, setup.rebuild_limit, rows)?;
            }
        }
        drop(check);
        let mut left = jobs;
        left.retain(|job| {
            let fails = rows[job.row].status == Status::CompileError;
            if fails && let Some(journal) = state.journal {
                journal.record(&rows[job.row]);
            }
            !fails
        });
        Ok((left, stopped))
    }

    /// Checks each schema mutant that survived, in each selection with no answer yet.
    pub(super) fn check_survivors(
        &self,
        check: &mut TypeCheck,
        jobs: &[Job],
        (trees, limit): (&[(Selection, TestTree<'_>)], Duration),
        rows: &mut [MutantRow],
        journal: Option<&Journal>,
    ) -> io::Result<Option<StopReason>> {
        let survivors: Vec<Job> = jobs
            .iter()
            .filter(|job| {
                let row = &rows[job.row];
                row.status == Status::Survived && row.tier == Tier::Schema
            })
            .cloned()
            .collect();
        let mut stopped = None;
        for &tree in trees {
            if stopped.is_none() {
                stopped = self.check_jobs(check, &survivors, tree, limit, rows)?;
            }
        }
        // The journal has the survivor. A later run must not read that result.
        for row in survivors.iter().map(|job| &rows[job.row]) {
            if row.status == Status::CompileError
                && let Some(journal) = journal
            {
                journal.record(row);
            }
        }
        Ok(stopped)
    }

    /// Checks each job with no answer for this selection in the scratch copy, one at a
    /// time.
    fn check_jobs(
        &self,
        check: &mut TypeCheck,
        jobs: &[Job],
        (selection, tree): (Selection, TestTree<'_>),
        limit: Duration,
        rows: &mut [MutantRow],
    ) -> io::Result<Option<StopReason>> {
        let jobs: Vec<&Job> = jobs
            .iter()
            .filter(|job| {
                rows[job.row].status != Status::CompileError
                    && !check.judged.contains(&(selection, job.planned.id))
            })
            .collect();
        if jobs.is_empty() {
            return Ok(None);
        }
        let compiles = if let Some(&compiles) = check.base.get(&selection) {
            compiles
        } else {
            self.progress("checking the types with no mutant");
            let compiles = matches!(self.check(check, tree, BASE_LIMIT)?, Outcome::Compiles);
            if !compiles {
                console::warn(
                    "`cargo check` fails with no mutant, so `--typecheck` judges no mutant",
                );
            }
            check.base.insert(selection, compiles);
            compiles
        };
        if !compiles {
            check.has_no_answer(selection, &jobs);
            return Ok(None);
        }
        self.progress("checking the types of the mutants");
        for (index, &job) in jobs.iter().enumerate() {
            if let Some(reason) = self.stop_reason() {
                check.has_no_answer(selection, &jobs[index..]);
                return Ok(Some(reason));
            }
            let file = &self.files[job.planned.file];
            let path = self.dirs.scratch.join(&file.path);
            let text = apply(&file.original, &job.planned.range, &job.planned.text);
            let outcome = fs::write(&path, text).and_then(|()| self.check(check, tree, limit));
            fs::write(&path, &file.original)?;
            let outcome = outcome?;
            let fails = matches!(outcome, Outcome::Fails(_));
            match outcome {
                Outcome::Unknown => {
                    check.has_no_answer(selection, &[job]);
                    continue;
                }
                Outcome::Compiles => {}
                Outcome::Fails(message) => {
                    let reason = format!("{TYPE_ERROR}: {message}");
                    let verdict = Verdict::with_reason(Status::CompileError, reason);
                    apply_verdict(&mut rows[job.row], verdict);
                }
            }
            check.has_answer(selection, job.planned.id, fails);
        }
        Ok(None)
    }

    /// Runs `cargo check` on the targets that `cargo test` builds: the ordinary
    /// library and binaries, and then the tests and the examples. A `cfg(not(test))`
    /// can make only one of the two fail.
    fn check(&self, check: &TypeCheck, tree: TestTree<'_>, limit: Duration) -> io::Result<Outcome> {
        // The settings of `cargo test`, because a `cfg(debug_assertions)` follows them.
        let inherits = format!("profile.{PLAIN_PROFILE}.inherits=\"test\"");
        let plain = ["--config", &inherits, "--profile", PLAIN_PROFILE];
        match self.check_targets(check, tree, limit, &plain)? {
            Outcome::Compiles => {
                let tests = ["--profile", "test", "--tests", "--examples"];
                self.check_targets(check, tree, limit, &tests)
            }
            outcome => Ok(outcome),
        }
    }

    fn check_targets(
        &self,
        check: &TypeCheck,
        tree: TestTree<'_>,
        limit: Duration,
        targets: &[&str],
    ) -> io::Result<Outcome> {
        let mut command = cargo(tree.dir, &check.target, tree.build_jobs);
        command.arg("check").args(targets);
        command.arg("--message-format=json");
        let command = finish_command(command, tree);
        let out = self.dirs.logs.join("typecheck.json");
        let err = self.dirs.logs.join("typecheck.err");
        let exit = run_to_files(command, &out, &err, limit, self.guard, Scope::Build)?;
        let build = parse_build(&fs::read_to_string(out)?);
        Ok(match exit {
            Exit::Code(Some(0)) if build.success => Outcome::Compiles,
            // An error with no compiler message says nothing about the mutant.
            Exit::Code(Some(_)) if !build.errors.is_empty() => {
                Outcome::Fails(first_error(&build.errors))
            }
            _ => Outcome::Unknown,
        })
    }
}
