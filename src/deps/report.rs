//! The report of a `deps` run.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use fallow_report_protocol::GateOutcome;
use serde::Serialize;

use crate::report::RustGateName;
use crate::report::{PROTOCOL_VERSION, TOOL_VERSION};

/// The version of the report shape. A change that removes a member or
/// changes its type increments it.
pub const SCHEMA_VERSION: u32 = 1;

/// True when `fix` can apply the action of a finding of `rule`. A warning is
/// not fixed: a person decides it. An entry with a reason in
/// `Finding::manual`, for example an entry that turns on features, is not
/// fixed either.
pub const fn fixes(rule: Rule) -> bool {
    matches!(
        rule,
        Rule::UnusedDependency
            | Rule::UnusedDevDependency
            | Rule::UnusedBuildDependency
            | Rule::UnusedWorkspaceDependency
            | Rule::MisplacedDependency
    )
}

/// The rule of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Rule {
    /// A `[dependencies]` entry that no code uses.
    UnusedDependency,
    /// A `[dev-dependencies]` entry that no code uses.
    UnusedDevDependency,
    /// A `[build-dependencies]` entry that the build script does not use.
    UnusedBuildDependency,
    /// A `[workspace.dependencies]` entry that no member inherits.
    UnusedWorkspaceDependency,
    /// A `[dependencies]` entry that only test code, benches or examples use.
    MisplacedDependency,
    /// An optional dependency that no code uses. A feature names it.
    UnusedOptionalDependency,
    /// A dependency that no code uses, and that a feature of the package
    /// configures, for example `std = ["dep/std"]`.
    FeatureOnlyDependency,
    /// An ignore entry that hides no finding.
    RedundantIgnore,
    /// A feature that turns on nothing, and that no code and no member names.
    UnusedFeature,
    /// A crate that the build of a member and the workspace build compile
    /// with different features.
    FeatureUnificationDrift,
}

impl Rule {
    /// Each rule.
    #[cfg(test)]
    pub const ALL: [Self; 10] = [
        Self::UnusedDependency,
        Self::UnusedDevDependency,
        Self::UnusedBuildDependency,
        Self::UnusedWorkspaceDependency,
        Self::MisplacedDependency,
        Self::UnusedOptionalDependency,
        Self::FeatureOnlyDependency,
        Self::RedundantIgnore,
        Self::UnusedFeature,
        Self::FeatureUnificationDrift,
    ];

    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnusedDependency => "unused-dependency",
            Self::UnusedDevDependency => "unused-dev-dependency",
            Self::UnusedBuildDependency => "unused-build-dependency",
            Self::UnusedWorkspaceDependency => "unused-workspace-dependency",
            Self::MisplacedDependency => "misplaced-dependency",
            Self::UnusedOptionalDependency => "unused-optional-dependency",
            Self::FeatureOnlyDependency => "feature-only-dependency",
            Self::RedundantIgnore => "redundant-ignore",
            Self::UnusedFeature => "unused-feature",
            Self::FeatureUnificationDrift => "feature-unification-drift",
        }
    }

    /// The severity. Only an `error` finding counts for the gate.
    pub const fn severity(self) -> Severity {
        match self {
            Self::UnusedDependency
            | Self::UnusedDevDependency
            | Self::UnusedBuildDependency
            | Self::UnusedWorkspaceDependency
            | Self::MisplacedDependency
            | Self::FeatureUnificationDrift => Severity::Error,
            Self::UnusedOptionalDependency
            | Self::FeatureOnlyDependency
            | Self::RedundantIgnore
            | Self::UnusedFeature => Severity::Warning,
        }
    }

    /// A one-line description of the rule.
    pub const fn description(self) -> &'static str {
        match self {
            Self::UnusedDependency => "A [dependencies] entry that no code of the package uses.",
            Self::UnusedDevDependency => {
                "A [dev-dependencies] entry that no test, bench or example uses."
            }
            Self::UnusedBuildDependency => {
                "A [build-dependencies] entry that the build script does not use."
            }
            Self::UnusedWorkspaceDependency => {
                "A [workspace.dependencies] entry that no member declares."
            }
            Self::MisplacedDependency => {
                "A [dependencies] entry that only tests, benches or examples use."
            }
            Self::UnusedOptionalDependency => {
                "An optional dependency that no code uses. A feature enables it."
            }
            Self::FeatureOnlyDependency => {
                "A dependency that no code uses. A feature of the package sets its features."
            }
            Self::RedundantIgnore => "An ignore entry that hides no finding.",
            Self::UnusedFeature => {
                "A feature that turns on nothing, and that no code and no member names."
            }
            Self::FeatureUnificationDrift => {
                "A crate that `cargo build -p <member>` and `cargo build --workspace` compile with different features."
            }
        }
    }
}

/// The severity of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(rename = "DepsSeverity")]
pub enum Severity {
    /// Counts for the `error-severity-findings` gate.
    Error,
    /// Does not count for a gate. The JSON value is `warn`.
    #[serde(rename = "warn")]
    Warning,
}

/// One finding. The field order is the wire order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(rename = "DepsFinding")]
pub struct Finding {
    /// The rule.
    pub rule: Rule,
    /// The severity of the rule.
    pub severity: Severity,
    /// The package. A workspace finding has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// The `Cargo.toml` path, relative to the workspace root.
    pub manifest_path: String,
    /// The one-based line of the entry, when the scan found it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// The table: `dependencies`, `dev-dependencies`, `build-dependencies`,
    /// `workspace.dependencies`, or the ignore table of a `redundant-ignore`.
    pub section: String,
    /// The platform of a `[target.<platform>.*]` table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// The key in `Cargo.toml`: the dependency name or its rename.
    pub dependency: String,
    /// The package name of a renamed dependency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_name: Option<String>,
    /// True for an optional dependency.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// The parts of the package that use the dependency. Only a
    /// `misplaced-dependency` finding has them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_by: Vec<&'static str>,
    /// True when `[dev-dependencies]` declares the same package. It is not
    /// part of the report.
    #[serde(skip)]
    pub in_dev: bool,
    /// Why `fix` does not change the entry, for an error finding that a
    /// person must decide. For example, the entry turns on features that
    /// another dependency can need. It is not part of the report.
    #[serde(skip)]
    pub manual: Option<&'static str>,
    /// The name of the crate in the code, when `fix` must run `cargo check`
    /// to judge the edit. A macro of an external crate that the entry does
    /// not relate to is the reason. It is not part of the report.
    #[serde(skip)]
    pub guard: Option<String>,
    /// The version of the crate, for a `feature-unification-drift` finding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The features of the crate that only the workspace build turns on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub workspace_only_features: Vec<String>,
    /// The features of the crate that only the build of the member turns on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub member_only_features: Vec<String>,
    /// The next steps. `cargo fallow fix` applies a step with `auto_fixable`.
    pub actions: Vec<Action>,
}

/// A next step for one finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(rename = "DepsAction")]
pub struct Action {
    /// The kind of the step.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// True when `cargo fallow fix` applies the step.
    pub auto_fixable: bool,
    /// What to do.
    pub description: String,
    /// The file to change, relative to the workspace root.
    pub file: String,
    /// The one-based line to change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// A package that the run did not judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(rename = "DepsSkippedPackage")]
pub struct SkippedPackage {
    /// The package name.
    pub package: String,
    /// The reason.
    pub reason: String,
}

/// The report of a `deps` run. The field order is the wire order.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DepsReport {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the report shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `deps`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The number of workspace members.
    pub members: usize,
    /// The number of findings.
    pub total_issues: usize,
    /// The findings, sorted by manifest, line, table, key, platform, rule,
    /// package and severity.
    pub findings: Vec<Finding>,
    /// The packages that the run did not judge.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedPackage>,
    /// The gate outcomes, keyed by gate name.
    pub gate_outcomes: BTreeMap<RustGateName, GateOutcome>,
}

impl DepsReport {
    /// Builds the report.
    pub fn new(
        members: usize,
        mut findings: Vec<Finding>,
        skipped: Vec<SkippedPackage>,
        gate: GateOutcome,
    ) -> Self {
        findings.sort_by(|a, b| {
            (
                &a.manifest_path,
                a.line,
                &a.section,
                &a.dependency,
                &a.platform,
                a.rule,
                &a.package,
                a.severity,
            )
                .cmp(&(
                    &b.manifest_path,
                    b.line,
                    &b.section,
                    &b.dependency,
                    &b.platform,
                    b.rule,
                    &b.package,
                    b.severity,
                ))
        });
        let mut gate_outcomes = BTreeMap::new();
        gate_outcomes.insert(RustGateName::ErrorSeverityFindings, gate);
        Self {
            protocol_version: PROTOCOL_VERSION,
            schema_version: SCHEMA_VERSION,
            version: TOOL_VERSION,
            kind: "deps",
            language: "rust",
            members,
            total_issues: findings.len(),
            findings,
            skipped,
            gate_outcomes,
        }
    }
}

/// The text after the line number of one finding.
pub fn detail(row: &Finding) -> String {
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
pub fn message(finding: &Finding) -> String {
    finding
        .actions
        .first()
        .map_or_else(|| detail(finding), |action| action.description.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(package: Option<&str>, severity: Severity) -> Finding {
        Finding {
            rule: Rule::UnusedDependency,
            severity,
            package: package.map(str::to_owned),
            manifest_path: "Cargo.toml".to_owned(),
            line: Some(3),
            section: "dependencies".to_owned(),
            platform: None,
            dependency: "alpha".to_owned(),
            package_name: None,
            optional: false,
            used_by: Vec::new(),
            in_dev: false,
            manual: None,
            guard: None,
            version: None,
            workspace_only_features: Vec::new(),
            member_only_features: Vec::new(),
            actions: Vec::new(),
        }
    }

    fn order(findings: Vec<Finding>) -> Vec<(Option<String>, Severity)> {
        DepsReport::new(
            1,
            findings,
            Vec::new(),
            GateOutcome::new(fallow_report_protocol::GateStatus::Pass, false),
        )
        .findings
        .into_iter()
        .map(|found| (found.package, found.severity))
        .collect()
    }

    #[test]
    fn findings_that_differ_only_in_package_or_severity_have_a_fixed_order() {
        let all = vec![
            finding(Some("b"), Severity::Error),
            finding(None, Severity::Error),
            finding(Some("a"), Severity::Warning),
            finding(Some("a"), Severity::Error),
        ];
        let mut reversed = all.clone();
        reversed.reverse();
        assert_eq!(order(all), order(reversed));
    }
}
