//! The run of the remaining mutants against the tests of each workspace member.

use std::collections::BTreeSet;
use std::io;
use std::time::{Duration, Instant};

use super::{Engine, Job, NO_TEST, RunState, baseline_with, rebuild_limit};
use crate::mutation::errors::detail;
use crate::mutation::report::{MutantRow, SchemaInfo, StopReason, WorkspaceTests};
use crate::mutation::run::millis;
use crate::mutation::status::Status;
use crate::mutation::target_cache::BuildKind;
use crate::mutation::testrun::{BuildMeta, RunSpec, TestTree, failures, prepare};

/// The time limit of one baseline suite of the whole workspace.
const WORKSPACE_BASELINE_LIMIT: Duration = Duration::from_hours(2);

/// The trees of the run against the tests of the workspace.
pub(super) struct WorkspacePhase<'a> {
    pub(super) schema: TestTree<'a>,
    pub(super) clean: TestTree<'a>,
    pub(super) schema_compiled: bool,
    pub(super) rebuild_limit: Duration,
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
        phase: &WorkspacePhase<'_>,
        (schema_jobs, rebuild_jobs): (Vec<Job>, Vec<Job>),
        rows: &mut [MutantRow],
    ) -> io::Result<(WorkspaceTests, Option<StopReason>)> {
        let start = Instant::now();
        let open = |job: &Job| {
            let row = &rows[job.row];
            matches!(row.status, Status::Survived)
                || (row.status == Status::NoCoverage && row.reason.as_deref() == Some(NO_TEST))
        };
        let schema_jobs: Vec<Job> = schema_jobs.into_iter().filter(&open).collect();
        let rebuild_jobs: Vec<Job> = rebuild_jobs.into_iter().filter(&open).collect();
        let mut info = WorkspaceTests::default();
        if schema_jobs.is_empty() && rebuild_jobs.is_empty() {
            return Ok((info, None));
        }
        self.progress("building the tests of the workspace");
        let ws_pkgs = self.target_state.package_and_dependents();
        self.target_state
            .switch(BuildKind::Clean, &ws_pkgs, "clean-for-ws-clean")?;
        let select = ["--workspace".to_owned()];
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
        let clean = baseline_with(clean_tree, &clean_meta, &spec)?;
        info.failures = failures(&clean).into_iter().collect();
        let no_tests = BTreeSet::new();
        let mut clean_setup =
            self.clean_setup(clean_tree, clean_meta, &clean, &no_tests, rebuild_limit)?;
        clean_setup.order = None;
        clean_setup.retry_a_pass = false;
        let schema_tree = TestTree {
            select: &select,
            ..phase.schema
        };
        let schema_part = if phase.schema_compiled && !schema_jobs.is_empty() {
            self.target_state
                .switch(BuildKind::Schema, &ws_pkgs, "clean-for-ws-schema")?;
            let meta = prepare_or_error(schema_tree, "workspace-schema")?;
            let spec = RunSpec {
                label: "workspace-schema".to_owned(),
                ..spec
            };
            let run = baseline_with(schema_tree, &meta, &spec)?;
            let mut setup = self.schema_tier(schema_tree, meta, &clean, &run, &no_tests)?;
            setup.order = None;
            setup.retry_a_pass = false;
            Some((setup, run))
        } else {
            None
        };
        let mut unused = SchemaInfo::default();
        let (schema_jobs, rebuild_jobs) = self.move_jobs_of_lost_tests(
            (schema_jobs, rebuild_jobs),
            schema_part.as_ref().map(|(_, run)| (&clean, run)),
            None,
            rows,
            &mut unused,
        );
        let before = rows.to_vec();
        // A job that a stop leaves out stays `pending` and gets its package row back.
        for job in schema_jobs.iter().chain(&rebuild_jobs) {
            rows[job.row].status = Status::Pending;
        }
        let state = RunState {
            selector: None,
            journal: None,
        };
        let mut stopped = match &schema_part {
            Some((setup, _)) => self.run_schema_jobs(&schema_jobs, setup, state, rows)?,
            None => None,
        };
        if stopped.is_none() {
            stopped = self.run_rebuild_jobs(&rebuild_jobs, &clean_setup, state, rows)?;
        }
        for job in schema_jobs.iter().chain(&rebuild_jobs) {
            let (row, package_row) = (&mut rows[job.row], &before[job.row]);
            if row.status == Status::Pending {
                row.clone_from(package_row);
                continue;
            }
            row.tests_run += package_row.tests_run;
            info.mutants_run += 1;
            if matches!(row.status, Status::Killed | Status::Timeout) {
                info.detected += 1;
            }
        }
        info.elapsed_ms = millis(start.elapsed());
        Ok((info, stopped))
    }
}
