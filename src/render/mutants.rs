//! The human and SARIF forms of the `mutants` reports.

use std::collections::BTreeMap;
use std::fmt::Write;

use fallow_report_protocol::GateStatus;
use serde_json::Value;

use super::human::plural;
use super::sarif::{Place, Row, rule_description};
use crate::console::printable;
use crate::mutation::equivalent::{Reason, SkippedMutant};
use crate::mutation::kill_matrix::proposal::{Proposal, Weight};
use crate::mutation::kill_matrix::replay::Replay;
use crate::mutation::kill_matrix::{KillMatrix, MatrixStatus};
use crate::mutation::report::{
    CoverageState, InspectReport, MapSource, MutantRow, Report, StopReason, survivor_message,
};
use crate::mutation::status::{Status, Tier};
use crate::report::RustGateName;
use crate::section::{Checked, Detail, Facts, Section};

/// The rule of each mutant that survived.
pub const SURVIVING_RULE: &str = "surviving-mutant";

/// The severity of a survivor. A survivor counts for the gate, so it is an
/// error. The shared finding and the SARIF level both come from it.
const SURVIVOR_SEVERITY: crate::finding::Severity = crate::finding::Severity::Error;

/// The most source lines that the human form of inspect shows for each side. The
/// JSON form has all lines.
const MAX_CHANGE_LINES: usize = 20;

/// The sections with one line for each mutant. A section with a gate shows only
/// when the report has that gate.
const SECTIONS: [(Status, &str, Option<RustGateName>); 5] = [
    (Status::Survived, "Survived", None),
    (
        Status::Timeout,
        "Timeout",
        Some(RustGateName::TimedOutMutants),
    ),
    (
        Status::NoCoverage,
        "No coverage",
        Some(RustGateName::UncoveredMutants),
    ),
    (Status::Flaky, "Flaky", None),
    (Status::RuntimeError, "Runtime error", None),
];

/// The human body of the `mutants` report without its gate block: the summary
/// first, then the survivors by file.
pub fn human_body(report: &Report) -> String {
    let mut out = String::new();
    // A write to a `String` cannot fail.
    let _ = writeln!(
        out,
        "cargo fallow mutation: {} {}",
        printable(&report.package),
        printable(&report.package_version)
    );
    summary_lines(&mut out, report);
    for (status, title, gate) in SECTIONS {
        if gate.is_none_or(|gate| report.gate_outcomes.contains_key(&gate)) {
            section(&mut out, &report.mutants, status, title);
        }
    }
    verdict_section(&mut out, &report.mutants);
    if let Some(matrix) = &report.kill_matrix {
        kill_matrix_lines(&mut out, matrix);
    }
    if let Some(skipped) = &report.skipped {
        skipped_lines(&mut out, skipped, report.summary.skipped_by_reason.as_ref());
    }
    out.push('\n');
    out
}

/// The text after the gate block: the next step when a mutant survived or failed a gate.
pub fn closing(report: &Report) -> &'static str {
    let mut gates = report.gate_outcomes.values();
    if report.total_issues > 0 || gates.any(|gate| gate.status == GateStatus::Fail) {
        "
Inspect a mutant: cargo fallow mutation --inspect <id>
"
    } else {
        ""
    }
}

fn summary_lines(out: &mut String, report: &Report) {
    let s = &report.summary;
    let score = s.score.map_or_else(
        || "no score".to_owned(),
        |score| format!("score {score:.1}%"),
    );
    let counts = [
        (s.killed, "killed"),
        (s.survived, "survived"),
        (s.timeout, "timeout"),
        (s.flaky, "flaky"),
        (s.no_coverage, "no coverage"),
        (s.compile_error, "compile error"),
        (s.runtime_error, "runtime error"),
        (s.pending, "pending"),
        (s.excluded, "excluded"),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, name)| format!("{count} {name}"))
    .collect::<Vec<_>>()
    .join(", ");
    let noun = plural(s.total, "mutant", "mutants");
    let _ = if counts.is_empty() {
        writeln!(out, "{} {noun}, {score}", s.total)
    } else {
        writeln!(out, "{} {noun}, {score}: {counts}", s.total)
    };
    if let Some(diff) = &report.in_diff {
        let base = diff.base.get(..12).unwrap_or(&diff.base);
        let _ = writeln!(
            out,
            "changed code against {} ({}): {} changed {}, {} {} outside the diff",
            printable(&diff.reference),
            printable(base),
            diff.changed_files,
            plural(diff.changed_files, "file", "files"),
            diff.mutants_outside,
            plural(diff.mutants_outside, "mutant", "mutants"),
        );
        if s.total == 0 {
            out.push_str("no mutant on a changed line\n");
        }
    }
    if let Some(reason) = report.stopped_by {
        let text = match reason {
            StopReason::TimeBudget => "the time budget ended",
            StopReason::LowMemory => "free memory stayed under the floor",
        };
        let _ = writeln!(out, "the run stopped early: {text}");
    }
    if report.guard.kills > 0 {
        let _ = writeln!(out, "memory guard kills: {}", report.guard.kills);
    }
    let selection = &report.selection;
    if selection.enabled {
        let _ = writeln!(
            out,
            "test selection: {} tests in the map, {} with no data, {} test runs, {} doctest runs",
            selection.tests_mapped,
            selection.tests_unmapped.len(),
            selection.tests_run,
            selection.doctests_run
        );
    }
    gap_lines(out, report);
    if selection.resumed > 0 {
        let _ = writeln!(
            out,
            "resumed: {} mutants came from the journal",
            selection.resumed
        );
    }
}

/// The kill matrix: its status, and the redundant test candidates.
fn kill_matrix_lines(out: &mut String, matrix: &KillMatrix) {
    let status = match matrix.status {
        MatrixStatus::Complete => "complete".to_owned(),
        MatrixStatus::Incomplete => {
            format!("incomplete: {}", printable(&matrix.reasons.join(", ")))
        }
    };
    let unique = matrix
        .tests
        .iter()
        .filter(|test| !test.unique_kills.is_empty())
        .count();
    let _ = writeln!(
        out,
        "\nKill matrix ({status}): {} {} with kills, {unique} with a unique kill, {} with coverage and no kill",
        matrix.tests.len(),
        plural(matrix.tests.len(), "test", "tests"),
        matrix.coverage_without_kills.len(),
    );
    if !matrix.inconclusive.is_empty() {
        let _ = writeln!(
            out,
            "Inconclusive tests ({}): selected for an undecided mutant ({}), so none is a candidate and the proposal keeps each one with kills.",
            matrix.inconclusive.len(),
            printable(&matrix.undecided.join(", "))
        );
        for test in &matrix.inconclusive {
            let _ = writeln!(out, "  {}", printable(test));
        }
    }
    if !matrix.candidates.is_empty() {
        let _ = writeln!(
            out,
            "Redundant test candidates ({}): other tests kill each of their mutants. Review each one; equal kill sets make both tests candidates.",
            matrix.candidates.len()
        );
        if !matrix.own_lines.is_empty() {
            let _ = writeln!(
                out,
                "A candidate with own lines executes lines that no other test executes."
            );
        }
        for test in &matrix.candidates {
            let _ = writeln!(out, "  {}{}", printable(test), own_note(matrix, test));
        }
    }
    if let Some(proposal) = &matrix.proposal {
        proposal_lines(out, matrix, proposal);
    }
}

/// The kill matrix of `--from-report`: the line of the package, and the matrix with
/// the proposal of the pins, as a run gives them.
pub fn replay_human(replay: &Replay) -> String {
    let field = |key: &str| {
        replay
            .report
            .get(key)
            .and_then(Value::as_str)
            .map_or_else(|| "?".to_owned(), printable)
    };
    let mut out = format!(
        "cargo fallow mutation: {} {}, the kill matrix of a saved report\n",
        field("package"),
        field("package_version")
    );
    kill_matrix_lines(&mut out, &replay.matrix);
    replay_verdict_lines(&mut out, &replay.report);
    out
}

fn replay_verdict_lines(out: &mut String, report: &Value) {
    let Some(mutants) = report.get("mutants").and_then(Value::as_array) else {
        return;
    };
    let dismissed: Vec<&Value> = mutants
        .iter()
        .filter(|row| row.get("verdict").is_some_and(Value::is_object))
        .collect();
    if dismissed.is_empty() {
        return;
    }
    let _ = writeln!(out, "\nVerdicts ({})", dismissed.len());
    for row in dismissed {
        let file = row.get("file").and_then(Value::as_str).unwrap_or("?");
        let line = row.get("line").and_then(Value::as_u64).unwrap_or(0);
        let id = row.get("id").and_then(Value::as_str).unwrap_or("?");
        let kind = row["verdict"]["kind"].as_str().unwrap_or("?");
        let reason = row["verdict"]["reason"].as_str().unwrap_or("");
        let _ = writeln!(
            out,
            "  {}:{line} [{id}]: {kind} ({})",
            printable(file),
            printable(reason)
        );
    }
}

/// The removal proposal: the tests to remove together, each with the kept tests
/// that kill its mutants, and the `--keep` values that match no test.
fn proposal_lines(out: &mut String, matrix: &KillMatrix, proposal: &Proposal) {
    if !proposal.remove.is_empty() {
        let weight = match proposal.weight {
            Weight::Count => "",
            Weight::Time => " by time",
        };
        let times = match (proposal.keep_ms, proposal.remove_ms) {
            (Some(keep), Some(remove)) => format!("; {keep} ms kept, {remove} ms removed"),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "Removal proposal{weight} ({} to remove together, {} to keep{times}): the kept tests kill each mutant that the removed tests kill. Review each one.",
            proposal.remove.len(),
            proposal.keep.len()
        );
        for removal in &proposal.remove {
            let _ = writeln!(
                out,
                "  {}{}, covered by {}",
                printable(&removal.test),
                own_note(matrix, &removal.test),
                printable(&removal.covered_by.join(", "))
            );
        }
    }
    for pin in &proposal.unmatched_pins {
        let _ = writeln!(
            out,
            "`--keep {}` matches no test with kills",
            printable(pin)
        );
    }
}

/// The own lines of `test`, when the run has a coverage map.
fn own_note(matrix: &KillMatrix, test: &str) -> String {
    match matrix.own_lines.get(test) {
        Some(0) => " (no own line)".to_owned(),
        Some(count) => format!(
            " ({count} own {})",
            plural(*count as usize, "line", "lines")
        ),
        None => String::new(),
    }
}

/// The mutants that the run left out: the count of each reason, then each of
/// them.
fn skipped_lines(
    out: &mut String,
    skipped: &[SkippedMutant],
    counts: Option<&BTreeMap<Reason, usize>>,
) {
    if skipped.is_empty() {
        out.push_str("\nNo mutant is skipped as equivalent.\n");
        return;
    }
    let _ = writeln!(out, "\nSkipped as equivalent ({}):", skipped.len());
    for (reason, count) in counts
        .into_iter()
        .flatten()
        .filter(|(_, count)| **count > 0)
    {
        let _ = writeln!(out, "  {}: {count}", reason.as_str());
    }
    for mutant in skipped {
        let _ = writeln!(
            out,
            "  {}:{}:{}  {} `{}` -> `{}`  {}  {}",
            printable(&mutant.location.file),
            mutant.location.line,
            mutant.location.column,
            mutant.operator,
            printable(&mutant.change.from),
            printable(&mutant.change.to),
            mutant.reason.as_str(),
            mutant.mutant_id,
        );
    }
}

/// The facts that change how a person reads the verdicts.
fn gap_lines(out: &mut String, report: &Report) {
    if !report.baseline.regressions.is_empty() {
        let _ = writeln!(
            out,
            "the schema build changes the result of {} ({}), so {} ran as a rebuild",
            plural(report.baseline.regressions.len(), "a test", "these tests"),
            printable(&report.baseline.regressions.join(", ")),
            plural(
                report.schema.moved_to_rebuild,
                "1 mutant",
                &format!("{} mutants", report.schema.moved_to_rebuild)
            ),
        );
    }
    let alone = &report.selection.tests_fail_alone;
    if !alone.is_empty() {
        let _ = writeln!(
            out,
            "these tests fail alone with no mutant, so they decide nothing: {}",
            printable(&alone.join(", "))
        );
    }
    if let Some(workspace) = &report.workspace_tests {
        let _ = writeln!(
            out,
            "workspace tests: {} of {} remaining {} detected",
            workspace.detected,
            workspace.mutants_run,
            plural(workspace.mutants_run, "mutant", "mutants"),
        );
    }
    if let Some(check) = &report.typecheck {
        let _ = writeln!(
            out,
            "type check: {} {} checked, {} with a compile error, {} with no answer",
            check.checked,
            plural(check.checked, "mutant", "mutants"),
            check.compile_errors,
            check.unchecked,
        );
    }
    let dependents = &report.gaps.untested_dependents;
    if !dependents.is_empty() {
        let _ = writeln!(
            out,
            "the tests of these members that depend on this package did not run: {}. \
             Pass `--test-workspace` to run them",
            printable(&dependents.join(", "))
        );
    }
}

fn section(out: &mut String, rows: &[MutantRow], status: Status, title: &str) {
    let mut by_file: BTreeMap<&str, Vec<&MutantRow>> = BTreeMap::new();
    let mut count = 0;
    for row in rows
        .iter()
        .filter(|row| row.status == status && !row.accepted)
    {
        by_file.entry(&row.file).or_default().push(row);
        count += 1;
    }
    if count == 0 {
        return;
    }
    let _ = writeln!(out, "\n{title} ({count})");
    for (file, mut rows) in by_file {
        // A file can have mutants of both tiers, and a person reads by position.
        rows.sort_by_key(|row| (row.line, row.column));
        let _ = writeln!(out, "  {}", printable(file));
        for row in rows {
            let _ = write!(
                out,
                "    :{}:{} {} `{}` -> `{}` [{}]",
                row.line,
                row.column,
                row.operator,
                printable(&row.original),
                printable(&row.replacement),
                row.id
            );
            if let Some(reason) = &row.reason {
                let _ = write!(out, ": {}", printable(reason));
            }
            out.push('\n');
        }
    }
}

fn verdict_section(out: &mut String, rows: &[MutantRow]) {
    let mut by_file: BTreeMap<&str, Vec<&MutantRow>> = BTreeMap::new();
    let mut count = 0;
    for row in rows.iter().filter(|row| row.verdict.is_some()) {
        by_file.entry(&row.file).or_default().push(row);
        count += 1;
    }
    if count == 0 {
        return;
    }
    let _ = writeln!(out, "\nVerdicts ({count})");
    for (file, mut rows) in by_file {
        rows.sort_by_key(|row| (row.line, row.column));
        let _ = writeln!(out, "  {}", printable(file));
        for row in rows {
            if let Some(verdict) = &row.verdict {
                let _ = writeln!(
                    out,
                    "    :{}:{} {} `{}` -> `{}` [{}]: {} ({})",
                    row.line,
                    row.column,
                    row.operator,
                    printable(&row.original),
                    printable(&row.replacement),
                    row.id,
                    verdict.kind.as_str(),
                    printable(&verdict.reason),
                );
            }
        }
    }
}

/// The survivors of a report.
fn survivors(report: &Report) -> impl Iterator<Item = &MutantRow> {
    report
        .mutants
        .iter()
        .filter(|row| row.status == Status::Survived)
}

/// The SARIF rule of the survivors in `report`.
pub fn rules(report: &Report) -> Vec<(String, String)> {
    let name = RustGateName::SurvivingMutants;
    survivors(report)
        .next()
        .map(|_| (name.as_str().to_owned(), rule_description(name).to_owned()))
        .into_iter()
        .collect()
}

/// The typed SARIF rows of the survivors in `report`. A row gives no column:
/// the report counts bytes, and a SARIF column counts UTF-16 units.
pub fn rows(report: &Report) -> Vec<Row> {
    survivors(report)
        .map(|row| Row {
            rule: RustGateName::SurvivingMutants.as_str().to_owned(),
            level: crate::finding::sarif_level(SURVIVOR_SEVERITY),
            message: survivor_message(row),
            place: Some(Place {
                path: row.file.clone(),
                start_line: u32::try_from(row.line).ok(),
                start_column: None,
                end_line: None,
            }),
            related: Vec::new(),
            mutant_id: Some(row.id.clone()),
        })
        .collect()
}

/// The survivors in the shared finding shape. The id is the hash of the mutant
/// id, which stays the same while the source of the mutant stays the same.
pub fn findings(report: &Report) -> Vec<crate::finding::Finding> {
    use crate::finding::{Category, Draft, Finding, Impact, Location};
    survivors(report)
        .map(|row| {
            Finding::new(Draft {
                check: "mutation",
                rule: SURVIVING_RULE,
                severity: SURVIVOR_SEVERITY,
                message: survivor_message(row),
                location: Location {
                    path: row.file.clone(),
                    line: u32::try_from(row.line).ok(),
                    column: None,
                    end_line: None,
                },
                identity: &[&row.id],
                category: Category::BugRisk,
                impact: Impact::Major,
            })
        })
        .collect()
}

/// The report with its section.
pub fn checked(report: Report) -> Checked<Report> {
    let summary = &report.summary;
    Checked {
        section: Section {
            findings: findings(&report),
            facts: Facts {
                detail: Detail::Mutants {
                    score: summary.score,
                    killed: summary.killed,
                    survived: summary.survived,
                    no_coverage: summary.no_coverage,
                    timeout: summary.timeout,
                    pending: summary.pending,
                },
                ..Facts::new(report.kind, report.total_issues)
            },
            gates: report.gate_outcomes.clone(),
        },
        report,
    }
}

/// The inspect report for a person.
pub fn inspect_human(report: &InspectReport) -> String {
    let mutant = &report.mutant;
    let mut out = String::new();
    let _ = writeln!(out, "mutant {}", mutant.id);
    let _ = writeln!(
        out,
        "  {}:{}:{}",
        printable(&mutant.file),
        mutant.line,
        mutant.column
    );
    let _ = writeln!(out, "  operator: {}", mutant.operator);
    let tier = match mutant.tier {
        Tier::Schema => "schema",
        Tier::Rebuild => "rebuild",
    };
    let _ = writeln!(out, "  tier: {tier}");
    if mutant.under_cfg {
        out.push_str("  a `cfg` attribute is on an enclosing item\n");
    }
    out.push_str("\nChange\n");
    change_side(&mut out, '-', &mutant.before);
    change_side(&mut out, '+', &mutant.after);
    coverage_lines(&mut out, report);
    out
}

fn change_side(out: &mut String, sign: char, text: &str) {
    let total = text.lines().count();
    for line in text.lines().take(MAX_CHANGE_LINES) {
        let _ = writeln!(out, "  {sign} {}", printable(line));
    }
    if total > MAX_CHANGE_LINES {
        let _ = writeln!(out, "  {sign} ... {} more lines", total - MAX_CHANGE_LINES);
    }
}

fn coverage_lines(out: &mut String, report: &InspectReport) {
    let coverage = &report.coverage;
    let source = match coverage.map {
        MapSource::Built => "built by this command",
        MapSource::Cached => "read from the cache",
        MapSource::None => "not available",
    };
    let _ = writeln!(out, "\nTests (coverage map {source})");
    match coverage.state {
        CoverageState::Covered => {
            for test in &coverage.tests {
                let _ = writeln!(out, "  {}", printable(test));
            }
        }
        CoverageState::NotCovered => out.push_str("  No test executes these lines.\n"),
        CoverageState::NoLineData => {
            out.push_str("  The map has no data on these lines, so a run has each test.\n");
        }
        CoverageState::ConstantContext => {
            out.push_str("  The compiler can evaluate this code, so a run has each test.\n");
        }
    }
    if !coverage.tests_without_data.is_empty() {
        out.push_str("\nTests with no coverage data (a run has each of them)\n");
        for test in &coverage.tests_without_data {
            let _ = writeln!(out, "  {}", printable(test));
        }
    }
    out.push_str("\nDoctests have no coverage data. A run has them when no other test fails.\n");
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use crate::format::Format;
    use crate::mutation::kill_matrix::proposal::Removal;
    use crate::mutation::report::{
        Baseline, Gaps, GateFlags, GuardInfo, RebuildInfo, SchemaInfo, SchemaStatus, SelectionInfo,
        Summary, WorkspaceTests, survivor_gate,
    };
    use crate::part::Single;
    use crate::render::sarif::{Log, Note};

    use super::*;

    fn matrix(own_lines: BTreeMap<String, u32>) -> KillMatrix {
        KillMatrix {
            status: MatrixStatus::Complete,
            reasons: Vec::new(),
            tests: Vec::new(),
            coverage_without_kills: Vec::new(),
            candidates: vec![
                "p::b a".to_owned(),
                "p::b b".to_owned(),
                "p::b c".to_owned(),
            ],
            undecided: Vec::new(),
            inconclusive: Vec::new(),
            own_lines,
            proposal: None,
        }
    }

    /// The report of a run with `mutants` and an enforced gate.
    fn report(mutants: Vec<MutantRow>) -> Report {
        let summary = Summary::of(&mutants);
        Report {
            skipped: None,
            typecheck: None,
            protocol_version: crate::report::PROTOCOL_VERSION,
            schema_version: 1,
            version: "0.0.0",
            kind: "mutation",
            language: "rust",
            package: "core-x".to_owned(),
            package_version: "0.1.0".to_owned(),
            total_issues: summary.survived,
            summary,
            gate_outcomes: BTreeMap::from([(
                RustGateName::SurvivingMutants,
                survivor_gate(&mutants, false, true),
            )]),
            in_diff: None,
            stopped_by: None,
            elapsed_ms: 0,
            baseline: Baseline::default(),
            schema: SchemaInfo::default(),
            rebuild: RebuildInfo::default(),
            gaps: Gaps::default(),
            selection: SelectionInfo::default(),
            workspace_tests: None,
            guard: GuardInfo {
                enabled: true,
                memory_limit_mib: 4096,
                low_memory_percent: 25,
                kills: 0,
                jobs: 1,
            },
            kill_matrix: None,
            mutants,
        }
    }

    fn survivor() -> MutantRow {
        MutantRow {
            id: "a1b2".to_owned(),
            tier: Tier::Schema,
            operator: "binary",
            file: "src/lib.rs".to_owned(),
            item: String::new(),
            line: 3,
            column: 7,
            original: "+".to_owned(),
            replacement: "-".to_owned(),
            status: Status::Survived,
            reason: None,
            killed_by: None,
            killers: Vec::new(),
            retried: false,
            removed_from_schema: false,
            under_cfg: false,
            duration_ms: 5,
            tests_run: 1,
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
    fn a_gated_status_has_a_section_and_an_accepted_mutant_is_not_in_it() {
        let place = |line, status, accepted| MutantRow {
            line,
            status,
            accepted,
            ..survivor()
        };
        let mut report = report(vec![
            place(1, Status::Timeout, false),
            place(2, Status::NoCoverage, false),
            place(3, Status::NoCoverage, true),
        ]);
        assert!(!human_body(&report).contains("(1)"));
        let gates = GateFlags {
            timeout: true,
            no_coverage: true,
            ..GateFlags::default()
        };
        report.gate_outcomes = gates.outcomes(&report.mutants, false);
        let gated = human_body(&report);
        assert!(
            gated.ends_with(
                "Timeout (1)\n  src/lib.rs\n    :1:7 binary `+` -> `-` [a1b2]\n\n\
                 No coverage (1)\n  src/lib.rs\n    :2:7 binary `+` -> `-` [a1b2]\n\n"
            ),
            "{gated}"
        );
    }

    #[test]
    fn a_survivor_and_its_gate_are_in_each_format() {
        let report = report(vec![survivor()]);
        let mut json = crate::section::with_header(json!(report)).unwrap_or_default();
        let single = Single::plain(checked(report));
        let text = |format| crate::render::single::text(&single, format).unwrap_or_default();
        let message = "Each test passed when `+` became `-` (binary).";
        assert_eq!(
            text(Format::Human),
            "cargo fallow mutation: core-x 0.1.0\n\
             1 mutant, score 0.0%: 1 survived\n\n\
             Survived (1)\n  src/lib.rs\n    :3:7 binary `+` -> `-` [a1b2]\n\n\
             Gates:\n  surviving-mutants: fail (1 file)\n\n\
             Inspect a mutant: cargo fallow mutation --inspect <id>\n"
        );
        let log = Log {
            rules: vec![(
                "surviving-mutants".to_owned(),
                "A mutant survived: each test passed with the change.".to_owned(),
            )],
            rows: vec![Row {
                rule: "surviving-mutants".to_owned(),
                level: "error",
                message: message.to_owned(),
                place: Some(Place {
                    path: "src/lib.rs".to_owned(),
                    start_line: Some(3),
                    start_column: None,
                    end_line: None,
                }),
                related: Vec::new(),
                mutant_id: Some("a1b2".to_owned()),
            }],
            notes: vec![Note {
                level: "error",
                text: "The `surviving-mutants` gate failed (enforced).".to_owned(),
                id: "surviving-mutants".to_owned(),
            }],
            successful: true,
        };
        json["render"] = json!({
            "rules": log.rules,
            "notifications": log.notes,
            "successful": true,
            "findings": single.part.section.findings,
        });
        let expected = crate::section::pretty(&json).unwrap_or_default();
        assert_eq!(text(Format::Json), expected);
        assert_eq!(
            text(Format::Sarif),
            crate::section::pretty(&log.to_value()).unwrap_or_default()
        );
        let codeclimate: Value =
            serde_json::from_str(&text(Format::Codeclimate)).unwrap_or_default();
        assert_eq!(
            codeclimate,
            json!([{
                "type": "issue",
                "check_name": "fallow/surviving-mutant",
                "description": message,
                "categories": ["Bug Risk"],
                "severity": "major",
                "fingerprint": "a82a2d10c191e054",
                "location": { "path": "src/lib.rs", "lines": { "begin": 3 } },
            }])
        );
        assert_eq!(
            text(Format::Compact),
            format!("src/lib.rs:3: surviving-mutant: {message}")
        );
        assert_eq!(
            text(Format::Markdown),
            format!(
                "## cargo fallow mutation: 1 issue\n\n\
                 | Gate | Status | Enforced |\n| --- | --- | --- |\n\
                 | `surviving-mutants` | **fail** | yes |\n\n\
                 ### mutation (1)\n\n\
                 | Location | Rule | Message |\n| --- | --- | --- |\n\
                 | `src/lib.rs:3` | `surviving-mutant` | {message} |\n"
            )
        );
        assert_eq!(
            text(Format::GithubAnnotations),
            format!(
                "::error file=src/lib.rs,line=3,title=cargo-fallow surviving-mutants::{message}"
            )
        );
        assert_eq!(
            text(Format::GithubSummary),
            format!(
                "### cargo fallow mutation\n\n1 issue, exit code 1.\n\n\
                 Mutation score 0%: 0 killed, 1 survived, 0 no coverage, 0 timeout, 0 pending.\n\n\
                 | Gate | Status | Enforced | Observed |\n| --- | --- | --- | --- |\n\
                 | `surviving-mutants` | fail | yes | 1 |\n\n\
                 #### Findings\n\n\
                 | Location | Rule | Message |\n| --- | --- | --- |\n\
                 | `src/lib.rs:3` | `surviving-mutants` | {message} |\n"
            )
        );
    }

    #[test]
    fn each_candidate_shows_its_own_lines() {
        let own = [
            ("p::b a".to_owned(), 0),
            ("p::b b".to_owned(), 1),
            ("p::b c".to_owned(), 4),
        ];
        let mut out = String::new();
        kill_matrix_lines(&mut out, &matrix(own.into()));
        assert!(
            out.contains(
                "A candidate with own lines executes lines that no other test executes.\n"
            )
        );
        assert!(
            out.ends_with(
                "  p::b a (no own line)\n  p::b b (1 own line)\n  p::b c (4 own lines)\n"
            )
        );
    }

    #[test]
    fn the_inconclusive_tests_come_before_the_candidates() {
        let with_doubt = KillMatrix {
            undecided: vec!["1 mutant timed out".to_owned()],
            inconclusive: vec!["p::b d".to_owned()],
            ..matrix(BTreeMap::new())
        };
        let mut out = String::new();
        kill_matrix_lines(&mut out, &with_doubt);
        assert!(out.contains(
            "Inconclusive tests (1): selected for an undecided mutant (1 mutant timed out), so none is a candidate and the proposal keeps each one with kills.\n  p::b d\nRedundant test candidates (3)"
        ));
    }

    #[test]
    fn a_replay_names_the_package_and_gives_the_matrix() {
        let replay = Replay {
            report: json!({ "package": "p", "package_version": "0.1.0" }),
            matrix: matrix(BTreeMap::new()),
        };
        let out = replay_human(&replay);
        assert!(out.starts_with(
            "cargo fallow mutation: p 0.1.0, the kill matrix of a saved report\n\nKill matrix (complete)"
        ));
        assert!(!out.contains("own line"));
        assert!(out.ends_with("  p::b a\n  p::b b\n  p::b c\n"));
    }

    #[test]
    fn gap_lines_render_each_verdict_caveat() {
        let report = Report {
            baseline: Baseline {
                regressions: vec!["order_kept".to_owned()],
                ..Baseline::default()
            },
            schema: SchemaInfo {
                status: SchemaStatus::Compiled,
                moved_to_rebuild: 1,
                ..SchemaInfo::default()
            },
            gaps: Gaps {
                untested_dependents: vec!["app-x".to_owned()],
                ..Gaps::default()
            },
            selection: SelectionInfo {
                tests_fail_alone: vec!["core-x::lib flaky".to_owned()],
                ..SelectionInfo::default()
            },
            workspace_tests: Some(WorkspaceTests {
                mutants_run: 2,
                detected: 1,
                ..WorkspaceTests::default()
            }),
            ..report(Vec::new())
        };
        let mut out = String::new();
        gap_lines(&mut out, &report);
        assert!(out.contains("order_kept"), "{out}");
        assert!(out.contains("1 mutant ran as a rebuild"), "{out}");
        assert!(out.contains("core-x::lib flaky"), "{out}");
        assert!(out.contains("1 of 2 remaining mutants detected"), "{out}");
        assert!(out.contains("app-x"), "{out}");
        assert!(out.contains("--test-workspace"), "{out}");
    }

    #[test]
    fn the_proposal_shows_each_removal_and_its_cover() {
        let own = [("p::b a".to_owned(), 0), ("p::b b".to_owned(), 2)];
        let with_proposal = KillMatrix {
            proposal: Some(Proposal {
                keep: vec!["p::b c".to_owned()],
                remove: vec![
                    Removal {
                        test: "p::b a".to_owned(),
                        covered_by: vec!["p::b c".to_owned()],
                    },
                    Removal {
                        test: "p::b b".to_owned(),
                        covered_by: vec!["p::b c".to_owned()],
                    },
                ],
                unmatched_pins: vec!["zz".to_owned()],
                weight: Weight::Count,
                keep_ms: None,
                remove_ms: None,
            }),
            ..matrix(own.into())
        };
        let mut out = String::new();
        kill_matrix_lines(&mut out, &with_proposal);
        assert!(out.ends_with(
            "Removal proposal (2 to remove together, 1 to keep): the kept tests kill each mutant that the removed tests kill. Review each one.\n  p::b a (no own line), covered by p::b c\n  p::b b (2 own lines), covered by p::b c\n`--keep zz` matches no test with kills\n"
        ));
    }

    #[test]
    fn a_proposal_with_times_names_them() {
        let with_times = KillMatrix {
            proposal: Some(Proposal {
                weight: Weight::Time,
                keep: vec!["p::b c".to_owned()],
                remove: vec![Removal {
                    test: "p::b a".to_owned(),
                    covered_by: vec!["p::b c".to_owned()],
                }],
                unmatched_pins: Vec::new(),
                keep_ms: Some(3),
                remove_ms: Some(900),
            }),
            ..matrix(BTreeMap::new())
        };
        let mut out = String::new();
        kill_matrix_lines(&mut out, &with_times);
        assert!(out.contains(
            "Removal proposal by time (1 to remove together, 1 to keep; 3 ms kept, 900 ms removed): "
        ));
    }
}
