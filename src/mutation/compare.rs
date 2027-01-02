//! Read-only comparison of two saved mutation JSON reports
//! (`cargo fallow mutation compare`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use fallow_report_protocol::{GateFile, GateOutcome, GateStatus};
use serde::Serialize;

use crate::console::printable;
use crate::error::CliError;
use crate::format::Format;
use crate::mutation::report::LANGUAGE;
use crate::mutation::saved::{self, SavedMutant};
use crate::mutation::status::Status;
use crate::mutation::verdicts::VerdictMap;
use crate::report::{PROTOCOL_VERSION, RustGateName, SCHEMA_VERSION, TOOL_VERSION};

/// The `kind` of a mutation compare report.
pub const COMPARE_KIND: &str = "mutation-compare";

/// Options for `cargo fallow mutation compare`.
#[derive(Debug, Clone)]
pub struct Options {
    /// Path to the base mutation JSON report.
    pub base: PathBuf,
    /// Path to the head mutation JSON report.
    pub head: PathBuf,
    /// Optional verdict document applied to both reports.
    pub verdicts: Option<PathBuf>,
    /// Minimum allowed `head_score - base_score` before failing the regression gate.
    pub min_score_delta: Option<f64>,
    /// Whether the `mutation-regression` gate is enforced.
    pub enforced: bool,
    /// Output format (`human` or `json`).
    pub format: Format,
}

/// One mutant whose status changed between base and head.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ComparedMutant {
    /// Stable 16-hex-digit mutant id.
    pub id: String,
    /// Workspace-relative file path.
    pub file: String,
    /// Enclosing item path in the file.
    pub item: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based byte column.
    pub column: usize,
    /// Operator name.
    pub operator: String,
    /// Original source snippet.
    pub original: String,
    /// Replacement source snippet.
    pub replacement: String,
    /// Status in the base report, or `null` when newly introduced in head.
    pub base_status: Option<Status>,
    /// Status in the head report.
    pub head_status: Status,
}

/// Summary counts of a mutation comparison.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct MutationCompareSummary {
    /// Total mutants in the base report.
    pub base_mutants: usize,
    /// Total mutants in the head report.
    pub head_mutants: usize,
    /// Mutants that are `survived` in head and were not `survived` in base.
    pub new_survivors: usize,
    /// Mutants that were `survived` in base and are `killed` in head.
    pub killed_survivors: usize,
    /// Mutants that are `no_coverage` in head and were not `no_coverage` in base.
    pub new_no_coverage: usize,
    /// Mutants dismissed by verdicts in base.
    pub verdict_dismissed_base: usize,
    /// Mutants dismissed by verdicts in head.
    pub verdict_dismissed_head: usize,
}

/// JSON report emitted by `cargo fallow mutation compare`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct MutationCompareReport {
    /// Shared report protocol version.
    pub protocol_version: u32,
    /// Report schema version.
    pub schema_version: u32,
    /// `cargo-fallow` version.
    pub version: &'static str,
    /// Always `mutation-compare`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Package name in the base report.
    pub base_package: String,
    /// Package name in the head report.
    pub head_package: String,
    /// True when base and head reports belong to different packages.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub different_packages: bool,
    /// Mutation score of the base report in percent, or `null`.
    pub base_score: Option<f64>,
    /// Mutation score of the head report in percent, or `null`.
    pub head_score: Option<f64>,
    /// `head_score - base_score`, or `null` when either score is absent.
    pub score_delta: Option<f64>,
    /// Number of newly surviving mutants.
    pub total_issues: usize,
    /// Summary counts of the comparison.
    pub summary: MutationCompareSummary,
    /// Gate outcomes keyed by gate name.
    pub gate_outcomes: BTreeMap<RustGateName, GateOutcome>,
    /// Mutants that are `survived` in head and were not `survived` in base.
    pub new_survivors: Vec<ComparedMutant>,
    /// Mutants that were `survived` in base and are `killed` in head.
    pub killed_survivors: Vec<ComparedMutant>,
    /// Mutants that are `no_coverage` in head and were not `no_coverage` in base.
    pub new_no_coverage: Vec<ComparedMutant>,
}

/// Compares two saved mutation JSON reports without compiling or running tests.
pub fn run(options: &Options) -> Result<MutationCompareReport, CliError> {
    let mut base = saved::load(&options.base)?;
    let mut head = saved::load(&options.head)?;
    let verdicts = options
        .verdicts
        .as_deref()
        .map(|path| VerdictMap::load(path, None))
        .transpose()?;
    if let Some(map) = &verdicts {
        saved::apply_verdicts(&mut base.mutants, map);
        saved::apply_verdicts(&mut head.mutants, map);
    }

    let verdict_dismissed_base = base
        .mutants
        .iter()
        .filter(|mutant| mutant.verdict.is_some())
        .count();
    let verdict_dismissed_head = head
        .mutants
        .iter()
        .filter(|mutant| mutant.verdict.is_some())
        .count();

    let base_score = saved::compute_score(&base.mutants);
    let head_score = saved::compute_score(&head.mutants);
    let score_delta = match (base_score, head_score) {
        (Some(b), Some(h)) => Some(h - b),
        _ => None,
    };

    let base_by_id: BTreeMap<&str, &SavedMutant> = base
        .mutants
        .iter()
        .map(|mutant| (mutant.id.as_str(), mutant))
        .collect();

    let mut new_survivors = Vec::new();
    let mut killed_survivors = Vec::new();
    let mut new_no_coverage = Vec::new();

    for mutant in &head.mutants {
        let base_status = base_by_id.get(mutant.id.as_str()).map(|prev| prev.status);
        match (base_status, mutant.status) {
            (prev, Status::Survived) if prev != Some(Status::Survived) => {
                new_survivors.push(compared(mutant, prev));
            }
            (Some(Status::Survived), Status::Killed) => {
                killed_survivors.push(compared(mutant, Some(Status::Survived)));
            }
            (prev, Status::NoCoverage) if prev != Some(Status::NoCoverage) => {
                new_no_coverage.push(compared(mutant, prev));
            }
            _ => {}
        }
    }

    sort_compared(&mut new_survivors);
    sort_compared(&mut killed_survivors);
    sort_compared(&mut new_no_coverage);

    let head_incomplete = head
        .mutants
        .iter()
        .any(|mutant| matches!(mutant.status, Status::Pending | Status::RuntimeError));
    let different_packages =
        !base.package.is_empty() && !head.package.is_empty() && base.package != head.package;

    let gate = regression_gate(
        &new_survivors,
        ScoreCheck {
            base: base_score,
            head: head_score,
            delta: score_delta,
            head_incomplete,
            min_delta: options.min_score_delta,
        },
        options.enforced,
    );
    let gate_outcomes = BTreeMap::from([(RustGateName::MutationRegression, gate)]);

    let summary = MutationCompareSummary {
        base_mutants: base.mutants.len(),
        head_mutants: head.mutants.len(),
        new_survivors: new_survivors.len(),
        killed_survivors: killed_survivors.len(),
        new_no_coverage: new_no_coverage.len(),
        verdict_dismissed_base,
        verdict_dismissed_head,
    };

    Ok(MutationCompareReport {
        protocol_version: PROTOCOL_VERSION,
        schema_version: SCHEMA_VERSION,
        version: TOOL_VERSION,
        kind: COMPARE_KIND,
        language: LANGUAGE,
        base_package: base.package,
        head_package: head.package,
        different_packages,
        base_score,
        head_score,
        score_delta,
        total_issues: new_survivors.len(),
        summary,
        gate_outcomes,
        new_survivors,
        killed_survivors,
        new_no_coverage,
    })
}

fn compared(mutant: &SavedMutant, base_status: Option<Status>) -> ComparedMutant {
    ComparedMutant {
        id: mutant.id.clone(),
        file: mutant.file.clone(),
        item: mutant.item.clone(),
        line: mutant.line,
        column: mutant.column,
        operator: mutant.operator.clone(),
        original: mutant.original.clone(),
        replacement: mutant.replacement.clone(),
        base_status,
        head_status: mutant.status,
    }
}

fn sort_compared(items: &mut [ComparedMutant]) {
    items.sort_by(|left, right| {
        (&left.file, left.line, left.column, &left.id).cmp(&(
            &right.file,
            right.line,
            right.column,
            &right.id,
        ))
    });
}

#[derive(Clone, Copy)]
struct ScoreCheck {
    base: Option<f64>,
    head: Option<f64>,
    delta: Option<f64>,
    head_incomplete: bool,
    min_delta: Option<f64>,
}

fn regression_gate(
    new_survivors: &[ComparedMutant],
    scores: ScoreCheck,
    enforced: bool,
) -> GateOutcome {
    let mut per_file: BTreeMap<&str, u32> = BTreeMap::new();
    for mutant in new_survivors {
        *per_file.entry(&mutant.file).or_default() += 1;
    }
    let survivor_count: u32 = per_file.values().sum();
    let score_regressed = scores.min_delta.is_some_and(|min| {
        (scores.base.is_some() && scores.head.is_none())
            || scores.delta.is_some_and(|delta| delta < min)
            || scores.head_incomplete
    });
    let status = if survivor_count > 0 || score_regressed {
        GateStatus::Fail
    } else if scores.head_incomplete {
        GateStatus::Warn
    } else {
        GateStatus::Pass
    };
    let observed = if survivor_count > 0 {
        f64::from(survivor_count)
    } else if score_regressed {
        1.0
    } else {
        0.0
    };
    let mut outcome = GateOutcome::measured(status, enforced, observed, 0.0);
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

/// Renders a [`MutationCompareReport`] for human consumption.
pub fn render_human(report: &MutationCompareReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "cargo fallow mutation compare: {} -> {}",
        printable(&report.base_package),
        printable(&report.head_package)
    );
    if report.different_packages {
        let _ = writeln!(
            out,
            "warning: base package `{}` differs from head package `{}`",
            printable(&report.base_package),
            printable(&report.head_package)
        );
    }
    let score_text = match (report.base_score, report.head_score, report.score_delta) {
        (Some(base), Some(head), Some(delta)) => {
            format!("score {base:.1}% -> {head:.1}% ({delta:+.1}%)")
        }
        (None, Some(head), _) => format!("score none -> {head:.1}%"),
        (Some(base), None, _) => format!("score {base:.1}% -> none"),
        _ => "no score".to_owned(),
    };
    let _ = writeln!(
        out,
        "{score_text}: {} new survivors, {} killed survivors, {} new no coverage",
        report.summary.new_survivors,
        report.summary.killed_survivors,
        report.summary.new_no_coverage
    );

    render_section(&mut out, "New survivors", &report.new_survivors);
    render_section(&mut out, "Killed survivors", &report.killed_survivors);
    render_section(&mut out, "New no coverage", &report.new_no_coverage);

    out.push_str("\nGates:\n");
    for (name, gate) in &report.gate_outcomes {
        let status = match gate.status {
            GateStatus::Pass => "pass",
            GateStatus::Warn => "warn",
            GateStatus::Fail => "fail",
            GateStatus::Skipped => "skipped",
        };
        let _ = writeln!(out, "  {}: {status}", name.as_str());
    }
    out
}

fn render_section(out: &mut String, title: &str, items: &[ComparedMutant]) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{title} ({})", items.len());
    for item in items {
        let prev = item.base_status.map_or("absent", Status::name);
        let _ = writeln!(
            out,
            "  {}:{}:{} {} `{}` -> `{}` ({prev} -> {}) [{}]",
            printable(&item.file),
            item.line,
            item.column,
            printable(&item.operator),
            printable(&item.original),
            printable(&item.replacement),
            item.head_status.name(),
            item.id,
        );
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    fn mutant_json(id: &str, item: &str, line: usize, status: &str) -> serde_json::Value {
        json!({
            "id": id,
            "tier": "schema",
            "operator": "relational-operator",
            "file": "src/lib.rs",
            "item": item,
            "line": line,
            "column": 5,
            "original": "a == 1",
            "replacement": "!=",
            "status": status
        })
    }

    fn write_report(dir: &std::path::Path, name: &str, mutants: &serde_json::Value) -> PathBuf {
        let path = dir.join(name);
        let doc = json!({
            "kind": "mutation",
            "package": "demo",
            "package_version": "0.1.0",
            "mutants": mutants,
        });
        fs::write(&path, doc.to_string()).expect("write report");
        path
    }

    #[test]
    fn compares_base_and_head_with_verdicts_and_score_delta_gate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = write_report(
            dir.path(),
            "base.json",
            &json!([
                mutant_json("1111111111111111", "fn a", 2, "killed"),
                mutant_json("2222222222222222", "fn b", 6, "survived"),
            ]),
        );
        let head = write_report(
            dir.path(),
            "head.json",
            &json!([
                mutant_json("1111111111111111", "fn a", 2, "survived"),
                mutant_json("2222222222222222", "fn b", 6, "killed"),
                mutant_json("3333333333333333", "fn c", 10, "no_coverage"),
            ]),
        );

        let report = run(&Options {
            base: base.clone(),
            head: head.clone(),
            verdicts: None,
            min_score_delta: None,
            enforced: true,
            format: Format::Json,
        })
        .expect("compare succeeds");

        assert_eq!(report.summary.new_survivors, 1);
        assert_eq!(report.new_survivors[0].id, "1111111111111111");
        assert_eq!(report.new_survivors[0].base_status, Some(Status::Killed));
        assert_eq!(report.summary.killed_survivors, 1);
        assert_eq!(report.killed_survivors[0].id, "2222222222222222");
        assert_eq!(report.summary.new_no_coverage, 1);
        assert_eq!(report.new_no_coverage[0].id, "3333333333333333");
        assert_eq!(report.base_score, Some(50.0));
        assert_eq!(report.head_score, Some(50.0));
        assert_eq!(report.score_delta, Some(0.0));
        assert!(report.gate_outcomes[&RustGateName::MutationRegression].fails_run());

        // Dismiss the regressed mutant with a verdict: gate passes.
        let verdicts = dir.path().join("verdicts.json");
        fs::write(
            &verdicts,
            r#"{
                "schema_version": 1,
                "verdicts": [{
                    "id": "1111111111111111",
                    "verdict": "equivalent",
                    "reason": "no observable difference"
                }]
            }"#,
        )
        .expect("write verdicts");

        let dismissed = run(&Options {
            base,
            head,
            verdicts: Some(verdicts),
            min_score_delta: Some(0.0),
            enforced: true,
            format: Format::Json,
        })
        .expect("compare with verdicts succeeds");
        assert_eq!(dismissed.summary.new_survivors, 0);
        assert_eq!(dismissed.summary.verdict_dismissed_head, 1);
        assert!(!dismissed.gate_outcomes[&RustGateName::MutationRegression].fails_run());
    }
}
