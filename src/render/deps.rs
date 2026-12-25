//! The human and SARIF forms of the `deps` report.

use std::collections::BTreeSet;
use std::fmt::Write;

use super::human::plural;
use super::sarif::{Place, Row};
use crate::console::printable;
use crate::deps::report::{DepsReport, Finding, Rule, Severity, detail, message};

/// The sections of the human form, in output order.
const SECTIONS: [(&str, &[Rule]); 5] = [
    (
        "Unused dependencies",
        &[
            Rule::UnusedDependency,
            Rule::UnusedDevDependency,
            Rule::UnusedBuildDependency,
            Rule::UnusedWorkspaceDependency,
        ],
    ),
    ("Move to [dev-dependencies]", &[Rule::MisplacedDependency]),
    (
        "Warnings",
        &[
            Rule::UnusedOptionalDependency,
            Rule::FeatureOnlyDependency,
            Rule::UnusedFeature,
        ],
    ),
    ("Redundant ignore entries", &[Rule::RedundantIgnore]),
    (
        "Feature sets that differ from the workspace build",
        &[Rule::FeatureUnificationDrift],
    ),
];

/// The human body of the `deps` report without its gate block.
pub fn human_body(report: &DepsReport) -> String {
    let mut out = String::new();
    let members = report.members;
    // A write to a `String` cannot fail.
    let _ = writeln!(
        out,
        "cargo fallow deps: {members} {}",
        plural(members, "member", "members")
    );
    if report.findings.is_empty() {
        out.push_str("No issues found\n");
    }
    for (title, rules) in SECTIONS {
        let rows: Vec<&Finding> = report
            .findings
            .iter()
            .filter(|finding| rules.contains(&finding.rule))
            .collect();
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n{title} ({})", rows.len());
        let mut manifest = "";
        for row in rows {
            if row.manifest_path != manifest {
                manifest = &row.manifest_path;
                let _ = writeln!(out, "  {}", printable(manifest));
            }
            let line = row.line.map_or_default(|line| format!(":{line} "));
            let _ = writeln!(out, "    {line}{}", printable(&detail(row)));
        }
    }
    for skipped in &report.skipped {
        let _ = writeln!(
            out,
            "\nNot judged: {} ({})",
            printable(&skipped.package),
            printable(&skipped.reason)
        );
    }
    out.push('\n');
    out
}

/// The SARIF rule descriptions of the findings in `report`.
pub fn rules(report: &DepsReport) -> Vec<(String, String)> {
    report
        .findings
        .iter()
        .map(|finding| finding.rule)
        .collect::<BTreeSet<Rule>>()
        .into_iter()
        .map(|rule| (rule.as_str().to_owned(), rule.description().to_owned()))
        .collect()
}

/// The typed SARIF rows of the findings in `report`.
pub fn rows(report: &DepsReport) -> Vec<Row> {
    report.findings.iter().map(row).collect()
}

fn row(finding: &Finding) -> Row {
    let level = match finding.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    Row {
        rule: finding.rule.as_str().to_owned(),
        level,
        message: message(finding),
        place: Some(Place {
            path: finding.manifest_path.clone(),
            start_line: finding.line,
            start_column: None,
            end_line: None,
        }),
        related: Vec::new(),
        mutant_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_deps_rule_is_in_one_section() {
        let total: usize = SECTIONS.iter().map(|(_, rules)| rules.len()).sum();
        assert_eq!(total, Rule::ALL.len());
        for rule in Rule::ALL {
            let count = SECTIONS
                .iter()
                .flat_map(|(_, rules)| rules.iter())
                .filter(|listed| **listed == rule)
                .count();
            assert_eq!(count, 1, "{}", rule.as_str());
        }
    }
}
