//! Per-check human body and SARIF rendering for [`crate::part::Part`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use fallow_report_protocol::GateOutcome;

use crate::console::printable;
use crate::part::{Body, Part};
use crate::policy::CheckPolicy;
use crate::render::sarif::{self, Log, Note, Row};
use crate::report::RustGateName;
use crate::rules::Rules;
use crate::suppress::STALE_RULE;

/// Short SARIF description for stale suppression comments.
const STALE_DESCRIPTION: &str = "A suppression comment hides no finding.";

/// The human body of one check part without its gate block.
pub fn human_body(part: &Part) -> String {
    match &part.body {
        Body::Parse => String::new(),
        Body::Deps(report) => with_stale(crate::render::deps::human_body(report), &part.policy),
        Body::Visibility(report) => with_stale(report.human_body(), &part.policy),
        Body::Mutants(report) => {
            with_stale(crate::render::mutants::human_body(report), &part.policy)
        }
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
        Body::TestIntegrity(report) => {
            with_stale(crate::test_integrity::human_body(report), &part.policy)
        }
        Body::CoverageGaps(report) => {
            with_stale(crate::coverage_gaps::human_body(report), &part.policy)
        }
        Body::Security(report) => with_stale(crate::security::human_body(report), &part.policy),
        Body::Flags(report) => with_stale(crate::flags::human_body(report), &part.policy),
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
        let kinds = printable(&entry.kinds.join(", "));
        let _ = writeln!(
            body,
            "  {STALE_RULE}: {}:{} ({kinds})",
            printable(&entry.path),
            entry.line
        );
    }
    body
}

/// The typed SARIF log of one check part.
pub fn log(part: &Part, levels: &Rules) -> Log {
    match &part.body {
        Body::Parse => sarif::gate_rows(&part.section.gates),
        Body::Deps(report) => of_rows(
            crate::render::deps::rules(report),
            crate::render::deps::rows(report),
            part,
            levels,
        ),
        Body::Visibility(report) => {
            let mut log = of_rows(
                crate::render::visibility::rules(report),
                crate::render::visibility::rows(report),
                part,
                levels,
            );
            if let Some(note) = crate::render::visibility::incomplete_note(report) {
                log.successful = false;
                log.notes.push(note);
            }
            log
        }
        Body::Mutants(report) => of_rows(
            crate::render::mutants::rules(report),
            crate::render::mutants::rows(report),
            part,
            levels,
        ),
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
        Body::TestIntegrity(_) => of_findings(&crate::test_integrity::sarif_rules(), part, levels),
        Body::CoverageGaps(_) => of_findings(&crate::coverage_gaps::sarif_rules(), part, levels),
        Body::Security(_) => with_parse_rows(&crate::security::sarif_rules(), part, levels),
        Body::Flags(_) => with_parse_rows(&crate::flags::sarif_rules(), part, levels),
    }
}

/// [`of_findings`] with a row for each file of the parse gate, for a check
/// that has no parse part next to it.
fn with_parse_rows(rules: &BTreeMap<String, String>, part: &Part, levels: &Rules) -> Log {
    let mut log = of_findings(rules, part, levels);
    let parse = sarif::parse_rows(&part.section.gates);
    log.rules.extend(parse.rules);
    log.rows.extend(parse.rows);
    log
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
    if !part.policy.stale.is_empty() && !used.iter().any(|(id, _)| id == STALE_RULE) {
        used.push((STALE_RULE.to_owned(), STALE_DESCRIPTION.to_owned()));
    }
    let notes = gate_notes(&part.section.gates);
    Log {
        rules: used,
        rows,
        notes,
        successful: true,
    }
}

/// Builds a typed SARIF log from the rows that a check makes from its own
/// report, with the stale suppressions of the section after them.
fn of_rows(mut rules: Vec<(String, String)>, rows: Vec<Row>, part: &Part, levels: &Rules) -> Log {
    let mut rows: Vec<Row> = rows.into_iter().map(|row| row.leveled(levels)).collect();
    let checked = rows.len();
    rows.extend(
        part.section
            .findings
            .iter()
            .filter(|finding| finding.rule == STALE_RULE)
            .map(|finding| Row::of_finding(finding, levels)),
    );
    if rows.len() > checked && !rules.iter().any(|(id, _)| id == STALE_RULE) {
        rules.push((STALE_RULE.to_owned(), STALE_DESCRIPTION.to_owned()));
    }
    Log {
        rules,
        rows,
        notes: gate_notes(&part.section.gates),
        successful: true,
    }
}

/// Converts failing or warning gate outcomes into SARIF notifications.
fn gate_notes(gates: &BTreeMap<RustGateName, GateOutcome>) -> Vec<Note> {
    gates
        .iter()
        .filter_map(|(name, outcome)| Note::of_gate(*name, outcome))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::{Category, Draft, Finding, Impact, Location, Severity};
    use crate::part::{Body, Part};
    use crate::policy::CheckPolicy;
    use crate::section::{Facts, Section};

    #[test]
    fn a_rule_named_stale_suppression_is_not_duplicated_in_sarif_rules() {
        let rules = BTreeMap::from([(
            STALE_RULE.to_owned(),
            "A file contains a pattern that a rule denies.".to_owned(),
        )]);
        let finding = Finding::new(Draft {
            check: "boundaries",
            rule: STALE_RULE,
            severity: Severity::Error,
            message: "match".to_owned(),
            location: Location::at("src/lib.rs", 1, 1),
            identity: &["src/lib.rs", "1"],
            category: Category::BugRisk,
            impact: Impact::Major,
        });
        let part = Part {
            body: Body::Parse,
            section: Section {
                facts: Facts::new("boundaries", 1),
                findings: vec![finding],
                gates: BTreeMap::new(),
            },
            policy: CheckPolicy::default(),
        };
        let log = of_findings(&rules, &part, &Rules::default());
        assert_eq!(log.rules.len(), 1);
        assert_eq!(log.rules[0].0, STALE_RULE);
    }
}
