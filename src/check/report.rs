//! The report of a `check` run: the sections of the checks that ran, in one
//! document.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use fallow_report_protocol::exit_code::{EXIT_GATE_FAILED, EXIT_OK};
use fallow_report_protocol::{GateOutcome, GateStatus};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::baseline;
use crate::diff::ChangedFiles;
use crate::error::CliError;
use crate::finding::{Finding, codeclimate};
use crate::format::Format;
use crate::health::Health;
use crate::part::{Body, Part};
use crate::policy::RunPolicy;
use crate::render;
use crate::render::sarif::{Log, Note};
use crate::report::RustGateName;
use crate::report::{PROTOCOL_VERSION, TOOL_VERSION};
use crate::rules::Rules;
use crate::runner::CheckName;
use crate::section::{pretty, to_value, with_header};
use crate::workspace::{Member, Workspace};

/// The version of the report shape of `check`. A change that removes a member
/// or changes its type increments it.
pub const SCHEMA_VERSION: u32 = 1;

/// The report of a `check` run. The field order is the wire order.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct CheckReport {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the report shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `check`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The workspace members.
    pub workspace: WorkspaceSummary,
    /// The checks that ran, in run order.
    pub checks: Vec<CheckName>,
    /// The number of findings.
    pub total_issues: usize,
    /// The health score of the Rust code, when a check with a penalty ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<Health>,
    /// With `--file-scores`: the score of each source file, the least
    /// maintainable first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_scores: Option<Vec<crate::hotspots::FileScore>>,
    /// With `--hotspots`: the files that are complex and change often, the
    /// riskiest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotspots: Option<Vec<crate::hotspots::Hotspot>>,
    /// With `--hotspots`: the settings and the counts of the ranking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotspot_summary: Option<crate::hotspots::HotspotSummary>,
    /// With `--trend` or `--trend-from`: the change against a snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_trend: Option<crate::hotspots::snapshot::HealthTrend>,
    /// The findings of each check in the shared shape, in check order.
    pub findings: Vec<Finding>,
    /// The gate outcomes of each check that ran, keyed by gate name.
    pub gate_outcomes: BTreeMap<RustGateName, GateOutcome>,
    /// The changed files of `--changed-since`. A run without the flag has no
    /// such member.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_since: Option<ChangedFiles>,
    /// The members of `--package`, sorted. A run without the flag has no
    /// such member.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packages: Option<Vec<String>>,
    /// The baseline of `--baseline`. A run without the flag has no such
    /// member.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<baseline::Summary>,
    /// The meaning of each rule with a finding, with `--explain`.
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The report of each check that ran, keyed by check name. Each report is
    /// the JSON report of the command of the same name. The parse gate has no
    /// report of its own.
    #[schemars(with = "Sections")]
    pub sections: Map<String, Value>,
    /// The typed parts of each section. They are not part of the JSON report.
    #[serde(skip)]
    parts: Vec<(CheckName, Part)>,
    /// True for a run with `--save-baseline`, which enforces no gate.
    #[serde(skip)]
    saved: bool,
    /// Configured rule severity levels for rendering SARIF.
    #[serde(skip)]
    levels: Rules,
}

/// The schema of the `sections` member: the report of each check that ran.
/// The report writes the map, so the type only describes it.
#[derive(schemars::JsonSchema)]
#[schemars(rename = "CheckSections", deny_unknown_fields)]
#[expect(dead_code, reason = "the type describes the JSON Schema only")]
struct Sections {
    /// The report of `cargo fallow deps`.
    #[schemars(skip_serializing_if = "Option::is_none")]
    deps: Option<crate::deps::report::DepsReport>,
    /// The report of `cargo fallow visibility`.
    #[schemars(skip_serializing_if = "Option::is_none")]
    visibility: Option<crate::visibility::report::VisibilityReport>,
    /// The report of `cargo fallow files`.
    #[schemars(skip_serializing_if = "Option::is_none")]
    files: Option<crate::structure::report::Report<crate::files::Summary, crate::files::Finding>>,
    /// The report of `cargo fallow boundaries`.
    #[schemars(skip_serializing_if = "Option::is_none")]
    boundaries: Option<
        crate::structure::report::Report<
            crate::structure::boundaries::Summary,
            crate::structure::boundaries::Finding,
        >,
    >,
    /// The report of `cargo fallow size`.
    #[schemars(skip_serializing_if = "Option::is_none")]
    size: Option<
        crate::structure::report::Report<
            crate::structure::size::Summary,
            crate::structure::size::Finding,
        >,
    >,
    /// The report of `cargo fallow complexity`.
    #[schemars(skip_serializing_if = "Option::is_none")]
    complexity: Option<
        crate::structure::report::Report<
            crate::structure::complexity::Summary,
            crate::structure::complexity::Finding,
        >,
    >,
    /// The report of `duplication`.
    #[schemars(skip_serializing_if = "Option::is_none")]
    duplication: Option<
        crate::structure::report::Report<
            crate::structure::dupes::Summary,
            crate::structure::dupes::CloneGroup,
        >,
    >,
    /// The report of the preview `test-integrity` check.
    #[schemars(rename = "test-integrity", skip_serializing_if = "Option::is_none")]
    test_integrity: Option<
        crate::structure::report::Report<
            crate::test_integrity::Summary,
            crate::test_integrity::Finding,
        >,
    >,
    /// The report of `health --coverage-gaps`.
    #[schemars(rename = "coverage-gaps", skip_serializing_if = "Option::is_none")]
    coverage_gaps: Option<
        crate::structure::report::Report<
            crate::coverage_gaps::Summary,
            crate::coverage_gaps::Finding,
        >,
    >,
}

/// The workspace part of the report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct WorkspaceSummary {
    /// The members, sorted by name.
    pub members: Vec<Member>,
}

impl CheckReport {
    /// Joins the sections of one run under `kind` (`"combined"`, `"dead-code"`
    /// or `"health"`).
    pub fn new(
        kind: &'static str,
        workspace: Workspace,
        parts: Vec<(CheckName, Part)>,
        health: Option<Health>,
    ) -> Result<Self, CliError> {
        let mut gate_outcomes = BTreeMap::new();
        let mut findings = Vec::new();
        let mut sections = Map::new();
        for (name, part) in &parts {
            for (gate, outcome) in &part.section.gates {
                // Each gate name belongs to one check.
                debug_assert!(!gate_outcomes.contains_key(gate), "{gate:?} repeats");
                gate_outcomes.insert(*gate, outcome.clone());
            }
            findings.extend(part.section.findings.iter().cloned());
            if *name != CheckName::Parse {
                sections.insert(name.as_str().to_owned(), part.json(None)?);
            }
        }
        Ok(Self {
            protocol_version: PROTOCOL_VERSION,
            schema_version: SCHEMA_VERSION,
            version: TOOL_VERSION,
            kind,
            language: "rust",
            workspace: WorkspaceSummary {
                members: workspace.members,
            },
            checks: parts.iter().map(|(name, _)| *name).collect(),
            total_issues: findings.len(),
            health,
            file_scores: None,
            hotspots: None,
            hotspot_summary: None,
            health_trend: None,
            findings,
            gate_outcomes,
            changed_since: None,
            packages: None,
            baseline: None,
            meta: None,
            sections,
            parts,
            saved: false,
            levels: Rules::default(),
        })
    }

    /// The report with the policy results of the run.
    pub fn with_policy(mut self, policy: RunPolicy) -> Self {
        self.changed_since = policy.changed_since;
        self.meta = policy.meta;
        self.packages = policy.packages;
        if let Some((summary, gate)) = policy.baseline {
            self.gate_outcomes.insert(RustGateName::StaleBaseline, gate);
            self.baseline = Some(summary);
        }
        self.saved = policy.saved;
        self.levels = policy.levels;
        self
    }

    /// The report with an unmatched scoped baseline attached.
    #[must_use]
    pub fn with_unmatched_baseline(mut self, path: &std::path::Path) -> Self {
        self.baseline = Some(baseline::Summary {
            path: path.display().to_string(),
            matched: 0,
            stale: Vec::new(),
        });
        self.gate_outcomes.insert(
            RustGateName::StaleBaseline,
            GateOutcome::new(GateStatus::Skipped, false),
        );
        self
    }

    /// The typed report of each check that ran.
    pub fn bodies(&self) -> impl Iterator<Item = &Body> {
        self.parts.iter().map(|(_, part)| &part.body)
    }

    /// True when an enforced gate of a check failed.
    pub fn fails_run(&self) -> bool {
        self.gate_outcomes.values().any(GateOutcome::fails_run)
    }

    /// The exit code of the report in `format`.
    pub fn exit_code(&self, format: Format) -> u8 {
        // A badge job uploads the badge, so a failed gate does not stop it.
        if self.fails_run() && format != Format::Badge {
            EXIT_GATE_FAILED
        } else {
            EXIT_OK
        }
    }

    /// The text of the report in `format`.
    pub fn text(&self, format: Format) -> Result<String, CliError> {
        Ok(match format {
            Format::Human => self.human(),
            Format::Json => {
                let mut value = with_header(to_value(self)?)?;
                for (name, part) in &self.parts {
                    if matches!(name, CheckName::Boundaries | CheckName::Duplication) {
                        render::saved::attach(
                            &mut value["sections"][name.as_str()],
                            render::part::log(part, &self.levels),
                            Vec::new(),
                            Some(&part.section.findings),
                        )?;
                    }
                }
                render::saved::attach(&mut value, self.log(), self.notes(), None)?;
                pretty(&value)?
            }
            Format::Sarif => pretty(&self.log().to_value())?,
            Format::Codeclimate => pretty(&codeclimate(&self.findings))?,
            Format::Compact => render::compact::lines(&self.findings),
            Format::Markdown => self.markdown(),
            Format::GithubAnnotations => {
                render::github::annotations(&self.log().rows, &render::github::path_prefix())
            }
            Format::GithubSummary
            | Format::PrCommentGithub
            | Format::PrCommentGitlab
            | Format::ReviewGithub
            | Format::ReviewGitlab => render::review::render(
                format,
                &render::github::Summary {
                    kind: self.kind,
                    total_issues: self.total_issues,
                    exit_code: if self.fails_run() {
                        EXIT_GATE_FAILED
                    } else {
                        EXIT_OK
                    },
                    mutants_line: None,
                    gates: &self.gate_outcomes,
                    rows: &self.log().rows,
                },
                &self.findings,
                &render::github::path_prefix(),
            )?,
            Format::Badge => render::badge::health(self.health.as_ref()),
        })
    }

    /// Write all requested formats from this run.
    pub fn write(&self, format: Format, output: &render::output::Output) -> Result<u8, CliError> {
        output.write(format, &|f| self.text(f))?;
        Ok(self.exit_code(format))
    }

    /// The report as markdown: the health score, the gate table and one table
    /// for each check that ran. The parse gate has a table only when a file
    /// does not parse.
    pub fn markdown(&self) -> String {
        let notes = self.notes();
        let groups = self
            .parts
            .iter()
            .filter(|(name, part)| *name != CheckName::Parse || !part.section.findings.is_empty())
            .map(|(name, part)| render::markdown::Group {
                check: name.as_str(),
                findings: &part.section.findings,
            })
            .collect();
        render::markdown::render(&render::markdown::Document {
            command: self.kind,
            notes,
            gates: &self.gate_outcomes,
            groups,
        })
    }

    fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if let Some(changed) = &self.changed_since {
            notes.push(render::human::changed_line(changed).trim_end().to_owned());
        }
        if let Some(names) = &self.packages {
            notes.push(render::human::packages_line(names).trim_end().to_owned());
        }
        if let Some(summary) = &self.baseline {
            notes.push(render::human::baseline_line(summary).trim_end().to_owned());
        }
        if let Some(line) = self.health_line() {
            notes.push(line);
        }
        notes
    }

    /// The line about the health score, or `None` for a run without health.
    fn health_line(&self) -> Option<String> {
        match self.health.as_ref()? {
            Health::Scoped(scoped) => {
                let flag = match scoped.scope {
                    "baseline" => "--baseline",
                    "package" => "--package",
                    _ => "--changed-since",
                };
                Some(format!(
                    "Health (rust): no score. A run with `{flag}` sees only part of the findings."
                ))
            }
            Health::Score(health) => Some(match (health.score, health.grade) {
                (Some(score), Some(grade)) => format!(
                    "Health (rust): {score:.1} ({grade}), formula version {}",
                    health.formula_version
                ),
                _ => format!(
                    "Health (rust): no score. The run did not include {}.",
                    health.missing_checks.join(", ")
                ),
            }),
        }
    }

    /// The number of targets in all members.
    pub fn target_count(&self) -> usize {
        self.workspace
            .members
            .iter()
            .map(|member| member.targets.len())
            .sum()
    }

    /// The report for a person: a header, the health score, the text of each
    /// check without its gate block, and one gate block for the run.
    pub fn human(&self) -> String {
        let members = self.workspace.members.len();
        let targets = self.target_count();
        let heading = if self.kind == "combined" {
            "cargo fallow".to_owned()
        } else {
            format!("cargo fallow {}", self.kind)
        };
        let mut text = format!(
            "{heading}: {members} {}, {targets} {}\n",
            plural(members, "member", "members"),
            plural(targets, "target", "targets"),
        );
        let names: Vec<&str> = self.checks.iter().map(|name| name.as_str()).collect();
        let _ = writeln!(text, "Checks: {}", names.join(", "));
        if let Some(changed) = &self.changed_since {
            text.push_str(&render::human::changed_line(changed));
        }
        if let Some(names) = &self.packages {
            text.push_str(&render::human::packages_line(names));
        }
        if let Some(summary) = &self.baseline {
            text.push_str(&render::human::baseline_line(summary));
        }
        if let Some(line) = self.health_line() {
            text.push_str(&line);
            text.push('\n');
        }
        text.push_str(&super::hotspots::human(self));
        if self.total_issues == 0 {
            text.push_str("No issues found\n");
        } else {
            let _ = writeln!(
                text,
                "{} {}",
                self.total_issues,
                plural(self.total_issues, "issue", "issues")
            );
        }
        for (name, part) in &self.parts {
            if *name == CheckName::Parse {
                continue;
            }
            let body = render::part::human_body(part);
            let _ = write!(text, "\n== {} ==\n{}\n", name.as_str(), body.trim_end());
        }
        text.push('\n');
        text.push_str(&render::parse_human(&self.gate_outcomes));
        text.push_str(&self.closing_lines());
        text
    }

    /// The last lines for a person: the gates that fail, and the next step.
    /// A clean run has none.
    fn closing_lines(&self) -> String {
        let failing = || {
            self.gate_outcomes
                .iter()
                .filter(|(_, outcome)| outcome.status == GateStatus::Fail)
        };
        let mut text = String::new();
        let enforced: Vec<String> = failing()
            .filter(|(_, outcome)| outcome.enforced)
            .map(|(name, outcome)| match outcome.observed {
                Some(observed) if observed > 0.0 => format!("{} ({observed})", name.as_str()),
                _ => name.as_str().to_owned(),
            })
            .collect();
        if !enforced.is_empty() {
            let _ = write!(text, "\n\nFailed: {}", enforced.join(", "));
        }
        let loose = failing().filter(|(_, outcome)| !outcome.enforced).count();
        if loose > 0 && self.saved {
            let _ = write!(
                text,
                "\n\n{loose} {} {}. A run with `--save-baseline` enforces no gate.",
                plural(loose, "gate", "gates"),
                plural(loose, "fails", "fail"),
            );
        } else if loose > 0 {
            let _ = write!(
                text,
                "\n\n{loose} {} {}, not enforced.",
                plural(loose, "gate", "gates"),
                plural(loose, "fails", "fail"),
            );
        }
        if self.total_issues > 0 {
            text.push_str(if text.is_empty() { "\n\n" } else { "\n" });
            text.push_str("Next: `cargo fallow explain <rule>` explains a rule.");
            let fixable = self
                .findings
                .iter()
                .any(|finding| finding.actions.iter().any(|action| action.auto_fixable));
            if fixable {
                text.push_str(" `cargo fallow fix --dry-run` shows the automatic edits.");
            }
        }
        text
    }

    /// One SARIF log with one run: the results, the rules and the gate
    /// notifications of each check and of the run.
    fn log(&self) -> Log {
        let mut log = Log::empty();
        for (_, part) in &self.parts {
            log.merge(render::part::log(part, &self.levels));
        }
        if let Some(gate) = self.gate_outcomes.get(&RustGateName::StaleBaseline) {
            log.notes
                .extend(Note::of_gate(RustGateName::StaleBaseline, gate));
        }
        log
    }
}

const fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}
