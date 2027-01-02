//! The runner of the static checks.
//!
//! A [`RunSpec`] states what a command wants, and [`run`] gives the checked
//! parts. A command with its own output uses [`resolve`] and a [`Session`].
//!
//! One run reads `cargo metadata` once. The module graph and the source walk
//! run on two threads: the graph feeds `deps` and `visibility`, and the walk
//! feeds `size`, `complexity` and `dupes`. `files` and `boundaries` read the
//! source on their own threads.

pub mod retained;
pub mod session;
pub mod spec;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use cargo_metadata::Metadata;
use clap::ValueEnum;
use serde::Serialize;

use crate::console::{self, Progress};
use crate::coverage_gaps;
use crate::error::{CliError, ErrorCode};
use crate::files::{self, Scan};
use crate::finding::{Action, Category, Draft, Finding, Impact, Location, Severity};
use crate::gates;
use crate::graph::extract::{FileFacts, Vis};
use crate::graph::{self, Graph};
use crate::health::{CRITICAL_CYCLOMATIC, LARGE_FUNCTION_LINES, Metrics};
use crate::macro_modules::folder_files;
use crate::modules::{ModuleDecl, TargetRoot, Visit, matches_prefix};
use crate::parse::{Edition, ParseOutcome, with_parsed};
use crate::part::{Body, Part, Single};
use crate::policy::{CheckPolicy, RunPolicy};
use crate::report::RustGateName;
use crate::scope::Scope;
use crate::section::{Checked, Detail, Facts, Section};
use crate::source_set::{Failure, SourceSet};
use crate::structure::boundaries::sources::Code;
use crate::structure::complexity::Function;
use crate::structure::config::{self, SourceScope};
use crate::structure::report::Report as StructureReport;
use crate::structure::source::{self, Heavy, Loaded, Needs, SourceFacts};
use crate::structure::{boundaries, complexity, crap, dupes, size};
use crate::test_integrity::{self, FileTests};
use crate::visibility::config::VisibilityOptions;
use crate::visibility::trace::inspect::Selection;
use crate::workspace::{self, Workspace};
use crate::{deps, visibility};
use session::Session;
use spec::{CloneSearch, Limits, RunSpec, Staleness};

/// High-level analysis categories for `--only-analyses` and `--skip-analyses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum AnalysisKind {
    /// Unused dependencies, unused files and visibility leaks.
    DeadCode,
    /// Exact, structural and loose code duplication.
    Duplication,
    /// Complexity, file and function size, and the health score.
    Health,
    /// Crate, module, source, item, re-export and cfg boundary rules.
    Architecture,
    /// Opt-in preview test-integrity rules.
    TestIntegrity,
}

impl AnalysisKind {
    /// Default analyses run by bare `cargo fallow` (plus opt-in `test-integrity`).
    pub const ALL: [Self; 5] = [
        Self::DeadCode,
        Self::Duplication,
        Self::Health,
        Self::Architecture,
        Self::TestIntegrity,
    ];

    /// The internal checks executed for this analysis category.
    pub const fn checks(self) -> &'static [CheckName] {
        match self {
            Self::DeadCode => &[CheckName::Deps, CheckName::Files, CheckName::Visibility],
            Self::Duplication => &[CheckName::Duplication],
            Self::Health => &[CheckName::Size, CheckName::Complexity],
            Self::Architecture => &[CheckName::Boundaries],
            Self::TestIntegrity => &[CheckName::TestIntegrity],
        }
    }
}

/// One check of the run.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum CheckName {
    /// The parse of each target root file: the `parse-error` gate.
    Parse,
    /// Unused dependencies.
    Deps,
    /// Unused source files.
    Files,
    /// Visibility in the fast mode.
    Visibility,
    /// Boundary rules (`architecture`).
    Boundaries,
    /// File and function size (`health`).
    Size,
    /// Complexity (`health`).
    Complexity,
    /// Duplicated code (`duplication`).
    Duplication,
    /// Preview test-integrity checks on the workspace syntax trees and module graph.
    TestIntegrity,
    /// Code that no test runs (`health --coverage-gaps`).
    CoverageGaps,
}

impl CheckName {
    /// Each check, in run and report order.
    pub const ALL: [Self; 10] = [
        Self::Parse,
        Self::Deps,
        Self::Files,
        Self::Visibility,
        Self::Boundaries,
        Self::Size,
        Self::Complexity,
        Self::Duplication,
        Self::TestIntegrity,
        Self::CoverageGaps,
    ];

    /// The checks of a run that selects no check: each check that needs no flag of
    /// its own.
    pub fn without_opt_in() -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|check| *check != Self::CoverageGaps)
            .collect()
    }

    /// The name in the report.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Deps => "deps",
            Self::Files => "files",
            Self::Visibility => "visibility",
            Self::Boundaries => "boundaries",
            Self::Size => "size",
            Self::Complexity => "complexity",
            Self::Duplication => "duplication",
            Self::TestIntegrity => "test-integrity",
            Self::CoverageGaps => "coverage-gaps",
        }
    }

    /// The gates of the check.
    pub const fn gates(self) -> &'static [RustGateName] {
        match self {
            Self::Parse => &[RustGateName::ParseError],
            Self::Deps => &[RustGateName::ErrorSeverityFindings],
            Self::Files => &[RustGateName::UnusedFiles],
            Self::Visibility => &[RustGateName::VisibilityFindings],
            Self::Boundaries => &[RustGateName::BoundaryViolations],
            Self::Size => &[RustGateName::FileGrowth],
            Self::Complexity => &[RustGateName::HealthFindings],
            Self::Duplication => &[
                RustGateName::DuplicationFindings,
                RustGateName::DuplicationThreshold,
            ],
            Self::TestIntegrity => &[RustGateName::TestIntegrityFindings],
            Self::CoverageGaps => &[RustGateName::HealthCoverageGaps],
        }
    }
}

/// The settings of the structure checks that read the source walk.
struct SourceSettings {
    /// True when a health flag needs the file scores.
    scores: bool,
    size: Option<config::Size>,
    /// The changes for the file-growth gate of `size`, with `--base` or
    /// `--staged`.
    changes: Option<crate::structure::git::Changes>,
    complexity: Option<config::Complexity>,
    dupes: Option<config::Duplication>,
    /// The LCOV data of `--coverage`.
    coverage: Option<crap::Lcov>,
    /// The `exclude` list of `health`, for `coverage-gaps`.
    gaps_exclude: Vec<String>,
}

impl SourceSettings {
    /// The tables of the checks of the run.
    fn read(workspace: &Workspace, spec: &RunSpec) -> Result<Self, CliError> {
        let runs = |check: CheckName| spec.checks.contains(&check);
        let needs_health =
            runs(CheckName::Size) || runs(CheckName::Complexity) || runs(CheckName::CoverageGaps);
        let health = needs_health
            .then(|| config::health_section(workspace))
            .transpose()?;
        let size = health
            .as_ref()
            .filter(|_| runs(CheckName::Size))
            .map(|table| {
                let mut size = table.to_size();
                if let Some(value) = spec.limits.file_lines {
                    size.max_file_lines = value;
                }
                size
            });
        let complexity = health
            .as_ref()
            .filter(|_| runs(CheckName::Complexity))
            .map(|table| complexity_settings(table.to_complexity(), spec.limits))
            .transpose()?;
        let gaps_exclude = health
            .as_ref()
            .filter(|_| runs(CheckName::CoverageGaps))
            .map_or_default(|table| table.exclude.clone());
        let dupes = runs(CheckName::Duplication)
            .then(|| clone_settings(workspace, &spec.clones))
            .transpose()?;
        Ok(Self {
            scores: false,
            changes: None,
            coverage: None,
            gaps_exclude,
            size,
            complexity,
            dupes,
        })
    }
}

/// The settings of `complexity`: the limit flags, then the table.
fn complexity_settings(
    mut settings: config::Complexity,
    limits: Limits,
) -> Result<config::Complexity, CliError> {
    if let Some(value) = limits.cyclomatic {
        settings.max_cyclomatic = value;
    }
    if let Some(value) = limits.cognitive {
        settings.max_cognitive = value;
    }
    if let Some(value) = limits.crap {
        settings.max_crap = value;
    }
    settings.validate()?;
    Ok(settings)
}

/// The settings of `duplication`: the search flags, then the table.
pub fn clone_settings(
    workspace: &Workspace,
    search: &CloneSearch,
) -> Result<config::Duplication, CliError> {
    let mut settings = config::duplication_section(workspace)?;
    if let Some(mode) = search.mode {
        settings.mode = mode;
    }
    if let Some(value) = search.min_tokens {
        settings.min_tokens = value;
    }
    if let Some(value) = search.min_lines {
        settings.min_lines = value;
    }
    if let Some(value) = search.min_occurrences {
        settings.min_occurrences = value;
    }
    if search.skip_local {
        settings.skip_local = true;
    }
    if let Some(ignore_imports) = search.ignore_imports {
        settings.ignore_imports = ignore_imports;
    }
    if let Some(value) = search.threshold {
        settings.threshold = Some(value);
    }
    if let Some(production) = search.production {
        settings.production = production;
    }
    settings.validate()?;
    Ok(settings)
}

/// The changes for the file-growth gate of `size`, with `--base` or
/// `--staged`. A base that git cannot read stops the run, as in
/// `size --base`.
fn growth_changes(
    spec: &RunSpec,
    workspace: &Workspace,
) -> Result<Option<crate::structure::git::Changes>, CliError> {
    let root = workspace.root.as_std_path();
    let size_runs = spec.checks.contains(&CheckName::Size);
    if !size_runs && spec.growth.staged {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--staged` needs the health analysis, and this run leaves it out",
        )
        .with_help("Include `health` in `--only-analyses` or remove it from `--skip-analyses`."));
    }
    Ok(
        match (
            &spec.growth.base,
            spec.growth.staged,
            &spec.growth.staged_tree,
        ) {
            _ if !size_runs => None,
            (Some(base), _, Some((git_root, tree_oid))) => {
                Some(crate::structure::git::tree_diff(git_root, base, tree_oid)?)
            }
            (_, true, _) => Some(crate::structure::git::staged(root)?),
            (Some(base), false, None) => Some(crate::structure::git::since_base(
                root,
                base,
                spec.growth.work_tree,
            )?),
            (None, false, _) => None,
        },
    )
}

/// Reads the LCOV file of `--coverage`. The flag needs the complexity check.
fn read_coverage(spec: &RunSpec, workspace: &Workspace) -> Result<Option<crap::Lcov>, CliError> {
    if spec.coverage.path.is_some() && !spec.checks.contains(&CheckName::Complexity) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--coverage` needs the complexity check of `health`",
        )
        .with_help("Include `complexity` in `--only-rules` or remove it from `--skip-rules`."));
    }
    crap::read(&spec.coverage, workspace)
}

/// The checked report of `files`.
type FilesChecked = Checked<StructureReport<files::Summary, files::Finding>>;

/// The checked report of `test-integrity`.
type TestIntegrityChecked =
    Checked<StructureReport<test_integrity::Summary, test_integrity::Finding>>;

/// The checked report of `coverage-gaps`.
type CoverageGapsChecked = Checked<StructureReport<coverage_gaps::Summary, coverage_gaps::Finding>>;

/// What the graph thread gives back.
#[derive(Default)]
struct GraphPart {
    selection: Option<Selection>,
    /// The `pub` items and the `dead_public` findings of each file.
    dead_counts: Option<crate::hotspots::DeadCounts>,
    deps: Option<Checked<deps::report::DepsReport>>,
    visibility: Option<Checked<visibility::report::VisibilityReport>>,
    test_integrity: Option<TestIntegrityChecked>,
    coverage_gaps: Option<CoverageGapsChecked>,
    public_items: Option<usize>,
    dead_public: Option<usize>,
    unused_deps: Option<usize>,
    /// The boundary rules on the module graph, with `share_graph`. The result
    /// stays apart, so an error keeps its place after the errors of the text
    /// rules.
    boundary_rules: Option<Result<boundaries::GraphRules, CliError>>,
}

/// The checked report of `boundaries`.
type BoundariesChecked = Checked<StructureReport<boundaries::Summary, boundaries::Finding>>;

/// What the boundary thread gives back.
enum Boundaries {
    /// The settings and the text rules. The graph thread runs the rules on the
    /// module graph.
    Text(Box<boundaries::Settings>, boundaries::TextPart),
    /// The whole section, and the unique walked file count when available.
    Done(Box<BoundariesChecked>, Option<usize>),
}

impl Boundaries {
    /// The section, with the rules on the module graph from the graph thread.
    fn finish(
        self,
        run: &ResolvedRun<'_>,
        graph_part: Option<&mut GraphPart>,
    ) -> Result<(BoundariesChecked, Option<usize>), CliError> {
        match self {
            Self::Text(settings, text) => {
                let walked_files = text.walked_files();
                // `share_graph` makes the graph thread run these rules.
                let graph = graph_part
                    .and_then(|part| part.boundary_rules.take())
                    .unwrap_or_else(|| {
                        Err(CliError::new(
                            ErrorCode::OutputFailed,
                            "the boundary rules on the module graph did not run",
                        ))
                    });
                let enforced = run.enforces(RustGateName::BoundaryViolations);
                boundaries::finish(&run.workspace, &settings, text, graph, enforced, &run.scope)
                    .map(|checked| (checked, walked_files))
            }
            Self::Done(section, files) => Ok((*section, files)),
        }
    }
}

/// True when a boundary rule reads the module graph. An invalid table stops
/// the run in the boundary thread, at the place of its error.
fn shares_graph(workspace: &Workspace) -> bool {
    boundaries::settings(workspace).is_ok_and(|table| boundaries::needs_graph(&table))
}

/// The work of the boundary thread. With `share_graph`, the graph thread runs
/// the rules on the module graph, on its own graph. Without it, the boundary
/// thread runs the whole section and builds a graph when a rule needs one.
fn boundary_thread(run: &ResolvedRun<'_>, share_graph: bool) -> Result<Boundaries, CliError> {
    let ResolvedRun {
        workspace,
        scope,
        progress,
        ..
    } = run;
    let source_reader = |path: &str, edition: Edition, take_heavy: bool| {
        read_source_file(run, path, edition, take_heavy)
    };
    let code_lookup = |path: &str| {
        let entry = run.files.loaded(path)?;
        entry.as_ref().as_ref().ok()?.code.as_ref().map(Arc::clone)
    };
    let readers = boundaries::SourceReaders {
        files: &source_reader,
        code: &code_lookup,
    };
    if share_graph {
        let settings = boundaries::settings(workspace)?;
        let text = boundaries::text_part(workspace, &settings, *progress, &readers)?;
        Ok(Boundaries::Text(Box::new(settings), text))
    } else {
        let enforced = run.enforces(RustGateName::BoundaryViolations);
        let session = run.session();
        boundaries::section(
            workspace,
            enforced,
            scope,
            *progress,
            &|| session.graph(),
            &readers,
        )
        .map(|(section, files)| Boundaries::Done(Box::new(section), files))
    }
}

/// What the source thread gives back.
#[derive(Default)]
struct SourcePart {
    functions: Vec<(String, Vec<Function>)>,
    /// The file scores, when a flag asks for them.
    file_scores: Option<Vec<crate::hotspots::FileScore>>,
    size: Option<Checked<StructureReport<size::Summary, size::Finding>>>,
    complexity: Option<Checked<StructureReport<complexity::Summary, complexity::Finding>>>,
    dupes: Option<Checked<StructureReport<dupes::Summary, dupes::CloneGroup>>>,
    metrics: Metrics,
}

/// The validated members of the `feature-unification-drift` rule, when `deps` runs.
fn drift_members(run: &ResolvedRun<'_>) -> Result<Vec<String>, CliError> {
    run.metadata
        .as_ref()
        .filter(|_| run.runs(CheckName::Deps))
        .map(|metadata| deps::drift::members(&run.workspace, &metadata.workspace_metadata))
        .transpose()
        .map(Option::unwrap_or_default)
}

/// Loads the workspace, with no resolve of the dependencies.
pub fn load(
    manifest_path: Option<&Path>,
    cargo_flags: &[String],
    progress: Progress,
) -> Result<Workspace, CliError> {
    let _phase = progress.phase("Reading cargo metadata");
    workspace::load(manifest_path, cargo_flags)
}

/// Loads the workspace and the resolve of `cargo metadata`.
pub fn load_resolved(
    manifest_path: Option<&Path>,
    cargo_flags: &[String],
    progress: Progress,
) -> Result<(Workspace, Metadata), CliError> {
    let _phase = progress.phase("Resolving the workspace with cargo metadata");
    workspace::load_resolved(manifest_path, cargo_flags)
}

/// What the checks of one run need of each file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SourceNeeds {
    /// The parse gate runs.
    pub parse: bool,
    /// The module graph runs.
    pub graph: bool,
    /// The `files` check runs.
    pub scan: bool,
    /// The source walk runs, or a boundary source rule needs test files.
    pub source: Option<Needs>,
    /// A boundary source rule with `scope = "production"` runs.
    pub code: bool,
    /// Preview `test-integrity` rules run.
    pub test_integrity: bool,
}

impl SourceNeeds {
    /// True when no check of the run reads the source set.
    pub const fn is_empty(self) -> bool {
        !self.parse
            && !self.graph
            && !self.scan
            && self.source.is_none()
            && !self.code
            && !self.test_integrity
    }
}

/// The child module declarations of `data` for parallel source set warming.
pub fn warm_modules(root: &Path, visit: &Visit, data: &FileData) -> Vec<ModuleDecl> {
    let facts = data
        .facts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(Arc::clone);
    if let Some(facts) = facts {
        let mut modules = facts.modules.clone();
        for (_, folder) in &facts.module_folders {
            modules.extend(folder_files(root, visit, folder, &mut Vec::new()));
        }
        return modules;
    }
    if let Some(scan) = &data.scan {
        let mut modules = scan.modules.clone();
        for folder in &scan.module_folders {
            modules.extend(folder_files(root, visit, folder, &mut Vec::new()));
        }
        return modules;
    }
    if let Some(source) = &data.source {
        let mut modules = source.modules.clone();
        for folder in &source.module_folders {
            modules.extend(folder_files(root, visit, folder, &mut Vec::new()));
        }
        return modules;
    }
    Vec::new()
}

/// The target roots of `members` for source set warming.
pub fn target_roots<'a>(
    members: impl IntoIterator<Item = &'a workspace::Member>,
) -> Vec<TargetRoot> {
    members
        .into_iter()
        .flat_map(|member| &member.targets)
        .map(|target| TargetRoot {
            path: target.src_path.clone(),
            edition: crate::workspace::parse_edition(&target.edition),
            test_only: false,
        })
        .collect()
}

/// What one parse of one file gives to the checks of a run.
pub struct FileData {
    /// The result of the parse. `Parsed` also for a file that got no parse.
    pub outcome: ParseOutcome,
    /// True when the loader skipped the parse for a generated file whose text
    /// reaches nothing.
    pub skipped_parse: bool,
    /// The line count of the file.
    pub lines: u32,
    /// True when the text has a generator header or an `@generated` marker.
    pub generated: bool,
    /// The module graph facts, when `graph` is needed. Released after the
    /// parse stage of the last graph build.
    pub facts: Mutex<Option<Arc<FileFacts>>>,
    /// The `files` check scan, when `scan` is needed.
    pub scan: Option<Scan>,
    /// The facts of the source walk, with no functions and no tokens.
    pub source: Option<SourceFacts>,
    /// The functions and the tokens. The one reader takes them out.
    pub heavy: Mutex<Option<Heavy>>,
    /// The text and the test ranges for the source rules.
    pub code: Option<Arc<Code>>,
    /// The extracted test-integrity facts of the file, when `test_integrity` is needed.
    pub test_integrity: Option<Arc<FileTests>>,
}

impl FileData {
    /// The same data again. A run takes the facts and the functions out of its
    /// data, so a kept result gives a copy to each run.
    fn copy(&self) -> Self {
        Self {
            outcome: self.outcome,
            skipped_parse: self.skipped_parse,
            lines: self.lines,
            generated: self.generated,
            facts: Mutex::new(lock(&self.facts).clone()),
            scan: self.scan.clone(),
            source: self.source.clone(),
            heavy: Mutex::new(lock(&self.heavy).clone()),
            code: self.code.clone(),
            test_integrity: self.test_integrity.clone(),
        }
    }
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Builds a source set for `root` with one shared parse loader for `needs`.
pub fn make_source_set(root: &Path, needs: SourceNeeds) -> SourceSet<FileData> {
    SourceSet::new(
        root,
        Box::new(move |path, edition, text| {
            retained::get_or_load(path, edition, needs, text, || {
                load_file_data(path, edition, text, needs)
            })
        }),
    )
}

/// Parses `text` at most one time and extracts every fact requested by `needs`.
fn load_file_data(
    path: &str,
    edition: Edition,
    text: &str,
    needs: SourceNeeds,
) -> Result<FileData, ParseOutcome> {
    let lines = source::count_lines(text);
    let generated =
        crate::source_set::is_generated(text) || crate::source_set::has_generated_marker(text);
    let skip_scan = needs.scan && files::skips_the_parse(text, generated);
    let other_need =
        needs.parse || needs.graph || needs.source.is_some() || needs.code || needs.test_integrity;
    if skip_scan && !other_need {
        return Ok(skipped_file_data(
            ParseOutcome::Parsed,
            true,
            lines,
            generated,
        ));
    }
    let parsed = with_parsed(text, edition, |file, normalized| {
        let facts = needs
            .graph
            .then(|| Arc::new(graph::extract::facts_of(file, normalized, edition)));
        let scan = if skip_scan {
            Some(Scan::default())
        } else if needs.scan {
            Some(files::scan_file(file, path))
        } else {
            None
        };
        let (source, heavy) = match needs.source {
            Some(source_needs) => {
                let (facts, heavy) =
                    source::source_facts_of(file, normalized, edition, source_needs, generated);
                (Some(facts), Some(heavy))
            }
            None => (None, None),
        };
        let code = needs
            .code
            .then(|| Arc::new(boundaries::sources::code_of(file, normalized)));
        let test_integrity = (needs.test_integrity && !generated)
            .then(|| Arc::new(test_integrity::extract_file(file, normalized)));
        FileData {
            outcome: ParseOutcome::Parsed,
            skipped_parse: false,
            lines,
            generated,
            facts: Mutex::new(facts),
            scan,
            source,
            heavy: Mutex::new(heavy),
            code,
            test_integrity,
        }
    });
    match parsed {
        Ok(data) => Ok(data),
        Err(outcome) if skip_scan => Ok(skipped_file_data(outcome, false, lines, generated)),
        Err(outcome) => Err(outcome),
    }
}

fn skipped_file_data(
    outcome: ParseOutcome,
    skipped_parse: bool,
    lines: u32,
    generated: bool,
) -> FileData {
    FileData {
        outcome,
        skipped_parse,
        lines,
        generated,
        facts: Mutex::new(None),
        scan: Some(Scan::default()),
        source: None,
        heavy: Mutex::new(None),
        code: None,
        test_integrity: None,
    }
}

/// True when the run needs `source::load_from` for structure checks or to
/// count `Metrics::total_files` when neither the module graph nor boundary
/// module rules walk every workspace member.
fn needs_source_walk(
    workspace: &Workspace,
    spec: &RunSpec,
    boundary_table: Option<&boundaries::Settings>,
) -> bool {
    let runs = |check: CheckName| spec.checks.contains(&check);
    if [
        CheckName::Size,
        CheckName::Complexity,
        CheckName::Duplication,
    ]
    .into_iter()
    .any(runs)
    {
        return true;
    }
    if !spec.health.counts() || !runs(CheckName::Boundaries) || runs(CheckName::Deps) {
        return false;
    }
    let covered_by_boundaries = boundary_table.is_some_and(|table| {
        boundaries::needs_graph(table) || boundaries::covers_all_members(workspace, table)
    });
    !covered_by_boundaries
}

/// Computes the per-file parse needs of one run from its checks and settings.
fn source_needs(
    workspace: &Workspace,
    spec: &RunSpec,
    scope: &Scope,
    source: &SourceSettings,
) -> (SourceNeeds, bool) {
    let runs = |check: CheckName| spec.checks.contains(&check);
    let boundary_table = runs(CheckName::Boundaries)
        .then(|| boundaries::settings(workspace).ok())
        .flatten();
    let boundary_graph = boundary_table.as_ref().is_some_and(boundaries::needs_graph);
    let code = boundary_table.as_ref().is_some_and(|table| {
        table
            .sources
            .iter()
            .any(|rule| rule.scope == SourceScope::Production)
    });
    let needs_walk = needs_source_walk(workspace, spec, boundary_table.as_ref());
    let source_need = if needs_walk {
        let measures =
            source.size.is_some() || source.complexity.is_some() || source.dupes.is_some();
        Some(Needs {
            functions: measures,
            tokens: source
                .dupes
                .as_ref()
                .map(|dupes| (dupes.mode, dupes.ignore_imports, dupes.ignore_string_values)),
        })
    } else if code {
        Some(Needs::default())
    } else {
        None
    };
    let test_integrity = is_test_integrity_active(spec, scope);
    let needs = SourceNeeds {
        parse: runs(CheckName::Parse),
        graph: runs(CheckName::Deps)
            || runs(CheckName::Visibility)
            || runs(CheckName::CoverageGaps)
            || boundary_graph
            || test_integrity,
        scan: runs(CheckName::Files),
        source: source_need,
        code,
        test_integrity,
    };
    (needs, needs_walk)
}

/// True when `test-integrity` is selected and opted in via `--preview` or
/// `[workspace.metadata.fallow.rules]`.
fn is_test_integrity_active(spec: &RunSpec, scope: &Scope) -> bool {
    spec.checks.contains(&CheckName::TestIntegrity)
        && (spec.preview || test_integrity::has_enabled_rules(scope.rules()))
}

/// The values of a run that each check reads. It owns them, so the threads
/// share them.
pub struct ResolvedRun<'s> {
    /// What the command wants.
    pub spec: &'s RunSpec,
    /// The workspace.
    pub workspace: Workspace,
    /// The resolve of `cargo metadata`, when the run needs it.
    pub metadata: Option<Metadata>,
    /// The findings that the report keeps.
    pub scope: Scope,
    /// The options of the visibility check: the flags and the table. A run
    /// without that check does not read the table.
    pub visibility: VisibilityOptions,
    /// The shared source file cache for the run.
    pub files: SourceSet<FileData>,
    needs: SourceNeeds,
    needs_source: bool,
    source: SourceSettings,
    progress: Progress,
}

impl ResolvedRun<'_> {
    /// True when the check is part of the run.
    pub fn runs(&self, check: CheckName) -> bool {
        self.spec.checks.contains(&check)
    }

    /// True when `test-integrity` is selected and opted in via `--preview` or
    /// `[workspace.metadata.fallow.rules]`.
    fn test_integrity_active(&self) -> bool {
        is_test_integrity_active(self.spec, &self.scope)
    }

    /// True when a flag enforces the gate and the run does not save a baseline.
    pub fn enforces(&self, gate: RustGateName) -> bool {
        self.scope.enforces(self.spec.enforced.contains(&gate))
    }

    /// True when the run makes the counts for the health score.
    fn counts_health(&self) -> bool {
        self.spec.health.counts()
    }

    /// A session of one thread, with no graph.
    pub fn session(&self) -> Session<'_> {
        let share_graph = self.runs(CheckName::Boundaries) && shares_graph(&self.workspace);
        let consumers =
            self.runs(CheckName::Visibility) && has_consumers(&self.workspace, &self.visibility);
        // `deps` and `test-integrity` build the workspace graph before the
        // consumer graph. The boundary rules alone build it after.
        let workspace_first = self.runs(CheckName::Deps)
            || self.runs(CheckName::CoverageGaps)
            || self.test_integrity_active();
        let release_first = !consumers || (share_graph && !workspace_first);
        let release_consumer = !share_graph || workspace_first;
        Session::new(
            &self.workspace,
            &self.visibility,
            self.progress,
            &self.files,
        )
        .release_facts_on_first_graph(release_first)
        .release_facts_on_consumer_graph(release_consumer)
    }
}

fn has_consumers(workspace: &Workspace, options: &VisibilityOptions) -> bool {
    let root = workspace.root.as_std_path();
    options.consumers.as_ref().map_or_else(
        || root.join("fuzz/Cargo.toml").is_file(),
        |names| !names.is_empty(),
    )
}

/// The result of a run, before a command renders it.
pub struct Report {
    /// Target details for an inspection.
    pub selection: Option<Selection>,
    /// Functions in the selected file.
    pub functions: Vec<Function>,
    /// The workspace.
    pub workspace: Workspace,
    /// The findings that the report keeps.
    pub scope: Scope,
    /// The parts of the checks that ran, in report order.
    pub parts: Vec<(CheckName, Part)>,
    /// The policy results of the whole run.
    pub policy: RunPolicy,
    /// The inputs of the health score.
    pub metrics: Metrics,
    /// The file scores, when a flag asks for them.
    pub scores: Option<Vec<crate::hotspots::FileScore>>,
    /// The git churn read concurrently for `--hotspots`.
    pub churn: Option<crate::hotspots::PreloadedChurn>,
}

impl Report {
    /// The facts of `check`, or `None` when `check` did not run.
    pub fn facts(&self, check: CheckName) -> Option<&Facts> {
        self.parts
            .iter()
            .find(|(name, _)| *name == check)
            .map(|(_, part)| &part.section.facts)
    }

    /// The run of a command with one primary check (plus an optional `parse`
    /// gate from `--fail-on-parse-error`).
    pub fn single(self) -> Result<Single, CliError> {
        let mut parse_part = None;
        let mut primary = None;
        for (name, part) in self.parts {
            if name == CheckName::Parse {
                parse_part = Some(part);
            } else if primary.is_none() {
                primary = Some(part);
            }
        }
        let Some(mut part) = primary.or_else(|| parse_part.take()) else {
            return Err(CliError::new(
                ErrorCode::OutputFailed,
                "the run has no check to report",
            ));
        };
        if let Some(parse) = parse_part {
            for (gate, outcome) in parse.section.gates {
                part.section.gates.insert(gate, outcome);
            }
            part.section.findings.extend(parse.section.findings);
        }
        Ok(Single {
            part,
            policy: self.policy,
        })
    }
}

/// Loads the workspace, and reads the scope and each table that the run needs.
/// An invalid table stops the run before the work starts.
pub fn resolve(spec: &RunSpec, progress: Progress) -> Result<ResolvedRun<'_>, CliError> {
    let manifest_path = spec.manifest_path.as_deref();
    let (workspace, metadata) = if spec.resolves {
        let (workspace, metadata) = load_resolved(manifest_path, &spec.cargo_flags, progress)?;
        (workspace, Some(metadata))
    } else {
        (load(manifest_path, &spec.cargo_flags, progress)?, None)
    };
    let rule_selection = match &spec.rule_filter {
        Some(filter) => {
            let custom = crate::scope::boundary_rules_of(&workspace);
            crate::rules::RuleSelection::resolve(
                filter.surface,
                &filter.only,
                &filter.skip,
                &custom,
            )?
        }
        None => crate::rules::RuleSelection::All,
    };
    let scope = Scope::load(&workspace, &spec.scope, spec.reads_baseline)?
        .narrowed(spec.staleness == Staleness::NotJudged)
        .with_rule_selection(rule_selection)
        .with_fail_on_findings(spec.gate_policy.promotes_warnings())
        .with_report_only(!spec.gate_policy.enforces_explicit());
    let mut visibility = spec.visibility.clone();
    if spec.checks.contains(&CheckName::Visibility) {
        visibility.cargo_flags.clone_from(&spec.cargo_flags);
        visibility.fail_on_issues =
            scope.enforces(spec.enforced.contains(&RustGateName::VisibilityFindings));
        visibility = visibility::config::resolve(&workspace, &visibility)?;
    }
    let visibility_kinds = if visibility::FindingKind::ALL
        .iter()
        .all(|kind| visibility.kinds.contains(kind))
    {
        Vec::new()
    } else {
        visibility.kinds.iter().map(|kind| kind.label()).collect()
    };
    let scope = scope.with_visibility_kinds(visibility_kinds);
    if spec.checks.contains(&CheckName::Boundaries) {
        let _ = boundaries::settings(&workspace)?;
    }
    let source = SourceSettings {
        scores: spec.health.scores(),
        changes: growth_changes(spec, &workspace)?,
        coverage: read_coverage(spec, &workspace)?,
        ..SourceSettings::read(&workspace, spec)?
    };
    let (needs, needs_source) = source_needs(&workspace, spec, &scope, &source);
    let files = make_source_set(workspace.root.as_std_path(), needs);
    Ok(ResolvedRun {
        spec,
        workspace,
        metadata,
        scope,
        visibility,
        files,
        needs,
        needs_source,
        source,
        progress,
    })
}

/// Counts reachable source files across all workspace targets using the
/// already-warmed [`SourceSet`] cache, with the same single-walk rules as
/// [`source::load_from`].
fn count_source_files(run: &ResolvedRun<'_>) -> usize {
    let root = run.workspace.root.as_std_path();
    let roots: Vec<TargetRoot> = run
        .workspace
        .members
        .iter()
        .flat_map(|member| &member.targets)
        .map(|target| TargetRoot {
            path: target.src_path.clone(),
            edition: crate::workspace::parse_edition(&target.edition),
            test_only: target.kind.iter().any(|kind| kind == "test"),
        })
        .collect();
    crate::modules::walk(root, &roots, |visit, _| {
        let entry = run.files.get(&visit.path, visit.edition);
        match entry.as_ref() {
            Ok(data) => Ok(((), warm_modules(root, visit, data))),
            Err(failure) => Err(format!("{failure:?}")),
        }
    })
    .files
    .len()
}

/// Runs the checks of `spec` and applies the policy one time.
pub fn run(spec: &RunSpec) -> Result<Report, CliError> {
    let run = resolve(spec, Progress::new(spec.quiet))?;
    let root = run.workspace.root.as_std_path();
    let mut parts: Vec<(CheckName, Part)> = Vec::new();
    let (mut results, cached_total_files, churn) = thread::scope(|threads| {
        let churn_thread = run
            .spec
            .health
            .hotspots_since()
            .map(|since| threads.spawn(move || crate::hotspots::preload_churn(root, since)));
        if !run.needs.is_empty() {
            let _phase = run.progress.phase("Parsing the source files");
            let roots = target_roots(&run.workspace.members);
            run.files
                .warm(&roots, |visit, data| warm_modules(root, visit, data));
        }
        // Count workspace files from the warmed graph cache before the graph
        // session releases `FileData::facts`.
        let cached_total_files = (run.needs.graph
            && !run.needs_source
            && run.counts_health()
            && (run.runs(CheckName::Deps) || run.runs(CheckName::Boundaries)))
        .then(|| count_source_files(&run));
        if run.runs(CheckName::Parse) {
            let _phase = run.progress.phase("Parsing target root files");
            let checked = parse_section(&run, run.enforces(RustGateName::ParseError));
            parts.push((CheckName::Parse, part(checked)));
        }
        let results = run_threads(&run)?;
        let churn = join(churn_thread)?;
        Ok::<_, CliError>((results, cached_total_files, churn))
    })?;
    let metrics = run_metrics(&run, &results, cached_total_files);
    drop(run.files);
    let selection = results.graph.selection.take();
    let functions = selection
        .as_ref()
        .and_then(|selected| {
            std::mem::take(&mut results.source.functions)
                .into_iter()
                .find(|(path, _)| *path == selected.file)
                .map(|(_, functions)| functions)
        })
        .unwrap_or_default();
    let scores = join_parts(results, &mut parts);
    let (policy, checks) = crate::policy::apply(
        &run.scope,
        spec.command,
        parts.iter_mut().map(|(_, part)| &mut part.section),
    )?;
    for ((_, part), check) in parts.iter_mut().zip(checks) {
        part.policy = check;
    }
    Ok(Report {
        selection,
        functions,
        workspace: run.workspace,
        scope: run.scope,
        parts,
        policy,
        metrics,
        scores,
        churn,
    })
}

/// Runs the non-visibility checks (`parse`, `deps`, `files`) of a
/// `dead-code --precise` run on the already-resolved [`ResolvedRun`] and
/// [`Session`] so every check shares one scope, baseline, and suppression pass.
pub fn run_dead_code_siblings(
    run: &ResolvedRun<'_>,
    session: &Session<'_>,
) -> Result<Vec<(CheckName, Part)>, CliError> {
    let mut parts = Vec::new();
    if run.runs(CheckName::Parse) {
        let _phase = run.progress.phase("Parsing target root files");
        let checked = parse_section(run, run.enforces(RustGateName::ParseError));
        parts.push((CheckName::Parse, part(checked)));
    }
    if let Some(metadata) = &run.metadata
        && run.runs(CheckName::Deps)
    {
        let drift_members = drift_members(run)?;
        let drift = if drift_members.is_empty() {
            deps::drift::Drift::default()
        } else {
            deps::run_feature_drift(
                &run.workspace,
                &drift_members,
                run.spec.manifest_path.as_deref(),
                &run.spec.cargo_flags,
            )
        };
        let module_graph = session.graph();
        let _phase = run.progress.phase("Checking the dependencies");
        let enforced = run.enforces(RustGateName::ErrorSeverityFindings);
        let report = deps::report_with(
            &run.workspace,
            metadata,
            module_graph,
            enforced,
            &run.scope,
            &drift,
        );
        parts.push((CheckName::Deps, part(deps::section(report))));
    }
    if run.runs(CheckName::Files) {
        parts.push((CheckName::Files, part(files_section(run)?)));
    }
    Ok(parts)
}

/// The results of the check threads.
struct Results {
    graph: GraphPart,
    source: SourcePart,
    boundaries: Option<BoundariesChecked>,
    boundary_files: Option<usize>,
    files: Option<FilesChecked>,
}

/// Runs the checks on one thread for each group.
fn run_threads(run: &ResolvedRun<'_>) -> Result<Results, CliError> {
    let needs_graph = run.runs(CheckName::Deps)
        || run.runs(CheckName::Visibility)
        || run.runs(CheckName::CoverageGaps)
        || run.test_integrity_active();
    let drift_members = drift_members(run)?;
    let share_graph =
        needs_graph && run.runs(CheckName::Boundaries) && shares_graph(&run.workspace);
    let inputs = GraphInputs { run, share_graph };
    let inputs_ref = &inputs;
    thread::scope(|threads| {
        let drift_thread = (!drift_members.is_empty()).then(|| {
            let members = &drift_members;
            threads.spawn(move || {
                Ok(deps::run_feature_drift(
                    &run.workspace,
                    members,
                    run.spec.manifest_path.as_deref(),
                    &run.spec.cargo_flags,
                ))
            })
        });
        let graph_thread =
            needs_graph.then(|| threads.spawn(move || graph_checks(inputs_ref, drift_thread)));
        let source_thread = run
            .needs_source
            .then(|| threads.spawn(|| source_checks(run)));
        let boundaries_thread = run
            .runs(CheckName::Boundaries)
            .then(|| threads.spawn(|| boundary_thread(run, share_graph)));
        let files_thread = run
            .runs(CheckName::Files)
            .then(|| threads.spawn(|| files_section(run)));
        let mut graph_part = join(graph_thread)?;
        let source_part = join(source_thread)?;
        // The graph thread gives the result of the boundary rules on the
        // module graph. The section joins it with the text rules.
        let boundaries_done = join(boundaries_thread)?
            .map(|part| part.finish(run, graph_part.as_mut()))
            .transpose()?;
        let (boundaries, boundary_files) = match boundaries_done {
            Some((checked, files)) => (Some(checked), files),
            None => (None, None),
        };
        let files = join(files_thread)?;
        Ok(Results {
            graph: graph_part.unwrap_or_default(),
            source: source_part.unwrap_or_default(),
            boundaries,
            boundary_files,
            files,
        })
    })
}

/// Adds the part of each check to `parts`, in report order. Returns the file
/// scores, when a flag asks for them.
fn join_parts(
    results: Results,
    parts: &mut Vec<(CheckName, Part)>,
) -> Option<Vec<crate::hotspots::FileScore>> {
    let Results {
        graph,
        source,
        boundaries,
        files,
        ..
    } = results;
    let checked = [
        (CheckName::Deps, graph.deps.map(part)),
        (CheckName::Files, files.map(part)),
        (CheckName::Visibility, graph.visibility.map(part)),
        (CheckName::Boundaries, boundaries.map(part)),
        (CheckName::Size, source.size.map(part)),
        (CheckName::Complexity, source.complexity.map(part)),
        (CheckName::Duplication, source.dupes.map(part)),
        (CheckName::TestIntegrity, graph.test_integrity.map(part)),
        (CheckName::CoverageGaps, graph.coverage_gaps.map(part)),
    ];
    parts.extend(
        checked
            .into_iter()
            .filter_map(|(name, part)| part.map(|part| (name, part))),
    );
    source
        .file_scores
        .map(|scores| crate::hotspots::with_dead_counts(scores, graph.dead_counts.as_ref()))
}

/// A checked report as a part, before the policy pass.
fn part<R: Into<Body>>(checked: Checked<R>) -> Part {
    Part::new(checked, CheckPolicy::default())
}

/// The `files` section, reading scans from the shared source set.
fn files_section(run: &ResolvedRun<'_>) -> Result<FilesChecked, CliError> {
    files::section(
        &run.workspace,
        run.enforces(RustGateName::UnusedFiles),
        &run.scope,
        run.progress,
        &|path, edition, included| scan_file(run, path, edition, included),
    )
}

fn scan_file(
    run: &ResolvedRun<'_>,
    path: &str,
    edition: Edition,
    included: bool,
) -> Result<Scan, Failure> {
    let entry = run.files.get(path, edition);
    match entry.as_ref() {
        Ok(data) => {
            if included {
                if data.outcome != ParseOutcome::Parsed {
                    return Err(Failure::Parse(data.outcome));
                }
                if data.skipped_parse {
                    let source =
                        std::fs::read_to_string(run.workspace.root.as_std_path().join(path))?;
                    return with_parsed(&source, edition, |file, _| files::scan_file(file, path))
                        .map_err(Failure::Parse);
                }
            }
            match &data.scan {
                Some(scan) => Ok(scan.clone()),
                None => Err(Failure::Parse(data.outcome)),
            }
        }
        Err(failure) => Err(failure.clone()),
    }
}

/// The inputs of the health score: the source counts with the counts of the
/// graph checks and the boundaries check.
fn run_metrics(
    run: &ResolvedRun<'_>,
    results: &Results,
    cached_total_files: Option<usize>,
) -> Metrics {
    if !run.counts_health() {
        return Metrics::default();
    }
    let graph_part = &results.graph;
    let mut metrics = results.source.metrics.clone();
    if !run.needs_source {
        metrics.total_files = cached_total_files.or(results.boundary_files).unwrap_or(0);
    }
    metrics.public_items = graph_part.public_items;
    metrics.dead_public = graph_part.dead_public;
    metrics.unused_deps = graph_part.unused_deps;
    metrics.declared_dependencies = graph_part.unused_deps.map(|_| {
        run.workspace
            .members
            .iter()
            .map(|member| member.links.len())
            .sum()
    });
    metrics.boundary_violations = results
        .boundaries
        .as_ref()
        .map(|checked| checked.section.findings.len());
    metrics
}

/// The result of a thread, or `None` when the thread did not start. A panic
/// of a check thread is an error of the run.
fn join<T>(
    handle: Option<thread::ScopedJoinHandle<'_, Result<T, CliError>>>,
) -> Result<Option<T>, CliError> {
    handle
        .map(|handle| {
            handle.join().unwrap_or_else(|_| {
                Err(CliError::new(
                    ErrorCode::OutputFailed,
                    "a check stopped with an internal error",
                ))
            })
        })
        .transpose()
}

/// The inputs of the checks on the module graph.
struct GraphInputs<'a> {
    run: &'a ResolvedRun<'a>,
    /// True when the graph thread runs the boundary rules on the module graph.
    share_graph: bool,
}

/// Runs `deps` and `visibility` on the graphs of one session. With
/// `share_graph`, it also runs the boundary rules on the module graph.
fn graph_checks(
    inputs: &GraphInputs<'_>,
    drift_thread: Option<thread::ScopedJoinHandle<'_, Result<deps::drift::Drift, CliError>>>,
) -> Result<GraphPart, CliError> {
    let run = inputs.run;
    let mut session = run.session();
    let mut part = graph_sections(inputs, &mut session, drift_thread)?;
    // The boundary rules run after `visibility`, so their memory does not
    // add to its peak.
    part.boundary_rules = inputs.share_graph.then(|| {
        let settings = boundaries::settings(&run.workspace)?;
        boundaries::graph_rules(&run.workspace, &settings, session.graph(), run.progress)
    });
    Ok(part)
}

/// The `deps` and `visibility` sections on the graphs of `session`. Each
/// graph is ready before the phase of its check starts.
fn graph_sections(
    inputs: &GraphInputs<'_>,
    session: &mut Session<'_>,
    drift_thread: Option<thread::ScopedJoinHandle<'_, Result<deps::drift::Drift, CliError>>>,
) -> Result<GraphPart, CliError> {
    let run = inputs.run;
    let ResolvedRun {
        workspace,
        scope,
        progress,
        ..
    } = run;
    let mut part = GraphPart::default();
    if let Some(metadata) = &run.metadata
        && run.runs(CheckName::Deps)
    {
        let module_graph = session.graph();
        let drift = join(drift_thread)?.unwrap_or_default();
        let _phase = progress.phase("Checking the dependencies");
        let enforced = run.enforces(RustGateName::ErrorSeverityFindings);
        let report = deps::report_with(workspace, metadata, module_graph, enforced, scope, &drift);
        part.unused_deps = run.counts_health().then(|| {
            report
                .findings
                .iter()
                .filter(|finding| finding.severity == Severity::Error)
                // The denominator counts member dependencies only.
                .filter(|finding| finding.rule != deps::report::Rule::UnusedWorkspaceDependency)
                .count()
        });
        part.deps = Some(deps::section(report));
    }
    if run.test_integrity_active() {
        let module_graph = session.graph();
        let enforced = run.enforces(RustGateName::TestIntegrityFindings);
        let loaded_tests: rustc_hash::FxHashMap<String, Arc<FileTests>> = module_graph
            .items
            .iter()
            .filter(|item| !module_graph.crates[item.krate].consumer)
            .filter_map(|item| {
                let entry = run.files.loaded(module_graph.item_file(item))?;
                let data = entry.as_ref().as_ref().ok()?;
                let tests = data.test_integrity.as_ref().map(Arc::clone)?;
                Some((module_graph.item_file(item).to_owned(), tests))
            })
            .collect();
        part.test_integrity = Some(test_integrity::section(
            module_graph,
            run.spec.preview,
            enforced,
            scope,
            *progress,
            &loaded_tests,
        ));
    }
    if run.runs(CheckName::CoverageGaps) {
        part.coverage_gaps = Some(coverage_gaps_section(run, workspace, session.graph()));
    }
    if run.runs(CheckName::Visibility) {
        let options = &run.visibility;
        if !inputs.share_graph && has_consumers(workspace, options) {
            session.drop_graph();
        }
        let module_graph = &*session.visibility_graph()?.graph;
        let _phase = progress.phase("Checking the visibility");
        let report = if let Some(target) = &run.spec.inspect {
            let (report, selection) = visibility::trace::inspect::inspect(
                module_graph,
                options,
                workspace,
                scope,
                target,
            )?;
            part.selection = Some(selection);
            report
        } else {
            visibility::fast_report(module_graph, options, workspace, scope)
        };
        if run.counts_health() {
            part.public_items = Some(public_items(module_graph, options));
            part.dead_public = Some(dead_items(&report).map(|(_, copies)| copies).sum());
            // A scope, a baseline or a kind filter hides findings, so the ratio
            // would read too low. The file scores then have no ratio.
            let all_dead = scope.is_full()
                && !scope.has_baseline()
                && (options.kinds.is_empty()
                    || options.kinds.contains(&visibility::FindingKind::DeadPublic));
            part.dead_counts = all_dead.then(|| dead_counts(module_graph, options, &report));
        }
        part.visibility = Some(report.checked());
    }
    Ok(part)
}

/// The `coverage-gaps` section on the module graph of the workspace.
fn coverage_gaps_section(
    run: &ResolvedRun<'_>,
    workspace: &Workspace,
    module_graph: &Graph,
) -> CoverageGapsChecked {
    coverage_gaps::section(&coverage_gaps::Inputs {
        graph: module_graph,
        workspace,
        lcov: run.source.coverage.as_ref(),
        lines: &|path| {
            let entry = run.files.loaded(path)?;
            entry.as_ref().as_ref().ok().map(|data| data.lines)
        },
        exclude: &run.source.gaps_exclude,
        enforced: run.enforces(RustGateName::HealthCoverageGaps),
        scope: &run.scope,
        progress: run.progress,
    })
}

/// The `pub` items and the `dead_public` findings of each file, for the
/// file scores.
fn dead_counts(
    module_graph: &Graph,
    options: &VisibilityOptions,
    report: &visibility::report::VisibilityReport,
) -> crate::hotspots::DeadCounts {
    let mut counts = crate::hotspots::DeadCounts::new();
    for item in &module_graph.items {
        if item.vis == Vis::Public && !is_api(&module_graph.crates[item.krate], options) {
            let file = module_graph.item_file(item).to_owned();
            counts.entry(file).or_default().0 += 1;
        }
    }
    for (file, copies) in dead_items(report) {
        counts.entry(file.to_owned()).or_default().1 += copies;
    }
    counts
}

/// The file of each `dead_public` finding, with the number of crates that hold the
/// item. The scores count a `pub` item one time for each crate, so they count a
/// dead item the same way.
fn dead_items(
    report: &visibility::report::VisibilityReport,
) -> impl Iterator<Item = (&str, usize)> {
    report
        .findings
        .iter()
        .filter(|finding| finding.kind == visibility::FindingKind::DeadPublic.label())
        .map(|finding| (finding.file.as_str(), 1 + finding.copies.len()))
}

/// The `pub` items of the crates whose public items are not an external API.
fn public_items(module_graph: &Graph, options: &VisibilityOptions) -> usize {
    module_graph
        .items
        .iter()
        .filter(|item| item.vis == Vis::Public)
        .filter(|item| !is_api(&module_graph.crates[item.krate], options))
        .count()
}

/// True when the public items of the crate are an external API.
/// A crate of a consumer workspace is not part of the workspace, so it counts
/// as an external API too.
fn is_api(krate: &graph::Crate, options: &VisibilityOptions) -> bool {
    krate.consumer || visibility::is_api(krate, &options.exclude, options.public.as_deref())
}

fn read_source_file(
    run: &ResolvedRun<'_>,
    path: &str,
    edition: Edition,
    take_heavy: bool,
) -> Result<source::SourceFileData, Failure> {
    let entry = run.files.get(path, edition);
    match entry.as_ref() {
        Ok(data) => {
            let Some(facts) = &data.source else {
                return Err(Failure::Parse(data.outcome));
            };
            let heavy = if take_heavy {
                data.heavy
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
            } else {
                None
            };
            Ok(source::SourceFileData {
                lines: data.lines,
                generated: data.generated,
                facts: facts.clone(),
                heavy,
            })
        }
        Err(failure) => Err(failure.clone()),
    }
}

/// Walks the source once and runs `size`, `complexity` and `dupes` on it.
fn source_checks(run: &ResolvedRun<'_>) -> Result<SourcePart, CliError> {
    let ResolvedRun {
        workspace,
        scope,
        source: settings,
        progress,
        ..
    } = run;
    // The id and the baseline entry of a clone name the functions of each copy.
    let measures =
        settings.size.is_some() || settings.complexity.is_some() || settings.dupes.is_some();
    let phase = progress.phase("Reading the source files");
    let loaded = source::load_from(
        workspace,
        Needs {
            functions: measures,
            tokens: settings
                .dupes
                .as_ref()
                .map(|dupes| (dupes.mode, dupes.ignore_imports, dupes.ignore_string_values)),
        },
        &|path, edition, take_heavy| read_source_file(run, path, edition, take_heavy),
    );
    drop(phase);
    let mut part = SourcePart {
        metrics: if run.counts_health() {
            function_metrics(&loaded, settings)
        } else {
            Metrics::default()
        },
        file_scores: settings
            .complexity
            .as_ref()
            .filter(|_| settings.scores)
            .map(|complexity| crate::hotspots::file_scores(&loaded, &complexity.exclude)),
        ..SourcePart::default()
    };
    if let Some(size) = &settings.size {
        let _phase = progress.phase("Measuring the files");
        part.size = Some(size::section(&size::Inputs {
            workspace,
            loaded: &loaded,
            settings: size,
            changes: settings.changes.as_ref(),
            enforced: run.enforces(RustGateName::FileGrowth),
            scope,
        })?);
    }
    if let Some(complexity) = &settings.complexity {
        let _phase = progress.phase("Measuring the complexity");
        let coverage = settings
            .coverage
            .as_ref()
            .map(|lcov| crap::join(lcov, &loaded, workspace.root.as_std_path()))
            .transpose()?;
        part.complexity = Some(complexity::section(
            &loaded,
            complexity,
            run.enforces(RustGateName::HealthFindings),
            scope,
            coverage.as_ref(),
        ));
    }
    if let Some(dupes) = &settings.dupes {
        let gates = dupes::Enforce {
            clones: run.enforces(RustGateName::DuplicationFindings),
            threshold: run.enforces(RustGateName::DuplicationThreshold),
        };
        part.dupes = Some(dupes::section(&loaded, dupes, gates, scope, *progress)?);
        part.metrics.duplication_percentage =
            part.dupes
                .as_ref()
                .and_then(|checked| match checked.section.facts.detail {
                    Detail::Dupes {
                        duplication_percentage,
                    } => Some(duplication_percentage),
                    _ => None,
                });
    }
    if run.spec.inspect.is_some() {
        part.functions = loaded
            .files
            .into_iter()
            .map(|file| (file.path, file.functions))
            .collect();
    }
    Ok(part)
}

/// The function counts of the health score. Each count leaves out the files
/// that the `exclude` list of its own check names.
fn function_metrics(loaded: &Loaded, settings: &SourceSettings) -> Metrics {
    let count = |exclude: &[String], keep: &dyn Fn(&Function) -> bool| -> (usize, usize) {
        let functions = loaded
            .files
            .iter()
            .filter(|file| !matches_prefix(&file.path, exclude))
            .flat_map(|file| &file.functions);
        functions.fold((0, 0), |(all, kept), function| {
            (all + 1, kept + usize::from(keep(function)))
        })
    };
    let complexity = settings.complexity.as_ref().map(|complexity| {
        count(&complexity.exclude, &|function| {
            function.cyclomatic >= CRITICAL_CYCLOMATIC
        })
    });
    let size = settings.size.as_ref().map(|size| {
        count(&size.exclude, &|function| {
            function.line_count() > LARGE_FUNCTION_LINES
        })
    });
    Metrics {
        total_files: loaded.files.len(),
        complexity_functions: complexity.map(|(all, _)| all),
        critical_functions: complexity.map(|(_, kept)| kept),
        size_functions: size.map(|(all, _)| all),
        large_functions: size.map(|(_, kept)| kept),
        ..Metrics::default()
    }
}

/// The section of the parse gate.
fn parse_section(run: &ResolvedRun<'_>, enforced: bool) -> Checked<Body> {
    let gates::Evaluation {
        outcomes,
        unreadable,
    } = gates::evaluate(&run.workspace, enforced, &|path, edition| match run
        .files
        .get(path, edition)
        .as_ref()
    {
        Ok(data) => Ok(data.outcome),
        Err(failure) => Err(failure.clone()),
    });
    for file in &unreadable {
        console::warn(&format!(
            "cannot read `{}`, so the parse-error gate does not judge it: {}",
            file.path, file.error
        ));
    }
    let gates = outcomes;
    let findings: Vec<Finding> = gates
        .get(&RustGateName::ParseError)
        .map_or_default(|outcome| {
            outcome
                .files
                .iter()
                .map(|file| {
                    Finding::new(Draft {
                        check: CheckName::Parse.as_str(),
                        rule: RustGateName::ParseError.as_str(),
                        severity: Severity::Error,
                        message: gates::parse_message(file).to_owned(),
                        location: Location {
                            path: file.path.clone(),
                            line: None,
                            column: None,
                            end_line: None,
                        },
                        identity: &[&file.path],
                        category: Category::BugRisk,
                        impact: Impact::Major,
                    })
                    .with_actions(vec![Action::new(
                        "fix-syntax",
                        false,
                        "Fix the syntax error so the file parses",
                    )])
                })
                .collect()
        });
    let facts = Facts::new("parse", findings.len());
    Checked {
        report: Body::Parse,
        section: Section {
            findings,
            facts,
            gates,
        },
    }
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "unit tests assert loader skip invariants directly"
)]
mod tests {
    use super::*;

    #[test]
    fn generated_file_reaching_nothing_skips_parse_when_scan_is_only_need() {
        let broken_generated = "// @generated by a tool\npub fn f( {\n";
        let needs = SourceNeeds {
            scan: true,
            ..Default::default()
        };
        let data = load_file_data("src/gen.rs", Edition::Edition2024, broken_generated, needs)
            .expect("scan-only load skips the parse");
        assert_eq!(data.outcome, ParseOutcome::Parsed);
        assert!(data.skipped_parse);
        assert!(data.generated);
        assert_eq!(data.scan, Some(Scan::default()));
    }

    #[test]
    fn generated_file_reaching_nothing_parses_when_another_need_is_set() {
        let valid_generated = "// @generated by a tool\npub static W: &[&str] = &[\"a\"];\n";
        let needs = SourceNeeds {
            scan: true,
            graph: true,
            ..Default::default()
        };
        let data = load_file_data("src/gen.rs", Edition::Edition2024, valid_generated, needs)
            .expect("graph need parses the file");
        assert_eq!(data.outcome, ParseOutcome::Parsed);
        assert!(!data.skipped_parse);
        assert_eq!(data.scan, Some(Scan::default()));
        assert!(data.facts.lock().expect("lock facts").as_ref().is_some());
    }

    #[test]
    fn generated_file_parse_failure_still_returns_scan_when_other_need_is_set() {
        let broken_generated = "// @generated by a tool\npub fn f( {\n";
        let needs = SourceNeeds {
            parse: true,
            scan: true,
            graph: true,
            ..Default::default()
        };
        let data = load_file_data("src/gen.rs", Edition::Edition2024, broken_generated, needs)
            .expect("generated skip preserves scan on parse failure");
        assert!(matches!(data.outcome, ParseOutcome::Failed { .. }));
        assert!(!data.skipped_parse);
        assert!(data.generated);
        assert_eq!(data.scan, Some(Scan::default()));
        assert!(data.facts.lock().expect("lock facts").is_none());
        assert!(data.source.is_none());
        assert!(data.code.is_none());
    }

    #[test]
    fn the_penalty_checks_are_check_names_in_run_order() {
        let names: Vec<&str> = CheckName::ALL
            .iter()
            .map(|name| name.as_str())
            .filter(|name| crate::health::Penalties::CHECKS.contains(name))
            .collect();
        assert_eq!(names, crate::health::Penalties::CHECKS);
    }
}
