//! The review output: one comment for each changed line with an introduced
//! finding, in the JSON shape that a script posts to GitHub or GitLab.
//!
//! The members and the markers are the ones of the review output of fallow, so
//! one script can post both.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Serialize;

use super::changes::Diff;
use super::output::base_line;
use super::report::{AuditReport, Verdict};
use crate::finding::{Finding, fingerprint};
use crate::render::github::path_prefix;
use crate::render::markdown::escape;

/// The most comments of one review.
const MAX_COMMENTS: usize = 50;

/// The largest comment body, in bytes.
const MAX_BODY: usize = 65_536;

/// The end of a body that is over [`MAX_BODY`].
const TRUNCATED: &str =
    "\n\n<!-- fallow-truncated -->\n> The text is too long, so this comment has only its start.";

/// The marker of the review body.
const REVIEW_MARKER: &str = "<!-- fallow-review -->";

/// The expression that finds the fingerprint in a posted comment.
const MARKER_REGEX: &str = r"^<!-- fallow-fingerprint:v4: ((?:[a-z]+:)?[0-9a-f]{16}) -->\s*$";

/// A review of a change. The field order is the wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ReviewEnvelope {
    /// Always `review-envelope`.
    kind: &'static str,
    /// Always `rust`.
    language: &'static str,
    /// The GitHub review event: always `COMMENT`. Absent for GitLab.
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<&'static str>,
    /// The body of the review.
    body: String,
    /// The body with the fingerprint of its text.
    summary: ReviewSummary,
    /// The comments, sorted by path and line.
    comments: Vec<ReviewComment>,
    /// The number of introduced findings with no comment: they are on no line
    /// that the change adds, or over the comment limit.
    omitted_findings: usize,
    /// The expression that finds the fingerprint in a posted comment.
    marker_regex: &'static str,
    /// The flags of `marker_regex`.
    marker_regex_flags: &'static str,
    /// The facts for the script that posts the review.
    meta: ReviewMeta,
    /// The exit code of the run.
    exit_code: u8,
}

/// The body of a review.
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct ReviewSummary {
    /// The text.
    body: String,
    /// A hash of the text.
    fingerprint: String,
}

/// The facts for the script that posts a review.
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct ReviewMeta {
    /// The version of the review shape.
    schema: &'static str,
    /// `github` or `gitlab`.
    provider: &'static str,
    /// The conclusion of a GitHub check: `success`, `neutral` or `failure`.
    /// Absent for GitLab.
    #[serde(skip_serializing_if = "Option::is_none")]
    check_conclusion: Option<&'static str>,
}

/// One comment of a review.
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct ReviewComment {
    /// GitHub: the path from the repository root.
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    /// GitHub: the line in the new version of the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<u32>,
    /// GitHub: always `RIGHT`, the new version of the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    side: Option<&'static str>,
    /// GitLab: the place of the discussion.
    #[serde(skip_serializing_if = "Option::is_none")]
    position: Option<ReviewPosition>,
    /// The text, with the marker of the fingerprint.
    body: String,
    /// The hash of the findings of the comment. It stays the same when the
    /// findings move.
    fingerprint: String,
    /// True when the body has only the start of the text.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

/// The place of a GitLab discussion.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
struct ReviewPosition {
    /// The base commit of the merge request.
    base_sha: String,
    /// The start commit of the merge request.
    start_sha: String,
    /// The head commit of the merge request.
    head_sha: String,
    /// Always `text`.
    position_type: &'static str,
    /// The path in the base version.
    old_path: String,
    /// The path in the new version.
    new_path: String,
    /// The line in the new version.
    new_line: u32,
}

/// The review of the introduced findings, for GitLab or for GitHub.
pub(super) fn envelope(report: &AuditReport, diff: &Diff, gitlab: bool) -> ReviewEnvelope {
    let prefix = path_prefix();
    let mut places: BTreeMap<(&str, u32), Vec<&Finding>> = BTreeMap::new();
    let counted: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|found| !found.inherited())
        .map(|found| &found.finding)
        .collect();
    for finding in &counted {
        let place = &finding.location;
        let start = place.line.unwrap_or(1);
        if let Some(line) = diff.first_added(&place.path, start, place.end_line.unwrap_or(start)) {
            places.entry((&place.path, line)).or_default().push(finding);
        }
    }
    let variable = |name: &str, commit: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| commit.to_owned())
    };
    let base_sha = variable("CI_MERGE_REQUEST_DIFF_BASE_SHA", &report.base_sha);
    let head_sha = variable("CI_COMMIT_SHA", &report.head_sha);
    let shown: usize = places.values().take(MAX_COMMENTS).map(Vec::len).sum();
    let comments: Vec<ReviewComment> = places
        .iter()
        .take(MAX_COMMENTS)
        .map(|(&(path, line), findings)| {
            let (body, hash, truncated) = comment(findings);
            let new_path = format!("{prefix}{path}");
            let old = diff.renames.get(path).map_or(path, String::as_str);
            let position = gitlab.then(|| ReviewPosition {
                base_sha: base_sha.clone(),
                start_sha: base_sha.clone(),
                head_sha: head_sha.clone(),
                position_type: "text",
                old_path: format!("{prefix}{old}"),
                new_path: new_path.clone(),
                new_line: line,
            });
            ReviewComment {
                path: (!gitlab).then_some(new_path),
                line: (!gitlab).then_some(line),
                side: (!gitlab).then_some("RIGHT"),
                position,
                body,
                fingerprint: hash,
                truncated,
            }
        })
        .collect();
    let omitted = counted.len() - shown;
    let summary = body(report, counted.len(), omitted);
    ReviewEnvelope {
        kind: "review-envelope",
        language: "rust",
        event: (!gitlab).then_some("COMMENT"),
        body: summary.body.clone(),
        summary,
        comments,
        omitted_findings: omitted,
        marker_regex: MARKER_REGEX,
        marker_regex_flags: "m",
        meta: ReviewMeta {
            schema: "fallow-review-envelope/v3",
            provider: if gitlab { "gitlab" } else { "github" },
            check_conclusion: (!gitlab).then_some(match report.verdict {
                Verdict::Pass => "success",
                Verdict::Warn => "neutral",
                Verdict::Fail => "failure",
            }),
        },
        exit_code: report.exit_code,
    }
}

/// The last line of a body, which holds its fingerprint.
fn marker(hash: &str) -> String {
    format!("\n\n<!-- fallow-fingerprint:v4: {hash} -->")
}

/// The review body. It has no verdict, because a script can post it once and
/// the verdict changes with each push.
fn body(report: &AuditReport, counted: usize, omitted: usize) -> ReviewSummary {
    let mut text = format!(
        "### cargo fallow audit\n\n{counted} {}.",
        match (report.attribution.gate, counted) {
            (super::Gate::NewOnly, 1) => "introduced finding",
            (super::Gate::NewOnly, _) => "introduced findings",
            (super::Gate::All, 1) => "finding in the changed files",
            (super::Gate::All, _) => "findings in the changed files",
        }
    );
    if omitted > 0 {
        let _ = write!(
            text,
            " {omitted} {} no comment on a changed line. The full report lists all of them.",
            if omitted == 1 { "has" } else { "have" }
        );
    }
    let _ = write!(text, "\n\n{}", escape(&base_line(report)));
    let hash = format!("rust:{}", fingerprint(&["review", &text]));
    let _ = write!(text, "\n\n{REVIEW_MARKER}{}", marker(&hash));
    ReviewSummary {
        body: text,
        fingerprint: hash,
    }
}

/// The body, the fingerprint and the truncation of the comment on `findings`.
fn comment(findings: &[&Finding]) -> (String, String, bool) {
    // Two packages can have libraries with one name, and then the ids of their
    // items are equal.
    let mut ids: Vec<[&str; 2]> = findings
        .iter()
        .map(|finding| {
            let package = finding.owner.as_ref().map_or("", |owner| &owner.package);
            [finding.id.as_str(), package]
        })
        .collect();
    ids.sort_unstable();
    let hash = match ids.as_slice() {
        [[id, ""]] => format!("rust:{id}"),
        _ => format!("rust:{}", fingerprint(&ids.concat())),
    };
    let parts: Vec<String> = findings
        .iter()
        .map(|finding| {
            let severity = match finding.severity {
                crate::finding::Severity::Error => "error",
                _ => "warning",
            };
            let mut text = format!(
                "**{severity}** `{}`: {}",
                finding.rule,
                escape(&finding.message)
            );
            for action in &finding.actions {
                let _ = write!(text, "\n- {}", escape(&action.description));
            }
            text
        })
        .collect();
    let mut text = parts.join("\n\n");
    let end = marker(&hash);
    let room = MAX_BODY - end.len();
    let truncated = text.len() > room;
    if truncated {
        text.truncate(text.floor_char_boundary(room - TRUNCATED.len()));
        text.push_str(TRUNCATED);
    }
    text.push_str(&end);
    (text, hash, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::{Category, Draft, Impact, Location, Severity};

    #[test]
    fn a_long_comment_keeps_its_marker_and_the_size_limit() {
        let finding = Finding::new(Draft {
            check: "deps",
            rule: "unused-dependency",
            severity: Severity::Error,
            message: "é".repeat(MAX_BODY),
            location: Location::at("Cargo.toml", 1, 1),
            identity: &["x"],
            category: Category::BugRisk,
            impact: Impact::Major,
        });
        let (text, hash, truncated) = comment(&[&finding]);
        assert!(truncated && text.len() <= MAX_BODY);
        assert_eq!(hash, format!("rust:{}", finding.id));
        assert!(text.ends_with(&format!("{hash} -->")));
        assert!(
            !comment(&[&Finding {
                message: "m".to_owned(),
                ..finding
            }])
            .2
        );
    }
}
