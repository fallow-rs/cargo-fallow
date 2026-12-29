//! The SARIF form of the `visibility` report.

use std::collections::BTreeSet;

use super::sarif::{Note, Place, Row};
use crate::visibility::report::{FindingRow, SEVERITY, VisibilityReport, message};

/// The descriptor id of the note on an incomplete `--precise` run.
const PRECISE_NOTE: &str = "visibility-precise";

/// The SARIF rule descriptions of the findings in `report`.
pub fn rules(report: &VisibilityReport) -> Vec<(String, String)> {
    report
        .findings
        .iter()
        .map(|finding| finding.kind)
        .collect::<BTreeSet<&'static str>>()
        .into_iter()
        .map(|kind| (kind.to_owned(), rule_text(kind).to_owned()))
        .collect()
}

/// The typed SARIF rows of the findings in `report`.
pub fn rows(report: &VisibilityReport) -> Vec<Row> {
    report.findings.iter().map(row).collect()
}

/// The note of a `--precise` run that did not decide each candidate, or `None`
/// for a complete run. With the note, the tool execution was not successful:
/// the log has the fast findings, but the run did not do all that it was asked.
pub fn incomplete_note(report: &VisibilityReport) -> Option<Note> {
    let precise = report.precise.as_ref()?;
    precise.incomplete().then(|| Note {
        level: "warning",
        text: precise.human_line(),
        id: PRECISE_NOTE.to_owned(),
    })
}

fn row(finding: &FindingRow) -> Row {
    Row {
        rule: finding.kind.to_owned(),
        level: crate::finding::sarif_level(SEVERITY),
        message: message(finding),
        place: Some(Place {
            path: finding.file.clone(),
            start_line: Some(finding.line),
            start_column: Some(finding.column),
            end_line: None,
        }),
        related: Vec::new(),
        mutant_id: None,
    }
}

fn rule_text(kind: &str) -> &'static str {
    match kind {
        "dead-public" => "A `pub` item that no code reaches.",
        "unnecessary-public" => "A `pub` item that only its own crate uses.",
        _ => "A restricted item that only its own module uses.",
    }
}
