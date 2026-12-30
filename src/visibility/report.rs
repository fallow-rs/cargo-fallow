//! The report of the `visibility` command.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use fallow_report_protocol::{GateFile, GateOutcome, GateStatus, TypeAwareStatus};
use serde::Serialize;

use crate::console::printable;
use crate::finding::Owner;
use crate::graph::extract::{ItemKind, Vis};
use crate::graph::{Graph, Item, ItemId};
use crate::report::RustGateName;
use crate::section::{Checked, Facts, Section};
use crate::visibility::precise::PreciseSummary;
use crate::visibility::shared::{self, Group, Twins};
use crate::visibility::{Analysis, Finding, FindingKind};

/// Applies the run scope and the configured kinds to a fast analysis.
pub(super) fn fast(
    graph: &Graph,
    options: &super::config::VisibilityOptions,
    scope: &crate::scope::Scope,
    mut analysis: Analysis,
) -> VisibilityReport {
    super::skip_generated(graph, &mut analysis);
    analysis.retain_kinds(&options.kinds);
    analysis.retain_scope(graph, scope);
    let mut report = VisibilityReport::new(Inputs {
        graph,
        analysis: &analysis,
        precise: None,
        enforced: options.fail_on_issues,
    });
    report.regate(scope);
    report
}

/// The version of the report shape. A change that removes a member or changes
/// its type increments it.
pub const SCHEMA_VERSION: u32 = 1;

/// The severity of each finding. The JSON severity and the SARIF level both
/// come from it. The rules table can change both later.
pub const SEVERITY: crate::finding::Severity = crate::finding::Severity::Error;
/// The `kind` of the report.
pub const KIND: &str = "visibility";
/// The type of the action of a finding on an item with a visibility keyword.
pub const CHANGE_ACTION: &str = "change-visibility";
/// The type of the action of a finding on an enum variant.
pub const REMOVE_ACTION: &str = "remove-item";

/// The report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct VisibilityReport {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the report shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `visibility`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The type analysis status of the run.
    pub type_aware: TypeAwareStatus,
    /// `fast` or `precise`.
    #[schemars(extend("enum" = ["fast", "precise"]))]
    pub mode: &'static str,
    /// The number of findings.
    pub total_issues: usize,
    /// The count of each finding kind.
    pub summary: Summary,
    /// The gate outcomes, keyed by gate name.
    pub gate_outcomes: BTreeMap<RustGateName, GateOutcome>,
    /// The result of `--precise` mode. `None` in the fast mode.
    pub precise: Option<PreciseSummary>,
    /// The size of the graph.
    pub graph: GraphSummary,
    /// The crates of the graph: one for each target.
    pub crates: Vec<CrateRow>,
    /// The findings, sorted by file, line and kind.
    pub findings: Vec<FindingRow>,
    /// The candidates that only an untyped credit keeps: a method call, a field
    /// access, or a name in macro tokens or in an attribute. They are not
    /// findings. `--precise` mode decides them. It also has the candidates that
    /// code in a gap of the graph can use, see `graph.gaps`.
    pub undecided: Vec<FindingRow>,
}

/// The count of each finding kind.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
#[schemars(rename = "VisibilitySummary")]
pub struct Summary {
    /// The `dead_public` findings.
    pub dead_public: usize,
    /// The `unnecessary_public` findings.
    pub unnecessary_public: usize,
    /// The `unnecessary_restricted_visibility` findings.
    pub unnecessary_restricted_visibility: usize,
    /// The undecided candidates.
    pub undecided: usize,
    /// The undecided candidates that code in a gap can use. `--precise` mode
    /// does not decide them.
    pub held: usize,
}

/// The size of the graph.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct GraphSummary {
    /// The crates: one for each target.
    pub crates: usize,
    /// The modules.
    pub modules: usize,
    /// The items.
    pub items: usize,
    /// The parsed files, counted once for each crate.
    pub files: u32,
    /// The files that a declaration reached but that did not parse. Their
    /// items and uses are not in the graph.
    pub skipped_files: Vec<SkippedRow>,
    /// The code that the graph does not have.
    pub gaps: Vec<GapRow>,
    /// The `.rs` files under the root folders that no declaration reached.
    pub unreached_files: u32,
}

/// Code of one crate that the graph does not have.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct GapRow {
    /// `unread-file`: a file that cannot be read or parsed. `opaque-include`:
    /// an `include!` call whose file is not known or cannot be read.
    /// `macro-include`: a call of a macro that adds the code of a file.
    #[schemars(extend("enum" = ["unread-file", "opaque-include", "macro-include"]))]
    pub kind: &'static str,
    /// The package.
    pub package: String,
    /// The crate name.
    #[serde(rename = "crate")]
    pub krate: String,
    /// The unread file or the file of the call.
    pub path: String,
    /// The line of the call. `None` for an unread file.
    pub line: Option<u32>,
    /// The reason.
    pub reason: String,
}

/// One crate of the graph.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct CrateRow {
    /// The package.
    pub package: String,
    /// The crate name.
    pub name: String,
    /// The target kind.
    pub kind: &'static str,
    /// True for a production binary.
    pub production: bool,
    /// The features of the package.
    pub features: Vec<String>,
    /// The features that the target needs.
    pub required_features: Vec<String>,
    /// The crate names that the code can use.
    pub externs: Vec<ExternRow>,
}

/// A crate name that the code can use.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ExternRow {
    /// The name in code.
    pub name: String,
    /// The workspace crate, or `None` for a crate outside the workspace.
    pub workspace_crate: Option<String>,
    /// The `cfg` or target triple of a platform-specific dependency.
    pub platform: Option<String>,
    /// True for an optional dependency.
    pub optional: bool,
}

/// A file that did not parse.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct SkippedRow {
    /// The path.
    pub path: String,
    /// The reason.
    pub reason: String,
}

/// One finding.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct FindingRow {
    /// The finding kind.
    #[schemars(extend("enum" = ["dead-public", "unnecessary-public", "unnecessary-restricted-visibility"]))]
    pub kind: &'static str,
    /// The package.
    pub package: String,
    /// The crate name.
    #[serde(rename = "crate")]
    pub krate: String,
    /// The item path from the crate root.
    pub item: String,
    /// The place of the item for a match in `audit`. It is not part of the report.
    #[serde(skip)]
    pub owner: Owner,
    /// The item kind.
    pub item_kind: &'static str,
    /// The file, relative to the workspace root.
    pub file: String,
    /// The one-based line of the name.
    pub line: u32,
    /// The one-based column of the name, in characters.
    pub column: u32,
    /// The one-based last line of the item.
    pub end_line: u32,
    /// The written visibility.
    pub visibility: String,
    /// The smaller visibility. An empty text means private.
    pub suggested: String,
    /// True when the check sees only test code that reaches the item. The step is
    /// `#[cfg(test)]`, not a smaller keyword. A module, an enum or a trait keeps the
    /// smaller keyword as its step, because other code can still need it. So does an item
    /// that another target with the file needs, and a `pub use` that an import or the
    /// header of an `impl` outside `cfg(test)` names. An
    /// `unnecessary-restricted-visibility` finding on an item that exists only in test
    /// builds has `false`.
    pub test_only: bool,
    /// True when a build without tests can need a `test_only` item. The smaller keyword
    /// is then the step.
    #[serde(skip)]
    pub needed_outside_tests: bool,
    /// True when code outside `cfg(test)` names a `test_only` item. The message
    /// and the step tell it.
    #[serde(skip)]
    pub named_outside_tests: bool,
    /// The same item in each other crate that holds the file. It is not part of the
    /// report.
    #[serde(skip)]
    pub copies: Vec<ItemCopy>,
    /// The next steps.
    pub actions: Vec<Action>,
}

/// The names of an item in one of the crates that hold its file.
#[derive(Debug, Clone)]
pub struct ItemCopy {
    /// The crate name.
    pub krate: String,
    /// The item path from the crate root.
    pub item: String,
    /// The place of the item for a match in `audit`.
    pub owner: Owner,
}

impl ItemCopy {
    fn new(graph: &Graph, twins: &Twins, item: ItemId) -> Self {
        Self {
            krate: graph.crates[graph.items[item].krate].name.clone(),
            item: graph.item_path(item),
            owner: owner(graph, twins, item),
        }
    }
}

fn owner(graph: &Graph, twins: &Twins, item: ItemId) -> Owner {
    let entry = &graph.items[item];
    Owner {
        package: graph.crates[entry.krate].package.clone(),
        module: entry.module,
        path_in_file: graph.path_in_file(item),
        twin: twins.number(item),
    }
}

/// The change of the visibility keyword.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "VisibilityAction")]
pub struct Action {
    /// `change-visibility`, or `remove-item` for an enum variant and as the
    /// second step of a `dead-public` finding.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// True for a `change-visibility` step of a finding with a keyword range:
    /// `cargo fallow fix` applies it, and checks the build after the edit. A
    /// change can still need a change in other code, so `fix` leaves out an
    /// edit that breaks the build. An undecided candidate, a `remove-item`
    /// step, a `dead-public` finding and a `test_only` finding stay false: a
    /// smaller keyword on them makes the compiler report dead code. A name in
    /// a `pub use` with a `{...}` group stays false too: the keyword applies
    /// to each name of the group.
    pub auto_fixable: bool,
    /// What the step does.
    pub description: &'static str,
    /// The text to replace: the written keyword.
    pub from: String,
    /// The new text. An empty text removes the keyword.
    pub to: String,
    /// The one-based position of the keyword, or `None` when the item has no
    /// keyword of its own, for example an enum variant.
    pub range: Option<Range>,
}

/// A range of text with one-based lines and columns in characters. The end is
/// the position after the last character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Range {
    /// The line of the first character.
    pub line: u32,
    /// The column of the first character.
    pub column: u32,
    /// The line of the end.
    pub end_line: u32,
    /// The column of the end.
    pub end_column: u32,
}

/// The inputs of one report.
pub struct Inputs<'a> {
    /// The graph.
    pub graph: &'a Graph,
    /// The findings and the undecided candidates.
    pub analysis: &'a Analysis,
    /// The result of `--precise` mode.
    pub precise: Option<PreciseSummary>,
    /// True when a finding fails the run.
    pub enforced: bool,
}

impl VisibilityReport {
    /// Builds the report.
    pub fn new(inputs: Inputs<'_>) -> Self {
        let Inputs {
            graph,
            analysis,
            precise,
            enforced,
        } = inputs;
        let all = analysis.findings.iter().chain(&analysis.undecided);
        let twins = Twins::new(graph, all);
        let rows = |groups: Vec<Group>, decided: bool| -> Vec<FindingRow> {
            let mut rows: Vec<FindingRow> = groups
                .into_iter()
                .map(|Group { finding, copies }| {
                    let mut row = row(graph, &twins, &finding);
                    for action in &mut row.actions {
                        action.auto_fixable = decided && fixable(graph, &finding, action);
                    }
                    row.copies = copies
                        .into_iter()
                        .map(|item| ItemCopy::new(graph, &twins, item))
                        .collect();
                    row
                })
                .collect();
            rows.sort_by(|a, b| {
                (&a.file, a.line, a.column, a.kind, &a.item)
                    .cmp(&(&b.file, b.line, b.column, b.kind, &b.item))
            });
            rows
        };
        let findings = rows(shared::groups(graph, &analysis.findings), true);
        let candidates = analysis.undecided.iter().copied().map(Group::from);
        let undecided = rows(candidates.collect(), false);
        let mut summary = Summary {
            undecided: undecided.len(),
            held: analysis.opaque.len(),
            ..Summary::default()
        };
        let count = |kind: FindingKind| {
            let of_kind = findings.iter().filter(|row| row.kind == kind.label());
            of_kind.count()
        };
        summary.dead_public = count(FindingKind::DeadPublic);
        summary.unnecessary_public = count(FindingKind::UnnecessaryPublic);
        summary.unnecessary_restricted_visibility = count(FindingKind::UnnecessaryRestricted);
        let mut gate_outcomes = BTreeMap::new();
        gate_outcomes.insert(
            RustGateName::VisibilityFindings,
            findings_gate(&findings, enforced),
        );
        Self {
            protocol_version: crate::report::PROTOCOL_VERSION,
            schema_version: SCHEMA_VERSION,
            version: crate::report::TOOL_VERSION,
            kind: KIND,
            language: "rust",
            type_aware: precise
                .as_ref()
                .map_or_else(TypeAwareStatus::default, PreciseSummary::type_aware),
            mode: if precise.is_some() { "precise" } else { "fast" },
            total_issues: findings.len(),
            summary,
            gate_outcomes,
            precise,
            graph: GraphSummary {
                crates: graph.crates.len(),
                modules: graph.modules.len(),
                items: graph.items.len(),
                files: graph.files,
                skipped_files: graph
                    .unread_files()
                    .map(|file| SkippedRow {
                        path: file.path.clone(),
                        reason: file.reason.clone(),
                    })
                    .collect(),
                gaps: graph
                    .gaps
                    .iter()
                    .map(|gap| GapRow {
                        kind: gap.kind.label(),
                        package: graph.crates[gap.krate].package.clone(),
                        krate: graph.crates[gap.krate].name.clone(),
                        path: gap.path.clone(),
                        line: gap.line,
                        reason: gap.reason.clone(),
                    })
                    .collect(),
                unreached_files: graph.unreached,
            },
            crates: graph
                .crates
                .iter()
                .filter(|entry| !entry.consumer)
                .map(|entry| crate_row(graph, entry))
                .collect(),
            findings,
            undecided,
        }
    }

    /// The human body of the `visibility` report without its gate block.
    pub fn human_body(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "cargo fallow visibility ({} mode)", self.mode);
        for finding in &self.findings {
            let change = if removes(finding) {
                "remove the variant".to_owned()
            } else if finding.suggested.is_empty() {
                format!("{} -> private", finding.visibility)
            } else {
                format!("{} -> {}", finding.visibility, finding.suggested)
            };
            let _ = writeln!(
                text,
                "  {}:{}:{} {} {} `{}`: {}{}",
                printable(&finding.file),
                finding.line,
                finding.column,
                finding.kind,
                finding.item_kind,
                printable(&finding.item),
                change,
                if finding.needed_outside_tests {
                    " (maybe only tests need it)"
                } else if finding.test_only {
                    " (only tests use it)"
                } else {
                    ""
                }
            );
        }
        let s = &self.summary;
        let _ = writeln!(
            text,
            "{} findings: {} dead-public, {} unnecessary-public, {} \
             unnecessary-restricted-visibility",
            self.total_issues,
            s.dead_public,
            s.unnecessary_public,
            s.unnecessary_restricted_visibility
        );
        let untyped = s.undecided - s.held;
        if untyped > 0 {
            let hint = if self.precise.is_none() {
                " Run with `--precise` to decide them."
            } else {
                ""
            };
            let _ = writeln!(
                text,
                "{untyped} candidates stay undecided, so they are not findings.{hint}"
            );
        }
        if s.held > 0 {
            let _ = writeln!(
                text,
                "{} candidates stay undecided, because code that the graph does not have can use \
                 them. The JSON report lists that code in `graph.gaps`.",
                s.held
            );
        }
        if let Some(precise) = &self.precise {
            let _ = writeln!(text, "{}", printable(&precise.human_line()));
        }
        if !self.graph.skipped_files.is_empty() {
            let _ = writeln!(
                text,
                "{} files did not parse, so their uses are not in the graph.",
                self.graph.skipped_files.len()
            );
        }
        text.push('\n');
        text
    }

    /// The findings in the shared shape. The id uses the crate, the item path,
    /// the item kind, the package, the file and the number of the item, not the line.
    pub fn shared_findings(&self) -> Vec<crate::finding::Finding> {
        use crate::finding::{Action as Step, Category, Draft, Finding, Impact, Location};
        self.findings
            .iter()
            .map(|finding| {
                let category = if finding.kind == "dead-public" {
                    Category::BugRisk
                } else {
                    Category::Clarity
                };
                let of = |krate: &str, item: &str, owner: &Owner| {
                    Finding::new(Draft {
                        check: KIND,
                        rule: finding.kind,
                        severity: SEVERITY,
                        message: message(finding),
                        location: Location {
                            path: finding.file.clone(),
                            line: Some(finding.line),
                            column: Some(finding.column),
                            end_line: Some(finding.end_line),
                        },
                        identity: &[krate, item, finding.item_kind],
                        category,
                        impact: Impact::Minor,
                    })
                    .with_anchor(&[&owner.package, &finding.file, &owner.twin.to_string()])
                    .with_owner(owner.clone())
                };
                let copies = finding.copies.iter();
                of(&finding.krate, &finding.item, &finding.owner)
                    .with_copies(
                        copies
                            .map(|copy| of(&copy.krate, &copy.item, &copy.owner))
                            .collect(),
                    )
                    .with_actions(
                        finding
                            .actions
                            .iter()
                            .map(|action| {
                                Step::new(action.kind, action.auto_fixable, action.description)
                            })
                            .collect(),
                    )
            })
            .collect()
    }

    /// The report with its section.
    pub fn checked(self) -> Checked<Self> {
        Checked {
            section: Section {
                findings: self.shared_findings(),
                facts: Facts::new(self.kind, self.total_issues),
                gates: self.gate_outcomes.clone(),
            },
            report: self,
        }
    }
}

/// True when `fix` applies the action of a decided finding. A smaller keyword
/// on a dead item, or on an item that only tests use, makes the compiler
/// report dead code. The keyword of a `use` group also changes the names that
/// keep their uses. These actions stay for a person.
fn fixable(graph: &Graph, finding: &Finding, action: &Action) -> bool {
    finding.kind != FindingKind::DeadPublic
        && !finding.test_only
        && !graph.items[finding.item].in_use_group
        && action.kind == CHANGE_ACTION
        && action.range.is_some()
}

fn crate_row(graph: &Graph, entry: &crate::graph::Crate) -> CrateRow {
    CrateRow {
        package: entry.package.clone(),
        name: entry.name.clone(),
        kind: entry.kind.label(),
        production: entry.production,
        features: entry.features.clone(),
        required_features: entry.required_features.clone(),
        externs: entry
            .externs
            .iter()
            .map(|name| ExternRow {
                name: name.name.clone(),
                workspace_crate: name.target.map(|id| graph.crates[id].name.clone()),
                platform: name.platform.clone(),
                optional: name.optional,
            })
            .collect(),
    }
}

/// True when the one step of the finding removes an enum variant.
fn removes(finding: &FindingRow) -> bool {
    finding.item_kind == ItemKind::Variant.label()
}

/// True for a module, an enum or a trait. Code can need one of its items in a way that
/// the check does not see, and `#[cfg(test)]` then breaks the build.
const fn holds_items(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Module | ItemKind::Enum | ItemKind::Trait)
}

/// True when `#[cfg(test)]` on a `test_only` item can break a build without tests.
const fn needed_outside_tests(finding: &Finding, kind: ItemKind) -> bool {
    finding.test_only && (finding.needed_outside_tests || holds_items(kind))
}

/// The message of a finding.
pub fn message(finding: &FindingRow) -> String {
    if removes(finding) {
        return format!(
            "No code reaches the {} `{}`. An enum variant has no visibility keyword. Remove \
             the variant when no code needs it.",
            finding.item_kind, finding.item
        );
    }
    let to = if finding.suggested.is_empty() {
        "private".to_owned()
    } else {
        format!("`{}`", finding.suggested)
    };
    let holder = finding.needed_outside_tests;
    let choice = if holder {
        " If no code outside `cfg(test)` needs it, you can also put `#[cfg(test)]` on it."
    } else {
        ""
    };
    match finding.kind {
        "dead-public" => format!(
            "No code reaches the {} `{}`. Remove it when no code needs it.",
            finding.item_kind, finding.item
        ),
        _ if finding.named_outside_tests && !holder => format!(
            "Only test code reaches the {} `{}`, but code outside `cfg(test)` names it. Put \
             `#[cfg(test)]` on that code too, or make the {0} {to}.",
            finding.item_kind, finding.item
        ),
        _ if finding.test_only && !holder => format!(
            "Only test code uses the {} `{}`. Put `#[cfg(test)]` on it, or move it into the \
             test module.",
            finding.item_kind, finding.item
        ),
        "unnecessary-public" => format!(
            "Only its own crate uses the {} `{}`. Make it {to}.{choice}",
            finding.item_kind, finding.item
        ),
        _ => format!(
            "Only its own module uses the {} `{}`. Make it {to}.{choice}",
            finding.item_kind, finding.item
        ),
    }
}

/// The outcome of the `visibility-findings` gate.
impl VisibilityReport {
    /// The gate with the configured rule levels and `--fail-on-findings`: a
    /// finding of a `warn` rule counts only when `--fail-on-findings` is on.
    pub fn regate(&mut self, scope: &crate::scope::Scope) {
        if scope.rules().is_empty() && !scope.fail_on_findings() {
            return;
        }
        let enforced = self
            .gate_outcomes
            .get(&RustGateName::VisibilityFindings)
            .is_some_and(|outcome| outcome.enforced);
        let counted: Vec<FindingRow> = self
            .findings
            .iter()
            .filter(|finding| scope.counts_for_gate(&[finding.kind], true))
            .cloned()
            .collect();
        self.gate_outcomes.insert(
            RustGateName::VisibilityFindings,
            findings_gate(&counted, enforced),
        );
    }
}

fn findings_gate(findings: &[FindingRow], enforced: bool) -> GateOutcome {
    let mut per_file: BTreeMap<&str, u32> = BTreeMap::new();
    for finding in findings {
        *per_file.entry(&finding.file).or_default() += 1;
    }
    let status = if findings.is_empty() {
        GateStatus::Pass
    } else {
        GateStatus::Fail
    };
    let count = u32::try_from(findings.len()).unwrap_or(u32::MAX);
    let mut outcome = GateOutcome::measured(status, enforced, f64::from(count), 0.0);
    outcome.files = per_file
        .into_iter()
        .map(|(path, error_count)| GateFile {
            path: path.to_owned(),
            error_count,
            panicked: false,
            reason: None,
        })
        .collect();
    outcome
}

const fn description(kind: FindingKind) -> &'static str {
    match kind {
        FindingKind::DeadPublic => {
            "Make the item `pub(crate)` to let the compiler confirm the dead code. `fix` does \
             not apply this step, because the dead code warning breaks a `-D warnings` build."
        }
        FindingKind::UnnecessaryPublic => "Make the item `pub(crate)`.",
        FindingKind::UnnecessaryRestricted => "Remove the visibility keyword.",
    }
}

/// The baseline entry of a finding: the same id as its finding in the shared
/// shape.
pub(super) fn baseline_entry(
    graph: &Graph,
    twins: &Twins,
    finding: &Finding,
) -> crate::baseline::Entry {
    let row = row(graph, twins, finding);
    let id = crate::finding::fingerprint(&[
        KIND,
        crate::finding::id_rule(row.kind),
        &row.krate,
        &row.item,
        row.item_kind,
    ]);
    let id =
        crate::finding::fingerprint(&[&id, &row.package, &row.file, &row.owner.twin.to_string()]);
    crate::baseline::Entry::new(KIND, row.kind, &id)
}

fn row(graph: &Graph, twins: &Twins, finding: &Finding) -> FindingRow {
    let item = &graph.items[finding.item];
    let krate = &graph.crates[item.krate];
    let written = written(&item.vis, item.kind);
    let suggested = match finding.kind {
        FindingKind::DeadPublic | FindingKind::UnnecessaryPublic => "pub(crate)".to_owned(),
        FindingKind::UnnecessaryRestricted => String::new(),
    };
    if item.kind == ItemKind::Variant {
        return variant_row(graph, twins, finding);
    }
    let range = item.vis_span.map(|span| Range {
        line: span.line,
        column: span.column,
        end_line: span.end_line,
        end_column: span.end_column,
    });
    FindingRow {
        kind: finding.kind.label(),
        package: krate.package.clone(),
        krate: krate.name.clone(),
        item: graph.item_path(finding.item),
        owner: owner(graph, twins, finding.item),
        item_kind: item.kind.label(),
        file: graph.item_file(item).to_owned(),
        line: item.line,
        column: item.column,
        end_line: item.end_line,
        visibility: written.clone(),
        suggested: suggested.clone(),
        test_only: finding.test_only,
        needed_outside_tests: needed_outside_tests(finding, item.kind),
        named_outside_tests: finding.named_outside_tests,
        copies: Vec::new(),
        actions: actions(finding, item, written, suggested, range),
    }
}

/// The steps of a finding on an item with a keyword. A `dead-public` item
/// gets the removal as a second step. An item that only tests use gets a step that names
/// `#[cfg(test)]`. When a build without tests can need the item, it is only a second
/// choice.
fn actions(
    finding: &Finding,
    item: &Item,
    written: String,
    suggested: String,
    range: Option<Range>,
) -> Vec<Action> {
    let group = item.in_use_group
        && finding.kind == FindingKind::UnnecessaryPublic
        && (!finding.test_only || finding.needed_outside_tests);
    let change = Action {
        kind: CHANGE_ACTION,
        auto_fixable: false,
        description: if group {
            USE_GROUP_STEP
        } else if needed_outside_tests(finding, item.kind) {
            holder_step(finding.kind)
        } else if finding.named_outside_tests {
            TEST_ONLY_NAMED_STEP
        } else if finding.test_only {
            TEST_ONLY_STEP
        } else {
            description(finding.kind)
        },
        from: written,
        to: suggested,
        range,
    };
    if finding.kind != FindingKind::DeadPublic {
        return vec![change];
    }
    vec![
        change,
        Action {
            kind: REMOVE_ACTION,
            auto_fixable: false,
            description: "Remove the item when no code needs it.",
            from: String::new(),
            to: String::new(),
            range: None,
        },
    ]
}

/// The step of an item that maybe only tests need.
const fn holder_step(kind: FindingKind) -> &'static str {
    if matches!(kind, FindingKind::UnnecessaryRestricted) {
        "Remove the visibility keyword. If no code outside `cfg(test)` needs the item, you can \
         also put `#[cfg(test)]` on it. With the smaller keyword alone, the compiler can report \
         dead code."
    } else {
        "Make the item `pub(crate)`. If no code outside `cfg(test)` needs the item, you can also \
         put `#[cfg(test)]` on it. With the smaller keyword alone, the compiler can report dead \
         code."
    }
}

/// The step of a finding on an item that only tests use.
const TEST_ONLY_STEP: &str = "Only test code uses the item. Put `#[cfg(test)]` on it, or move it \
                              into the test module. A smaller keyword alone makes the compiler \
                              report dead code.";

/// The step when code outside `cfg(test)` names an item that only tests use.
const TEST_ONLY_NAMED_STEP: &str = "Only test code reaches the item, but code outside `cfg(test)` \
                                    names it. Put `#[cfg(test)]` on the item and on that code. \
                                    The smaller keyword also works, but the compiler can then \
                                    report dead code.";

/// The step of an `unnecessary-public` finding on a name in a `use` group.
const USE_GROUP_STEP: &str = "Move the name out of the `{...}` group into its own \
                              `pub(crate) use`. The keyword of the group applies to each of its \
                              names, so `fix` does not apply this step.";

/// A variant has no visibility keyword of its own, so its one step is to
/// remove it.
fn variant_row(graph: &Graph, twins: &Twins, finding: &Finding) -> FindingRow {
    let item = &graph.items[finding.item];
    let krate = &graph.crates[item.krate];
    FindingRow {
        kind: finding.kind.label(),
        package: krate.package.clone(),
        krate: krate.name.clone(),
        item: graph.item_path(finding.item),
        owner: owner(graph, twins, finding.item),
        item_kind: item.kind.label(),
        file: graph.item_file(item).to_owned(),
        line: item.line,
        column: item.column,
        end_line: item.end_line,
        visibility: String::new(),
        suggested: String::new(),
        test_only: finding.test_only,
        needed_outside_tests: needed_outside_tests(finding, item.kind),
        named_outside_tests: finding.named_outside_tests,
        copies: Vec::new(),
        actions: vec![Action {
            kind: REMOVE_ACTION,
            auto_fixable: false,
            description: "An enum variant has no visibility keyword. Remove the variant when \
                          no code needs it.",
            from: String::new(),
            to: String::new(),
            range: None,
        }],
    }
}

/// The written visibility as text. An enum variant has the visibility of its
/// enum, with no keyword of its own.
pub fn written(vis: &Vis, kind: ItemKind) -> String {
    match vis {
        Vis::Public if kind == ItemKind::Variant => String::new(),
        Vis::Private => String::new(),
        Vis::Public => "pub".to_owned(),
        Vis::Crate => "pub(crate)".to_owned(),
        Vis::Super => "pub(super)".to_owned(),
        Vis::In(path) if path.len() == 1 && path[0] == "self" => "pub(self)".to_owned(),
        Vis::In(path) => format!("pub(in {})", path.join("::")),
    }
}
