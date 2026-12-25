//! Per-check human body and SARIF rendering for [`crate::part::Part`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::Value;

use crate::part::{Body, Part};
use crate::policy::CheckPolicy;
use crate::render::sarif::{self, Log, Note, Row};
use crate::rules::Rules;
use crate::suppress::STALE_RULE;

/// Short SARIF description for stale suppression comments.
const STALE_DESCRIPTION: &str = "A suppression comment hides no finding.";

/// The human body of one check part without its gate block.
pub fn human_body(part: &Part) -> String {
    match &part.body {
        Body::Parse => String::new(),
        Body::Legacy(legacy) => without_gates(&legacy.human).to_owned(),
        Body::Files(report) => with_stale(crate::files::human_body(report), &part.policy),
        Body::Api(report) => with_stale(crate::api::human_body(report), &part.policy),
        Body::Size(report) => with_stale(crate::structure::size::human_body(report), &part.policy),
        Body::Complexity(report) => with_stale(
            crate::structure::complexity::human_body(report),
            &part.policy,
        ),
        Body::Dupes(report) => {
            with_stale(crate::structure::dupes::human_body(report), &part.policy)
        }
        Body::Boundaries(report) => with_stale(
            crate::structure::boundaries::human_body(report),
            &part.policy,
        ),
    }
}

/// Appends stale suppression lines to a typed check's human body.
fn with_stale(mut body: String, policy: &CheckPolicy) -> String {
    if policy.stale.is_empty() {
        return body;
    }
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    for entry in &policy.stale {
        let kinds = entry.kinds.join(", ");
        let _ = writeln!(
            body,
            "  {STALE_RULE}: {}:{} ({kinds})",
            entry.path, entry.line
        );
    }
    body
}

/// The typed SARIF log of one check part.
pub fn log(part: &Part, levels: &Rules) -> Log {
    match &part.body {
        Body::Parse => sarif::gate_rows(&part.section.gates),
        Body::Files(_) => of_findings(&crate::files::sarif_rules(), part, levels),
        Body::Api(_) => of_findings(&crate::api::sarif_rules(), part, levels),
        Body::Size(_) => of_findings(&crate::structure::size::sarif_rules(), part, levels),
        Body::Complexity(_) => {
            of_findings(&crate::structure::complexity::sarif_rules(), part, levels)
        }
        Body::Dupes(_) => of_findings(&crate::structure::dupes::sarif_rules(), part, levels),
        Body::Boundaries(report) => of_findings(
            &crate::structure::boundaries::sarif_rules(report),
            part,
            levels,
        ),
        Body::Legacy(_) => Log {
            rules: Vec::new(),
            rows: Vec::new(),
            notes: Vec::new(),
            successful: true,
        },
    }
}

/// The SARIF JSON value of one check part.
pub fn sarif(part: &Part, levels: &Rules) -> Value {
    match &part.body {
        Body::Legacy(legacy) => legacy.sarif.clone(),
        _ => log(part, levels).to_value(),
    }
}

/// Builds a typed SARIF log from `part.section.findings` and `part.section.gates`.
pub(super) fn of_findings(rules: &BTreeMap<String, String>, part: &Part, levels: &Rules) -> Log {
    let rows: Vec<Row> = part
        .section
        .findings
        .iter()
        .map(|finding| Row::of_finding(finding, levels))
        .collect();
    let used_ids: BTreeSet<&str> = rows.iter().map(|row| row.rule.as_str()).collect();
    let mut used: Vec<(String, String)> = rules
        .iter()
        .filter(|(id, _)| used_ids.contains(id.as_str()))
        .map(|(id, text)| (id.clone(), text.clone()))
        .collect();
    if used_ids.contains(STALE_RULE) {
        used.push((STALE_RULE.to_owned(), STALE_DESCRIPTION.to_owned()));
    }
    let notes: Vec<Note> = part
        .section
        .gates
        .iter()
        .filter_map(|(name, outcome)| Note::of_gate(*name, outcome))
        .collect();
    Log {
        rules: used,
        rows,
        notes,
        successful: true,
    }
}

/// The text of a check without its gate block. The block starts at the last
/// line `Gates:` and goes to the end.
fn without_gates(text: &str) -> &str {
    match text.rfind("Gates:") {
        Some(start) if text[..start].is_empty() || text[..start].ends_with('\n') => &text[..start],
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_block_goes_and_the_body_stays() {
        assert_eq!(without_gates("a\nb\n\nGates:\n  x: pass\n"), "a\nb\n\n");
        assert_eq!(without_gates("Gates:\n  x: pass"), "");
        assert_eq!(without_gates("no block"), "no block");
        assert_eq!(without_gates("text Gates: inline"), "text Gates: inline");
    }
}
