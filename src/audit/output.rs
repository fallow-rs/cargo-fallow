//! The report of an audit in each format.

use std::fmt::Write as _;

use serde_json::{Value, json};

use super::changes::Diff;
use super::report::{AuditFinding, AuditReport};
use super::{Gate, review};
use crate::console::printable;
use crate::error::CliError;
use crate::finding::{Finding, codeclimate};
use crate::format::Format;
use crate::render::{self, github, markdown, sarif};
use crate::rules::Rules;
use crate::section::{pretty, report_text};

/// The marker that finds the comment of an earlier run.
const STICKY_MARKER: &str = "<!-- fallow-id: cargo-fallow-audit -->";

/// The text of the report in `format`.
pub(super) fn text(report: &AuditReport, diff: &Diff, format: Format) -> Result<String, CliError> {
    Ok(match format {
        Format::Human | Format::Badge => human(report),
        Format::Json => report_text(report)?,
        Format::Sarif => pretty(&sarif_log(report))?,
        Format::Codeclimate => pretty(&climate(report))?,
        Format::Compact => compact(report),
        Format::Markdown => markdown_text(report),
        Format::GithubAnnotations => github::annotations(&log(report).rows, &github::path_prefix()),
        Format::GithubSummary => github::summary(
            &github::Summary {
                kind: report.kind,
                total_issues: report.total_issues,
                exit_code: report.exit_code,
                note: Some(verdict_line(report)),
                gates: &report.gate_outcomes,
                rows: &summary_rows(report),
            },
            &github::path_prefix(),
        ),
        Format::PrCommentGithub | Format::PrCommentGitlab => {
            format!("{STICKY_MARKER}\n{}", markdown_text(report))
        }
        Format::ReviewGithub => report_text(&review::envelope(report, diff, false))?,
        Format::ReviewGitlab => report_text(&review::envelope(report, diff, true))?,
    })
}

/// The line that names the base.
pub(super) fn base_line(report: &AuditReport) -> String {
    let base: String = report.base_sha.chars().take(12).collect();
    let how = report
        .base_description
        .as_ref()
        .map_or_else(String::new, |text| format!(", {}", printable(text)));
    let count = report.changed_files_count;
    format!(
        "Base: `{}` (fork point {base}{how}), {count} changed {}",
        printable(&report.base_ref),
        if count == 1 { "file" } else { "files" },
    )
}

/// The line with the counts behind the verdict.
fn verdict_line(report: &AuditReport) -> String {
    let inherited = report.findings.iter().filter(|f| f.inherited()).count();
    let counted = report.total_issues - inherited;
    let verdict = report.verdict.as_str();
    match report.attribution.gate {
        Gate::All => format!("Verdict: {verdict}. {counted} in the changed files."),
        Gate::NewOnly if report.attribution.worsened_count > 0 => format!(
            "Verdict: {verdict}. {counted} introduced, {} worsened, {inherited} inherited.",
            report.attribution.worsened_count
        ),
        Gate::NewOnly => {
            format!("Verdict: {verdict}. {counted} introduced, {inherited} inherited.")
        }
    }
}

/// The title and the findings of each group: the introduced ones first.
fn groups(report: &AuditReport) -> Vec<(&'static str, Vec<&AuditFinding>)> {
    match report.attribution.gate {
        Gate::All => vec![("findings", report.findings.iter().collect())],
        Gate::NewOnly => {
            let introduced: Vec<&AuditFinding> = report
                .findings
                .iter()
                .filter(|found| !found.inherited())
                .collect();
            let worsened: Vec<&AuditFinding> = report
                .findings
                .iter()
                .filter(|found| found.worsened)
                .collect();
            let inherited: Vec<&AuditFinding> = report
                .findings
                .iter()
                .filter(|found| found.inherited() && !found.worsened)
                .collect();
            let mut out = vec![("introduced", introduced)];
            if !worsened.is_empty() {
                out.push(("worsened", worsened));
            }
            out.push(("inherited", inherited));
            out
        }
    }
}

fn human(report: &AuditReport) -> String {
    let mut text = format!(
        "cargo fallow audit: {}\n{}\nAnalyses: {}\n",
        report.verdict.as_str(),
        base_line(report),
        report.analyses.join(", ")
    );
    if let Some(names) = &report.packages {
        text.push_str(&render::human::packages_line(names));
    }
    if let Some(summary) = &report.baseline {
        let _ = writeln!(
            text,
            "Baseline: `{}`, {} left out",
            printable(&summary.path),
            summary.matched
        );
    }
    for (title, findings) in groups(report) {
        let mut letters = title.chars();
        let first = letters.next().map(|c| c.to_ascii_uppercase());
        let title: String = first.into_iter().chain(letters).collect();
        let _ = writeln!(text, "\n{title} ({})", findings.len());
        for found in findings {
            let line = render::compact::lines(std::slice::from_ref(&found.finding));
            let suffix = worsened_suffix(found);
            for part in line.lines() {
                let _ = writeln!(text, "  {}{suffix}", printable(part));
            }
        }
    }
    append_cleared_complexity(&mut text, report);
    append_security_suppressions(&mut text, report);
    append_weakening_signals(&mut text, report);
    text.push('\n');
    text.push_str(&render::human::gates_block(&report.gate_outcomes));
    if report.total_issues > 0 {
        text.push_str("\n\nNext: `cargo fallow explain <rule>` explains a rule.");
    }
    text
}

fn worsened_suffix(found: &AuditFinding) -> String {
    if !found.worsened {
        return String::new();
    }
    match (found.base_metric, found.head_metric) {
        (Some(base), Some(head)) => format!(" [worsened: {base} -> {head}]"),
        _ => " [worsened]".to_owned(),
    }
}

fn append_cleared_complexity(text: &mut String, report: &AuditReport) {
    if report.cleared_complexity.is_empty() {
        return;
    }
    text.push_str("\nCleared complexity\n");
    for entry in &report.cleared_complexity {
        let helpers = if entry.inlined_helpers.is_empty() {
            String::new()
        } else {
            format!(
                " (expanded {} via single-use helpers: {})",
                entry.expanded_cognitive,
                entry.inlined_helpers.join(", ")
            )
        };
        let note = if entry.exceeds_limit {
            " [warning: extracting single-use helpers did not reduce control-flow complexity below the limit]"
        } else {
            ""
        };
        let _ = writeln!(
            text,
            "  {}:{} {} cognitive {} -> {}{}{}",
            printable(&entry.path),
            entry.line,
            printable(&entry.name),
            entry.base_cognitive,
            entry.head_cognitive,
            printable(&helpers),
            note
        );
    }
}

fn append_security_suppressions(text: &mut String, report: &AuditReport) {
    if report.security_suppressions_without_reason.is_empty() {
        return;
    }
    let _ = writeln!(
        text,
        "\nSecurity suppressions without reason ({})",
        report.security_suppressions_without_reason.len()
    );
    for entry in &report.security_suppressions_without_reason {
        let _ = writeln!(
            text,
            "  {}:{} {} (add `-- <reason>`)",
            printable(&entry.path),
            entry.line,
            printable(&entry.kinds.join(", "))
        );
    }
}

fn append_weakening_signals(text: &mut String, report: &AuditReport) {
    if report.weakening_signals.is_empty() {
        return;
    }
    let _ = writeln!(
        text,
        "\nWeakening signals ({})",
        report.weakening_signals.len()
    );
    for signal in &report.weakening_signals {
        let place = signal.line.map_or_else(
            || printable(&signal.path),
            |line| format!("{}:{line}", printable(&signal.path)),
        );
        let _ = writeln!(
            text,
            "  {} {} {}",
            signal.kind.as_str(),
            place,
            printable(&signal.detail)
        );
    }
}

fn markdown_text(report: &AuditReport) -> String {
    let owned_groups: Vec<(&'static str, Vec<Finding>)> = groups(report)
        .into_iter()
        .map(|(check, findings)| {
            (
                check,
                findings.into_iter().map(|f| f.finding.clone()).collect(),
            )
        })
        .collect();
    let mut notes = vec![verdict_line(report), base_line(report)];
    for entry in &report.cleared_complexity {
        if entry.exceeds_limit {
            notes.push(format!(
                "Warning: `{}:{}` (`{}`) dropped from cognitive {} to {}, but expanded cognitive complexity is {} across single-use helpers ({}). Extracting single-use helpers did not reduce control-flow complexity below the limit.",
                printable(&entry.path),
                entry.line,
                printable(&entry.name),
                entry.base_cognitive,
                entry.head_cognitive,
                entry.expanded_cognitive,
                printable(&entry.inlined_helpers.join(", "))
            ));
        }
    }
    if !report.security_suppressions_without_reason.is_empty() {
        notes.push(format!(
            "Security suppressions without `-- <reason>` in changed files: {}.",
            report.security_suppressions_without_reason.len()
        ));
    }
    if !report.weakening_signals.is_empty() {
        notes.push(format!(
            "Weakening signals detected: {}.",
            report.weakening_signals.len()
        ));
    }
    markdown::render(&markdown::Document {
        command: "audit",
        notes,
        gates: &report.gate_outcomes,
        groups: owned_groups
            .iter()
            .map(|(check, findings)| markdown::Group { check, findings })
            .collect(),
    })
}

fn compact(report: &AuditReport) -> String {
    let lines: Vec<String> = report
        .findings
        .iter()
        .map(|found| {
            let line = render::compact::lines(std::slice::from_ref(&found.finding));
            if found.worsened {
                if let (Some(base), Some(head)) = (found.base_metric, found.head_metric) {
                    format!("{line} [worsened: {base} -> {head}]")
                } else {
                    format!("{line} [worsened]")
                }
            } else if found.inherited() {
                format!("{line} [inherited]")
            } else {
                line
            }
        })
        .collect();
    lines.join("\n")
}

/// The rows of the findings, then the files of a failed parse gate. An
/// inherited finding is a note.
fn log(report: &AuditReport) -> sarif::Log {
    let mut log = sarif::Log::empty();
    for found in &report.findings {
        let finding = &found.finding;
        let mut row = sarif::Row::of_finding(finding, &Rules::default());
        if found.inherited() {
            row.level = "note";
        }
        log.rows.push(row);
        if !log.rules.iter().any(|(id, _)| *id == finding.rule) {
            let name = if finding.check == "boundaries" {
                "boundaries"
            } else {
                &finding.rule
            };
            let text = crate::rule_texts::find(name).map_or("", |rule| rule.meaning);
            log.rules.push((finding.rule.clone(), text.to_owned()));
        }
    }
    // The findings already have a row for each file that does not parse.
    let gates = sarif::gate_rows(&report.gate_outcomes);
    log.notes.extend(gates.notes);
    log
}

/// The rows of the job summary. The table has no level column and a limit, so
/// each inherited finding has a mark and comes after the findings that count.
fn summary_rows(report: &AuditReport) -> Vec<sarif::Row> {
    let mut rows = log(report).rows;
    for (row, found) in rows.iter_mut().zip(&report.findings) {
        if found.inherited() {
            row.message.push_str(" (inherited)");
        }
    }
    rows.sort_by_key(|row| github::rank(row.level));
    rows
}

fn sarif_log(report: &AuditReport) -> Value {
    let mut log = log(report).to_value();
    mark(
        &mut log["runs"][0]["results"],
        &report.findings,
        |row, found| {
            if let Some(introduced) = found.introduced {
                row["baselineState"] = json!(if introduced { "new" } else { "unchanged" });
            }
        },
    );
    log
}

fn climate(report: &AuditReport) -> Value {
    let findings: Vec<Finding> = report.findings.iter().map(|f| f.finding.clone()).collect();
    let mut issues = codeclimate(&findings);
    mark(&mut issues, &report.findings, |issue, found| {
        if found.inherited() {
            issue["severity"] = json!("info");
        }
    });
    issues
}

/// Changes the row of each finding. The rows start with one row for each
/// finding, in report order.
fn mark(rows: &mut Value, findings: &[AuditFinding], change: impl Fn(&mut Value, &AuditFinding)) {
    for (row, found) in rows.as_array_mut().into_iter().flatten().zip(findings) {
        change(row, found);
    }
}
