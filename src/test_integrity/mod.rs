//! Preview test-integrity rules on the workspace syntax trees and module graph.
//!
//! Four graph-decidable rules detect low-signal tests without running them:
//! - `test-empty-body`: a test function with an empty body.
//! - `test-no-assertions`: a non-empty test function with no observable check.
//! - `test-discarded-result`: a test statement that discards a call or block
//!   result with `let _ = ...` or `_ = ...`.
//! - `test-no-production-reach`: a test function that statically reaches zero
//!   production items of the workspace.
//!
//! All four rules are `preview` (off by default). Enable them with
//! `cargo fallow check --preview`, or configure individual rules in
//! `[workspace.metadata.fallow.rules]`.

mod analyze;
mod reach;

pub use analyze::{FileTests, extract as extract_file};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use serde::Serialize;

use crate::console::{Progress, printable};
use crate::finding::{self as shared, Category, Draft, Impact, Location, Severity};
use crate::gates::count_gate;
use crate::graph::Graph;
use crate::report::RustGateName as Gate;
use crate::rules::{Level, Rules};
use crate::scope::Scope;
use crate::section::{Checked, Detail, Facts, Section};
use crate::structure::report::{Action, Report, plural, shared_actions};
use reach::Reached;

/// The check name.
pub const CHECK: &str = "test-integrity";

/// One test-integrity rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    /// A test function whose body has zero statements and no tail expression.
    EmptyBody,
    /// A non-empty test function with no observable assertion or check.
    NoAssertions,
    /// A test statement that discards a call or block result via `let _ = ...`.
    DiscardedResult,
    /// A test function that statically reaches zero production workspace items.
    NoProductionReach,
}

impl Rule {
    /// Every test-integrity rule, in report order.
    pub const ALL: [Self; 4] = [
        Self::EmptyBody,
        Self::NoAssertions,
        Self::DiscardedResult,
        Self::NoProductionReach,
    ];

    /// The kebab-case rule name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EmptyBody => "test-empty-body",
            Self::NoAssertions => "test-no-assertions",
            Self::DiscardedResult => "test-discarded-result",
            Self::NoProductionReach => "test-no-production-reach",
        }
    }

    /// Short description for SARIF rule metadata.
    const fn sarif_description(self) -> &'static str {
        match self {
            Self::EmptyBody => "A test function has an empty body.",
            Self::NoAssertions => "A test function has no observable assertion or check.",
            Self::DiscardedResult => "A test discards a call or block result with `let _ = ...`.",
            Self::NoProductionReach => {
                "A test function statically reaches zero production items of the workspace."
            }
        }
    }

    /// The effective severity for this rule, or `None` when the rule is off.
    pub fn effective_severity(self, rules: &Rules, preview: bool) -> Option<Severity> {
        match rules.level(&[self.as_str()]) {
            Some(Level::Error) => Some(Severity::Error),
            Some(Level::Warn) => Some(Severity::Warn),
            Some(Level::Off) => None,
            None => preview.then_some(Severity::Warn),
        }
    }
}

/// True when `[workspace.metadata.fallow.rules]` explicitly enables at least
/// one test-integrity rule (`warn` or `error`).
pub fn has_enabled_rules(rules: &Rules) -> bool {
    Rule::ALL.iter().any(|rule| {
        matches!(
            rules.level(&[rule.as_str()]),
            Some(Level::Error | Level::Warn)
        )
    })
}

/// One test-integrity finding in the section JSON report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "TestIntegrityFinding")]
pub struct Finding {
    /// The rule name (`test-empty-body`, `test-no-assertions`,
    /// `test-discarded-result`, or `test-no-production-reach`).
    pub rule: &'static str,
    /// The file, relative to the workspace root.
    pub path: String,
    /// The one-based line number.
    pub line: u32,
    /// The one-based column number.
    pub column: u32,
    /// The qualified test function name in its file.
    pub test: String,
    /// The message.
    pub message: String,
    /// The next steps.
    pub actions: Vec<Action>,
}

/// The summary of a `test-integrity` section.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "TestIntegritySummary")]
pub struct Summary {
    /// Number of test functions analyzed.
    pub tests: usize,
    /// Number of `test-empty-body` findings.
    pub empty_body: usize,
    /// Number of `test-no-assertions` findings.
    pub no_assertions: usize,
    /// Number of `test-discarded-result` findings.
    pub discarded_result: usize,
    /// Number of `test-no-production-reach` findings.
    pub no_production_reach: usize,
    /// Number of `test-no-assertions` and `test-no-production-reach` findings
    /// that the report leaves out, because code that the graph does not have
    /// can make them wrong.
    pub held: usize,
}

/// Effective severities for the four preview rules in one run.
#[derive(Clone, Copy)]
struct RuleSeverities {
    empty_body: Option<Severity>,
    no_assertions: Option<Severity>,
    discarded_result: Option<Severity>,
    no_production_reach: Option<Severity>,
}

impl RuleSeverities {
    fn of(rules: &Rules, preview: bool) -> Self {
        Self {
            empty_body: Rule::EmptyBody.effective_severity(rules, preview),
            no_assertions: Rule::NoAssertions.effective_severity(rules, preview),
            discarded_result: Rule::DiscardedResult.effective_severity(rules, preview),
            no_production_reach: Rule::NoProductionReach.effective_severity(rules, preview),
        }
    }

    const fn needs_reach(self) -> bool {
        self.no_assertions.is_some() || self.no_production_reach.is_some()
    }

    fn active_rules(self) -> Vec<&'static str> {
        [
            (self.empty_body.is_some(), Rule::EmptyBody),
            (self.no_assertions.is_some(), Rule::NoAssertions),
            (self.discarded_result.is_some(), Rule::DiscardedResult),
            (self.no_production_reach.is_some(), Rule::NoProductionReach),
        ]
        .into_iter()
        .filter_map(|(active, rule)| active.then_some(rule.as_str()))
        .collect()
    }
}

/// The results of the rules for the tests of one run.
#[derive(Default)]
struct Collected {
    findings: Vec<Finding>,
    /// One finding in the shared shape for each entry of `findings`, in the
    /// same order.
    shared: Vec<shared::Finding>,
    ids: shared::Ids,
    /// The number of findings that code outside the graph can make wrong.
    held: usize,
}

impl Collected {
    /// True when `reached` proves the finding of `rule`. An unknown answer
    /// counts a held finding, when the scope shows findings at the place.
    fn decides(
        &mut self,
        rule: Rule,
        reached: Reached,
        path: &str,
        line: u32,
        scope: &Scope,
    ) -> bool {
        if reached == Reached::Unknown && is_visible(rule, path, line, scope) {
            self.held += 1;
        }
        reached == Reached::No
    }
}

/// Runs the test-integrity check on `graph` using the per-file test facts in
/// `loaded_tests`.
pub fn section(
    graph: &Graph,
    preview: bool,
    enforced: bool,
    scope: &Scope,
    progress: Progress,
    loaded_tests: &FxHashMap<String, Arc<FileTests>>,
) -> Checked<Report<Summary, Finding>> {
    let _phase = progress.phase("Checking test integrity");

    let (files_seen, file_tests) = collect_file_tests(graph, loaded_tests);
    let severities = RuleSeverities::of(scope.rules(), preview);
    let reach_map = if severities.needs_reach() {
        reach::compute(graph, &file_tests)
    } else {
        FxHashMap::default()
    };

    let mut total_tests = 0usize;
    let mut collected = Collected::default();

    for path in files_seen {
        let Some(tests) = file_tests.get(path) else {
            continue;
        };
        for func in tests.functions.iter().filter(|func| func.is_test) {
            total_tests += 1;
            let reach = reach_map
                .get(&(path.to_owned(), func.line, func.column))
                .copied()
                .unwrap_or_default();
            evaluate_test(path, func, reach, severities, scope, &mut collected);
        }
    }

    build_checked(
        total_tests,
        collected,
        enforced,
        scope,
        severities.active_rules(),
    )
}

fn collect_file_tests<'a>(
    graph: &'a Graph,
    loaded_tests: &'a FxHashMap<String, Arc<FileTests>>,
) -> (BTreeSet<&'a str>, FxHashMap<String, &'a FileTests>) {
    let mut files_seen: BTreeSet<&'a str> = BTreeSet::new();
    for item in &graph.items {
        let path = graph.item_file(item);
        if !graph.crates[item.krate].consumer && !graph.generated_files.contains(path) {
            files_seen.insert(path);
        }
    }
    let mut file_tests: FxHashMap<String, &'a FileTests> = FxHashMap::default();
    for path in &files_seen {
        if let Some(tests) = loaded_tests.get(*path) {
            file_tests.insert((*path).to_owned(), tests.as_ref());
        }
    }
    (files_seen, file_tests)
}

fn build_checked(
    total_tests: usize,
    collected: Collected,
    enforced: bool,
    scope: &Scope,
    active_rules: Vec<&'static str>,
) -> Checked<Report<Summary, Finding>> {
    let Collected {
        findings,
        shared: mut shared_findings,
        held,
        ..
    } = collected;
    let summary = Summary {
        tests: total_tests,
        empty_body: 0,
        no_assertions: 0,
        discarded_result: 0,
        no_production_reach: 0,
        held,
    };
    let mut report = Report::new(CHECK, summary, findings);
    report.retain_baseline(scope, &mut shared_findings);
    count_summary(&mut report);

    let error_count = shared_findings
        .iter()
        .filter(|finding| {
            finding.severity == Severity::Error
                || (scope.fail_on_findings() && finding.severity == Severity::Warn)
        })
        .count();
    let gates = BTreeMap::from([(
        Gate::TestIntegrityFindings,
        count_gate(error_count, enforced),
    )]);
    report.gate_outcomes = gates.clone();
    let facts = Facts {
        detail: Detail::TestIntegrity { active_rules },
        ..Facts::new(CHECK, shared_findings.len())
    };
    Checked {
        report,
        section: Section {
            findings: shared_findings,
            facts,
            gates,
        },
    }
}

fn evaluate_test(
    path: &str,
    func: &analyze::FnFact,
    reach: reach::TestReach,
    severities: RuleSeverities,
    scope: &Scope,
    collected: &mut Collected,
) {
    if func.is_empty {
        if let Some(severity) = severities.empty_body {
            push_finding(
                Rule::EmptyBody,
                severity,
                path,
                func.line,
                func.column,
                &func.qual_path,
                format!("Test `{}` has an empty body.", func.qual_path),
                vec![Action::manual(
                    "implement-or-remove-test",
                    "Add test assertions or remove the empty test",
                )],
                &[path, &func.qual_path],
                &[&func.item],
                scope,
                collected,
            );
        }
        return;
    }

    if let Some(severity) = severities.no_assertions
        && !func.same_file_assertion
        && collected.decides(Rule::NoAssertions, reach.assertion, path, func.line, scope)
    {
        push_finding(
            Rule::NoAssertions,
            severity,
            path,
            func.line,
            func.column,
            &func.qual_path,
            format!(
                "Test `{}` has no observable assertion or check.",
                func.qual_path
            ),
            vec![Action::manual(
                "add-assertion",
                "Assert the expected outcome or return a Result",
            )],
            &[path, &func.qual_path],
            &[&func.item],
            scope,
            collected,
        );
    }

    if let Some(severity) = severities.discarded_result {
        report_discards(path, func, severity, scope, collected);
    }

    if let Some(severity) = severities.no_production_reach
        && collected.decides(
            Rule::NoProductionReach,
            reach.production,
            path,
            func.line,
            scope,
        )
    {
        push_finding(
            Rule::NoProductionReach,
            severity,
            path,
            func.line,
            func.column,
            &func.qual_path,
            format!(
                "Test `{}` reaches zero production items of the workspace.",
                func.qual_path
            ),
            vec![Action::manual(
                "exercise-production-code",
                "Call production code under test or remove the dead test",
            )],
            &[path, &func.qual_path],
            &[&func.item],
            scope,
            collected,
        );
    }
}

/// Adds a finding for each discarded result in the body of `func`.
fn report_discards(
    path: &str,
    func: &analyze::FnFact,
    severity: Severity,
    scope: &Scope,
    collected: &mut Collected,
) {
    for discard in &func.discarded_results {
        push_finding(
            Rule::DiscardedResult,
            severity,
            path,
            discard.line,
            discard.column,
            &func.qual_path,
            format!(
                "Test `{}` discards the result of `{}`.",
                func.qual_path, discard.target
            ),
            vec![Action::manual(
                "assert-result",
                "Assert the returned value or error instead of discarding it",
            )],
            &[path, &func.qual_path, &discard.target],
            &[&func.item, &discard.text],
            scope,
            collected,
        );
    }
}

fn count_summary(report: &mut Report<Summary, Finding>) {
    let mut empty_body = 0usize;
    let mut no_assertions = 0usize;
    let mut discarded_result = 0usize;
    let mut no_production_reach = 0usize;
    for finding in &report.findings {
        match finding.rule {
            "test-empty-body" => empty_body += 1,
            "test-no-assertions" => no_assertions += 1,
            "test-discarded-result" => discarded_result += 1,
            "test-no-production-reach" => no_production_reach += 1,
            _ => {}
        }
    }
    report.summary.empty_body = empty_body;
    report.summary.no_assertions = no_assertions;
    report.summary.discarded_result = discarded_result;
    report.summary.no_production_reach = no_production_reach;
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared finding builder for the four test-integrity rules"
)]
fn push_finding(
    rule: Rule,
    severity: Severity,
    path: &str,
    line: u32,
    column: u32,
    test: &str,
    message: String,
    actions: Vec<Action>,
    identity: &[&str],
    anchor: &[&str],
    scope: &Scope,
    collected: &mut Collected,
) {
    let shared = shared::Finding::new(Draft {
        check: CHECK,
        rule: rule.as_str(),
        severity,
        message: message.clone(),
        location: Location::at(path.to_owned(), line, column),
        identity,
        category: Category::BugRisk,
        impact: Impact::Major,
    })
    .with_anchor(anchor)
    .with_actions(shared_actions(&actions));
    let shared = collected.ids.unique(shared);
    if !is_visible(rule, path, line, scope) {
        return;
    }

    collected.findings.push(Finding {
        rule: rule.as_str(),
        path: path.to_owned(),
        line,
        column,
        test: test.to_owned(),
        message,
        actions,
    });
    collected.shared.push(shared);
}

/// True when the scope keeps a finding of `rule` and no suppression comment
/// hides it. A comment that hides it counts as used, so the check for stale
/// comments does not report it.
fn is_visible(rule: Rule, path: &str, line: u32, scope: &Scope) -> bool {
    scope.keeps(path) && !scope.hides(CHECK, rule.as_str(), path, Some(&(line..=line)))
}

/// The human report body without its gate block.
pub fn human_body(report: &Report<Summary, Finding>) -> String {
    let mut text = format!(
        "Test integrity (preview): {} {} analyzed, {} {}.\n",
        report.summary.tests,
        plural(report.summary.tests, "test", "tests"),
        report.total_issues,
        plural(report.total_issues, "finding", "findings"),
    );
    for finding in &report.findings {
        let _ = writeln!(
            text,
            "  {}: {}:{}:{} ({})",
            finding.rule,
            printable(&finding.path),
            finding.line,
            finding.column,
            printable(&finding.test),
        );
    }
    let held = report.summary.held;
    if held > 0 {
        let _ = writeln!(
            text,
            "{held} {} not reported, because code that the graph does not have can make {} wrong.",
            plural(held, "finding is", "findings are"),
            plural(held, "it", "them"),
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
