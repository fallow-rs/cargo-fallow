//! The report of the `mutants` command.

use std::collections::BTreeMap;

use fallow_report_protocol::{GateFile, GateOutcome, GateStatus};
use serde::Serialize;

use crate::mutation::equivalent::{Reason, SkippedMutant};
use crate::mutation::kill_matrix::KillMatrix;
use crate::mutation::removal::{RoundRecord, Via};
use crate::mutation::run::TypecheckMode;
use crate::mutation::status::{Status, Tier, score};
use crate::mutation::testrun::TestRun;
use crate::report::RustGateName;

/// The `kind` of a run report.
pub const KIND: &str = "mutation";
/// The `kind` of an inspect report.
pub const INSPECT_KIND: &str = "mutation-inspect";
/// The `language` of each report.
pub const LANGUAGE: &str = "rust";

/// One mutant in the report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct MutantRow {
    /// The stable id: 16 hexadecimal digits.
    pub id: String,
    /// The tier that ran the mutant.
    pub tier: Tier,
    /// The operator name.
    pub operator: &'static str,
    /// The file, relative to the workspace root.
    pub file: String,
    /// The items around the mutant in its file, outermost first: inline modules, traits,
    /// impl blocks and functions, for example `impl Clock for Fake/fn now` or
    /// `impl Fake/fn new`. Empty outside these items. Each run writes the field.
    /// `--from-report` leaves it out when the saved report does not have it.
    #[schemars(skip_serializing_if = "String::is_empty")]
    pub item: String,
    /// The line in the original file, from 1.
    pub line: usize,
    /// The column in the original file, from 1, in bytes.
    pub column: usize,
    /// The start of the original text.
    pub original: String,
    /// The replacement text.
    pub replacement: String,
    /// The status.
    pub status: Status,
    /// The reason of a status without a test result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The first test that failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub killed_by: Option<String>,
    /// Each test that kills the mutant. Only a `--kill-matrix` run fills it: a run
    /// without the flag stops at the first failure.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub killers: Vec<String>,
    /// True when the mutant got a second run.
    pub retried: bool,
    /// True when the mutant broke the schema, so the removal loop removed it.
    pub removed_from_schema: bool,
    /// True when a `cfg` attribute is on an enclosing item.
    pub under_cfg: bool,
    /// The wall time of the runs, in milliseconds.
    pub duration_ms: u64,
    /// The nextest tests that gave a result with this mutant, over all runs.
    pub tests_run: u64,
    /// The doctests that gave a result with this mutant, over all runs.
    pub doctests_run: u64,
    /// True when the coverage map has no data on the lines of this mutant, so the
    /// mutant ran each test.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_line_data: bool,
    /// True when no test executes the mutant and `--allow-no-coverage` names it, so
    /// the `uncovered-mutants` gate does not count it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub accepted: bool,
    /// The tests that ran with an undecided mutant (a timeout, a runtime error, a
    /// flaky result), or that the coverage map selects for an excluded mutant, as
    /// `killed_by` names them, for the kill matrix. `None` when each nextest test
    /// ran or would run, or the mutant comes from the journal.
    #[serde(skip)]
    pub covering: Option<Vec<String>>,
    /// Tests known to cover this mutant site when it survived or had no coverage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covering_tests: Vec<String>,
    /// Verdict applied from `--verdicts`, if this mutant was dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<crate::mutation::verdicts::AppliedVerdict>,
    /// The read-only next steps. The tool never writes a test or changes code, so
    /// no action can be applied automatically.
    pub actions: Vec<Action>,
}

/// A read-only next step for one mutant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(rename = "MutantAction")]
pub struct Action {
    /// The kind of the step.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// Always false.
    pub auto_fixable: bool,
    /// What the step shows.
    pub description: &'static str,
    /// The command of the step.
    pub command: String,
}

/// The kind of the only action.
const INSPECT_ACTION: &str = "inspect-mutant";

/// The actions of a mutant with this status. `inspect` is the command that shows
/// one mutant, without the id.
pub fn actions_for(row: &MutantRow, inspect: &str) -> Vec<Action> {
    let description = match row.status {
        // A survivor with a reason had a failed test that passed one at a time.
        Status::Survived if row.reason.is_some() => {
            "A test failed with this change, and each test passed one at a time. \
             Inspect the change and the tests that execute it."
        }
        Status::Survived => {
            "Each test passed with this change. Inspect the change and the tests that execute it."
        }
        Status::NoCoverage => {
            "No test can see this change. Inspect the change and the coverage of its lines."
        }
        Status::Flaky => {
            "Two runs of this change disagree. Inspect the change and the tests that execute it."
        }
        Status::Killed
        | Status::Timeout
        | Status::CompileError
        | Status::RuntimeError
        | Status::Pending
        | Status::Excluded => return Vec::new(),
    };
    vec![Action {
        kind: INSPECT_ACTION,
        auto_fixable: false,
        description,
        command: format!("{inspect} {}", row.id),
    }]
}

/// The reason of a row with the status `excluded`.
pub const EXCLUDED_REASON: &str = "`--exclude` names this mutant";

/// Gives the row the status `excluded`, with no test result, when `ids` holds its
/// id. Returns whether it did.
pub fn exclude(ids: &[String], row: &mut MutantRow) -> bool {
    if !ids.contains(&row.id) {
        return false;
    }
    row.status = Status::Excluded;
    row.reason = Some(EXCLUDED_REASON.to_owned());
    true
}

/// The SARIF message of a survivor.
pub fn survivor_message(row: &MutantRow) -> String {
    let change = format!(
        "`{}` became `{}` ({})",
        row.original, row.replacement, row.operator
    );
    match &row.reason {
        Some(reason) => format!("Each test passed one at a time when {change}: {reason}."),
        None => format!("Each test passed when {change}."),
    }
}

/// The outcome of the `surviving-mutants` gate. A run with no survivor and no
/// result for some mutant gets `warn`, not `pass`, because the gate did not judge
/// those mutants.
pub fn survivor_gate(rows: &[MutantRow], no_run: bool, enforced: bool) -> GateOutcome {
    row_gate(rows, no_run, enforced, |row| row.status == Status::Survived)
}

/// The gate flags of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GateFlags {
    /// True when a survivor fails the run.
    pub survivors: bool,
    /// True when a mutant with `timeout` fails the run.
    pub timeout: bool,
    /// True when a mutant with `no_coverage` fails the run.
    pub no_coverage: bool,
    /// The ids of the mutants that can have `no_coverage`.
    pub allowed_no_coverage: Vec<String>,
    /// True when no gate fails the run.
    pub report_only: bool,
}

impl GateFlags {
    /// Marks a mutant that no test executes when `--allow-no-coverage` names it, so
    /// that the report shows which mutants the gate does not count.
    pub fn accept(&self, row: &mut MutantRow) {
        row.accepted =
            row.status == Status::NoCoverage && self.allowed_no_coverage.contains(&row.id);
    }

    /// The outcome of each gate. The survivor gate is always in the report. A flag
    /// adds each other gate. Call `accept` on each row first.
    pub fn outcomes(
        &self,
        rows: &[MutantRow],
        no_run: bool,
    ) -> BTreeMap<RustGateName, GateOutcome> {
        let enforced = !self.report_only;
        let mut gates = BTreeMap::from([(
            RustGateName::SurvivingMutants,
            survivor_gate(rows, no_run, self.survivors),
        )]);
        if self.timeout {
            let gate = row_gate(rows, no_run, enforced, |row| row.status == Status::Timeout);
            gates.insert(RustGateName::TimedOutMutants, gate);
        }
        if self.no_coverage {
            let gate = row_gate(rows, no_run, enforced, |row| {
                row.status == Status::NoCoverage && !row.accepted
            });
            gates.insert(RustGateName::UncoveredMutants, gate);
        }
        gates
    }
}

/// The outcome of a gate that counts the rows that `fails` selects, by file.
fn row_gate(
    rows: &[MutantRow],
    no_run: bool,
    enforced: bool,
    fails: impl Fn(&MutantRow) -> bool,
) -> GateOutcome {
    let mut per_file: BTreeMap<&str, u32> = BTreeMap::new();
    let mut undecided = false;
    for row in rows {
        if fails(row) {
            *per_file.entry(&row.file).or_default() += 1;
        }
        undecided |= matches!(row.status, Status::Pending | Status::RuntimeError);
    }
    let observed: u32 = per_file.values().sum();
    let status = if no_run {
        GateStatus::Skipped
    } else if observed > 0 {
        GateStatus::Fail
    } else if undecided {
        GateStatus::Warn
    } else {
        GateStatus::Pass
    };
    let mut outcome = GateOutcome::measured(status, enforced, f64::from(observed), 0.0);
    outcome.files = per_file
        .into_iter()
        .map(|(path, error_count)| GateFile {
            path: path.to_owned(),
            error_count,
            panicked: false,
            reason: None,
        })
        .collect();
    outcome
}

/// The count of each status.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
#[schemars(rename = "MutantsSummary")]
pub struct Summary {
    /// All mutants.
    pub total: usize,
    /// See [`Status::Killed`].
    pub killed: usize,
    /// See [`Status::Survived`].
    pub survived: usize,
    /// See [`Status::Timeout`].
    pub timeout: usize,
    /// See [`Status::Flaky`].
    pub flaky: usize,
    /// See [`Status::NoCoverage`].
    pub no_coverage: usize,
    /// See [`Status::CompileError`].
    pub compile_error: usize,
    /// See [`Status::RuntimeError`].
    pub runtime_error: usize,
    /// See [`Status::Pending`].
    pub pending: usize,
    /// See [`Status::Excluded`].
    pub excluded: usize,
    /// Detected mutants in percent, or `None` with no test result.
    pub score: Option<f64>,
    /// With `--list --skipped`: the number of mutants of each skip reason. `total`
    /// does not count them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_by_reason: Option<BTreeMap<Reason, usize>>,
}

impl Summary {
    /// Counts the rows.
    pub fn of(rows: &[MutantRow]) -> Self {
        let mut summary = Self {
            total: rows.len(),
            ..Self::default()
        };
        for row in rows {
            let count = match row.status {
                Status::Killed => &mut summary.killed,
                Status::Survived => &mut summary.survived,
                Status::Timeout => &mut summary.timeout,
                Status::Flaky => &mut summary.flaky,
                Status::NoCoverage => &mut summary.no_coverage,
                Status::CompileError => &mut summary.compile_error,
                Status::RuntimeError => &mut summary.runtime_error,
                Status::Pending => &mut summary.pending,
                Status::Excluded => &mut summary.excluded,
            };
            *count += 1;
        }
        summary.score = score(summary.killed, summary.timeout, summary.survived);
        summary
    }
}

/// The time limit of each suite, in milliseconds.
#[derive(Debug, Clone, Copy, Default, Serialize, schemars::JsonSchema)]
pub struct Timeouts {
    /// A nextest run of a schema mutant.
    pub schema_nextest: u64,
    /// A doctest run of a schema mutant.
    pub schema_doc: u64,
    /// A nextest run of a rebuild mutant.
    pub rebuild_nextest: u64,
    /// A doctest run of a rebuild mutant.
    pub rebuild_doc: u64,
}

/// The baseline part of the report.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct Baseline {
    /// The run on the unmodified copy.
    pub clean: Option<TestRun>,
    /// The run on the schema build with no active mutant.
    pub schema: Option<TestRun>,
    /// The tests that fail on the unmodified copy. They decide no mutant.
    pub failures: Vec<String>,
    /// The tests that pass on the unmodified copy and fail on the schema build.
    /// They decide no schema mutant.
    pub regressions: Vec<String>,
    /// True when both runs completed and `regressions` is empty.
    pub tests_pass_with_schema: bool,
    /// The time limits from these runs.
    pub timeout_ms: Timeouts,
}

/// The result of the schema build.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SchemaStatus {
    /// The schema compiles.
    Compiled,
    /// The schema did not compile within the round cap.
    NeverCompiled,
    /// The crate has no site.
    NoSites,
    /// The command did not select this tier.
    #[default]
    NotRun,
}

/// One mutant that the removal loop removed.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct RemovedMutant {
    /// The id.
    pub id: String,
    /// The file.
    pub file: String,
    /// The line.
    pub line: usize,
    /// The replacement.
    pub replacement: String,
    /// The compile round.
    pub round: u32,
    /// How the loop found the mutant.
    pub how: Via,
    /// The compiler error code.
    pub code: Option<String>,
    /// The compiler message.
    pub message: String,
}

/// One compiler error, without its spans.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ErrorSummary {
    /// The error code.
    pub code: Option<String>,
    /// The first line of the message.
    pub message: String,
}

/// The schema part of the report.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct SchemaInfo {
    /// The result of the build.
    pub status: SchemaStatus,
    /// The mutants that ran as a rebuild, because the schema build changes the result
    /// of a test that can see them, or because the schema never compiled in the build
    /// of the workspace.
    pub moved_to_rebuild: usize,
    /// The compile rounds, or -1 when the schema never compiled.
    pub rounds: i64,
    /// The size of the source files.
    pub source_bytes: usize,
    /// The size of the schema files in the build of the package.
    pub schema_bytes: usize,
    /// The mutants that the walk found.
    pub candidates: usize,
    /// The mutants in the final schema.
    pub kept: usize,
    /// The kept mutants under a `cfg` attribute.
    pub kept_under_cfg: usize,
    /// The kept mutants that a build reads, from the probe builds. With
    /// `--test-workspace`, the build of the workspace also counts.
    pub kept_compile_checked: usize,
    /// False when a probe build had another error, so the probe proves nothing.
    /// Then each mutant runs, and a survivor can be code that no build reads.
    pub probe_verified: bool,
    /// The removed mutants.
    pub removed: Vec<RemovedMutant>,
    /// One record for each compile round. With `--test-workspace`, the rounds of the
    /// workspace build come after the rounds of the package build.
    pub round_log: Vec<RoundRecord>,
    /// The errors of the last failed round.
    pub last_errors: Vec<ErrorSummary>,
}

/// The rebuild part of the report.
#[derive(Debug, Clone, Copy, Default, Serialize, schemars::JsonSchema)]
pub struct RebuildInfo {
    /// The mutants that the walk found.
    pub candidates: usize,
    /// The functions with a return type that has no known replacement.
    pub unknown_return_types: u32,
    /// False when a probe build had another error, so the probe proves nothing.
    pub probe_verified: bool,
}

/// A file that the walk reached but cannot use.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct FileSkip {
    /// The path.
    pub path: String,
    /// The reason.
    pub reason: String,
}

/// What the run does not cover. A score says nothing about this code.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct Gaps {
    /// The source files with a mutant.
    pub files: usize,
    /// The files that the walk reached but cannot use.
    pub files_skipped: Vec<FileSkip>,
    /// The `.rs` files that no `mod` declaration reached: for example a file of a
    /// macro-declared module, a test-only file or an unused file.
    pub unreached_src_files: u32,
    /// Operator tokens in macro arguments and macro bodies.
    pub macro_tokens: u32,
    /// Schema operators in constant contexts and patterns.
    pub const_context: u32,
    /// Schema operators in `let` chains.
    pub let_chain: u32,
    /// Operators in test code.
    pub test_code: u32,
    /// The mutants that the run left out, because the syntax proves that they cannot
    /// change a result. A replacement that is already the body of the function does not
    /// count. `--list --skipped` shows both. Absent when there is none.
    #[serde(skip_serializing_if = "is_zero")]
    pub equivalent: usize,
    /// The features of this run. Other feature sets are not compiled.
    pub features: &'static str,
    /// True when the doctests ran for the survivors.
    pub doctests: bool,
    /// The workspace members that depend on the package and whose tests did not run.
    /// `--test-workspace` runs them.
    pub untested_dependents: Vec<String>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes the field by reference"
)]
const fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// The run of the survivors against the tests of each workspace member.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct WorkspaceTests {
    /// The mutants that ran these tests.
    pub mutants_run: usize,
    /// The mutants that these tests detected.
    pub detected: usize,
    /// The time of this stage in milliseconds.
    pub elapsed_ms: u64,
    /// The tests that fail with no mutant in the workspace run.
    pub failures: Vec<String>,
}

/// The result of `--typecheck`: the schema mutants that `cargo check` compiled alone.
#[derive(Debug, Clone, Copy, Serialize, schemars::JsonSchema)]
pub struct TypecheckInfo {
    /// The mutants that the flag selects.
    pub mode: TypecheckMode,
    /// True when each selected mutant has an answer.
    pub completed: bool,
    /// The mutants with an answer.
    pub checked: usize,
    /// The mutants that do not compile alone. They have the status `compile_error`.
    pub compile_errors: usize,
    /// The part of `compile_errors` that the run found before a test ran.
    pub compile_errors_before_tests: usize,
    /// The mutants with no answer, for example after a time limit. They keep the
    /// status of their tests.
    pub unchecked: usize,
}

impl TypecheckInfo {
    /// The result before the first check.
    pub const fn new(mode: TypecheckMode) -> Self {
        Self {
            mode,
            completed: false,
            checked: 0,
            compile_errors: 0,
            compile_errors_before_tests: 0,
            unchecked: 0,
        }
    }
}

/// Where the coverage map of a run comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MapSource {
    /// The run has no map, so each mutant runs each test.
    #[default]
    None,
    /// The run built the map.
    Built,
    /// The run read the map from the cache.
    Cached,
}

/// The test selection part of the report.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct SelectionInfo {
    /// True when a coverage map selects the tests of each mutant.
    pub enabled: bool,
    /// Where the map comes from.
    pub map: MapSource,
    /// The time to build the map, in milliseconds. A cached map has 0.
    pub map_ms: u64,
    /// The tests with data in the map.
    pub tests_mapped: usize,
    /// The tests with no usable data. Each mutant runs these tests.
    pub tests_unmapped: Vec<String>,
    /// The tests that fail when they run alone with no mutant. They decide nothing.
    pub tests_fail_alone: Vec<String>,
    /// The tests with data in the map, as the map names them. Only the kill matrix
    /// reads them, so the report does not have them.
    #[serde(skip)]
    #[schemars(skip)]
    pub mapped_tests: Vec<String>,
    /// The mutants with no coverage data on their lines, so they ran each test.
    pub mutants_without_line_data: usize,
    /// The mutants that the journal gave. The package tests did not run again for
    /// these mutants.
    pub resumed: usize,
    /// The sum of `tests_run` over the mutants.
    pub tests_run: u64,
    /// The sum of `doctests_run` over the mutants.
    pub doctests_run: u64,
    /// The own lines of each test of the map, with `--kill-matrix`. Only the kill
    /// matrix reads them, so the report has them there.
    #[serde(skip)]
    #[schemars(skip)]
    pub own_lines: BTreeMap<String, u32>,
}

/// The guard part of the report.
#[derive(Debug, Clone, Copy, Serialize, schemars::JsonSchema)]
pub struct GuardInfo {
    /// False only with `--no-memory-guard`.
    pub enabled: bool,
    /// The limit for one test process.
    pub memory_limit_mib: u64,
    /// The floor of the free memory.
    pub low_memory_percent: u32,
    /// The process trees that the guard killed.
    pub kills: u32,
    /// The parallel jobs.
    pub jobs: usize,
}

/// Why a run stopped before its last mutant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The time budget ended.
    TimeBudget,
    /// The free memory stayed under the floor.
    LowMemory,
}

/// The diff of an `--in-diff` run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DiffInfo {
    /// The ref of the flag.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The commit that the working tree is compared with: the fork point of the
    /// ref and `HEAD`.
    pub base: String,
    /// The files with a changed line.
    pub changed_files: usize,
    /// The mutants that the run left out, because no line of the mutant changed.
    pub mutants_outside: usize,
}

/// The report of one run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "MutantsReport")]
pub struct Report {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the report shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `mutants`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The package.
    pub package: String,
    /// The package version.
    pub package_version: String,
    /// The number of surviving mutants.
    pub total_issues: usize,
    /// The count of each status.
    pub summary: Summary,
    /// The gate outcomes, keyed by gate name.
    pub gate_outcomes: BTreeMap<RustGateName, GateOutcome>,
    /// The diff of an `--in-diff` run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_diff: Option<DiffInfo>,
    /// Why the run stopped before its last mutant.
    pub stopped_by: Option<StopReason>,
    /// The wall time of the run.
    pub elapsed_ms: u64,
    /// The baseline runs.
    pub baseline: Baseline,
    /// The schema tier.
    pub schema: SchemaInfo,
    /// The rebuild tier.
    pub rebuild: RebuildInfo,
    /// What the run does not cover.
    pub gaps: Gaps,
    /// The test selection.
    pub selection: SelectionInfo,
    /// The run of the survivors against the tests of the workspace.
    pub workspace_tests: Option<WorkspaceTests>,
    /// The result of `--typecheck`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typecheck: Option<TypecheckInfo>,
    /// The memory guard.
    pub guard: GuardInfo,
    /// The kill matrix of a `--kill-matrix` run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kill_matrix: Option<KillMatrix>,
    /// With `--list --skipped`: the mutants that the run left out, because they
    /// cannot change a result, by file and offset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Vec<SkippedMutant>>,
    /// Each mutant, by tier, file and offset.
    pub mutants: Vec<MutantRow>,
}

impl Report {
    /// True when the machine stopped the run, no enforced gate failed, and an
    /// enforced gate did not judge each mutant. The run then has no verdict that a
    /// person chose to accept, so it is an execution error. A gate that failed is a
    /// verdict, and the report must show it.
    pub fn gate_has_no_verdict(&self) -> bool {
        self.stopped_by == Some(StopReason::LowMemory)
            && !self.gate_outcomes.values().any(GateOutcome::fails_run)
            && self
                .gate_outcomes
                .values()
                .any(|gate| gate.enforced && gate.status == GateStatus::Warn)
    }
}

/// How the coverage map sees the lines of one mutant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoverageState {
    /// The listed tests execute a line of the mutant.
    Covered,
    /// The map has data on the lines, and no test executes them.
    NotCovered,
    /// The map has no data on the lines, so a run has each test.
    NoLineData,
    /// The mutant is in a constant context. The compiler can evaluate such code, so
    /// the map says nothing about it, and a run has each test.
    ConstantContext,
}

/// The mutant of an inspect report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct InspectedMutant {
    /// The stable id.
    pub id: String,
    /// The tier of the mutant. A schema mutant can move to the rebuild tier in a run
    /// when it breaks the schema build.
    pub tier: Tier,
    /// The operator name.
    pub operator: &'static str,
    /// The file, relative to the workspace root.
    pub file: String,
    /// The line, from 1.
    pub line: usize,
    /// The column, from 1, in bytes.
    pub column: usize,
    /// The replacement text.
    pub replacement: String,
    /// The whole lines of the mutant in the source.
    pub before: String,
    /// The same lines with the mutant applied.
    pub after: String,
    /// True when a `cfg` attribute is on an enclosing item.
    pub under_cfg: bool,
}

/// The coverage part of an inspect report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct InspectCoverage {
    /// Where the map comes from.
    pub map: MapSource,
    /// How the map sees the lines of the mutant.
    pub state: CoverageState,
    /// The tests that execute a line of the mutant, sorted by name.
    pub tests: Vec<String>,
    /// The tests with no usable data, sorted by name. A run has these tests for each
    /// mutant.
    pub tests_without_data: Vec<String>,
}

/// The report of `--inspect`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct InspectReport {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the report shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `mutation-inspect`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The package.
    pub package: String,
    /// The mutant.
    pub mutant: InspectedMutant,
    /// The tests of the mutant.
    pub coverage: InspectCoverage,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mutation::status::RETRY_PASSED_ALONE;

    fn row(file: &str, status: Status) -> MutantRow {
        MutantRow {
            id: "0000000000000001".to_owned(),
            tier: Tier::Schema,
            operator: "o",
            file: file.to_owned(),
            item: String::new(),
            line: 1,
            column: 1,
            original: "a".to_owned(),
            replacement: "b".to_owned(),
            status,
            reason: None,
            killed_by: None,
            killers: Vec::new(),
            retried: false,
            removed_from_schema: false,
            under_cfg: false,
            duration_ms: 0,
            tests_run: 0,
            doctests_run: 0,
            no_line_data: false,
            accepted: false,
            covering: None,
            covering_tests: Vec::new(),
            verdict: None,
            actions: Vec::new(),
        }
    }

    #[test]
    fn an_excluded_row_counts_for_no_gate_and_has_no_action() {
        let mut excluded = row("a.rs", Status::Pending);
        excluded.id = "00000000000000ab".to_owned();
        let mut other = row("a.rs", Status::Survived);
        let ids = ["00000000000000ab".to_owned()];
        assert!(exclude(&ids, &mut excluded));
        assert!(!exclude(&ids, &mut other));
        assert_eq!(excluded.status, Status::Excluded);
        assert_eq!(excluded.reason.as_deref(), Some(EXCLUDED_REASON));
        assert_eq!(other.status, Status::Survived);
        assert!(actions_for(&excluded, "inspect").is_empty());
        let summary = Summary::of(&[excluded.clone(), other]);
        assert_eq!(
            (summary.total, summary.excluded, summary.survived),
            (2, 1, 1)
        );
        let gate = survivor_gate(&[excluded], false, true);
        assert_eq!(gate.status, GateStatus::Pass);
    }

    #[test]
    fn a_survivor_after_a_failed_test_does_not_say_that_each_test_passed() {
        let mut survivor = row("a.rs", Status::Survived);
        let plain = &actions_for(&survivor, "inspect")[0].description;
        assert!(plain.starts_with("Each test passed with this change."));
        assert_eq!(
            survivor_message(&survivor),
            "Each test passed when `a` became `b` (o)."
        );
        survivor.reason = Some(RETRY_PASSED_ALONE.to_owned());
        let after_failure = &actions_for(&survivor, "inspect")[0].description;
        assert!(after_failure.starts_with("A test failed with this change"));
        assert_eq!(
            survivor_message(&survivor),
            format!(
                "Each test passed one at a time when `a` became `b` (o): {RETRY_PASSED_ALONE}."
            )
        );
    }

    fn status_of(statuses: &[Status]) -> GateStatus {
        let rows: Vec<MutantRow> = statuses.iter().map(|s| row("a.rs", *s)).collect();
        survivor_gate(&rows, false, true).status
    }

    #[test]
    fn the_gate_counts_only_survivors_and_warns_on_a_mutant_with_no_result() {
        assert_eq!(status_of(&[]), GateStatus::Pass);
        assert_eq!(status_of(&[Status::Killed]), GateStatus::Pass);
        assert_eq!(status_of(&[Status::NoCoverage]), GateStatus::Pass);
        assert_eq!(status_of(&[Status::Flaky]), GateStatus::Pass);
        assert_eq!(status_of(&[Status::Pending]), GateStatus::Warn);
        assert_eq!(status_of(&[Status::RuntimeError]), GateStatus::Warn);
        let both = [Status::Pending, Status::Survived];
        assert_eq!(status_of(&both), GateStatus::Fail);
    }

    #[test]
    fn a_flag_adds_a_gate_and_an_allowed_mutant_does_not_fail_it() {
        let flags = GateFlags {
            timeout: true,
            no_coverage: true,
            allowed_no_coverage: vec!["00000000000000ab".to_owned()],
            ..GateFlags::default()
        };
        let mut allowed = row("a.rs", Status::NoCoverage);
        allowed.id = "00000000000000ab".to_owned();
        let mut rows = [
            allowed,
            row("b.rs", Status::NoCoverage),
            row("c.rs", Status::Timeout),
        ];
        for row in &mut rows {
            flags.accept(row);
        }
        let gates = flags.outcomes(&rows, false);
        for (name, file) in [
            (RustGateName::UncoveredMutants, "b.rs"),
            (RustGateName::TimedOutMutants, "c.rs"),
        ] {
            let gate = &gates[&name];
            assert!(gate.fails_run(), "{name:?}");
            assert!(gate.files.iter().map(|f| &f.path).eq([file]), "{name:?}");
        }
        assert_eq!(GateFlags::default().outcomes(&rows, false).len(), 1);
    }

    #[test]
    fn the_gate_names_each_file_once_with_its_count() {
        let rows = [
            row("b.rs", Status::Survived),
            row("a.rs", Status::Survived),
            row("b.rs", Status::Survived),
            row("c.rs", Status::Killed),
        ];
        let gate = survivor_gate(&rows, false, false);
        assert!(!gate.fails_run());
        assert_eq!(gate.observed, Some(3.0));
        let files: Vec<(&str, u32)> = gate
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.error_count))
            .collect();
        assert_eq!(files, [("a.rs", 1), ("b.rs", 2)]);
    }

    #[test]
    fn an_enforced_gate_has_no_verdict_after_a_low_memory_stop() {
        let verdict = |statuses: &[GateStatus], enforced: bool, stop: Option<StopReason>| {
            let gate = |status: &GateStatus| GateOutcome::measured(*status, enforced, 0.0, 0.0);
            let gates = RustGateName::ALL
                .into_iter()
                .zip(statuses.iter().map(gate))
                .collect();
            let report = Report {
                workspace_tests: None,
                typecheck: None,
                protocol_version: crate::report::PROTOCOL_VERSION,
                schema_version: 1,
                version: "0",
                kind: KIND,
                language: LANGUAGE,
                package: String::new(),
                package_version: String::new(),
                total_issues: 0,
                summary: Summary::default(),
                gate_outcomes: gates,
                in_diff: None,
                stopped_by: stop,
                elapsed_ms: 0,
                baseline: Baseline::default(),
                schema: SchemaInfo::default(),
                rebuild: RebuildInfo::default(),
                gaps: Gaps::default(),
                selection: SelectionInfo::default(),
                guard: GuardInfo {
                    enabled: true,
                    memory_limit_mib: 1,
                    low_memory_percent: 1,
                    kills: 0,
                    jobs: 1,
                },
                kill_matrix: None,
                skipped: None,
                mutants: Vec::new(),
            };
            report.gate_has_no_verdict()
        };
        let low = Some(StopReason::LowMemory);
        assert!(verdict(&[GateStatus::Warn], true, low));
        assert!(!verdict(&[GateStatus::Warn], false, low));
        // A survivor is a verdict, also in a stopped run.
        assert!(!verdict(&[GateStatus::Fail], true, low));
        assert!(!verdict(&[GateStatus::Fail, GateStatus::Warn], true, low));
        // A time budget is a limit that a person chose.
        assert!(!verdict(
            &[GateStatus::Warn],
            true,
            Some(StopReason::TimeBudget)
        ));
    }
}
