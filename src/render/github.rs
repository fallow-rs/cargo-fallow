//! The GitHub formats: workflow commands for annotations, and a job summary.
//!
//! Both formats read the typed SARIF rows of a run, the one location contract
//! that each command shares. They give the same text as the jq filters of the
//! GitHub Action, so a script outside the action has the same output. Each
//! path starts at the repository root, so GitHub can find the file.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use fallow_report_protocol::GateOutcome;

use super::markdown::{code, escape};
use super::sarif::Row;
use crate::report::RustGateName;
use crate::workspace::Loaded;

/// The most annotations of one run. GitHub shows at most 10 of each level
/// for a step, so the errors come first.
pub const MAX_ANNOTATIONS: usize = 50;

/// The most findings in the table of the job summary.
pub const MAX_SUMMARY_FINDINGS: usize = 50;

/// The parts of a job summary.
pub struct Summary<'a> {
    /// The `kind` of the report, for example `check`.
    pub kind: &'a str,
    /// The number of findings.
    pub total_issues: usize,
    /// The exit code of the run.
    pub exit_code: u8,
    /// A line under the title: the mutation score line or the audit verdict.
    pub note: Option<String>,
    /// The gate outcomes of the run.
    pub gates: &'a BTreeMap<RustGateName, GateOutcome>,
    /// The SARIF rows of the run.
    pub rows: &'a [Row],
}

/// The path from the repository root to the workspace root, with a `/` at
/// the end, or an empty string outside a git work tree.
pub fn path_prefix() -> String {
    /// The root of the last run and its prefix. Each run has its own pointer,
    /// so a repository that is new since the last run counts.
    static PREFIX: Mutex<Option<(Arc<Path>, String)>> = Mutex::new(None);
    let Some(Loaded { root, .. }) = crate::workspace::loaded() else {
        return String::new();
    };
    let mut known = PREFIX.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, prefix)) = known
        .as_ref()
        .filter(|(known, _)| Arc::ptr_eq(known, &root))
    {
        return prefix.clone();
    }
    let prefix = match crate::diff::git(&root, &["rev-parse", "--show-prefix"]) {
        Ok(output) => String::from_utf8_lossy(&output).trim().to_owned(),
        // Outside a work tree each path stays relative to the workspace.
        Err(detail) if detail.contains("not a git repository") => String::new(),
        Err(detail) => {
            crate::console::warn(&format!(
                "git cannot give the path from the repository root, so the paths stay relative to the workspace root: {}",
                detail.trim()
            ));
            String::new()
        }
    };
    *known = Some((root, prefix.clone()));
    prefix
}

/// The workflow commands of the rows: at most [`MAX_ANNOTATIONS`], the errors
/// first, then a notice when the log has more rows.
pub fn annotations(rows: &[Row], prefix: &str) -> String {
    let mut all: Vec<&Row> = rows.iter().collect();
    // A stable sort keeps the report order within each level.
    all.sort_by_key(|row| rank(row.level));
    let mut lines: Vec<String> = all
        .iter()
        .take(MAX_ANNOTATIONS)
        .map(|row| annotation(row, prefix))
        .collect();
    if all.len() > MAX_ANNOTATIONS {
        lines.push(format!(
            "::notice::cargo-fallow wrote {MAX_ANNOTATIONS} of {} findings as annotations, errors first. The job summary and the report files hold all of them.",
            all.len()
        ));
    }
    lines.join("\n")
}

/// The order of a SARIF level: errors first.
pub fn rank(level: &str) -> u8 {
    match level {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    }
}

fn annotation(row: &Row, prefix: &str) -> String {
    let mut properties = Vec::new();
    if let Some(place) = &row.place {
        properties.push(format!(
            "file={}",
            property_escape(&format!("{prefix}{}", place.path))
        ));
        for (name, value) in [
            ("line", place.start_line),
            ("col", place.start_column),
            ("endLine", place.end_line),
        ] {
            if let Some(value) = value {
                properties.push(format!("{name}={value}"));
            }
        }
    }
    properties.push(format!(
        "title={}",
        property_escape(&format!("cargo-fallow {}", row.rule))
    ));
    let command = match row.level {
        "error" => "error",
        "warning" => "warning",
        _ => "notice",
    };
    format!(
        "::{command} {}::{}",
        properties.join(","),
        data_escape(&row.message)
    )
}

/// The escape of the message of a workflow command.
pub fn data_escape(text: &str) -> String {
    text.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// The escape of a property value of a workflow command.
fn property_escape(text: &str) -> String {
    data_escape(text).replace(':', "%3A").replace(',', "%2C")
}

/// The job summary in markdown: the issue count and the exit code, the gate
/// table and the findings table.
pub fn summary(summary: &Summary<'_>, prefix: &str) -> String {
    let issues = summary.total_issues;
    let mut text = format!(
        "### cargo fallow {}\n\n{issues} {}, exit code {}.\n",
        summary.kind,
        if issues == 1 { "issue" } else { "issues" },
        summary.exit_code
    );
    if let Some(line) = &summary.note {
        let _ = write!(text, "\n{line}\n");
    }
    text.push_str("\n| Gate | Status | Enforced | Observed |\n| --- | --- | --- | --- |\n");
    for (name, outcome) in summary.gates {
        let _ = writeln!(
            text,
            "| `{}` | {} | {} | {} |",
            name.as_str(),
            serde_json::to_value(outcome.status)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default(),
            if outcome.enforced { "yes" } else { "no" },
            outcome.observed.map_or_default(number)
        );
    }
    let all = summary.rows;
    if !all.is_empty() {
        let shown = all.len().min(MAX_SUMMARY_FINDINGS);
        let count = if all.len() > shown {
            format!(" ({shown} of {})", all.len())
        } else {
            String::new()
        };
        let _ = write!(
            text,
            "\n#### Findings{count}\n\n| Location | Rule | Message |\n| --- | --- | --- |\n"
        );
        for row in all.iter().take(shown) {
            let mut location = prefix.to_owned();
            if let Some(place) = &row.place {
                location.push_str(&place.path);
                if let Some(line) = place.start_line {
                    let _ = write!(location, ":{line}");
                }
            }
            let _ = writeln!(
                text,
                "| {} | {} | {} |",
                code(&location),
                code(&row.rule),
                escape(&row.message)
            );
        }
    }
    text
}

/// A number as jq writes it: a whole number has no fraction.
fn number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the value is a whole number under 1e15"
        )]
        let whole = value as i64;
        whole.to_string()
    } else {
        value.to_string()
    }
}

/// The mutation score line of a `mutants` report.
pub fn mutants_line(detail: &crate::section::Detail) -> Option<String> {
    let crate::section::Detail::Mutants {
        score: Some(score),
        killed,
        survived,
        no_coverage,
        timeout,
        pending,
    } = *detail
    else {
        return None;
    };
    let percent = (score * 10.0).round() / 10.0;
    Some(format!(
        "Mutation score {}%: {killed} killed, {survived} survived, {no_coverage} no coverage, {timeout} timeout, {pending} pending.",
        number(percent),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::sarif::Place;

    fn row(level: &'static str, rule: &str, message: &str) -> Row {
        Row {
            rule: rule.to_owned(),
            level,
            message: message.to_owned(),
            place: None,
            related: Vec::new(),
            mutant_id: None,
        }
    }

    #[test]
    fn the_escapes_follow_the_workflow_command_rules() {
        assert_eq!(data_escape("100%\r\nnext"), "100%25%0D%0Anext");
        assert_eq!(property_escape("a:b,c%"), "a%3Ab%2Cc%25");
    }

    #[test]
    fn errors_come_first_and_the_list_has_a_cap() {
        let mut rows: Vec<Row> = (0..MAX_ANNOTATIONS)
            .map(|index| row("warning", "w", &format!("w{index}")))
            .collect();
        rows.push(Row {
            place: Some(Place {
                path: "src/a b.rs".to_owned(),
                start_line: Some(3),
                start_column: Some(2),
                end_line: Some(4),
            }),
            ..row("error", "e,1", "bad\nthing")
        });
        let text = annotations(&rows, "crates/x/");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "::error file=crates/x/src a b.rs,line=3,col=2,endLine=4,title=cargo-fallow e%2C1::bad%0Athing"
                .replace("src a b", "src/a b")
        );
        assert_eq!(lines[1], "::warning title=cargo-fallow w::w0");
        assert_eq!(lines.len(), MAX_ANNOTATIONS + 1);
        assert!(
            lines[MAX_ANNOTATIONS].starts_with("::notice::cargo-fallow wrote 50 of 51 findings")
        );
        assert_eq!(annotations(&[], ""), "");
    }

    #[test]
    fn a_number_is_whole_or_has_its_fraction() {
        assert_eq!(number(4.0), "4");
        assert_eq!(number(20.69), "20.69");
    }

    #[test]
    fn mutants_line_formats_score_and_counts_from_detail() {
        let detail = crate::section::Detail::Mutants {
            score: Some(80.04),
            killed: 8,
            survived: 2,
            no_coverage: 1,
            timeout: 0,
            pending: 3,
        };
        assert_eq!(
            mutants_line(&detail).as_deref(),
            Some("Mutation score 80%: 8 killed, 2 survived, 1 no coverage, 0 timeout, 3 pending.")
        );
        let no_score = crate::section::Detail::Mutants {
            score: None,
            killed: 0,
            survived: 0,
            no_coverage: 0,
            timeout: 0,
            pending: 0,
        };
        assert_eq!(mutants_line(&no_score), None);
        assert_eq!(mutants_line(&crate::section::Detail::None), None);
    }
}
