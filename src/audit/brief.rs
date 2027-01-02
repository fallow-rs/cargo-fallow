//! The documents of `--brief` and `--decisions`.

use std::fmt::Write as _;

use serde::Serialize;

use super::output::base_line;
use super::report::{AuditAttribution, AuditFinding, AuditReport, AuditSummary, Verdict};
use super::structure::Facts;
use super::weakening::WeakeningSignal;
use crate::console::printable;
use crate::error::CliError;
use crate::format::Format;
use crate::render::markdown::{code, escape};
use crate::report::TOOL_VERSION;
use crate::section::report_text;

/// The default number of decisions.
pub const DEFAULT_DECISIONS: u8 = 4;

/// The risk of a change, from its size only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RiskClass {
    /// Fewer than 5 files and fewer than 100 net lines.
    Low,
    /// At least 5 files or 100 net lines.
    Medium,
    /// At least 20 files or 500 net lines.
    High,
}

/// The review that a risk class needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewEffort {
    /// A short look.
    Glance,
    /// A review of each line.
    Review,
    /// A slow review of each line and its callers.
    DeepDive,
}

/// The size of the change.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DiffTriage {
    /// The number of changed files.
    pub files: usize,
    /// The number of hunks.
    pub hunks: usize,
    /// The added lines minus the removed lines.
    pub net_lines: i64,
    /// The risk class of the size.
    pub risk_class: RiskClass,
    /// The review effort of the risk class.
    pub review_effort: ReviewEffort,
}

impl DiffTriage {
    pub(super) const fn new(files: usize, hunks: usize, net_lines: i64) -> Self {
        let lines = net_lines.unsigned_abs();
        let (risk_class, review_effort) = if files >= 20 || lines >= 500 {
            (RiskClass::High, ReviewEffort::DeepDive)
        } else if files >= 5 || lines >= 100 {
            (RiskClass::Medium, ReviewEffort::Review)
        } else {
            (RiskClass::Low, ReviewEffort::Glance)
        };
        Self {
            files,
            hunks,
            net_lines,
            risk_class,
            review_effort,
        }
    }
}

/// The changed files by folder, in an order for the review.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ReviewPartition {
    /// The folders with a changed file, sorted.
    pub units: Vec<ReviewUnit>,
    /// The folders in review order: a folder comes after the folders that its
    /// files import from. A cycle breaks at the first folder by name.
    pub order: Vec<String>,
}

/// The changed files of one folder.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ReviewUnit {
    /// The folder, or an empty string for the workspace root.
    pub unit: String,
    /// The changed files, sorted.
    pub files: Vec<String>,
}

/// The files that the diff does not show but that use a changed file.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ImpactClosure {
    /// The number of files that import a changed file, directly or through
    /// other files.
    pub affected_count: usize,
    /// The first 10 of these files.
    pub affected_not_shown: Vec<String>,
    /// The number of these files in each folder, the largest first, at most 25
    /// folders.
    pub affected_by_dir: Vec<AffectedDirectory>,
    /// The number of folders that the list leaves out.
    pub affected_by_dir_omitted: usize,
    /// The direct uses of a changed file in a file that the diff does not
    /// show, at most 25.
    pub coordination_gap: Vec<CoordinationGap>,
    /// The number of direct uses that the list leaves out.
    pub coordination_gap_omitted: usize,
}

/// The number of affected files in a folder.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AffectedDirectory {
    /// The folder, or an empty string for the workspace root.
    pub dir: String,
    /// The number of files.
    pub count: usize,
}

/// A file outside the diff that uses a changed file.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct CoordinationGap {
    /// The changed file.
    pub changed_file: String,
    /// The file that uses it.
    pub consumer_file: String,
    /// The line of the first use.
    pub line: u32,
}

/// What the change adds to and removes from the structure.
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct ReviewDeltas {
    /// The boundary violations that the change introduces, as `rule::path`.
    pub boundary_introduced: Vec<String>,
    /// The number of public API items of the published libraries that the
    /// change adds.
    pub public_api_added: usize,
    /// The number of public API items that the change removes.
    pub public_api_removed: usize,
    /// The number of public API items whose signature changes.
    pub public_api_changed: usize,
    /// The libraries whose API the run did not compare, as `package: reason`.
    pub public_api_skipped: Vec<String>,
    /// The new dependencies on external packages, as `manifest::package`.
    pub dependency_added: Vec<String>,
    /// The new dependencies between members, as `manifest::package`.
    pub workspace_dependency_added: Vec<String>,
    /// The new members.
    pub workspace_package_added: Vec<String>,
}

/// The kind of a structural decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DecisionCategory {
    /// A new edge between members, or a new boundary violation.
    CouplingBoundary,
    /// A change of the API of a published library.
    PublicApiContract,
    /// A new external package.
    Dependency,
}

impl DecisionCategory {
    /// How hard the decision is to undo.
    const fn weight(self) -> usize {
        match self {
            Self::CouplingBoundary => 2,
            Self::PublicApiContract => 3,
            Self::Dependency => 5,
        }
    }
}

/// A structural decision of the change, as a question for the reviewer.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct Decision {
    /// A hash of `signal_key`.
    pub signal_id: String,
    /// The kind.
    pub category: DecisionCategory,
    /// The question for the reviewer.
    pub question: String,
    /// The cost of the change, as a fact.
    pub tradeoff: String,
    /// The file that makes the decision.
    pub anchor_file: String,
    /// The line in the file.
    pub anchor_line: u32,
    /// The fact behind the decision.
    pub signal_key: String,
    /// The number of files outside the diff that the anchor affects.
    pub blast: usize,
    /// The rank: `blast` times the weight of the kind.
    pub consequence: usize,
    /// The number of files outside the diff that use the anchor directly.
    pub internal_consumer_count: usize,
}

/// The parts of a decision that its fact gives.
pub(super) struct Signal {
    pub category: DecisionCategory,
    pub key: String,
    pub question: String,
    pub tradeoff: String,
    pub anchor: (String, u32),
    pub blast: usize,
    pub consumers: usize,
}

impl From<Signal> for Decision {
    fn from(signal: Signal) -> Self {
        Self {
            signal_id: crate::finding::fingerprint(&["decision", &signal.key]),
            category: signal.category,
            question: signal.question,
            tradeoff: signal.tradeoff,
            anchor_file: signal.anchor.0,
            anchor_line: signal.anchor.1,
            signal_key: signal.key,
            blast: signal.blast,
            consequence: signal.blast * signal.category.weight(),
            internal_consumer_count: signal.consumers,
        }
    }
}

/// The decisions that the limit leaves out.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DecisionTruncation {
    /// The number of decisions.
    pub collapsed: usize,
    /// Why the list leaves them out.
    pub reason: String,
}

/// The document of `--decisions`. The field order is the wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DecisionSurface {
    /// The version of cargo-fallow.
    version: &'static str,
    /// Always `decision-surface`.
    kind: &'static str,
    /// Always `rust`.
    language: &'static str,
    /// Always `audit`.
    command: &'static str,
    /// The ref that the change starts from.
    base_ref: String,
    /// The merge base of the ref and `HEAD`.
    base_sha: String,
    /// The commit of `HEAD`.
    head_sha: String,
    /// The decisions, the largest `consequence` first.
    decisions: Vec<Decision>,
    /// Present when the limit leaves out a decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<DecisionTruncation>,
    /// The number of decisions before the limit.
    signal_count: usize,
    /// The libraries whose API the run did not compare, as `package: reason`.
    /// Only a change of the manifest gives a decision for them.
    public_api_skipped: Vec<String>,
}

/// The document of `--brief`. The field order is the wire order.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AuditBrief<'a> {
    /// The version of cargo-fallow.
    version: &'static str,
    /// Always `audit-brief`.
    kind: &'static str,
    /// Always `rust`.
    language: &'static str,
    /// Always `audit`.
    command: &'static str,
    /// The verdict of the audit. A brief exits 0 with each verdict.
    verdict: Verdict,
    /// The ref that the change starts from.
    base_ref: &'a str,
    /// How the run found the ref. Absent when `--base` names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    base_description: Option<&'a str>,
    /// The merge base of the ref and `HEAD`.
    base_sha: &'a str,
    /// The commit of `HEAD`.
    head_sha: &'a str,
    /// The number of changed files.
    changed_files_count: usize,
    /// The size of the change.
    triage: &'a DiffTriage,
    /// The changed files in review order.
    partition: &'a ReviewPartition,
    /// The files outside the diff that the change affects.
    impact_closure: &'a ImpactClosure,
    /// The changes of the structure.
    deltas: &'a ReviewDeltas,
    /// The decisions, the largest `consequence` first.
    decisions: Vec<Decision>,
    /// Present when the limit leaves out a decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<DecisionTruncation>,
    /// The number of decisions before the limit.
    signal_count: usize,
    /// The findings by analysis.
    summary: &'a AuditSummary,
    /// The introduced and the inherited findings.
    attribution: &'a AuditAttribution,
    /// The findings, in check order.
    findings: &'a [AuditFinding],
    /// Anti-gaming weakening signals detected between base and head.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    weakening_signals: Vec<WeakeningSignal>,
}

/// The note of a library in `public_api_skipped`.
const API_SKIPPED: &str = "API not compared";

/// The text of `--brief` when `full`, else of `--decisions`.
pub(super) fn text(
    report: &AuditReport,
    facts: &Facts,
    max: usize,
    full: bool,
    format: Format,
) -> Result<String, CliError> {
    let mut decisions = facts.decisions.clone();
    decisions.sort_by(|a, b| {
        (b.consequence, b.category)
            .cmp(&(a.consequence, a.category))
            .then_with(|| a.signal_key.cmp(&b.signal_key))
    });
    let signal_count = decisions.len();
    let collapsed = signal_count.saturating_sub(max);
    decisions.truncate(max);
    let truncated = (collapsed > 0).then(|| DecisionTruncation {
        collapsed,
        reason: format!("`--max-decisions` is {max}"),
    });
    if !full {
        let surface = DecisionSurface {
            version: TOOL_VERSION,
            kind: "decision-surface",
            language: "rust",
            command: "audit",
            base_ref: report.base_ref.clone(),
            base_sha: report.base_sha.clone(),
            head_sha: report.head_sha.clone(),
            decisions,
            truncated,
            signal_count,
            public_api_skipped: facts.deltas.public_api_skipped.clone(),
        };
        if format == Format::Json {
            return report_text(&surface);
        }
        let mut page = Page::new(format, "Decisions", report);
        page.decisions(&surface.decisions, surface.truncated.as_ref());
        for key in &surface.public_api_skipped {
            page.item(key, API_SKIPPED);
        }
        return Ok(page.text);
    }
    let brief = AuditBrief {
        version: TOOL_VERSION,
        kind: "audit-brief",
        language: "rust",
        command: "audit",
        verdict: report.verdict,
        base_ref: &report.base_ref,
        base_description: report.base_description.as_deref(),
        base_sha: &report.base_sha,
        head_sha: &report.head_sha,
        changed_files_count: report.changed_files_count,
        triage: &facts.triage,
        partition: &facts.partition,
        impact_closure: &facts.impact,
        deltas: &facts.deltas,
        decisions,
        truncated,
        signal_count,
        summary: &report.summary,
        attribution: &report.attribution,
        findings: &report.findings,
        weakening_signals: report.weakening_signals.clone(),
    };
    if format == Format::Json {
        return report_text(&brief);
    }
    Ok(page(&brief, report, format))
}

/// A brief for a person, as plain text or as markdown.
fn page(brief: &AuditBrief<'_>, report: &AuditReport, format: Format) -> String {
    let mut page = Page::new(format, "Review brief", report);
    let triage = brief.triage;
    let (risk, effort) = match triage.risk_class {
        RiskClass::Low => ("low", "a glance"),
        RiskClass::Medium => ("medium", "a review"),
        RiskClass::High => ("high", "a deep dive"),
    };
    page.line(&format!(
        "Size: {}, {}, {:+} net lines. Risk {risk}: this change needs {effort}.",
        plural(triage.files, "file"),
        plural(triage.hunks, "hunk"),
        triage.net_lines
    ));
    page.line(&format!("Verdict: {}", report.verdict.as_str()));
    page.title("Review order");
    for unit in &brief.partition.order {
        let files = brief
            .partition
            .units
            .iter()
            .find(|entry| entry.unit == *unit)
            .map_or(0, |entry| entry.files.len());
        page.item(or_root(unit), &format!("{files} changed"));
    }
    let impact = &brief.impact_closure;
    page.title(&format!(
        "Affected files outside the diff ({})",
        impact.affected_count
    ));
    for entry in &impact.affected_by_dir {
        page.item(or_root(&entry.dir), &format!("{} affected", entry.count));
    }
    for gap in &impact.coordination_gap {
        let place = format!("{}:{}", gap.consumer_file, gap.line);
        page.item(&place, &format!("uses {}", gap.changed_file));
    }
    page.title("Structure");
    let deltas = &brief.deltas;
    page.line(&format!(
        "Public API: {} added, {} removed, {} changed",
        deltas.public_api_added, deltas.public_api_removed, deltas.public_api_changed
    ));
    for (what, keys) in [
        (API_SKIPPED, &deltas.public_api_skipped),
        ("new boundary violation", &deltas.boundary_introduced),
        ("new dependency", &deltas.dependency_added),
        ("new member dependency", &deltas.workspace_dependency_added),
        ("new member", &deltas.workspace_package_added),
    ] {
        for key in keys {
            page.item(key, what);
        }
    }
    page.decisions(&brief.decisions, brief.truncated.as_ref());
    let introduced: Vec<&AuditFinding> = brief
        .findings
        .iter()
        .filter(|found| !found.inherited())
        .collect();
    page.title(&format!("Findings ({})", introduced.len()));
    for found in introduced {
        let place = &found.finding.location;
        let line = place
            .line
            .map_or_else(String::new, |line| format!(":{line}"));
        page.item(&format!("{}{line}", place.path), &found.finding.message);
    }
    page.text
}

/// The count and the noun, for example `2 files`.
fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

const fn or_root(dir: &str) -> &str {
    if dir.is_empty() { "." } else { dir }
}

/// A page under construction.
struct Page {
    text: String,
    markdown: bool,
}

impl Page {
    fn new(format: Format, title: &str, report: &AuditReport) -> Self {
        let markdown = format == Format::Markdown;
        let mut page = Self {
            text: format!("{}{title}\n", if markdown { "## " } else { "" }),
            markdown,
        };
        page.line(&base_line(report));
        page
    }

    fn title(&mut self, title: &str) {
        let mark = if self.markdown { "### " } else { "" };
        let _ = write!(self.text, "\n{mark}{title}\n");
        if self.markdown {
            self.text.push('\n');
        }
    }

    fn line(&mut self, text: &str) {
        if self.markdown {
            let _ = write!(self.text, "\n{}\n", escape(text));
        } else {
            let _ = writeln!(self.text, "{}", printable(text));
        }
    }

    /// An entry of a list: a name and a note.
    fn item(&mut self, name: &str, note: &str) {
        if self.markdown {
            let _ = writeln!(self.text, "- {}: {}", code(name), escape(note));
        } else {
            let _ = writeln!(self.text, "  {}: {}", printable(name), printable(note));
        }
    }

    fn decisions(&mut self, decisions: &[Decision], truncated: Option<&DecisionTruncation>) {
        self.title(&format!("Decisions ({})", decisions.len()));
        for decision in decisions {
            let place = format!("{}:{}", decision.anchor_file, decision.anchor_line);
            self.item(
                &place,
                &format!("{} {}", decision.question, decision.tradeoff),
            );
        }
        if let Some(left) = truncated {
            self.line(&format!("{} more: {}.", left.collapsed, left.reason));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_risk_class_starts_at_each_limit() {
        let class = |files, lines| DiffTriage::new(files, 1, lines).risk_class;
        assert_eq!(class(4, 99), RiskClass::Low);
        assert_eq!(class(5, 0), RiskClass::Medium);
        assert_eq!(class(1, -100), RiskClass::Medium);
        assert_eq!(class(20, 0), RiskClass::High);
        assert_eq!(class(1, 500), RiskClass::High);
    }
}
