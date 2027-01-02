//! The verdict and the JSON report of an audit.

use std::collections::{BTreeMap, BTreeSet};

use fallow_report_protocol::exit_code::{EXIT_GATE_FAILED, EXIT_OK};
use fallow_report_protocol::{GateOutcome, GateStatus};
use serde::Serialize;
use serde_json::Value;

use super::complexity::ClearedComplexity;
use super::weakening::WeakeningSignal;
use super::{Gate, Head, Options, PARSE, View};
use crate::baseline;
use crate::diff::git;
use crate::error::CliError;
use crate::finding::{Finding, Severity};
use crate::report::{RustGateName, TOOL_VERSION};
use crate::runner::AnalysisKind;
use crate::suppress::SuppressionEntry;

/// The result of an audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(rename = "AuditVerdict")]
pub enum Verdict {
    /// No finding counts.
    Pass,
    /// Each finding that counts has the `warn` severity, or a changed file does
    /// not parse.
    Warn,
    /// A finding that counts has the `error` severity.
    Fail,
}

impl Verdict {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// How `audit` treats inherited findings whose measured metric became worse.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    clap::ValueEnum,
    serde::Serialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "AuditWorsened")]
pub enum WorsenedPolicy {
    /// Worsened inherited findings surface as warnings, and fail with
    /// `--fail-on-findings`.
    #[default]
    Warn,
    /// Worsened inherited findings count as introduced error findings and fail
    /// the audit gate.
    Error,
    /// Worsened inherited findings do not affect the verdict.
    Off,
}

/// A finding with its place in the change.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct AuditFinding {
    /// The finding, in the shape of each other report.
    #[serde(flatten)]
    pub finding: Finding,
    /// True when the change introduces the finding. False when the base commit
    /// has it too. Absent with `--gate all`, which reads no base commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub introduced: Option<bool>,
    /// True when an inherited finding became strictly worse than in the base
    /// commit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worsened: bool,
    /// The measured metric in the base commit when `worsened` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_metric: Option<u64>,
    /// The measured metric in the head version when `worsened` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_metric: Option<u64>,
}

impl AuditFinding {
    pub(super) const fn new(
        finding: Finding,
        introduced: Option<bool>,
        worsened: Option<(u64, u64)>,
    ) -> Self {
        let (is_worsened, base_metric, head_metric) = match worsened {
            Some((base, head)) => (true, Some(base), Some(head)),
            None => (false, None, None),
        };
        Self {
            finding,
            introduced,
            worsened: is_worsened,
            base_metric,
            head_metric,
        }
    }

    /// True when the base commit has the finding, so it does not count.
    pub fn inherited(&self) -> bool {
        self.introduced == Some(false)
    }

    /// True when this finding is worsened and active under `policy`.
    pub const fn counts_as_worsened(&self, policy: WorsenedPolicy) -> bool {
        self.worsened && !matches!(policy, WorsenedPolicy::Off)
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires a shared reference"
)]
const fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// The findings of the report by analysis.
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct AuditSummary {
    /// The unused dependencies, the unused files and the visibility findings.
    pub dead_code_findings: usize,
    /// The boundary violations.
    pub architecture_findings: usize,
    /// The complexity and the size findings.
    pub complexity_findings: usize,
    /// The clone groups with a copy in a changed file.
    pub duplication_clone_groups: usize,
    /// The number of findings of each rule.
    pub by_rule: BTreeMap<String, usize>,
}

/// The introduced and the inherited findings of each analysis. With
/// `--gate all` each count is 0.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AuditAttribution {
    /// The findings that count for the verdict.
    pub gate: Gate,
    /// The dead-code findings that the change introduces.
    pub dead_code_introduced: usize,
    /// The dead-code findings that the base commit has too.
    pub dead_code_inherited: usize,
    /// The boundary violations that the change introduces.
    pub architecture_introduced: usize,
    /// The boundary violations that the base commit has too.
    pub architecture_inherited: usize,
    /// The complexity and size findings that the change introduces.
    pub complexity_introduced: usize,
    /// The complexity and size findings that the base commit has too.
    pub complexity_inherited: usize,
    /// The clone groups that the change introduces.
    pub duplication_introduced: usize,
    /// The clone groups that the base commit has too.
    pub duplication_inherited: usize,
    /// The inherited clone groups that the base run did not report, but where
    /// the change adds no line of a copy.
    pub duplication_demoted: usize,
    /// The inherited findings whose measured metric became strictly worse.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub worsened_count: usize,
}

/// The report of `audit`. The field order is the wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AuditReport {
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `audit`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Always `audit`.
    pub command: &'static str,
    /// The result.
    pub verdict: Verdict,
    /// The ref that the change starts from.
    pub base_ref: String,
    /// How the run found the ref. Absent when `--base` names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_description: Option<String>,
    /// The merge base of the ref and `HEAD`.
    pub base_sha: String,
    /// The commit of `HEAD`. The run also reads the uncommitted changes.
    pub head_sha: String,
    /// The number of changed files.
    pub changed_files_count: usize,
    /// The analyses that ran.
    pub analyses: Vec<&'static str>,
    /// The number of findings, the inherited ones included.
    pub total_issues: usize,
    /// The findings by analysis.
    pub summary: AuditSummary,
    /// The introduced and the inherited findings.
    pub attribution: AuditAttribution,
    /// The findings, in check order.
    pub findings: Vec<AuditFinding>,
    /// Complexity findings cleared between base and head, with expanded
    /// cognitive scores across single-use private helpers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleared_complexity: Vec<ClearedComplexity>,
    /// Security suppression comments in changed files without a `-- <reason>`
    /// explanation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub security_suppressions_without_reason: Vec<SuppressionEntry>,
    /// Anti-gaming weakening signals detected between base and head.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weakening_signals: Vec<WeakeningSignal>,
    /// The gate outcomes, keyed by gate name.
    pub gate_outcomes: BTreeMap<RustGateName, GateOutcome>,
    /// The members of `--package`, sorted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packages: Option<Vec<String>>,
    /// The configured baseline, whose findings the report leaves out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<baseline::Summary>,
    /// The meaning of each rule with a finding, with `--explain`.
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The exit code of the run.
    pub exit_code: u8,
}

/// The analysis that runs a check. Each run has the parse check.
fn analysis(check: &str) -> Option<AnalysisKind> {
    Some(match check {
        PARSE => return None,
        "boundaries" => AnalysisKind::Architecture,
        "duplication" => AnalysisKind::Duplication,
        "size" | "complexity" => AnalysisKind::Health,
        _ => AnalysisKind::DeadCode,
    })
}

/// The value of `--only-analyses` for an analysis.
const fn name(kind: AnalysisKind) -> &'static str {
    match kind {
        AnalysisKind::DeadCode => "dead-code",
        AnalysisKind::Duplication => "duplication",
        AnalysisKind::Health => "health",
        AnalysisKind::Architecture => "architecture",
        AnalysisKind::TestIntegrity => "test-integrity",
    }
}

/// A finding, with the fingerprint of its clone group.
pub(super) type Kept = (AuditFinding, Option<String>);

/// The number of findings of an analysis that `keep` accepts. The findings of
/// one clone group count once.
fn count(kept: &[Kept], kind: AnalysisKind, keep: impl Fn(&AuditFinding) -> bool) -> usize {
    let counted = kept
        .iter()
        .filter(|(found, _)| analysis(found.finding.check) == Some(kind) && keep(found));
    let mut groups = BTreeSet::new();
    counted
        .filter(|(_, group)| group.as_ref().is_none_or(|group| groups.insert(group)))
        .count()
}

/// The verdict of the findings. It does not depend on the exit code, which
/// `--report-only` changes.
fn verdict(findings: &[AuditFinding], parse: &GateOutcome, options: &Options) -> Verdict {
    let of_findings = findings
        .iter()
        .filter(|found| !found.inherited() && found.finding.check != PARSE)
        .map(|found| match found.finding.severity {
            Severity::Error => Verdict::Fail,
            _ if options.fail_on_findings => Verdict::Fail,
            _ => Verdict::Warn,
        })
        .max()
        .unwrap_or(Verdict::Pass);
    let of_worsened = findings
        .iter()
        .filter(|found| found.worsened && found.finding.check != PARSE)
        .map(|_| match options.worsened {
            WorsenedPolicy::Off => Verdict::Pass,
            WorsenedPolicy::Warn if options.fail_on_findings => Verdict::Fail,
            WorsenedPolicy::Warn => Verdict::Warn,
            WorsenedPolicy::Error => Verdict::Fail,
        })
        .max()
        .unwrap_or(Verdict::Pass);
    let of_parse = match parse.status {
        GateStatus::Fail if options.fail_on_parse_error => Verdict::Fail,
        GateStatus::Fail => Verdict::Warn,
        _ => Verdict::Pass,
    };
    of_findings.max(of_worsened).max(of_parse)
}

impl AuditReport {
    pub(super) fn new(
        head: &Head<'_>,
        kept: Vec<Kept>,
        demoted: usize,
        parse: GateOutcome,
        weakening_signals: Vec<WeakeningSignal>,
    ) -> Result<Self, CliError> {
        let options = head.options;
        let all = |_: &AuditFinding| true;
        let added = |found: &AuditFinding| found.introduced == Some(true);
        let old = AuditFinding::inherited;
        let worsened_count = kept.iter().filter(|(found, _)| found.worsened).count();
        let mut summary = AuditSummary {
            dead_code_findings: count(&kept, AnalysisKind::DeadCode, all),
            architecture_findings: count(&kept, AnalysisKind::Architecture, all),
            complexity_findings: count(&kept, AnalysisKind::Health, all),
            duplication_clone_groups: count(&kept, AnalysisKind::Duplication, all),
            by_rule: BTreeMap::new(),
        };
        let attribution = AuditAttribution {
            gate: options.gate,
            dead_code_introduced: count(&kept, AnalysisKind::DeadCode, added),
            dead_code_inherited: count(&kept, AnalysisKind::DeadCode, old),
            architecture_introduced: count(&kept, AnalysisKind::Architecture, added),
            architecture_inherited: count(&kept, AnalysisKind::Architecture, old),
            complexity_introduced: count(&kept, AnalysisKind::Health, added),
            complexity_inherited: count(&kept, AnalysisKind::Health, old),
            duplication_introduced: count(&kept, AnalysisKind::Duplication, added),
            duplication_inherited: count(&kept, AnalysisKind::Duplication, old),
            duplication_demoted: demoted,
            worsened_count,
        };
        let findings: Vec<AuditFinding> = kept.into_iter().map(|(found, _)| found).collect();
        for found in &findings {
            *summary
                .by_rule
                .entry(found.finding.rule.clone())
                .or_default() += 1;
        }
        let verdict = verdict(&findings, &parse, options);
        let meta = options
            .explain
            .then(|| {
                crate::rule_texts::meta(
                    findings
                        .iter()
                        .map(|found| (found.finding.check, found.finding.rule.as_str())),
                )
            })
            .transpose()?;
        let mut report = Self {
            version: TOOL_VERSION,
            kind: "audit",
            language: "rust",
            command: "audit",
            verdict,
            base_ref: head.base.reference.clone(),
            base_description: head.base.description.clone(),
            base_sha: head.changed.base.clone(),
            head_sha: head_sha(head)?,
            changed_files_count: head.diff.listed.len(),
            analyses: options.analyses.iter().map(|kind| name(*kind)).collect(),
            total_issues: findings.len(),
            summary,
            attribution,
            findings,
            cleared_complexity: Vec::new(),
            security_suppressions_without_reason: Vec::new(),
            weakening_signals,
            gate_outcomes: BTreeMap::new(),
            packages: (!options.packages.is_empty()).then(|| {
                let mut names = options.packages.clone();
                names.sort();
                names.dedup();
                names
            }),
            baseline: None,
            meta,
            exit_code: EXIT_OK,
        };
        let enforced = options.view == View::Verdict && options.gate_policy.enforces_findings();
        let mut gate_outcomes = BTreeMap::from([
            (
                RustGateName::AuditVerdict,
                report.gate(enforced, options.worsened),
            ),
            (RustGateName::ParseError, parse),
        ]);
        if !options.fail_on_weakening.is_empty() {
            let matched = report
                .weakening_signals
                .iter()
                .filter(|signal| signal.kind.is_armed(&options.fail_on_weakening))
                .count();
            let weak_enforced =
                options.view == View::Verdict && options.gate_policy.enforces_explicit();
            gate_outcomes.insert(
                RustGateName::WeakeningSignals,
                crate::gates::count_gate(matched, weak_enforced),
            );
        }
        report.gate_outcomes = gate_outcomes;
        if report.fails_run() {
            report.exit_code = EXIT_GATE_FAILED;
        }
        Ok(report)
    }

    /// The gate of the verdict. It observes the findings that count.
    fn gate(&self, enforced: bool, worsened: WorsenedPolicy) -> GateOutcome {
        let status = match self.verdict {
            Verdict::Pass => GateStatus::Pass,
            Verdict::Warn => GateStatus::Warn,
            Verdict::Fail => GateStatus::Fail,
        };
        let counted = self
            .findings
            .iter()
            .filter(|found| !found.inherited() || found.counts_as_worsened(worsened));
        let mut gate = crate::gates::count_gate(counted.count(), enforced);
        gate.status = status;
        gate
    }

    /// True when an enforced gate failed.
    pub fn fails_run(&self) -> bool {
        self.gate_outcomes.values().any(GateOutcome::fails_run)
    }
}

fn head_sha(head: &Head<'_>) -> Result<String, CliError> {
    git(head.git_root(), &["rev-parse", "HEAD"])
        .map(|output| String::from_utf8_lossy(&output).trim().to_owned())
        .map_err(|detail| CliError::output(&std::io::Error::other(detail)))
}
