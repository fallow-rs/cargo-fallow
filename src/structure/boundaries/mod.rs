//! Crate, source and module boundary rules.
//!
//! The rules are in `[workspace.metadata.fallow.boundaries]`:
//!
//! - A crate rule names workspace packages that must not depend on other
//!   workspace packages. The edges come from `cargo metadata`: each section of
//!   `Cargo.toml` counts, also `[dev-dependencies]`, unless `kinds` limits it.
//! - A source rule names code patterns that must not appear in some folders,
//!   for example process-tree calls outside the package that owns them. A
//!   pattern matches a token sequence, so whitespace and comments do not count,
//!   and a pattern in a string or a comment does not match. With
//!   `match = "text"`, a pattern matches the plain text instead. `scope` and
//!   `allow` are in [`sources`].
//! - A module rule names modules of one package that must not use other
//!   modules of that package. It reads each `use` item and each path in the
//!   code that starts with `crate`, `self` or `super`.
//! - An item rule and a glob re-export rule work on the module graph. See
//!   [`items`].

mod cfg;
mod items;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::thread;

use ra_ap_parser::LexedStr;
use ra_ap_syntax::ast::{self, AstNode, HasAttrs, HasName};
use ra_ap_syntax::{NodeOrToken, SyntaxKind, SyntaxNode, T, TextSize};
use rustc_hash::FxHashSet;
use serde::Serialize;

use crate::console::{Progress, printable, warn};
use crate::error::{CliError, ErrorCode};
use crate::finding::{self as shared, Category, Draft, Impact, Location, Severity};
use crate::graph::Graph;
use crate::graph::resolve::Resolver;
use crate::macro_modules;
use crate::modules::{ModuleDecl, TargetRoot, Walk, walk};
use crate::parse::{Edition, with_parsed};
use crate::report::RustGateName as Gate;
use crate::scope::Scope;
use crate::section::{Checked, Facts, Section};
use crate::workspace::parse_edition;
pub mod guard;
pub mod sources;

use crate::gates::count_gate;
use crate::modules::matches_prefix;
use crate::structure::config::{
    self, CrateRule, DependencyKind, ModuleRule, SourceRule, SourceScope,
};
use crate::structure::report::{Action, Report, plural, shared_actions};
use crate::structure::source::{self, LineIndex, is_space_or_comment};
use crate::workspace::{self, LinkKind, Member, Workspace};

/// The `deny` value that names each workspace package.
const ANY: &str = "*";

/// Replaces each `{name}` in a message template with its value.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    values
        .iter()
        .fold(template.to_owned(), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), value)
        })
}

/// The kind of a boundary finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "BoundariesKind")]
pub enum Kind {
    /// A workspace package depends on a denied workspace package.
    CrateDependency,
    /// A file contains a denied pattern.
    SourcePattern,
    /// A module uses a denied module.
    ModulePath,
    /// Code uses a denied workspace item, with the path resolved.
    ItemPath,
    /// A `pub use <path>::*` re-exports a denied crate or module.
    GlobReexport,
    /// Code that a `cfg` build compiles uses an item that the build does not
    /// compile.
    CfgPath,
    /// An `allow` entry of a source rule does not fit its file: the file has
    /// fewer matches than `max`, or it lacks a `require` pattern.
    AllowEntry,
}

impl Kind {
    /// Each kind.
    #[cfg(test)]
    pub const ALL: [Self; 7] = [
        Self::CrateDependency,
        Self::SourcePattern,
        Self::ModulePath,
        Self::ItemPath,
        Self::GlobReexport,
        Self::CfgPath,
        Self::AllowEntry,
    ];

    /// The kind in the report.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CrateDependency => "crate-dependency",
            Self::SourcePattern => "source-pattern",
            Self::ModulePath => "module-path",
            Self::ItemPath => "item-path",
            Self::GlobReexport => "glob-reexport",
            Self::CfgPath => "cfg-path",
            Self::AllowEntry => "allow-entry",
        }
    }
}

/// Where the path of an item rule finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "BoundariesOrigin")]
pub enum Origin {
    /// In code.
    Code,
    /// In the tokens of a macro. The line is the line of the macro.
    Macro,
}

/// One violation of a rule.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "BoundariesFinding")]
pub struct Finding {
    /// The rule name.
    pub rule: String,
    /// The kind of the rule.
    pub kind: Kind,
    /// The package or the module that the rule checks.
    pub from: String,
    /// The denied package, pattern owner or module path.
    pub to: String,
    /// The file of the violation.
    pub path: String,
    /// The line. It starts at 1.
    pub line: u32,
    /// The column. It starts at 1.
    pub col: u32,
    /// The denied pattern, for a source rule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// The `Cargo.toml` sections of the dependency, for a crate rule.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependency_kinds: Vec<&'static str>,
    /// Where the path of an item rule is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// The message.
    pub message: String,
    /// The next steps.
    pub actions: Vec<Action>,
}

/// The summary of a boundaries run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "BoundariesSummary")]
pub struct Summary {
    /// The crate rules.
    pub crate_rules: usize,
    /// The source rules.
    pub source_rules: usize,
    /// The module rules.
    pub module_rules: usize,
    /// The item rules.
    pub item_rules: usize,
    /// The glob re-export rules.
    pub reexport_rules: usize,
    /// The `cfg` rules.
    pub cfg_rules: usize,
    /// The uses that the item rules cannot resolve and that name a denied
    /// item: a path that does not resolve to its end, a method call or a
    /// field access. They give no finding.
    pub unresolved: usize,
    /// The dependency edges between workspace packages.
    pub workspace_edges: usize,
    /// The files that the source rules read.
    pub source_files: usize,
}

/// The shared source readers passed into the boundary check.
pub struct SourceReaders<'a> {
    /// Reads source walk facts for test file discovery.
    pub files: &'a source::Files<'a>,
    /// Looks up pre-parsed production code for source rules.
    pub code: &'a sources::CodeLookup<'a>,
}

/// The checked report of `boundaries`, with its walked file count when every
/// workspace member was walked or the module graph was built.
pub type SectionOutcome = (Checked<Report<Summary, Finding>>, Option<usize>);

/// Checks the rules of the workspace. `enforced` is true when a violation
/// fails the run. The report keeps only the findings in `scope`. `graph` gives
/// the module graph. The check calls it only when a rule reads the graph.
pub fn section<'g>(
    workspace: &Workspace,
    enforced: bool,
    scope: &Scope,
    progress: Progress,
    graph: &(dyn Fn() -> &'g Graph + Sync),
    readers: &SourceReaders<'_>,
) -> Result<SectionOutcome, CliError> {
    let settings = settings(workspace)?;
    // The graph build runs on its own thread while the text rules read the
    // source files. The rules on the graph run after the text rules, so their
    // warnings come after the warnings of the text rules.
    let (module_graph, text) = thread::scope(|threads| {
        let graph_thread = needs_graph(&settings).then(|| threads.spawn(graph));
        let text = text_part(workspace, &settings, progress, readers);
        let module_graph = graph_thread.map(|handle| {
            handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
        (module_graph, text)
    });
    let text = text?;
    let total_files = text.walked_files;
    let graph = module_graph.map_or_else(
        || Ok(GraphRules::default()),
        |module_graph| graph_rules(workspace, &settings, module_graph, progress),
    );
    finish(&settings, text, graph, enforced, scope).map(|checked| (checked, total_files))
}

/// The settings of the boundary rules.
pub type Settings = config::Boundaries;

/// The settings of the boundary rules, from `[workspace.metadata.fallow]`.
pub fn settings(workspace: &Workspace) -> Result<Settings, CliError> {
    config::section(workspace, "boundaries")
}

/// True when a rule reads the module graph: an item, re-export or cfg rule.
pub fn needs_graph(settings: &config::Boundaries) -> bool {
    !(settings.items.is_empty() && settings.reexports.is_empty() && settings.cfg.is_empty())
}

/// True when module rules cover every member of `workspace`, so the module
/// walk visits every workspace target.
pub fn covers_all_members(workspace: &Workspace, settings: &config::Boundaries) -> bool {
    !workspace.members.is_empty()
        && workspace.members.iter().all(|member| {
            settings
                .modules
                .iter()
                .any(|rule| rule.package == member.name)
        })
}

/// The result of the crate, source and module rules.
#[derive(Debug)]
pub struct TextPart {
    edges: usize,
    findings: Vec<Finding>,
    source_files: usize,
    walked_files: Option<usize>,
}

impl TextPart {
    /// The unique walked file count when module rules walked every workspace
    /// member.
    pub const fn walked_files(&self) -> Option<usize> {
        self.walked_files
    }
}

/// Runs the crate, source and module rules.
pub fn text_part(
    workspace: &Workspace,
    settings: &config::Boundaries,
    progress: Progress,
    readers: &SourceReaders<'_>,
) -> Result<TextPart, CliError> {
    let resolver = Names::new(workspace, &settings.groups)?;
    let _phase = progress.phase("Checking the boundary rules");
    let edges = edges(workspace);
    let (findings, source_files, walked_files) =
        text_rules(workspace, settings, &edges, &resolver, readers)?;
    Ok(TextPart {
        edges: edges.len(),
        findings,
        source_files,
        walked_files,
    })
}

/// The result of the item, re-export and cfg rules.
#[derive(Debug, Default)]
pub struct GraphRules {
    findings: Vec<Finding>,
    unresolved: usize,
}

/// Runs the item, re-export and cfg rules on `module_graph`. These rules do
/// not read the production flag of a crate, so the production selection of
/// the graph does not change the result.
pub fn graph_rules(
    workspace: &Workspace,
    settings: &config::Boundaries,
    module_graph: &Graph,
    progress: Progress,
) -> Result<GraphRules, CliError> {
    let resolver = Names::new(workspace, &settings.groups)?;
    let _phase = progress.phase("Checking the boundary rules on the module graph");
    let mut graph_resolver = None;
    let resolved = if settings.items.is_empty() && settings.reexports.is_empty() {
        items::Outcome::default()
    } else {
        let graph_resolver = graph_resolver.get_or_insert_with(|| Resolver::new(module_graph));
        items::check(
            module_graph,
            graph_resolver,
            &settings.items,
            &settings.reexports,
            &resolver,
        )?
    };
    let mut findings = resolved.findings;
    cfg::check_rules(&settings.cfg)?;
    if !settings.cfg.is_empty() {
        let graph_resolver = graph_resolver.get_or_insert_with(|| Resolver::new(module_graph));
        findings.extend(cfg::findings(
            workspace,
            module_graph,
            graph_resolver,
            &settings.cfg,
        ));
    }
    Ok(GraphRules {
        findings,
        unresolved: resolved.unresolved,
    })
}

/// Joins the text rules and the rules on the module graph and writes the
/// section. An error of the graph rules comes after the errors of the text
/// rules.
pub fn finish(
    settings: &config::Boundaries,
    text: TextPart,
    graph: Result<GraphRules, CliError>,
    enforced: bool,
    scope: &Scope,
) -> Result<Checked<Report<Summary, Finding>>, CliError> {
    let TextPart {
        edges,
        mut findings,
        source_files,
        ..
    } = text;
    let graph = graph?;
    findings.extend(graph.findings);
    findings.retain(|finding| scope.keeps(&finding.path));
    findings.sort_by(|a, b| {
        (&a.rule, &a.path, a.line, a.col, &a.to, &a.pattern)
            .cmp(&(&b.rule, &b.path, b.line, b.col, &b.to, &b.pattern))
    });
    let summary = Summary {
        crate_rules: settings.crates.len(),
        source_rules: settings.sources.len(),
        module_rules: settings.modules.len(),
        item_rules: settings.items.len(),
        reexport_rules: settings.reexports.len(),
        cfg_rules: settings.cfg.len(),
        unresolved: graph.unresolved,
        workspace_edges: edges,
        source_files,
    };
    let mut report = Report::new("architecture", summary, findings);
    let mut findings = shared_findings(&report);
    let rules = scope.rules();
    // A rule name, a kind or `boundaries` can turn a boundary finding off, and
    // `--only-rules` / `--skip-rules` can narrow the reported rules.
    // The filter goes before the baseline, so a saved baseline does not hold
    // the finding.
    Scope::retain_where(&mut report.findings, &mut findings, |finding| {
        let names = level_names(finding);
        scope.keeps_rule(&names) && !rules.is_off(&names)
    });
    report.retain_baseline(scope, &mut findings);
    for (finding, shared) in report.findings.iter().zip(findings.iter_mut()) {
        shared.severity = rules.severity(&level_names(finding), shared.severity);
    }
    let counted = report
        .findings
        .iter()
        .filter(|finding| scope.counts_for_gate(&level_names(finding), true))
        .count();
    report
        .gate_outcomes
        .insert(Gate::BoundaryViolations, count_gate(counted, enforced));
    let facts = Facts::new(report.kind, report.total_issues);
    let gates = report.gate_outcomes.clone();
    Ok(Checked {
        report,
        section: Section {
            findings,
            facts,
            gates,
        },
    })
}

/// The findings of the crate, source and module rules, and the number of
/// source files that the source rules judged.
fn text_rules(
    workspace: &Workspace,
    settings: &config::Boundaries,
    edges: &[Edge],
    resolver: &Names<'_>,
    readers: &SourceReaders<'_>,
) -> Result<(Vec<Finding>, usize, Option<usize>), CliError> {
    let mut findings = Vec::new();
    for rule in &settings.crates {
        findings.extend(crate_rule(workspace, edges, rule, resolver)?);
    }
    let mut tests = None;
    let mut prepared = Vec::with_capacity(settings.sources.len());
    for rule in &settings.sources {
        prepared.push(prepare_source_rule(
            workspace,
            rule,
            &mut tests,
            readers.files,
        )?);
    }
    let source_files = if prepared.is_empty() {
        0
    } else {
        let (found, read) = sources::judge_files(workspace, &prepared, readers.code);
        findings.extend(found);
        read
    };
    let mut walks: BTreeMap<String, Vec<Walk<FileScan>>> = BTreeMap::new();
    for rule in &settings.modules {
        findings.extend(module_rule(workspace, rule, &mut walks)?);
    }
    let walked_files = (!workspace.members.is_empty() && walks.len() == workspace.members.len())
        .then(|| count_walked_files(workspace, &walks));
    Ok((findings, source_files, walked_files))
}

/// Counts reachable source files across all workspace targets with the same
/// single-walk rules as [`source::load_from`], reusing declarations already
/// parsed during [`module_rule`].
fn count_walked_files(
    workspace: &Workspace,
    walks: &BTreeMap<String, Vec<Walk<FileScan>>>,
) -> usize {
    let root = workspace.root.as_std_path();
    let mut by_file: rustc_hash::FxHashMap<(&str, Edition), &FileScan> =
        rustc_hash::FxHashMap::default();
    for walked in walks.values().flatten() {
        for file in &walked.files {
            by_file
                .entry((file.path.as_str(), file.edition))
                .or_insert(file);
        }
    }
    let roots: Vec<TargetRoot> = workspace
        .members
        .iter()
        .flat_map(|member| &member.targets)
        .map(|target| TargetRoot {
            path: target.src_path.clone(),
            edition: parse_edition(&target.edition),
            test_only: target.kind.iter().any(|kind| kind == "test"),
        })
        .collect();
    walk(root, &roots, |visit, skipped| {
        let Some(file) = by_file.get(&(visit.path.as_str(), visit.edition)) else {
            return Err("skipped".to_owned());
        };
        let mut modules = file.source_modules.clone();
        for folder in &file.source_folders {
            modules.extend(macro_modules::folder_files(root, visit, folder, skipped));
        }
        Ok(((), modules))
    })
    .files
    .len()
}

/// The names of a finding in `[workspace.metadata.fallow.rules]`: the rule
/// name of its table, its kind, and `boundaries` for each boundary rule.
fn level_names(finding: &Finding) -> [&str; 3] {
    [&finding.rule, finding.kind.as_str(), "boundaries"]
}

/// The findings in the shared shape. The id uses the rule, the file, the
/// denied target and the place among the same violations in the file, not the
/// line.
fn shared_findings(report: &Report<Summary, Finding>) -> Vec<shared::Finding> {
    let keys: Vec<(_, u32)> = report
        .findings
        .iter()
        .map(|finding| {
            // The kind keeps the count of an `allow-entry` finding apart, so
            // it does not move the index of a source finding of its file.
            let key = (
                finding.rule.as_str(),
                finding.kind,
                finding.path.as_str(),
                finding.to.as_str(),
                finding.pattern.as_deref().unwrap_or_default(),
            );
            (key, finding.line)
        })
        .collect();
    report
        .findings
        .iter()
        .zip(shared::occurrences(&keys))
        .map(|(finding, index)| {
            let index = index.to_string();
            let pattern = finding.pattern.as_deref().unwrap_or_default();
            let entry = Kind::AllowEntry.as_str();
            let identity: Vec<&str> = if finding.kind == Kind::AllowEntry {
                vec![&finding.path, &finding.to, pattern, &index, entry]
            } else {
                vec![&finding.path, &finding.to, pattern, &index]
            };
            shared::Finding::new(Draft {
                check: "boundaries",
                rule: &finding.rule,
                severity: Severity::Error,
                message: finding.message.clone(),
                location: Location::at(finding.path.clone(), finding.line, finding.col),
                identity: &identity,
                category: Category::BugRisk,
                impact: Impact::Major,
            })
            .with_actions(shared_actions(&finding.actions))
        })
        .collect()
}

/// The names of packages and groups.
pub(super) struct Names<'a> {
    members: BTreeSet<&'a str>,
    groups: &'a BTreeMap<String, Vec<String>>,
}

impl<'a> Names<'a> {
    fn new(
        workspace: &'a Workspace,
        groups: &'a BTreeMap<String, Vec<String>>,
    ) -> Result<Self, CliError> {
        let members: BTreeSet<&str> = workspace
            .members
            .iter()
            .map(|member| member.name.as_str())
            .collect();
        for (group, names) in groups {
            for name in names {
                if name.starts_with('@') || name == ANY {
                    return Err(invalid(&format!(
                        "group `{group}` names `{name}`; a group lists package names only"
                    )));
                }
                if !members.contains(name.as_str()) {
                    no_match(&format!(
                        "group `{group}` names `{name}`, which is not a workspace package"
                    ))?;
                }
            }
        }
        Ok(Self { members, groups })
    }

    /// The package names that `values` names. An unknown package name fails
    /// the table through [`no_match`].
    fn expand(&self, rule: &str, values: &[String]) -> Result<BTreeSet<String>, CliError> {
        let mut names = BTreeSet::new();
        for value in values {
            if value == ANY {
                names.extend(self.members.iter().map(|&name| name.to_owned()));
            } else if let Some(group) = value.strip_prefix('@') {
                let Some(list) = self.groups.get(group) else {
                    return Err(invalid(&format!(
                        "rule `{rule}` names the unknown group `@{group}`"
                    )));
                };
                names.extend(list.iter().cloned());
            } else {
                if !self.members.contains(value.as_str()) {
                    no_match(&format!(
                        "rule `{rule}` names `{value}`, which is not a workspace package"
                    ))?;
                }
                names.insert(value.clone());
            }
        }
        Ok(names)
    }
}

pub(super) fn invalid(message: &str) -> CliError {
    CliError::new(
        ErrorCode::InvalidConfig,
        format!("`[workspace.metadata.fallow.boundaries]` is not valid: {message}"),
    )
    .with_help("Correct the table in the root Cargo.toml.")
}

/// The answer to a name of a rule that matches nothing in the workspace. Such
/// a rule cannot report, so the table is not valid. This function is the one
/// place of that decision. To give a warning, use `warn(message); Ok(())`.
fn no_match(message: &str) -> Result<(), CliError> {
    Err(invalid(message))
}

/// One dependency of a workspace package on a workspace package.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Edge {
    from: String,
    to: String,
    /// The name in `Cargo.toml`: the rename, or the package name.
    key: String,
    kind: DependencyKind,
}

fn edges(workspace: &Workspace) -> Vec<Edge> {
    let mut found: Vec<Edge> = workspace
        .members
        .iter()
        .flat_map(|member| {
            member
                .links
                .iter()
                .filter(|link| link.workspace)
                .map(|link| Edge {
                    from: member.name.clone(),
                    to: link.package.clone(),
                    key: link.rename.clone().unwrap_or_else(|| link.package.clone()),
                    kind: match link.kind {
                        LinkKind::Normal => DependencyKind::Normal,
                        LinkKind::Dev => DependencyKind::Dev,
                        LinkKind::Build => DependencyKind::Build,
                    },
                })
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

const fn kind_name(kind: DependencyKind) -> &'static str {
    match kind {
        DependencyKind::Normal => "normal",
        DependencyKind::Dev => "dev",
        DependencyKind::Build => "build",
    }
}

fn crate_rule(
    workspace: &Workspace,
    edges: &[Edge],
    rule: &CrateRule,
    names: &Names<'_>,
) -> Result<Vec<Finding>, CliError> {
    let from = names.expand(&rule.rule, &rule.from)?;
    let deny = names.expand(&rule.rule, &rule.deny)?;
    let allow = names.expand(&rule.rule, &rule.allow)?;
    let mut grouped: BTreeMap<(&str, &str), Vec<&Edge>> = BTreeMap::new();
    for edge in edges {
        let kind_ok = rule
            .kinds
            .as_ref()
            .is_none_or(|kinds| kinds.contains(&edge.kind));
        if kind_ok
            && from.contains(&edge.from)
            && deny.contains(&edge.to)
            && !allow.contains(&edge.to)
        {
            grouped
                .entry((&edge.from, &edge.to))
                .or_default()
                .push(edge);
        }
    }
    Ok(grouped
        .into_iter()
        .map(|((from, to), found)| {
            let member = workspace.members.iter().find(|member| member.name == from);
            let manifest = member.map_or_else(String::new, |member| member.manifest_path.clone());
            let line = member.map_or(1, |member| dependency_line(workspace, member, &found[0].key));
            let message = rule.message.as_deref().map_or_else(
                || format!("{from} must not depend on workspace crate {to}"),
                |template| fill(template, &[("from", from), ("to", to)]),
            );
            Finding {
                rule: rule.rule.clone(),
                kind: Kind::CrateDependency,
                from: from.to_owned(),
                to: to.to_owned(),
                path: manifest,
                line,
                col: 1,
                pattern: None,
                dependency_kinds: found.iter().map(|edge| kind_name(edge.kind)).collect(),
                origin: None,
                message,
                actions: vec![Action::manual(
                    "remove-dependency",
                    format!(
                        "Remove the dependency of {from} on {to}, or move the shared code to a crate that the rule allows"
                    ),
                )],
            }
        })
        .collect())
}

/// The line of the dependency `key` in the manifest of `member`, or 1.
fn dependency_line(workspace: &Workspace, member: &Member, key: &str) -> u32 {
    let path = workspace::absolute_path(&workspace.root, &member.manifest_path);
    let Ok(text) = fs::read_to_string(path) else {
        return 1;
    };
    text.lines()
        .position(|line| declares_dependency(line, key))
        .and_then(|index| u32::try_from(index + 1).ok())
        .unwrap_or(1)
}

/// True when a manifest line declares `key`: `key = ...`, `key.workspace = ...`
/// or a `[...dependencies.key]` table.
fn declares_dependency(line: &str, key: &str) -> bool {
    let line = line.trim();
    if let Some(table) = line
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return table.rsplit_once('.').is_some_and(|(section, name)| {
            section.ends_with("dependencies") && name.trim_matches('"') == key
        });
    }
    let name = line
        .split(['=', '.'])
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches('"');
    name == key && line.len() > name.len()
}

fn check_patterns(rule: &SourceRule) -> Result<(), CliError> {
    if let Some(pattern) = rule
        .deny
        .iter()
        .find(|pattern| sources::is_empty_pattern(rule.matching, pattern))
    {
        return Err(invalid(&format!(
            "rule `{}` has the empty pattern `{pattern}`",
            rule.rule
        )));
    }
    Ok(())
}

/// Validates one source rule and collects its target files and allow entries.
/// `tests` holds the test files of the workspace after the first rule with
/// `scope = "production"`.
fn prepare_source_rule<'r>(
    workspace: &Workspace,
    rule: &'r SourceRule,
    tests: &mut Option<BTreeSet<String>>,
    source_files: &source::Files<'_>,
) -> Result<sources::Prepared<'r>, CliError> {
    let patterns: Vec<(String, Vec<String>)> = rule
        .deny
        .iter()
        .map(|pattern| (pattern.clone(), lex(pattern)))
        .collect();
    check_patterns(rule)?;
    let root = workspace.root.as_std_path();
    let pruned_targets = pruned_target_dirs(workspace);
    let mut files = BTreeSet::new();
    for path in &rule.paths {
        let trimmed = path.trim_end_matches('/');
        let absolute = root.join(trimmed);
        let Ok(metadata) = fs::metadata(&absolute) else {
            return Err(invalid(&format!(
                "rule `{}` names `{path}`, which does not exist",
                rule.rule
            )));
        };
        if metadata.is_file() {
            add_rust_file(root, &absolute, &mut files);
        } else if metadata.is_dir() {
            rust_files_in_dir(root, &absolute, &pruned_targets, &mut files);
        }
    }
    files.retain(|path: &String| !matches_prefix(path, &rule.exclude));
    if rule.scope == SourceScope::Production {
        let tests = tests.get_or_insert_with(|| sources::test_files(workspace, source_files));
        files.retain(|path| !tests.contains(path));
    }
    let allowed = sources::allowed(rule, &files)?;
    Ok(sources::Prepared {
        rule,
        files,
        patterns,
        allowed,
    })
}

fn source_finding(
    workspace: &Workspace,
    rule: &SourceRule,
    path: &str,
    pattern: &str,
    line: u32,
    col: u32,
) -> Finding {
    let owner = rule.owner.clone().unwrap_or_default();
    let message = rule.message.as_deref().map_or_else(
        || {
            if owner.is_empty() {
                format!("{path} contains the denied pattern {pattern}")
            } else {
                format!("{path} contains {pattern}, which belongs to {owner}")
            }
        },
        |template| {
            fill(
                template,
                &[("path", path), ("pattern", pattern), ("owner", &owner)],
            )
        },
    );
    let move_to = if owner.is_empty() {
        "the package that owns it".to_owned()
    } else {
        owner.clone()
    };
    Finding {
        rule: rule.rule.clone(),
        kind: Kind::SourcePattern,
        from: package_of(workspace, path),
        to: owner,
        path: path.to_owned(),
        line,
        col,
        pattern: Some(pattern.to_owned()),
        dependency_kinds: Vec::new(),
        origin: None,
        message,
        actions: vec![Action::manual(
            "move-code",
            format!("Move the code with `{pattern}` to {move_to}, and call it from here"),
        )],
    }
}

/// The workspace package whose folder holds `path`, the deepest one first.
fn package_of(workspace: &Workspace, path: &str) -> String {
    workspace
        .members
        .iter()
        .filter_map(|member| {
            let dir = Path::new(&member.manifest_path)
                .parent()?
                .to_str()?
                .to_owned();
            (dir.is_empty() || matches_prefix(path, std::slice::from_ref(&dir)))
                .then_some((dir.len(), &member.name))
        })
        .max()
        .map_or_default(|(_, name)| name.clone())
}

/// Relative paths of build output `target` directories at the workspace root
/// and each workspace package root.
fn pruned_target_dirs(workspace: &Workspace) -> FxHashSet<String> {
    pruned_target_dirs_for(
        workspace
            .members
            .iter()
            .map(|member| member.manifest_path.as_str()),
    )
}

fn pruned_target_dirs_for<'a>(
    manifest_paths: impl IntoIterator<Item = &'a str>,
) -> FxHashSet<String> {
    let mut dirs = FxHashSet::default();
    dirs.insert("target".to_owned());
    for manifest_path in manifest_paths {
        if let Some(parent) = Path::new(manifest_path)
            .parent()
            .and_then(Path::to_str)
            .filter(|dir| !dir.is_empty())
        {
            dirs.insert(format!("{parent}/target"));
        }
    }
    dirs
}

/// Inserts `path` into `found` when it has a `.rs` extension and lies under `root`.
fn add_rust_file(root: &Path, path: &Path, found: &mut BTreeSet<String>) {
    if path.extension().is_some_and(|extension| extension == "rs")
        && let Some(relative) = relative(root, path)
    {
        found.insert(relative);
    }
}

/// True when `entry_path` is `.git` or a pruned workspace or package `target` directory.
fn should_skip_dir(
    root: &Path,
    entry_path: &Path,
    name: &std::ffi::OsStr,
    pruned_targets: &FxHashSet<String>,
) -> bool {
    name == ".git"
        || (name == "target"
            && relative(root, entry_path).is_some_and(|rel| pruned_targets.contains(&rel)))
}

/// Adds each `.rs` file below `dir`, relative to `root`, with `/`.
/// Skips `.git` and workspace or package root `target` directories.
fn rust_files_in_dir(
    root: &Path,
    dir: &Path,
    pruned_targets: &FxHashSet<String>,
    found: &mut BTreeSet<String>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        // A link can point back to a parent folder, so the walk skips links.
        if kind.is_symlink() {
            continue;
        }
        let entry_path = entry.path();
        if kind.is_dir() {
            if !should_skip_dir(root, &entry_path, &entry.file_name(), pruned_targets) {
                rust_files_in_dir(root, &entry_path, pruned_targets, found);
            }
            continue;
        }
        #[allow(
            clippy::filetype_is_file,
            reason = "read only regular files; skip FIFOs, sockets, and devices"
        )]
        if kind.is_file() {
            add_rust_file(root, &entry_path, found);
        }
    }
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = rest
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect();
    Some(parts?.join("/"))
}

/// The tokens of a pattern, without whitespace and comments.
fn lex(text: &str) -> Vec<String> {
    let lexed = LexedStr::new(Edition::CURRENT, text);
    (0..lexed.len())
        .filter(|&index| {
            !is_space_or_comment(lexed.kind(index)) && lexed.kind(index) != SyntaxKind::EOF
        })
        .map(|index| lexed.text(index).to_owned())
        .collect()
}

/// The byte spans of the non-trivia tokens of a file.
struct Lexed {
    spans: Vec<(usize, usize)>,
}

impl Lexed {
    fn new(text: &str) -> Self {
        let lexed = LexedStr::new(Edition::CURRENT, text);
        let mut spans = Vec::with_capacity(lexed.len() / 2);
        for index in 0..lexed.len() {
            let kind = lexed.kind(index);
            if !is_space_or_comment(kind) && kind != SyntaxKind::EOF {
                let start = lexed.text_start(index);
                let end = start + lexed.text(index).len();
                spans.push((start, end));
            }
        }
        Self { spans }
    }

    /// The offset of the first place of `wanted`.
    #[cfg(test)]
    fn find(&self, text: &str, wanted: &[String]) -> Option<usize> {
        self.matches(text, wanted).next()
    }

    /// The offset of each place of `wanted`, in order.
    fn matches<'a>(
        &'a self,
        text: &'a str,
        wanted: &'a [String],
    ) -> impl Iterator<Item = usize> + 'a {
        let len = wanted.len();
        let first = wanted.first().map(String::as_str);
        let rest = wanted.get(1..).unwrap_or_default();
        let windows = if len == 0 {
            self.spans[..0].windows(1)
        } else {
            self.spans.windows(len)
        };
        windows
            .filter(move |window| {
                let Some(first) = first else {
                    return false;
                };
                let (start, end) = window[0];
                if end - start != first.len() || text.get(start..end) != Some(first) {
                    return false;
                }
                window[1..].iter().zip(rest).all(|(&(s, e), want)| {
                    e - s == want.len() && text.get(s..e) == Some(want.as_str())
                })
            })
            .map(|window| window[0].0)
    }
}

fn line_col(text: &str, offset: usize) -> (u32, u32) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let start = before.rfind('\n').map_or(0, |at| at + 1);
    let col = before[start..].chars().count() + 1;
    (
        u32::try_from(line).unwrap_or(u32::MAX),
        u32::try_from(col).unwrap_or(u32::MAX),
    )
}

/// A path in the code of a module.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UsedPath {
    /// The module of the code, as `crate::a::b`.
    module: Vec<String>,
    /// The path, made absolute.
    path: Vec<String>,
    line: u32,
    col: u32,
}

/// What the module rules read from one file.
struct FileScan {
    path: String,
    edition: Edition,
    used: Vec<UsedPath>,
    modules: Vec<ModuleFacts>,
    /// Module-level `mod` declarations (excluding function-body modules),
    /// matching [`source::load_from`].
    source_modules: Vec<ModuleDecl>,
    /// Module-level `automod::dir!` folders, matching [`source::load_from`].
    source_folders: Vec<ModuleDecl>,
}

/// One module of a file with the names that its items declare.
struct ModuleFacts {
    /// The module, as `crate::a::b`.
    path: Vec<String>,
    /// The names of the items of the module, also of a `use` item.
    names: BTreeSet<String>,
    /// The names of child `mod` declarations in this module.
    submodules: BTreeSet<String>,
    /// True when the module can have a name that the scan does not see.
    open: bool,
}

fn module_inputs<'w>(
    workspace: &'w Workspace,
    rule: &ModuleRule,
) -> Result<Option<(&'w Member, RulePaths)>, CliError> {
    let Some(member) = workspace
        .members
        .iter()
        .find(|member| member.name == rule.package)
    else {
        no_match(&format!(
            "rule `{}` names `{}`, which is not a workspace package",
            rule.rule, rule.package
        ))?;
        return Ok(None);
    };
    let paths = RulePaths {
        from: module_paths(&rule.rule, &rule.from)?,
        deny: module_paths(&rule.rule, &rule.deny)?,
        allow: module_paths(&rule.rule, &rule.allow)?,
    };
    Ok(Some((member, paths)))
}

fn module_rule(
    workspace: &Workspace,
    rule: &ModuleRule,
    walks_by_package: &mut BTreeMap<String, Vec<Walk<FileScan>>>,
) -> Result<Vec<Finding>, CliError> {
    let Some((member, paths)) = module_inputs(workspace, rule)? else {
        return Ok(Vec::new());
    };
    let root = workspace.root.as_std_path();
    let walks = walks_by_package
        .entry(member.name.clone())
        .or_insert_with(|| {
            if member.targets.len() > 1 {
                sources::parallel_map(&member.targets, |target| used_paths(root, target))
            } else {
                member
                    .targets
                    .iter()
                    .map(|target| used_paths(root, target))
                    .collect()
            }
        });
    if walks.iter().all(|walked| walked.skipped.is_empty()) {
        validate_module_rule(rule, &paths, walks)?;
    }
    let mut found: BTreeMap<(String, u32, u32, String), Finding> = BTreeMap::new();
    for walked in walks.iter() {
        for skipped in &walked.skipped {
            warn(&format!(
                "the rule `{}` does not judge `{}`: {}",
                rule.rule, skipped.path, skipped.reason
            ));
        }
        for file in &walked.files {
            for item in &file.used {
                let Some(denied) = paths.denied(item) else {
                    continue;
                };
                let finding = module_finding(rule, &file.path, item, denied);
                let key = (file.path.clone(), item.line, item.col, finding.to.clone());
                found.entry(key).or_insert(finding);
            }
        }
    }
    Ok(found.into_values().collect())
}

/// Checks that each `from`, `deny` and `allow` path of `rule` matches a module
/// or item of the package.
fn validate_module_rule(
    rule: &ModuleRule,
    paths: &RulePaths,
    walks: &[Walk<FileScan>],
) -> Result<(), CliError> {
    let modules: Vec<&ModuleFacts> = walks
        .iter()
        .flat_map(|walked| walked.files.iter())
        .flat_map(|file| file.modules.iter())
        .collect();
    for (raw, path) in rule.from.iter().zip(&paths.from) {
        if !matches_from_module(&modules, path) {
            no_match(&format!(
                "rule `{}` names `{raw}`, which the package `{}` does not have",
                rule.rule, rule.package
            ))?;
        }
    }
    for (raw, path) in rule
        .deny
        .iter()
        .zip(&paths.deny)
        .chain(rule.allow.iter().zip(&paths.allow))
    {
        if !matches_module_or_item(&modules, path) {
            no_match(&format!(
                "rule `{}` names `{raw}`, which the package `{}` does not have",
                rule.rule, rule.package
            ))?;
        }
    }
    Ok(())
}

/// True when `path` is a loaded module, a declared `mod` child of a loaded
/// module, or inside an `open` module (for example from a macro call).
fn matches_from_module(modules: &[&ModuleFacts], path: &[String]) -> bool {
    if modules.iter().any(|facts| starts_with(&facts.path, path)) {
        return true;
    }
    let Some(prefix_len) = (1..path.len())
        .rev()
        .find(|&len| modules.iter().any(|facts| facts.path == path[..len]))
    else {
        return false;
    };
    let prefix = &path[..prefix_len];
    let next = &path[prefix_len];
    modules.iter().any(|facts| {
        facts.path == prefix
            && (facts.open || (prefix_len + 1 == path.len() && facts.submodules.contains(next)))
    })
}

/// True when `path` is a module in `modules`, or an item in its longest
/// matching module prefix (or that module is `open`).
fn matches_module_or_item(modules: &[&ModuleFacts], path: &[String]) -> bool {
    let Some(prefix_len) = (1..=path.len())
        .rev()
        .find(|&len| modules.iter().any(|facts| facts.path == path[..len]))
    else {
        return false;
    };
    if prefix_len == path.len() {
        return true;
    }
    let prefix = &path[..prefix_len];
    let next = &path[prefix_len];
    modules
        .iter()
        .any(|facts| facts.path == prefix && (facts.open || facts.names.contains(next)))
}

/// The module paths of one module rule.
struct RulePaths {
    from: Vec<Vec<String>>,
    deny: Vec<Vec<String>>,
    allow: Vec<Vec<String>>,
}

impl RulePaths {
    /// The denied prefix that a used path breaks, if the rule checks the
    /// module of the path and does not allow the path.
    fn denied(&self, item: &UsedPath) -> Option<&[String]> {
        if !self
            .from
            .iter()
            .any(|prefix| starts_with(&item.module, prefix))
        {
            return None;
        }
        let denied = self
            .deny
            .iter()
            .find(|prefix| starts_with(&item.path, prefix))?;
        let allowed = self
            .allow
            .iter()
            .any(|prefix| starts_with(&item.path, prefix))
            || starts_with(&item.path, &item.module);
        (!allowed).then_some(denied.as_slice())
    }
}

/// The paths that the code of one target uses, for each file.
fn used_paths(root: &Path, target: &workspace::Target) -> Walk<FileScan> {
    let roots = [TargetRoot {
        path: target.src_path.clone(),
        edition: parse_edition(&target.edition),
        test_only: false,
    }];
    walk(root, &roots, |visit, skipped| {
        let text = fs::read_to_string(root.join(&visit.path))
            .map_err(|err| format!("cannot read the file: {err}"))?;
        let mut base = vec!["crate".to_owned()];
        base.extend(visit.module_path.iter().cloned());
        with_parsed(&text, visit.edition, |file, normalized| {
            let mut scan = PathScan {
                text: normalized,
                lines: None,
                used: Vec::new(),
                decls: Vec::new(),
                source_modules: Vec::new(),
                calls: Vec::new(),
                modules: vec![ModuleFacts {
                    path: base.clone(),
                    names: BTreeSet::new(),
                    submodules: BTreeSet::new(),
                    open: false,
                }],
            };
            scan.items(file.syntax(), &base, 0, &mut Vec::new(), true);
            let mut source_folders = Vec::new();
            for (call, inline, in_module_scope) in &scan.calls {
                if *in_module_scope {
                    let token_decls =
                        macro_modules::token_declarations(call, inline, visit.edition);
                    let dirs = macro_modules::folders(call, inline);
                    scan.source_modules.extend(token_decls.iter().cloned());
                    source_folders.extend(dirs.iter().cloned());
                    scan.decls.extend(token_decls);
                    for dir in &dirs {
                        scan.decls
                            .extend(macro_modules::folder_files(root, visit, dir, skipped));
                    }
                } else {
                    scan.decls.extend(macro_modules::declarations(
                        root, visit, call, inline, false, skipped,
                    ));
                }
            }
            (
                FileScan {
                    path: visit.path.clone(),
                    edition: visit.edition,
                    used: scan.used,
                    modules: scan.modules,
                    source_modules: scan.source_modules,
                    source_folders,
                },
                scan.decls,
            )
        })
        .map_err(crate::structure::source::parse_reason)
    })
}

/// The finding for a used path that breaks the denied prefix `denied`.
fn module_finding(rule: &ModuleRule, path: &str, item: &UsedPath, denied: &[String]) -> Finding {
    let module = item.module.join("::");
    let to = item.path.join("::");
    let message = rule.message.as_deref().map_or_else(
        || format!("{module} must not use {to}"),
        |template| fill(template, &[("from", &module), ("to", &to)]),
    );
    let advice = format!(
        "Remove the use of {} from {module}, or move the shared code to a module that the rule allows",
        denied.join("::")
    );
    Finding {
        rule: rule.rule.clone(),
        kind: Kind::ModulePath,
        from: module,
        to,
        path: path.to_owned(),
        line: item.line,
        col: item.col,
        pattern: None,
        dependency_kinds: Vec::new(),
        origin: None,
        message,
        actions: vec![Action::manual("move-code", advice)],
    }
}

fn strip_raw(text: &str) -> String {
    text.strip_prefix("r#").unwrap_or(text).to_owned()
}

fn module_paths(rule: &str, values: &[String]) -> Result<Vec<Vec<String>>, CliError> {
    values
        .iter()
        .map(|value| {
            let segments: Vec<String> = value
                .split("::")
                .map(|part| strip_raw(part.trim()))
                .collect();
            if segments.first().map(String::as_str) != Some("crate")
                || segments.iter().any(String::is_empty)
            {
                return Err(invalid(&format!(
                    "rule `{rule}` names the module `{value}`; write a module path as `crate::a::b`"
                )));
            }
            Ok(segments)
        })
        .collect()
}

fn starts_with(path: &[String], prefix: &[String]) -> bool {
    path.len() >= prefix.len() && path[..prefix.len()] == *prefix
}

/// The walk of one file for the module rules.
struct PathScan<'a> {
    text: &'a str,
    lines: Option<LineIndex<'a>>,
    used: Vec<UsedPath>,
    decls: Vec<ModuleDecl>,
    source_modules: Vec<ModuleDecl>,
    /// The macro calls in the place of an item, with the inline modules around
    /// each call and whether the call is at module scope.
    calls: Vec<(ast::MacroCall, Vec<String>, bool)>,
    modules: Vec<ModuleFacts>,
}

impl PathScan<'_> {
    /// Walks `node` in the module `module`. `inline` is the path of the inline
    /// modules since the file module.
    fn items(
        &mut self,
        node: &SyntaxNode,
        module: &[String],
        facts: usize,
        inline: &mut Vec<String>,
        in_module_scope: bool,
    ) {
        let is_item_container = matches!(
            node.kind(),
            SyntaxKind::SOURCE_FILE | SyntaxKind::ITEM_LIST | SyntaxKind::EXTERN_ITEM_LIST
        );
        let at_module_level = in_module_scope
            && matches!(node.kind(), SyntaxKind::SOURCE_FILE | SyntaxKind::ITEM_LIST);
        for child in node.children() {
            if is_item_container {
                self.record_item(&child, facts);
            }
            match child.kind() {
                SyntaxKind::MODULE => self.module(&child, module, inline, at_module_level),
                SyntaxKind::USE => {
                    if let Some(tree) =
                        ast::Use::cast(child.clone()).and_then(|item| item.use_tree())
                    {
                        self.use_tree(&tree, &[], module);
                    }
                }
                SyntaxKind::PATH => self.path(&child, module),
                SyntaxKind::MACRO_CALL => {
                    if matches!(node.kind(), SyntaxKind::SOURCE_FILE | SyntaxKind::ITEM_LIST) {
                        let call = ast::MacroCall::cast(child.clone());
                        self.calls
                            .extend(call.map(|call| (call, inline.clone(), at_module_level)));
                    }
                    self.items(&child, module, facts, inline, false);
                }
                // The path in `pub(in crate::a)` is a place, not a use.
                SyntaxKind::VISIBILITY => {}
                // The parser keeps the arguments of a macro call as tokens,
                // so they hold no `PATH` node.
                SyntaxKind::TOKEN_TREE if node.kind() == SyntaxKind::MACRO_CALL => {
                    self.token_paths(&child, module);
                }
                _ => self.items(&child, module, facts, inline, false),
            }
        }
    }

    fn record_item(&mut self, child: &SyntaxNode, facts: usize) {
        match child.kind() {
            SyntaxKind::MACRO_CALL => {
                if let Some(entry) = self.modules.get_mut(facts) {
                    entry.open = true;
                }
            }
            SyntaxKind::EXTERN_CRATE => {
                if let Some(entry) = self.modules.get_mut(facts) {
                    record_extern_crate(child, entry);
                }
            }
            SyntaxKind::USE => {
                if let Some(entry) = self.modules.get_mut(facts)
                    && let Some(tree) =
                        ast::Use::cast(child.clone()).and_then(|item| item.use_tree())
                {
                    record_use_tree(&tree, None, entry);
                }
            }
            _ => self.record_named_item(child, facts),
        }
    }

    fn record_named_item(&mut self, child: &SyntaxNode, facts: usize) {
        let Some(name) = child.children().find_map(ast::Name::cast) else {
            return;
        };
        let plain = crate::attrs::plain_name(&name);
        if let Some(entry) = self.modules.get_mut(facts) {
            entry.names.insert(plain.clone());
            if child.kind() == SyntaxKind::MODULE {
                entry.submodules.insert(plain.clone());
            }
        }
        if child.kind() == SyntaxKind::MACRO_RULES && has_macro_export(child) {
            self.modules.push(ModuleFacts {
                path: vec!["crate".to_owned()],
                names: BTreeSet::from([plain]),
                submodules: BTreeSet::new(),
                open: false,
            });
        }
    }

    fn module(
        &mut self,
        node: &SyntaxNode,
        module: &[String],
        inline: &mut Vec<String>,
        in_module_scope: bool,
    ) {
        let Some(item) = ast::Module::cast(node.clone()) else {
            return;
        };
        let Some(name) = item.name() else {
            return;
        };
        let name = crate::attrs::plain_name(&name);
        let Some(list) = item.item_list() else {
            let decl = ModuleDecl {
                name,
                inline_path: inline.clone(),
                inline_folder: None,
                path_attr: None,
                under_cfg: false,
                cfg_off: false,
                test_only: false,
            };
            let resolved = decl.for_module(&item);
            if in_module_scope {
                self.source_modules.extend(resolved.clone());
            }
            self.decls.extend(resolved);
            return;
        };
        let mut inner = module.to_vec();
        inner.push(name.clone());
        let facts = self.modules.len();
        self.modules.push(ModuleFacts {
            path: inner.clone(),
            names: BTreeSet::new(),
            submodules: BTreeSet::new(),
            open: false,
        });
        inline.push(name);
        self.items(list.syntax(), &inner, facts, inline, in_module_scope);
        inline.pop();
    }

    fn use_tree(&mut self, tree: &ast::UseTree, prefix: &[String], module: &[String]) {
        let mut path = prefix.to_vec();
        if let Some(own) = tree.path() {
            path.extend(segments(&own));
        }
        if let Some(list) = tree.use_tree_list() {
            for inner in list.use_trees() {
                self.use_tree(&inner, &path, module);
            }
            return;
        }
        if path.last().map(String::as_str) == Some("self") && path.len() > 1 {
            path.pop();
        }
        let offset = tree.syntax().text_range().start();
        self.push(module, &path, offset);
    }

    fn path(&mut self, node: &SyntaxNode, module: &[String]) {
        let Some(path) = ast::Path::cast(node.clone()) else {
            return;
        };
        self.push_path(module, &path, node.text_range().start());
        // A path can hold more paths, for example in generic arguments.
        for child in node.descendants().skip(1) {
            if child.kind() == SyntaxKind::PATH
                && child
                    .parent()
                    .is_some_and(|parent| parent.kind() != SyntaxKind::PATH)
                && let Some(inner) = ast::Path::cast(child.clone())
            {
                self.push_path(module, &inner, child.text_range().start());
            }
        }
    }

    fn push_path(&mut self, module: &[String], path: &ast::Path, offset: TextSize) {
        if !starts_with_relative_root(path) {
            return;
        }
        self.push(module, &segments(path), offset);
    }

    fn token_paths(&mut self, tree: &SyntaxNode, module: &[String]) {
        let tokens: Vec<(SyntaxKind, String, TextSize)> = tree
            .descendants_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter(|token| !is_space_or_comment(token.kind()))
            .map(|token| {
                (
                    token.kind(),
                    token.text().to_owned(),
                    token.text_range().start(),
                )
            })
            .collect();
        for (inline_mods, path, offset) in token_chains(&tokens) {
            if inline_mods.is_empty() {
                self.push(module, &path, offset);
            } else {
                let mut effective = module.to_vec();
                effective.extend(inline_mods);
                self.push(&effective, &path, offset);
            }
        }
    }

    fn push(&mut self, module: &[String], path: &[String], offset: TextSize) {
        let Some(absolute) = absolute(module, path) else {
            return;
        };
        let lines = self.lines.get_or_insert_with(|| LineIndex::new(self.text));
        let (line, col) = lines.position(offset);
        self.used.push(UsedPath {
            module: module.to_vec(),
            path: absolute,
            line,
            col,
        });
    }
}

/// Records the binding name of an `extern crate` item.
fn record_extern_crate(node: &SyntaxNode, entry: &mut ModuleFacts) {
    let Some(item) = ast::ExternCrate::cast(node.clone()) else {
        return;
    };
    if let Some(rename) = item.rename() {
        if let Some(name) = rename.name() {
            entry.names.insert(crate::attrs::plain_name(&name));
        }
    } else if let Some(name_ref) = item.name_ref() {
        entry.names.insert(strip_raw(name_ref.text()));
    }
}

/// Records the names that `tree` binds in `entry`. `prefix_last` is the last
/// segment of the enclosing `use` prefix, so `use a::b::{self}` binds `b`.
fn record_use_tree(tree: &ast::UseTree, prefix_last: Option<&str>, entry: &mut ModuleFacts) {
    let own = tree.path().map_or_default(|path| segments(&path));
    if let Some(list) = tree.use_tree_list() {
        let next_prefix = own.last().map(String::as_str).or(prefix_last);
        for inner in list.use_trees() {
            record_use_tree(&inner, next_prefix, entry);
        }
        return;
    }
    if tree.star_token().is_some() {
        entry.open = true;
        return;
    }
    if let Some(rename) = tree.rename() {
        if let Some(name) = rename.name() {
            entry.names.insert(crate::attrs::plain_name(&name));
        }
        return;
    }
    if let Some(name) = use_tree_binding(&own, prefix_last) {
        entry.names.insert(name);
    }
}

/// The name bound by a `use` leaf without a rename, resolving `self` to its
/// enclosing segment.
fn use_tree_binding(own: &[String], prefix_last: Option<&str>) -> Option<String> {
    let last = own.last()?;
    if last != "self" {
        return Some(last.clone());
    }
    own.iter()
        .rev()
        .nth(1)
        .cloned()
        .or_else(|| prefix_last.map(str::to_owned))
}

/// True when `node` has a `macro_export` attribute, also inside `cfg_attr`.
fn has_macro_export(node: &SyntaxNode) -> bool {
    ast::AnyHasAttrs::cast(node.clone()).is_some_and(|owner| {
        owner.attrs().any(|attr| {
            crate::attrs::applied_bodies(&attr)
                .iter()
                .any(|body| body == "macro_export" || body.starts_with("macro_export("))
        })
    })
}

/// The `crate::`, `self::` and `super::` paths in a token stream of a macro
/// call, with any enclosing inline `mod` names and the start offset of the
/// first token.
fn token_chains(
    tokens: &[(SyntaxKind, String, TextSize)],
) -> Vec<(Vec<String>, Vec<String>, TextSize)> {
    let mut found = Vec::new();
    let mut index = 0;
    let mut brace_depth: usize = 0;
    let mut mod_stack: Vec<(usize, String)> = Vec::new();
    while index < tokens.len() {
        if let Some(next) = skip_visibility_tokens(tokens, index) {
            index = next;
            continue;
        }
        if let Some((next, name)) = inline_mod_open(tokens, index) {
            brace_depth += 1;
            mod_stack.push((brace_depth, name));
            index = next;
            continue;
        }
        if step_brace(tokens[index].0, &mut brace_depth, &mut mod_stack) {
            index += 1;
            continue;
        }
        if !is_path_root(tokens, index) {
            index += 1;
            continue;
        }
        let (path, offset, next) = read_path_chain(tokens, index);
        if path.len() >= 2 {
            let inline_mods = mod_stack.iter().map(|(_, name)| name.clone()).collect();
            found.push((inline_mods, path, offset));
        }
        index = next;
    }
    found
}

/// Updates `brace_depth` and `mod_stack` when `kind` is `{` or `}`.
fn step_brace(
    kind: SyntaxKind,
    brace_depth: &mut usize,
    mod_stack: &mut Vec<(usize, String)>,
) -> bool {
    match kind {
        T!['{'] => {
            *brace_depth += 1;
            true
        }
        T!['}'] => {
            while mod_stack.last().is_some_and(|(d, _)| *d >= *brace_depth) {
                mod_stack.pop();
            }
            *brace_depth = brace_depth.saturating_sub(1);
            true
        }
        _ => false,
    }
}

/// Skips `pub(...)` visibility tokens so `pub(in crate::a)` is not read as a
/// use.
fn skip_visibility_tokens(tokens: &[(SyntaxKind, String, TextSize)], at: usize) -> Option<usize> {
    if tokens.get(at)?.0 != T![pub] || tokens.get(at + 1)?.0 != T!['('] {
        return None;
    }
    let mut depth: usize = 0;
    let mut cursor = at + 1;
    while let Some((kind, _, _)) = tokens.get(cursor) {
        if *kind == T!['('] {
            depth += 1;
        } else if *kind == T![')'] {
            depth -= 1;
            if depth == 0 {
                return Some(cursor + 1);
            }
        }
        cursor += 1;
    }
    Some(cursor)
}

/// Matches `mod <ident> {` in a token stream, returning the index after `{`
/// and the plain module name.
fn inline_mod_open(
    tokens: &[(SyntaxKind, String, TextSize)],
    at: usize,
) -> Option<(usize, String)> {
    if tokens.get(at)?.0 != T![mod] {
        return None;
    }
    let (name_kind, name_text, _) = tokens.get(at + 1)?;
    if *name_kind != SyntaxKind::IDENT || tokens.get(at + 2)?.0 != T!['{'] {
        return None;
    }
    Some((at + 3, strip_raw(name_text)))
}

/// True when `tokens[at]` is a `crate`, `self` or `super` root not preceded
/// by a `::` separator.
fn is_path_root(tokens: &[(SyntaxKind, String, TextSize)], at: usize) -> bool {
    let is_root = matches!(tokens[at].0, T![crate] | T![self] | T![super]);
    let after_sep = (at >= 1 && tokens[at - 1].0 == T![::])
        || (at >= 2 && tokens[at - 2].0 == T![:] && tokens[at - 1].0 == T![:]);
    is_root && !after_sep
}

/// Reads a `::`-separated path starting at `at`, returning the segments, the
/// start offset, and the index after the path.
fn read_path_chain(
    tokens: &[(SyntaxKind, String, TextSize)],
    at: usize,
) -> (Vec<String>, TextSize, usize) {
    let (_, ref text, offset) = tokens[at];
    let mut path = vec![text.clone()];
    let mut cursor = at + 1;
    while let Some(sep) = separator_len(tokens, cursor) {
        let Some((next_kind, next_text, _)) = tokens.get(cursor + sep) else {
            break;
        };
        if !matches!(*next_kind, SyntaxKind::IDENT | T![super]) {
            break;
        }
        path.push(strip_raw(next_text));
        cursor += sep + 1;
    }
    (path, offset, cursor)
}

/// The number of tokens that form a `::` separator at `at`, or `None`.
fn separator_len(tokens: &[(SyntaxKind, String, TextSize)], at: usize) -> Option<usize> {
    if tokens.get(at).is_some_and(|(kind, _, _)| *kind == T![::]) {
        Some(1)
    } else if tokens.get(at).is_some_and(|(kind, _, _)| *kind == T![:])
        && tokens
            .get(at + 1)
            .is_some_and(|(kind, _, _)| *kind == T![:])
    {
        Some(2)
    } else {
        None
    }
}

/// True when `path` starts with `crate`, `self` or `super` without a leading `::`.
fn starts_with_relative_root(path: &ast::Path) -> bool {
    let Some(first) = path.segments().next() else {
        return false;
    };
    first.coloncolon_token().is_none()
        && (first.crate_token().is_some()
            || first.self_token().is_some()
            || first.super_token().is_some())
}

fn segments(path: &ast::Path) -> Vec<String> {
    path.segments()
        .map(|segment| {
            let text = segment.name_ref().map_or_else(
                || segment.syntax().text().to_string(),
                |name| name.text().to_string(),
            );
            strip_raw(&text)
        })
        .collect()
}

/// The path from the crate root, or `None` for a path that does not start at
/// `crate`, `self` or `super`. A plain path can name a local item or another
/// crate, and the scan cannot tell which, so it skips such a path.
fn absolute(module: &[String], path: &[String]) -> Option<Vec<String>> {
    let first = path.first()?;
    match first.as_str() {
        "crate" => Some(path.to_vec()),
        "self" => {
            let mut full = module.to_vec();
            full.extend(path[1..].iter().cloned());
            Some(full)
        }
        "super" => {
            let mut full = module.to_vec();
            let mut rest = path;
            while rest.first().map(String::as_str) == Some("super") {
                if full.len() <= 1 {
                    return None;
                }
                full.pop();
                rest = &rest[1..];
            }
            full.extend(rest.iter().cloned());
            Some(full)
        }
        _ => None,
    }
}

/// The human body of the `boundaries` report without its gate block.
pub fn human_body(report: &Report<Summary, Finding>) -> String {
    let summary = &report.summary;
    let rules = summary.crate_rules
        + summary.source_rules
        + summary.module_rules
        + summary.item_rules
        + summary.reexport_rules
        + summary.cfg_rules;
    let mut text = format!(
        "cargo fallow architecture: {rules} {}, {} workspace {}, {} source {}\n",
        plural(rules, "rule", "rules"),
        summary.workspace_edges,
        plural(summary.workspace_edges, "edge", "edges"),
        summary.source_files,
        plural(summary.source_files, "file", "files"),
    );
    if rules == 0 {
        text.push_str("No rules. Add them to `[workspace.metadata.fallow.boundaries]`.\n");
    } else if report.findings.is_empty() {
        text.push_str("No violations\n");
    }
    for finding in &report.findings {
        let _ = writeln!(
            text,
            "  {}: {} ({}:{})",
            printable(&finding.rule),
            printable(&finding.message),
            printable(&finding.path),
            finding.line
        );
    }
    if summary.unresolved > 0 {
        let _ = writeln!(
            text,
            "  {} {} that the item rules cannot resolve, with the name of a denied item",
            summary.unresolved,
            plural(summary.unresolved, "use", "uses")
        );
    }
    text
}

/// The SARIF rule descriptions of the `boundaries` report.
pub fn sarif_rules(report: &Report<Summary, Finding>) -> BTreeMap<String, String> {
    // A source rule can give `source-pattern` and `allow-entry` findings. The
    // rule text comes from a `source-pattern` finding when the rule has one,
    // so it does not depend on the order of the findings.
    let mut rules: BTreeMap<String, String> = BTreeMap::new();
    for finding in &report.findings {
        let text = match finding.kind {
            Kind::CrateDependency => "A workspace crate depends on a crate that a rule denies.",
            Kind::SourcePattern => "A file contains a pattern that a rule denies.",
            Kind::ModulePath => "A module uses a module that a rule denies.",
            Kind::ItemPath => "Code uses a workspace item that a rule denies.",
            Kind::GlobReexport => "A glob re-export reads a crate or a module that a rule denies.",
            Kind::CfgPath => {
                "Code that a cfg build compiles uses an item that the build does not compile."
            }
            Kind::AllowEntry => {
                "An allow entry of a source rule does not fit its file: fewer matches than \
                     max, or a missing required pattern."
            }
        };
        if finding.kind == Kind::AllowEntry {
            rules
                .entry(finding.rule.clone())
                .or_insert_with(|| text.to_owned());
        } else {
            rules.insert(finding.rule.clone(), text.to_owned());
        }
    }
    rules
}

#[cfg(test)]
mod tests;
