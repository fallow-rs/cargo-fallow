//! The run of the remaining mutants against the tests of each workspace member.

use std::collections::BTreeSet;
use std::io;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::typecheck::{Selection, TypeCheck};
use super::{Engine, Job, RunState, SchemaStage, TierRun, rebuild_limit, workspace_select};
use crate::mutation::errors::detail;
use crate::mutation::journal::Journal;
use crate::mutation::report::{MutantRow, StopReason, WorkspaceTests};
use crate::mutation::run::millis;
use crate::mutation::status::{Status, Tier};
use crate::mutation::target_cache::BuildKind;
use crate::mutation::testrun::{BuildMeta, RunSpec, TestTree, failures, prepare};

/// The time limit of one baseline suite of the whole workspace.
const WORKSPACE_BASELINE_LIMIT: Duration = Duration::from_hours(2);

/// The trees of the run against the tests of the workspace.
pub(super) struct WorkspacePhase<'a, 'w> {
    /// The schema build of the package.
    pub(super) stage: &'a mut SchemaStage<'w>,
    pub(super) schema: TestTree<'a>,
    pub(super) clean: TestTree<'a>,
    pub(super) rebuild_limit: Duration,
    /// The state of `--typecheck`.
    pub(super) typecheck: Option<&'a Mutex<TypeCheck>>,
    pub(super) journal: Option<&'a Journal>,
}

/// The trees of a type check with `--test-workspace`. The workspace turns on the
/// features that its members ask for, and the package must also compile without them.
pub(super) const fn selections<'a>(
    clean: TestTree<'a>,
    workspace: &'a [String],
) -> [(Selection, TestTree<'a>); 2] {
    [
        (Selection::Package, clean),
        (
            Selection::Workspace,
            TestTree {
                select: workspace,
                ..clean
            },
        ),
    ]
}

/// Builds the test binaries of a tree. A build error stops the stage.
fn prepare_or_error(tree: TestTree<'_>, label: &str) -> io::Result<BuildMeta> {
    prepare(tree, label)?.map_err(|failure| {
        io::Error::other(format!(
            "the tests of the workspace do not build: {}",
            detail(&failure)
        ))
    })
}

impl Engine<'_> {
    /// Runs each mutant that the tests of the package do not detect against the tests
    /// of each workspace member.
    ///
    /// The tests of the package are fast and the coverage map holds them, so they run
    /// first. A workspace can hold many tests, and such a run needs one build of each
    /// test binary, so only the remaining mutants get this run. A schema build runs
    /// these mutants with no further compile.
    pub(super) fn workspace_stage(
        &self,
        phase: &mut WorkspacePhase<'_, '_>,
        (schema_jobs, rebuild_jobs): (Vec<Job>, Vec<Job>),
        rows: &mut [MutantRow],
    ) -> io::Result<(WorkspaceTests, Option<StopReason>)> {
        let start = Instant::now();
        // A job with no coverage is in a build, but no test of the package detects it.
        let open =
            |job: &Job| matches!(rows[job.row].status, Status::Survived | Status::NoCoverage);
        let mut schema_jobs: Vec<Job> = schema_jobs.into_iter().filter(&open).collect();
        let mut rebuild_jobs: Vec<Job> = rebuild_jobs.into_iter().filter(&open).collect();
        let mut info = WorkspaceTests::default();
        if schema_jobs.is_empty() && rebuild_jobs.is_empty() {
            return Ok((info, None));
        }
        self.progress("building the tests of the workspace");
        let ws_pkgs = self.target_state.package_and_dependents();
        self.target_state
            .switch(BuildKind::Clean, &ws_pkgs, "clean-for-ws-clean")?;
        let select = workspace_select();
        let clean_tree = TestTree {
            select: &select,
            ..phase.clean
        };
        let build_start = Instant::now();
        let clean_meta = prepare_or_error(clean_tree, "workspace-clean")?;
        let rebuild_limit = rebuild_limit(build_start.elapsed()).max(phase.rebuild_limit);
        let spec = RunSpec {
            label: "workspace-clean".to_owned(),
            limit: WORKSPACE_BASELINE_LIMIT,
            ..RunSpec::new(self.options.jobs)
        };
        self.progress("running the baseline of the workspace");
        let clean = self.baseline_with(clean_tree, &clean_meta, &spec)?;
        info.failures = failures(&clean).into_iter().collect();
        if clean.nextest.pass + clean.doc.pass == 0 {
            // No test of the workspace passes, so the package result stays.
            info.elapsed_ms = millis(start.elapsed());
            return Ok((info, None));
        }
        let no_tests = BTreeSet::new();
        phase.rebuild_limit = rebuild_limit;
        let mut clean_setup =
            self.clean_setup(clean_tree, clean_meta, &clean, &no_tests, rebuild_limit)?;
        clean_setup.order = None;
        clean_setup.retry_a_pass = false;
        let schema_tree = TestTree {
            select: &select,
            ..phase.schema
        };
        let schema_compiled = if phase.stage.writer.is_some() && !schema_jobs.is_empty() {
            self.target_state
                .switch(BuildKind::Schema, &ws_pkgs, "clean-for-ws-schema")?;
            let start = schema_jobs.iter().map(|job| job.planned.id).collect();
            let kept = self.workspace_schema(phase.stage, schema_tree, start)?;
            for mut job in schema_jobs.extract_if(.., |job| !kept.contains(&job.planned.id)) {
                // A schema that never compiled leaves mutants that broke nothing.
                let removed = !phase.stage.kept.contains(&job.planned.id);
                phase.stage.info.moved_to_rebuild += usize::from(!removed);
                for row in [&mut job.planned.row, &mut rows[job.row]] {
                    row.tier = Tier::Rebuild;
                    row.removed_from_schema = removed;
                }
                rebuild_jobs.push(job);
            }
            !kept.is_empty()
        } else {
            false
        };
        let schema_part = if schema_compiled {
            let meta = prepare_or_error(schema_tree, "workspace-schema")?;
            let spec = RunSpec {
                label: "workspace-schema".to_owned(),
                ..spec
            };
            let run = self.baseline_with(schema_tree, &meta, &spec)?;
            let mut setup = self.schema_tier(schema_tree, meta, &clean, &run, &no_tests)?;
            setup.order = None;
            setup.retry_a_pass = false;
            Some((setup, run))
        } else {
            None
        };
        let (schema_jobs, rebuild_jobs) = self.move_jobs_of_lost_tests(
            (schema_jobs, rebuild_jobs),
            schema_part.as_ref().map(|(_, run)| (&clean, run)),
            None,
            rows,
            &mut phase.stage.info,
        );
        let checking = RunState {
            selector: None,
            // A compile error needs no test, so a later run can read it.
            journal: phase.journal,
            typecheck: phase.typecheck,
        };
        let trees = selections(phase.clean, &select);
        let (schema_jobs, stopped) =
            self.check_before_tests(schema_jobs, &clean_setup, &trees, checking, rows)?;
        if stopped.is_some() {
            info.elapsed_ms = millis(start.elapsed());
            return Ok((info, stopped));
        }
        let setups = (schema_part.as_ref().map(|(setup, _)| setup), &clean_setup);
        let stopped = self.run_open_jobs(&schema_jobs, &rebuild_jobs, setups, rows, &mut info)?;
        info.elapsed_ms = millis(start.elapsed());
        Ok((info, stopped))
    }

    /// Runs the jobs against the tests of the workspace and counts the results. A job
    /// that a stop leaves out keeps the row of the package tests.
    fn run_open_jobs(
        &self,
        schema_jobs: &[Job],
        rebuild_jobs: &[Job],
        (schema_setup, clean_setup): (Option<&TierRun<'_>>, &TierRun<'_>),
        rows: &mut [MutantRow],
        info: &mut WorkspaceTests,
    ) -> io::Result<Option<StopReason>> {
        let before = rows.to_vec();
        // A job that a stop leaves out stays `pending` and gets its package row back.
        for job in schema_jobs.iter().chain(rebuild_jobs) {
            rows[job.row].status = Status::Pending;
        }
        let state = RunState {
            selector: None,
            journal: None,
            typecheck: None,
        };
        let mut stopped = match schema_setup {
            Some(setup) => self.run_schema_jobs(schema_jobs, setup, state, rows)?,
            None => None,
        };
        if stopped.is_none() {
            stopped = self.run_rebuild_jobs(rebuild_jobs, clean_setup, state, rows)?;
        }
        for job in schema_jobs.iter().chain(rebuild_jobs) {
            let (row, package_row) = (&mut rows[job.row], &before[job.row]);
            if row.status == Status::Pending {
                row.clone_from(package_row);
                continue;
            }
            row.tests_run += package_row.tests_run;
            row.doctests_run += package_row.doctests_run;
            row.duration_ms += package_row.duration_ms;
            info.mutants_run += 1;
            if matches!(row.status, Status::Killed | Status::Timeout) {
                info.detected += 1;
            }
        }
        Ok(stopped)
    }
}
