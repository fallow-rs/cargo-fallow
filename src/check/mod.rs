//! The `check` command: the static checks of the workspace in one run.
//!
//! One run reads `cargo metadata` once. The module graph and the source walk
//! run on two threads: the graph feeds `deps` and `visibility`, and the walk
//! feeds `size`, `complexity` and `dupes`. `files` and `boundaries` read the
//! source on their own threads. Each check gives the same section as its own
//! command, with its own gates. [`report`] joins the sections.
//!
//! `mutants` and `visibility --precise` are not part of the run: they build
//! and run the tests or rust-analyzer, and take minutes.

pub mod report;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::thread;

use fallow_report_protocol::exit_code::EXIT_INVALID_INPUT;

use crate::cli::VisibilityOptions;
use crate::error::{CliError, ErrorCode};
use crate::finding::{Action, Category, Draft, Finding, Impact, Location, Severity};
use crate::format::Format;
use crate::gates::{self, RustGateName};
use crate::graph::{self, Graph, extract::Vis};
use crate::health::{
    self, CRITICAL_CYCLOMATIC, Health, LARGE_FUNCTION_LINES, Metrics, ScopedHealth,
};
use crate::part::{Body, Part};
use crate::policy::{CheckPolicy, RunPolicy};
use crate::render::{self, Progress};
use crate::runner::CheckName;
use crate::runner::session::Session;
use crate::runner::spec::{Growth, HealthCounts, RunSpec, Staleness};
use crate::scope::Scope;
use crate::section::{Checked, Detail, Facts, Section};
use crate::structure::complexity::Function;
use crate::structure::config::{self, matches_prefix};
use crate::structure::report::Report as StructureReport;
use crate::structure::source::{self, Loaded, Needs};
use crate::structure::{boundaries, complexity, crap, dupes, size};
use crate::workspace::{self, Workspace};
use crate::{deps, files, visibility};

/// The options of one `check` run.
#[derive(Debug, Clone)]
pub struct Options {
    /// The `Cargo.toml` of the workspace, when the user gave one.
    pub manifest_path: Option<PathBuf>,
    /// The output format.
    pub format: Format,
    /// True when progress lines stay hidden.
    pub quiet: bool,
    /// The checks to run. Empty means each check.
    pub only: Vec<CheckName>,
    /// The checks to leave out.
    pub skip: Vec<CheckName>,
    /// True when the gate of each check that ran is enforced.
    pub fail_on_issues: bool,
    /// True when the `parse-error` gate is enforced.
    pub fail_on_parse_error: bool,
    /// The ref of `--base` for the file-growth gate of `size`.
    pub base: Option<String>,
    /// True with `--staged`: the file-growth gate compares the index with HEAD.
    pub staged: bool,
    /// The flags for the `cargo metadata` call of `deps`.
    pub cargo_flags: Vec<String>,
    /// The scope flags: `--changed-since` and the baseline flags.
    pub scope: crate::scope::ScopeArgs,
    /// The flags of the file scores, the hotspots and the trend.
    pub health: crate::hotspots::HealthArgs,
    /// The LCOV flags of the CRAP score.
    pub coverage: crate::structure::crap::CoverageArgs,
}

impl Options {
    /// The checks that run, in report order.
    pub fn selected(&self) -> Vec<CheckName> {
        CheckName::ALL
            .into_iter()
            .filter(|name| self.only.is_empty() || self.only.contains(name))
            .filter(|name| !self.skip.contains(name))
            .collect()
    }

    /// The run of these options.
    fn spec(&self) -> Result<RunSpec, CliError> {
        let checks = selected_checks(self)?;
        let mut enforced = BTreeSet::new();
        if self.fail_on_issues {
            enforced.extend(checks.iter().flat_map(|check| check.gates()).copied());
        }
        if self.fail_on_parse_error {
            enforced.insert(RustGateName::ParseError);
        }
        let growth = Growth {
            base: self.base.clone(),
            staged: self.staged,
        };
        Ok(RunSpec {
            manifest_path: self.manifest_path.clone(),
            cargo_flags: self.cargo_flags.clone(),
            quiet: self.quiet,
            scope: self.scope.clone(),
            // A growth finding depends on the old version of the run, so the
            // run does not judge stale baseline entries, the same as `size`.
            staleness: if growth.compares() {
                Staleness::NotJudged
            } else {
                Staleness::Judged
            },
            enforced,
            growth,
            coverage: self.coverage.clone(),
            health: if self.health.needs_functions() {
                HealthCounts::Files
            } else {
                HealthCounts::Score
            },
            ..RunSpec::new("check", checks)
        })
    }
}

/// Runs `check` and returns the process exit code.
pub fn run(options: &Options) -> u8 {
    execute(options)
        .and_then(|report| report.write(options.format))
        .unwrap_or_else(|err| {
            err.emit(options.format);
            EXIT_INVALID_INPUT
        })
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
}

impl SourceSettings {
    /// The tables of the checks of the run.
    fn read(workspace: &Workspace, spec: &RunSpec) -> Result<Self, CliError> {
        let runs = |check: CheckName| spec.checks.contains(&check);
        let complexity: Option<config::Complexity> = runs(CheckName::Complexity)
            .then(|| config::section(workspace, "complexity"))
            .transpose()?;
        if let Some(complexity) = &complexity {
            complexity.validate()?;
        }
        let dupes: Option<config::Duplication> = runs(CheckName::Dupes)
            .then(|| config::section(workspace, "dupes"))
            .transpose()?;
        if let Some(dupes) = &dupes {
            dupes.validate()?;
        }
        Ok(Self {
            scores: false,
            changes: None,
            coverage: None,
            size: runs(CheckName::Size)
                .then(|| config::section(workspace, "size"))
                .transpose()?,
            complexity,
            dupes,
        })
    }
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
    if !size_runs && spec.growth.compares() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--base` and `--staged` need the size check, and this run leaves it out",
        )
        .with_help("Add `size` to `--only`, or remove it from `--skip`."));
    }
    Ok(match (&spec.growth.base, spec.growth.staged) {
        _ if !size_runs => None,
        (Some(base), _) => Some(crate::structure::git::since_base(root, base)?),
        (None, true) => Some(crate::structure::git::staged(root)?),
        (None, false) => None,
    })
}

/// Reads the LCOV file of `--coverage`. The flag needs the complexity check.
fn read_coverage(spec: &RunSpec, workspace: &Workspace) -> Result<Option<crap::Lcov>, CliError> {
    if spec.coverage.path.is_some() && !spec.checks.contains(&CheckName::Complexity) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--coverage` needs the complexity check",
        )
        .with_help("Add `complexity` to `--only`, or remove it from `--skip`."));
    }
    crap::read(&spec.coverage, workspace)
}

/// The checked report of `files`.
type FilesChecked = Checked<StructureReport<files::Summary, files::Finding>>;

/// What the graph thread gives back.
#[derive(Default)]
struct GraphPart {
    /// The `pub` items and the `dead_public` findings of each file.
    dead_counts: Option<crate::hotspots::DeadCounts>,
    deps: Option<Checked<deps::report::DepsReport>>,
    /// The `files` section, from the scans of the graph parse.
    /// The result stays apart, so an error of `files` keeps its place after
    /// the errors of the other checks.
    files: Option<Result<FilesChecked, CliError>>,
    visibility: Option<Checked<visibility::report::VisibilityReport>>,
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
    /// The whole section.
    Done(Box<BoundariesChecked>),
}

impl Boundaries {
    /// The section, with the rules on the module graph from the graph thread.
    fn finish(
        self,
        run: &ResolvedRun<'_>,
        graph_part: Option<&mut GraphPart>,
    ) -> Result<BoundariesChecked, CliError> {
        match self {
            Self::Text(settings, text) => {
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
                boundaries::finish(&settings, text, graph, enforced, &run.scope)
            }
            Self::Done(section) => Ok(*section),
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
    if share_graph {
        let settings = boundaries::settings(workspace)?;
        let text = boundaries::text_part(workspace, &settings, *progress)?;
        Ok(Boundaries::Text(Box::new(settings), text))
    } else {
        let enforced = run.enforces(RustGateName::BoundaryViolations);
        boundaries::section(workspace, enforced, scope, *progress)
            .map(|section| Boundaries::Done(Box::new(section)))
    }
}

/// What the source thread gives back.
#[derive(Default)]
struct SourcePart {
    /// The file scores, when a flag asks for them.
    file_scores: Option<Vec<crate::hotspots::FileScore>>,
    size: Option<Checked<StructureReport<size::Summary, size::Finding>>>,
    complexity: Option<Checked<StructureReport<complexity::Summary, complexity::Finding>>>,
    dupes: Option<Checked<StructureReport<dupes::Summary, dupes::CloneGroup>>>,
    metrics: Metrics,
}

/// The findings of the `feature-unification-drift` rule, when `deps` runs.
fn check_drift(run: &ResolvedRun<'_>) -> Result<Option<deps::drift::Drift>, CliError> {
    run.metadata
        .as_ref()
        .filter(|_| run.runs(CheckName::Deps))
        .map(|metadata| {
            deps::feature_drift(
                &run.workspace,
                metadata,
                run.spec.manifest_path.as_deref(),
                &run.spec.cargo_flags,
            )
        })
        .transpose()
}

/// Loads the workspace, with the resolve of `cargo metadata` when the run needs
/// it.
fn load_workspace(
    spec: &RunSpec,
    progress: Progress,
) -> Result<(Workspace, Option<cargo_metadata::Metadata>), CliError> {
    if spec.resolves {
        let _phase = progress.phase("Resolving the workspace with cargo metadata");
        let (workspace, metadata) =
            workspace::load_resolved(spec.manifest_path.as_deref(), &spec.cargo_flags)?;
        return Ok((workspace, Some(metadata)));
    }
    let _phase = progress.phase("Reading cargo metadata");
    Ok((
        workspace::load(spec.manifest_path.as_deref(), &spec.cargo_flags)?,
        None,
    ))
}

/// Runs the selected checks and joins their sections.
pub fn execute(options: &Options) -> Result<report::CheckReport, CliError> {
    let run = run_spec(&options.spec()?)?;
    let root = run.workspace.root.clone().into_std_path_buf();
    let health = scoped_health(run.metrics, &run.scope);
    let report =
        report::CheckReport::new(run.workspace, run.parts, health)?.with_policy(run.policy);
    crate::hotspots::attach(report, &root, &options.health, run.scores)
}

/// The values of a run that each check reads. It owns them, so the threads
/// share them.
struct ResolvedRun<'s> {
    /// What the command wants.
    spec: &'s RunSpec,
    /// The workspace.
    workspace: Workspace,
    /// The resolve of `cargo metadata`, when the run needs it.
    metadata: Option<cargo_metadata::Metadata>,
    /// The findings that the report keeps.
    scope: Scope,
    /// The options of the visibility check: the flags and the table. A run
    /// without that check does not read the table.
    visibility: VisibilityOptions,
    source: SourceSettings,
    progress: Progress,
}

impl ResolvedRun<'_> {
    /// True when the check is part of the run.
    fn runs(&self, check: CheckName) -> bool {
        self.spec.checks.contains(&check)
    }

    /// True when a flag enforces the gate and the run does not save a baseline.
    fn enforces(&self, gate: RustGateName) -> bool {
        self.scope.enforces(self.spec.enforced.contains(&gate))
    }

    /// A session of one thread, with no graph.
    const fn session(&self) -> Session<'_> {
        Session::new(&self.workspace, &self.visibility, self.progress)
    }
}

/// The result of a run, before a command renders it.
struct Report {
    /// The workspace.
    workspace: Workspace,
    /// The findings that the report keeps.
    scope: Scope,
    /// The parts of the checks that ran, in report order.
    parts: Vec<(CheckName, Part)>,
    /// The policy results of the whole run.
    policy: RunPolicy,
    /// The inputs of the health score.
    metrics: Metrics,
    /// The file scores, when a flag asks for them.
    scores: Option<Vec<crate::hotspots::FileScore>>,
}

/// Loads the workspace, and reads the scope and each table that the run needs.
/// An invalid table stops the run before the work starts.
fn resolve(spec: &RunSpec, progress: Progress) -> Result<ResolvedRun<'_>, CliError> {
    let (workspace, metadata) = load_workspace(spec, progress)?;
    let scope =
        Scope::load(&workspace, &spec.scope)?.narrowed(spec.staleness == Staleness::NotJudged);
    let mut visibility = VisibilityOptions::table_only();
    if spec.checks.contains(&CheckName::Visibility) {
        visibility.cargo_flags.clone_from(&spec.cargo_flags);
        visibility.fail_on_issues =
            scope.enforces(spec.enforced.contains(&RustGateName::VisibilityFindings));
        visibility = visibility::config::resolve(&workspace, &visibility)?;
    }
    let scope = scope.with_visibility_kinds(&visibility.kinds);
    let source = SourceSettings {
        scores: spec.health == HealthCounts::Files,
        changes: growth_changes(spec, &workspace)?,
        coverage: read_coverage(spec, &workspace)?,
        ..SourceSettings::read(&workspace, spec)?
    };
    Ok(ResolvedRun {
        spec,
        workspace,
        metadata,
        scope,
        visibility,
        source,
        progress,
    })
}

/// Runs the checks of `spec` and applies the policy one time.
fn run_spec(spec: &RunSpec) -> Result<Report, CliError> {
    let run = resolve(spec, Progress::new(spec.quiet))?;
    let mut parts: Vec<(CheckName, Part)> = Vec::new();
    if run.runs(CheckName::Parse) {
        let _phase = run.progress.phase("Parsing target root files");
        let checked = parse_section(&run.workspace, run.enforces(RustGateName::ParseError));
        parts.push((CheckName::Parse, part(checked)));
    }
    let results = run_threads(&run)?;
    let metrics = run_metrics(&run.workspace, &results);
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
        workspace: run.workspace,
        scope: run.scope,
        parts,
        policy,
        metrics,
        scores,
    })
}

/// The results of the check threads.
struct Results {
    graph: GraphPart,
    source: SourcePart,
    boundaries: Option<BoundariesChecked>,
    files: Option<FilesChecked>,
}

/// Runs the checks on one thread for each group.
fn run_threads(run: &ResolvedRun<'_>) -> Result<Results, CliError> {
    let needs_graph = run.runs(CheckName::Deps) || run.runs(CheckName::Visibility);
    // The deps and boundary penalties count per source file, so the walk runs
    // for them too.
    let needs_source = [
        CheckName::Deps,
        CheckName::Boundaries,
        CheckName::Size,
        CheckName::Complexity,
        CheckName::Dupes,
    ]
    .into_iter()
    .any(|check| run.runs(check));
    let drift = check_drift(run)?;
    let inputs = GraphInputs {
        run,
        drift: drift.as_ref(),
        share_graph: needs_graph && run.runs(CheckName::Boundaries) && shares_graph(&run.workspace),
    };
    thread::scope(|threads| {
        let graph_thread = needs_graph.then(|| threads.spawn(|| graph_checks(&inputs)));
        let source_thread = needs_source.then(|| threads.spawn(|| source_checks(run)));
        let boundaries_thread = run
            .runs(CheckName::Boundaries)
            .then(|| threads.spawn(|| boundary_thread(run, inputs.share_graph)));
        // With the graph, the files check reads the scans of the graph parse.
        let files_thread = (run.runs(CheckName::Files) && !needs_graph)
            .then(|| threads.spawn(|| files_section(run, None)));
        let mut graph_part = join(graph_thread)?;
        let source_part = join(source_thread)?;
        // The graph thread gives the result of the boundary rules on the
        // module graph. The section joins it with the text rules.
        let boundaries = join(boundaries_thread)?
            .map(|part| part.finish(run, graph_part.as_mut()))
            .transpose()?;
        let files = take_files(graph_part.as_mut(), files_thread)?;
        Ok(Results {
            graph: graph_part.unwrap_or_default(),
            source: source_part.unwrap_or_default(),
            boundaries,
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
    } = results;
    let checked = [
        (CheckName::Deps, graph.deps.map(part)),
        (CheckName::Files, files.map(part)),
        (CheckName::Visibility, graph.visibility.map(part)),
        (CheckName::Boundaries, boundaries.map(part)),
        (CheckName::Size, source.size.map(part)),
        (CheckName::Complexity, source.complexity.map(part)),
        (CheckName::Dupes, source.dupes.map(part)),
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

/// The `files` section. `scans` holds the scans of the graph parse.
fn files_section(
    run: &ResolvedRun<'_>,
    scans: Option<files::FileScans>,
) -> Result<FilesChecked, CliError> {
    files::section(
        &run.workspace,
        run.enforces(RustGateName::UnusedFiles),
        &run.scope,
        run.progress,
        scans,
    )
}

/// The checks that run, or an input error when the flags leave none or when
/// a health flag needs a check that does not run.
fn selected_checks(options: &Options) -> Result<Vec<CheckName>, CliError> {
    let selected = options.selected();
    if selected.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--only` and `--skip` leave no check to run",
        )
        .with_help("Remove a value from `--skip`, or add one to `--only`."));
    }
    options
        .health
        .validate(selected.contains(&CheckName::Complexity))?;
    Ok(selected)
}

/// The inputs of the health score: the source counts with the counts of the
/// graph checks and the boundaries check.
fn run_metrics(workspace: &Workspace, results: &Results) -> Metrics {
    let graph_part = &results.graph;
    let mut metrics = results.source.metrics.clone();
    metrics.public_items = graph_part.public_items;
    metrics.dead_public = graph_part.dead_public;
    metrics.unused_deps = graph_part.unused_deps;
    metrics.declared_dependencies = graph_part.unused_deps.map(|_| {
        workspace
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

/// The health part of the report. The penalties count the whole workspace, so
/// a scoped run gives no score.
fn scoped_health(metrics: Metrics, scope: &Scope) -> Option<Health> {
    health::score(metrics).map(|health| {
        if let Some(filter) = scope.filter() {
            Health::Scoped(ScopedHealth::filtered(filter))
        } else if scope.has_baseline() {
            Health::Scoped(ScopedHealth::baseline())
        } else {
            Health::Score(Box::new(health))
        }
    })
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

/// The `files` section: from the graph thread when it ran there, else from
/// its own thread. Its error comes after the errors of the other checks.
fn take_files(
    graph: Option<&mut GraphPart>,
    own: Option<thread::ScopedJoinHandle<'_, Result<FilesChecked, CliError>>>,
) -> Result<Option<FilesChecked>, CliError> {
    match graph.and_then(|part| part.files.take()) {
        Some(files) => files.map(Some),
        None => join(own),
    }
}

/// The inputs of the checks on the module graph.
struct GraphInputs<'a> {
    run: &'a ResolvedRun<'a>,
    /// The findings of the `feature-unification-drift` rule, when `deps` runs.
    drift: Option<&'a deps::drift::Drift>,
    /// True when the graph thread runs the boundary rules on the module graph.
    share_graph: bool,
}

/// Runs `deps`, `visibility` and `files` on the graphs of one session. With
/// `share_graph`, it also runs the boundary rules on the module graph.
fn graph_checks(inputs: &GraphInputs<'_>) -> Result<GraphPart, CliError> {
    let run = inputs.run;
    let session = run.session();
    let scans = run
        .runs(CheckName::Files)
        .then(|| session.graph_with_scans());
    thread::scope(|threads| {
        let files_thread = scans.map(|scans| threads.spawn(|| files_section(run, Some(scans))));
        let mut part = graph_sections(inputs, &session)?;
        // The boundary rules run after `visibility`, so their memory does not
        // add to its peak.
        part.boundary_rules = inputs.share_graph.then(|| {
            let settings = boundaries::settings(&run.workspace)?;
            boundaries::graph_rules(&run.workspace, &settings, session.graph(), run.progress)
        });
        part.files = join(files_thread).transpose();
        Ok(part)
    })
}

/// The `deps` and `visibility` sections on the graphs of `session`. Each
/// graph is ready before the phase of its check starts.
fn graph_sections(inputs: &GraphInputs<'_>, session: &Session<'_>) -> Result<GraphPart, CliError> {
    let run = inputs.run;
    let ResolvedRun {
        workspace,
        scope,
        progress,
        ..
    } = run;
    let mut part = GraphPart::default();
    if let (Some(metadata), Some(drift)) = (&run.metadata, inputs.drift) {
        let module_graph = session.graph();
        let _phase = progress.phase("Checking the dependencies");
        let enforced = run.enforces(RustGateName::ErrorSeverityFindings);
        let report = deps::report_with(workspace, metadata, module_graph, enforced, scope, drift);
        part.unused_deps = Some(
            report
                .findings
                .iter()
                .filter(|finding| finding.severity == deps::report::Severity::Error)
                // The denominator counts member dependencies only.
                .filter(|finding| finding.rule != deps::report::Rule::UnusedWorkspaceDependency)
                .count(),
        );
        part.deps = Some(deps::section(report));
    }
    if run.runs(CheckName::Visibility) {
        let options = &run.visibility;
        let module_graph = &*session.visibility_graph()?.graph;
        let _phase = progress.phase("Checking the visibility");
        let report = visibility::fast_report(module_graph, options, workspace, scope);
        part.public_items = Some(public_items(module_graph, options));
        part.dead_public = Some(report.summary.dead_public);
        // A scope, a baseline or a kind filter hides findings, so the ratio
        // would read too low. The file scores then have no ratio.
        let all_dead = scope.is_full()
            && !scope.has_baseline()
            && (options.kinds.is_empty()
                || options.kinds.contains(&visibility::FindingKind::DeadPublic));
        part.dead_counts = all_dead.then(|| dead_counts(module_graph, options, &report));
        part.visibility = Some(report.checked());
    }
    Ok(part)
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
            counts.entry(item.file.clone()).or_default().0 += 1;
        }
    }
    for finding in &report.findings {
        if finding.kind == visibility::FindingKind::DeadPublic.label() {
            counts.entry(finding.file.clone()).or_default().1 += 1;
        }
    }
    counts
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

/// Walks the source once and runs `size`, `complexity` and `dupes` on it.
fn source_checks(run: &ResolvedRun<'_>) -> Result<SourcePart, CliError> {
    let ResolvedRun {
        workspace,
        scope,
        source: settings,
        progress,
        ..
    } = run;
    // A `dupes` baseline entry names the functions of each copy.
    let measures = settings.size.is_some()
        || settings.complexity.is_some()
        || (settings.dupes.is_some() && scope.uses_baseline());
    let phase = progress.phase("Reading the source files");
    let loaded = source::load(
        workspace,
        Needs {
            functions: measures,
            tokens: settings
                .dupes
                .as_ref()
                .map(|dupes| (dupes.mode, dupes.ignore_imports)),
        },
    );
    drop(phase);
    let mut part = SourcePart {
        metrics: function_metrics(&loaded, settings),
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
fn parse_section(workspace: &Workspace, enforced: bool) -> Checked<Body> {
    let gates::Evaluation {
        outcomes,
        unreadable,
    } = gates::evaluate(workspace, enforced);
    for file in &unreadable {
        render::warn(&format!(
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
                        message: render::parse_message(file).to_owned(),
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
