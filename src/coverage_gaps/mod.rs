//! The code that no test runs: `health --coverage-gaps`.
//!
//! - `untested-file`: a source file with functions, and no test runs one.
//! - `untested-export`: a `pub` function or method of a library that no test
//!   runs, in a file with other tested code.
//!
//! With `--coverage`, the `DA` lines of the LCOV file decide. A file or a
//! function with no line in the data gives no finding, because the build that
//! wrote the data did not have it. Without `--coverage`, the module graph
//! decides: [`reach`] walks from the test code through each name that the code
//! can use. A crate that code outside the graph can call gives no finding.

mod evidence;
mod reach;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rustc_hash::FxHashSet;
use serde::Serialize;

use crate::call::Place;
use crate::console::{Progress, printable};
use crate::finding::{self as shared, Category, Draft, Impact, Location, Severity};
use crate::gates::count_gate;
use crate::graph::extract::{ItemKind, Vis};
use crate::graph::{CrateKind, Graph, Item, ItemId};
use crate::modules::matches_prefix;
use crate::report::RustGateName as Gate;
use crate::scope::Scope;
use crate::section::{Checked, Facts, Section};
use crate::structure::boundaries::sources::read_calls;
use crate::structure::crap::Lcov;
use crate::structure::report::{Action, Report, plural, shared_actions};
use crate::workspace::Workspace;

/// The check name.
pub const CHECK: &str = "coverage-gaps";

/// One rule of the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// No test runs a function of the file.
    UntestedFile,
    /// No test runs the `pub` function of a library.
    UntestedExport,
}

impl Rule {
    /// Each rule, in report order.
    pub const ALL: [Self; 2] = [Self::UntestedFile, Self::UntestedExport];

    /// The rule name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UntestedFile => "untested-file",
            Self::UntestedExport => "untested-export",
        }
    }

    const fn sarif_description(self) -> &'static str {
        match self {
            Self::UntestedFile => "No test runs a function of the file.",
            Self::UntestedExport => "No test runs the public function of the library.",
        }
    }
}

/// The data that decides which code a test runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "CoverageGapsSource")]
pub enum Source {
    /// The `DA` lines of the LCOV file of `--coverage`.
    Lcov,
    /// The module graph: the code that the test code can use.
    Static,
}

/// One coverage gap.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "CoverageGapsFinding")]
pub struct Finding {
    /// `untested-file` or `untested-export`.
    pub rule: &'static str,
    /// The file, relative to the workspace root.
    pub path: String,
    /// The one-based line of the function name. An `untested-file` finding has
    /// none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// The one-based column of the function name. An `untested-file` finding
    /// has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// The path of the function from its crate root. An `untested-file` finding
    /// has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export: Option<String>,
    /// The number of functions in the file, for an `untested-file` finding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functions: Option<usize>,
    /// The message.
    pub message: String,
    /// The next steps.
    pub actions: Vec<Action>,
}

/// The counts of the check.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "CoverageGapsSummary")]
pub struct Summary {
    /// The data that decides which code a test runs.
    pub source: Source,
    /// The library and binary files with a function outside test code and outside
    /// `impl Trait for Type` blocks.
    pub runtime_files: usize,
    /// The runtime files with a function that a test runs.
    pub covered_files: usize,
    /// `covered_files` as a percentage of the runtime files that the data
    /// decides, rounded to 1 decimal. It is 100 when the data decides no file.
    pub file_coverage_pct: f64,
    /// The `untested-file` findings.
    pub untested_files: usize,
    /// The `untested-export` findings.
    pub untested_exports: usize,
    /// The runtime files that the data does not decide. They give no finding.
    pub undecided_files: usize,
    /// The packages with code that the module graph does not have, or that such
    /// code can call. Only a run without `--coverage` has them.
    pub undecided_packages: Vec<String>,
}

/// What a run of the check reads.
pub struct Inputs<'a> {
    /// The module graph of the workspace.
    pub graph: &'a Graph,
    /// The workspace, for the manifests and the documentation.
    pub workspace: &'a Workspace,
    /// The data of `--coverage`.
    pub lcov: Option<&'a Lcov>,
    /// The number of lines of a source file.
    pub lines: &'a dyn Fn(&str) -> Option<u32>,
    /// The `exclude` list of `health`.
    pub exclude: &'a [String],
    /// True when the gate is enforced.
    pub enforced: bool,
    /// The findings that the report keeps.
    pub scope: &'a Scope,
    /// The progress lines.
    pub progress: Progress,
}

/// The item at the place of each finding, by file.
type Items = BTreeMap<String, BTreeMap<Place, shared::Call>>;

/// The answer for one file or one function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Run {
    /// The data shows that no test runs it.
    No,
    /// The data does not decide.
    Unknown,
    /// A test runs it.
    Yes,
}

/// One function of a file. Two crates can hold one file, for example a binary
/// and a library, so the answers of both crates join.
struct Unit {
    item: ItemId,
    export: bool,
    /// True for a method of an `impl Trait for Type` block. It can show that a test
    /// runs the file, but it is no gap by itself.
    trait_impl: bool,
    run: Run,
}

/// The functions of each file, by the line and the column of their names.
type Files<'g> = BTreeMap<&'g str, BTreeMap<(u32, u32), Unit>>;

/// Runs the check.
pub fn section(inputs: &Inputs<'_>) -> Checked<Report<Summary, Finding>> {
    let _phase = inputs.progress.phase("Checking the coverage gaps");
    let graph = inputs.graph;
    let (files, undecided_packages) = match inputs.lcov {
        Some(lcov) => (
            units(inputs, &|item| lcov_run(inputs, lcov, item)),
            Vec::new(),
        ),
        None => {
            let evidence = evidence::Evidence::read(graph, inputs.workspace);
            let reach = reach::compute(graph, &evidence);
            let files = units(inputs, &|id| {
                if reach.reached[id] {
                    Run::Yes
                } else if reach.undecided[graph.items[id].krate] {
                    Run::Unknown
                } else {
                    Run::No
                }
            });
            let packages: BTreeSet<String> = graph
                .crates
                .iter()
                .zip(&reach.undecided)
                .filter(|(krate, undecided)| **undecided && is_runtime(krate.kind))
                .map(|(krate, _)| krate.package.clone())
                .collect();
            (files, packages.into_iter().collect())
        }
    };
    let mut findings = Vec::new();
    let (mut covered_files, mut undecided_files) = (0, 0);
    for (path, units) in &files {
        match units.values().map(|unit| unit.run).max() {
            Some(Run::Yes) => {
                covered_files += 1;
                findings.extend(
                    units
                        .values()
                        .filter(|unit| unit.export && unit.run == Run::No)
                        .map(|unit| export_finding(graph, path, unit.item, inputs.lcov.is_some())),
                );
            }
            Some(Run::Unknown) | None => undecided_files += 1,
            Some(Run::No) => {
                let functions = units.values().filter(|unit| !unit.trait_impl).count();
                findings.push(file_finding(path, functions, inputs.lcov.is_some()));
            }
        }
    }
    let decided = files.len() - undecided_files;
    let summary = Summary {
        source: if inputs.lcov.is_some() {
            Source::Lcov
        } else {
            Source::Static
        },
        runtime_files: files.len(),
        covered_files,
        file_coverage_pct: percentage(covered_files, decided),
        untested_files: 0,
        untested_exports: 0,
        undecided_files,
        undecided_packages,
    };
    checked(summary, findings, inputs)
}

/// The functions that the scope keeps, with the answer of `run`.
fn units<'g>(inputs: &Inputs<'g>, run: &dyn Fn(ItemId) -> Run) -> Files<'g> {
    let graph = inputs.graph;
    // A test target can compile a file of the package with `#[path = ".."]`.
    let run_elsewhere: FxHashSet<(&str, u32, u32)> = graph
        .items
        .iter()
        .enumerate()
        .filter(|(id, item)| !is_runtime(graph.crates[item.krate].kind) && run(*id) == Run::Yes)
        .map(|(_, item)| (graph.item_file(item), item.line, item.column))
        .collect();
    let mut files = Files::new();
    for (id, item) in graph.items.iter().enumerate() {
        let krate = &graph.crates[item.krate];
        if krate.consumer || !is_runtime(krate.kind) || !has_testable_code(item) {
            continue;
        }
        let path = graph.item_file(item);
        if graph.generated_files.contains(path)
            || matches_prefix(path, inputs.exclude)
            || !inputs.scope.keeps(path)
        {
            continue;
        }
        let export =
            krate.kind == CrateKind::Lib && item.vis == Vis::Public && !item.flags.trait_impl;
        let answer = if run_elsewhere.contains(&(path, item.line, item.column)) {
            Run::Yes
        } else {
            run(id)
        };
        files
            .entry(path)
            .or_default()
            .entry((item.line, item.column))
            .and_modify(|unit| {
                unit.run = unit.run.max(answer);
                unit.export |= export;
            })
            .or_insert(Unit {
                item: id,
                export,
                trait_impl: item.flags.trait_impl,
                run: answer,
            });
    }
    files.retain(|_, units| units.values().any(|unit| !unit.trait_impl));
    files
}

const fn is_runtime(kind: CrateKind) -> bool {
    matches!(kind, CrateKind::Lib | CrateKind::Bin)
}

/// True for a function with a body that a test can run. A method of a `trait`
/// block can have no body, so it does not count.
const fn has_testable_code(item: &Item) -> bool {
    matches!(item.kind, ItemKind::Function | ItemKind::Method)
        && !item.test_only
        && !item.flags.test_fn
        && !item.flags.trait_item
}

/// The answer of the LCOV data for one function: the counts of the lines from
/// its name to its end. The compiler can run a `const fn`, and the data does
/// not count such a run.
fn lcov_run(inputs: &Inputs<'_>, lcov: &Lcov, id: ItemId) -> Run {
    let item = &inputs.graph.items[id];
    let path = inputs.graph.item_file(item);
    let Some(counts) = lcov.lines_of(path) else {
        return Run::Unknown;
    };
    let last = counts.keys().next_back().copied().unwrap_or(0);
    // A line after the end of the file shows that the data is older than the
    // file. The complexity check gives the warning.
    if (inputs.lines)(path).is_none_or(|lines| last > lines) {
        return Run::Unknown;
    }
    let mut own = counts
        .range(item.line..=item.end_line.max(item.line))
        .map(|(_, count)| *count)
        .peekable();
    if own.peek().is_none() {
        Run::Unknown
    } else if own.any(|count| count > 0) {
        Run::Yes
    } else if item.flags.const_fn {
        Run::Unknown
    } else {
        Run::No
    }
}

/// `part` as a percentage of `all`, rounded to 1 decimal.
#[expect(
    clippy::cast_precision_loss,
    reason = "a file count never approaches the f64 integer limit"
)]
fn percentage(part: usize, all: usize) -> f64 {
    if all == 0 {
        return 100.0;
    }
    (part as f64 * 1000.0 / all as f64).round() / 10.0
}

fn file_finding(path: &str, functions: usize, measured: bool) -> Finding {
    Finding {
        rule: Rule::UntestedFile.as_str(),
        path: path.to_owned(),
        line: None,
        column: None,
        export: None,
        functions: Some(functions),
        message: if measured {
            "The coverage data has no executed line in the functions of this file."
        } else {
            "No test code can reach a function of this file."
        }
        .to_owned(),
        actions: vec![Action::manual(
            "add-tests",
            "Add a test that runs the code of the file",
        )],
    }
}

fn export_finding(graph: &Graph, path: &str, id: ItemId, measured: bool) -> Finding {
    let item = &graph.items[id];
    let export = graph.item_path(id);
    Finding {
        rule: Rule::UntestedExport.as_str(),
        path: path.to_owned(),
        line: Some(item.line),
        column: Some(item.column),
        message: if measured {
            format!("The coverage data has no executed line in the public function `{export}`.")
        } else {
            format!("No test code can reach the public function `{export}`.")
        },
        export: Some(export),
        functions: None,
        actions: vec![
            Action::manual("add-tests", "Add a test that calls the function"),
            Action::suppress(
                "// fallow-ignore-next-line untested-export",
                "above-function-declaration",
            ),
        ],
    }
}

fn is_visible(scope: &Scope, finding: &Finding) -> bool {
    let lines = finding.line.map(|line| line..=line);
    !scope.hides(CHECK, finding.rule, &finding.path, lines.as_ref())
}

fn checked(
    summary: Summary,
    findings: Vec<Finding>,
    inputs: &Inputs<'_>,
) -> Checked<Report<Summary, Finding>> {
    let items = items(inputs.workspace, &findings);
    // Two `impl` blocks of one type can have a function with the same path.
    let mut ids = shared::Ids::default();
    let (findings, mut findings_shared): (Vec<Finding>, Vec<shared::Finding>) = findings
        .into_iter()
        .map(|finding| {
            let shared = ids.unique(shared_finding(&finding, &items));
            (finding, shared)
        })
        .filter(|(finding, _)| is_visible(inputs.scope, finding))
        .unzip();
    let mut report = Report::new(CHECK, summary, findings);
    report.retain_baseline(inputs.scope, &mut findings_shared);
    let count = |rule: Rule| {
        report
            .findings
            .iter()
            .filter(|finding| finding.rule == rule.as_str())
            .count()
    };
    let counts = Rule::ALL.map(|rule| (rule, count(rule)));
    let gate_count = counts
        .iter()
        .filter(|(rule, _)| inputs.scope.counts_for_gate(&[rule.as_str()], false))
        .map(|(_, count)| count)
        .sum();
    let [(_, untested_files), (_, untested_exports)] = counts;
    report.summary.untested_files = untested_files;
    report.summary.untested_exports = untested_exports;
    let gates = BTreeMap::from([(
        Gate::HealthCoverageGaps,
        count_gate(gate_count, inputs.enforced),
    )]);
    report.gate_outcomes.clone_from(&gates);
    let facts = Facts {
        skipped_packages: report.summary.undecided_packages.clone(),
        ..Facts::new(CHECK, report.total_issues)
    };
    Checked {
        report,
        section: Section {
            findings: findings_shared,
            facts,
            gates,
        },
    }
}

/// The place of the function of a finding.
fn place_of(finding: &Finding) -> Option<Place> {
    Some(Place {
        line: finding.line?,
        column: finding.column?,
        name: None,
    })
}

/// The call data of each function, for its `impl` and its `cfg` conditions.
fn items(workspace: &Workspace, findings: &[Finding]) -> Items {
    let mut places: BTreeMap<&str, BTreeSet<Place>> = BTreeMap::new();
    for finding in findings {
        if let Some(place) = place_of(finding) {
            places.entry(&finding.path).or_default().insert(place);
        }
    }
    read_calls(workspace, places)
}

fn shared_finding(finding: &Finding, items: &Items) -> shared::Finding {
    let location = Location {
        path: finding.path.clone(),
        line: finding.line,
        column: finding.column,
        end_line: None,
    };
    let export = finding.export.as_deref().unwrap_or_default();
    let item = items.get(&finding.path).zip(place_of(finding));
    let item = item.and_then(|(items, place)| items.get(&place));
    shared::Finding::new(Draft {
        check: CHECK,
        rule: finding.rule,
        severity: Severity::Warn,
        message: finding.message.clone(),
        location,
        identity: &[&finding.path, export],
        category: Category::BugRisk,
        impact: Impact::Minor,
    })
    .with_anchor(&[item.map_or("", |item| &item.function)])
    .with_actions(shared_actions(&finding.actions))
}

/// The human report body without its gate block.
pub fn human_body(report: &Report<Summary, Finding>) -> String {
    let summary = &report.summary;
    let source = match summary.source {
        Source::Lcov => "LCOV data",
        Source::Static => "static test reachability",
    };
    let mut text = format!(
        "Coverage gaps ({source}): {} of {} {} tested, {} {}.\n",
        summary.covered_files,
        summary.runtime_files,
        plural(summary.runtime_files, "file", "files"),
        report.total_issues,
        plural(report.total_issues, "finding", "findings"),
    );
    for finding in &report.findings {
        let _ = match (finding.line, finding.column, &finding.export) {
            (Some(line), Some(column), Some(export)) => writeln!(
                text,
                "  {}: {}:{line}:{column} ({})",
                finding.rule,
                printable(&finding.path),
                printable(export),
            ),
            _ => {
                let functions = finding.functions.unwrap_or(0);
                writeln!(
                    text,
                    "  {}: {} ({functions} {})",
                    finding.rule,
                    printable(&finding.path),
                    plural(functions, "function", "functions"),
                )
            }
        };
    }
    let undecided = summary.undecided_files;
    if undecided > 0 {
        let reason = match summary.source {
            Source::Lcov => "the coverage data has no current lines for",
            Source::Static => "code that the module graph does not have can call",
        };
        let _ = writeln!(
            text,
            "{undecided} {} not judged, because {reason} {}.",
            plural(undecided, "file is", "files are"),
            plural(undecided, "it", "them"),
        );
    }
    text
}

/// The SARIF rule descriptions.
pub fn sarif_rules() -> BTreeMap<String, String> {
    crate::workspace::text_map(&mut Rule::ALL.iter().map(|rule| {
        (
            rule.as_str().to_owned(),
            rule.sarif_description().to_owned(),
        )
    }))
}
