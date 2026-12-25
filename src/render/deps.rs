//! The human and SARIF forms of the `deps` report.

use std::collections::BTreeSet;
use std::fmt::Write;

use super::human::plural;
use super::sarif::{Place, Row};
use crate::console::printable;
use crate::deps::report::{DepsReport, Finding, Rule, Severity};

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

/// The text after the line number of one finding.
fn detail(row: &Finding) -> String {
    let mut text = row.dependency.clone();
    if let Some(package) = &row.package_name {
        let _ = write!(text, " (package `{package}`)");
    }
    match &row.platform {
        Some(platform) => {
            let _ = write!(text, " [target.'{platform}'.{}]", row.section);
        }
        None => {
            let _ = write!(text, " [{}]", row.section);
        }
    }
    match row.rule {
        Rule::MisplacedDependency => {
            let _ = write!(text, ", used only by {}", row.used_by.join(", "));
        }
        Rule::UnusedOptionalDependency => text.push_str(", optional, no code uses it"),
        Rule::FeatureOnlyDependency => {
            text.push_str(", no code uses it, a feature sets its features");
        }
        Rule::UnusedFeature => text.push_str(", turns on nothing, no code names it"),
        Rule::FeatureUnificationDrift => {
            let version = row.version.as_deref().unwrap_or_default();
            let _ = write!(text, " {version}");
            if !row.workspace_only_features.is_empty() {
                let _ = write!(
                    text,
                    ", only the workspace build turns on {}",
                    row.workspace_only_features.join(", ")
                );
            }
            if !row.member_only_features.is_empty() {
                let _ = write!(
                    text,
                    ", only the member build turns on {}",
                    row.member_only_features.join(", ")
                );
            }
        }
        _ => {}
    }
    text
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

/// The findings in the shared shape. The id uses the manifest, the table, the
/// platform and the key, not the line.
pub fn findings(report: &DepsReport) -> Vec<crate::finding::Finding> {
    report.findings.iter().map(shared_finding).collect()
}

/// The parts of the finding id. A drift finding adds the version, because
/// two versions of one crate can drift for one member.
fn identity<'a>(finding: &'a Finding, package: &'a str, platform: &'a str) -> Vec<&'a str> {
    let mut parts = vec![
        finding.manifest_path.as_str(),
        package,
        finding.section.as_str(),
        platform,
        finding.dependency.as_str(),
    ];
    parts.extend(finding.version.as_deref());
    parts
}

/// One finding in the shared shape.
pub fn shared_finding(finding: &Finding) -> crate::finding::Finding {
    use crate::finding::{Action, Category, Draft, Finding as Shared, Impact, Location};
    let (severity, impact) = match finding.severity {
        Severity::Error => (crate::finding::Severity::Error, Impact::Major),
        Severity::Warning => (crate::finding::Severity::Warning, Impact::Minor),
    };
    let platform = finding.platform.as_deref().unwrap_or_default();
    let package = finding.package.as_deref().unwrap_or_default();
    Shared::new(Draft {
        check: "deps",
        rule: finding.rule.as_str(),
        severity,
        message: message(finding),
        location: Location {
            path: finding.manifest_path.clone(),
            line: finding.line,
            column: None,
            end_line: None,
        },
        identity: &identity(finding, package, platform),
        category: Category::BugRisk,
        impact,
    })
    .with_actions(
        finding
            .actions
            .iter()
            .map(|action| Action::new(action.kind, action.auto_fixable, &action.description))
            .collect(),
    )
}

/// The message of a finding: its first step, or the detail line.
fn message(finding: &Finding) -> String {
    finding
        .actions
        .first()
        .map_or_else(|| detail(finding), |action| action.description.clone())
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
