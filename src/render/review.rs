//! Sticky comments and inline review envelopes for GitHub and GitLab.

use std::fmt::Write as _;

use serde_json::{Value, json};

use super::github::{self, Summary};
use super::markdown::{SIZE_CAP, code, escape};
use super::output::compact;
use crate::error::CliError;
use crate::finding::{Finding, fingerprint};
use crate::format::Format;

const MARKER: &str = r"^<!-- fallow-fingerprint:v4: ((?:[a-z]+:)?[0-9a-f]{16}) -->\s*$";

/// The provider-specific summary or review for the same set of findings.
pub fn render(
    format: Format,
    summary: &Summary<'_>,
    findings: &[Finding],
    prefix: &str,
) -> Result<String, CliError> {
    if format == Format::GithubSummary {
        return Ok(github::summary(summary, prefix));
    }
    let github = matches!(format, Format::PrCommentGithub | Format::ReviewGithub);
    let status = if summary.exit_code != 0 {
        "failed"
    } else {
        "passed"
    };
    let title = if github {
        "Pull request"
    } else {
        "Merge request"
    };
    let mut body = format!(
        "<!-- fallow-id: fallow-results -->\n## {title} checks {status}\n\n{}",
        github::summary(summary, prefix)
    );
    cap(&mut body);
    if !format.is_review() {
        return Ok(body);
    }
    let id = fingerprint(&[&body]);
    mark(&mut body, &id);
    let provider = if github { "github" } else { "gitlab" };
    let mut envelope = json!({
        "body": body,
        "summary": {"body":body, "fingerprint":id},
        "comments": comments(findings, prefix, github),
        "marker_regex": MARKER,
        "marker_regex_flags":"m",
        "meta":{"provider":provider, "schema":"fallow-review-envelope/v3"},
    });
    if github {
        envelope["event"] = Value::from("COMMENT");
        envelope["meta"]["check_conclusion"] = Value::from(if summary.exit_code != 0 {
            "failure"
        } else if findings.is_empty() {
            "success"
        } else {
            "neutral"
        });
    }
    compact(&envelope)
}

/// A source line gets one comment. A second rule on that line changes its fingerprint.
fn comments(findings: &[Finding], prefix: &str, github: bool) -> Vec<Value> {
    let mut rows: Vec<_> = findings.iter().collect();
    rows.sort_unstable_by_key(|row| (&row.location.path, row.location.line.unwrap_or(1), &row.id));
    rows.chunk_by(|a, b| {
        a.location.path == b.location.path
            && a.location.line.unwrap_or(1) == b.location.line.unwrap_or(1)
    })
    .take(github::MAX_SUMMARY_FINDINGS)
    .map(|group| {
        let first = group[0];
        let path = format!("{prefix}{}", first.location.path);
        let line = first.location.line.unwrap_or(1);
        let mut body = String::new();
        for row in group {
            let _ = writeln!(body, "**{}** {}\n", code(&row.rule), escape(&row.message));
            if body.len() >= SIZE_CAP {
                break;
            }
        }
        let id = if group.len() == 1 {
            first.id.clone()
        } else {
            let ids: Vec<_> = group.iter().map(|row| row.id.as_str()).collect();
            format!("merged:{}", fingerprint(&ids))
        };
        let truncated = cap(&mut body);
        mark(&mut body, &id);
        let mut comment = json!({"body":body, "fingerprint":id});
        if truncated {
            comment["truncated"] = true.into();
        }
        if github {
            comment["path"] = path.into();
            comment["line"] = line.into();
            comment["side"] = "RIGHT".into();
        } else {
            comment["position"] =
                json!({"position_type":"text","old_path":path,"new_path":path,"new_line":line});
        }
        comment
    })
    .collect()
}

fn mark(body: &mut String, id: &str) {
    let _ = write!(
        body,
        "\n<!-- fallow-review -->\n<!-- fallow-fingerprint:v4: {id} -->"
    );
}

fn cap(text: &mut String) -> bool {
    if text.len() <= SIZE_CAP {
        return false;
    }
    text.truncate(text.floor_char_boundary(SIZE_CAP));
    text.push_str("\n\nSee the full report.\n<!-- fallow-truncated -->\n");
    true
}
