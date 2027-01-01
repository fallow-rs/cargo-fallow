//! Read-only workspace inspection commands: `project info`, `project boundaries`,
//! and `project suppressions`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use fallow_report_protocol::exit_code::EXIT_OK;
use serde::Serialize;

use crate::console::{self, Progress, printable};
use crate::error::CliError;
use crate::format::Format;
use crate::report::TOOL_VERSION;
use crate::section::report_text;
use crate::structure::config::{
    self, Boundaries, CfgRule, CrateRule, ItemRule, ModuleRule, ReexportRule, SourceRule,
};
use crate::suppress::{self, SuppressionEntry, SuppressionScope};
use crate::workspace::{self, Target, Workspace};

/// The selected `project` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Print workspace members, targets, configured sections, and baseline path.
    Info,
    /// Print configured `[workspace.metadata.fallow.boundaries]` rules.
    Boundaries,
    /// Print active suppression comments across the workspace.
    Suppressions {
        /// When true, include only suppression comments without a reason.
        missing_reason: bool,
    },
}

/// Options for running `cargo fallow project`.
#[derive(Debug, Clone)]
pub struct Options {
    /// Optional path to the workspace `Cargo.toml`.
    pub manifest_path: Option<PathBuf>,
    /// Output format (`human` or `json`).
    pub format: Format,
    /// Hide progress output on stderr.
    pub quiet: bool,
    /// Cargo flags forwarded to `cargo metadata`.
    pub cargo_flags: Vec<String>,
    /// Which inspection subcommand to run.
    pub action: Action,
}

/// Summary of one workspace member in `project info`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ProjectMember {
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Manifest path relative to the workspace root.
    pub manifest_path: String,
    /// Primary Rust edition of the package targets.
    pub edition: String,
    /// True when the package is publishable (`publish` is not `false`).
    pub published: bool,
    /// Targets declared by the package.
    pub targets: Vec<Target>,
    /// Direct workspace member dependencies, sorted.
    pub workspace_dependencies: Vec<String>,
}

/// Output document for `cargo fallow project info`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ProjectInfoReport {
    /// Version of cargo-fallow.
    pub version: &'static str,
    /// Always `project-info`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Workspace root manifest path, relative to the workspace root.
    pub manifest_path: String,
    /// Workspace members, sorted by name.
    pub members: Vec<ProjectMember>,
    /// Keys configured under `[workspace.metadata.fallow]`, sorted.
    pub configured_sections: Vec<String>,
    /// Configured baseline path under `[workspace.metadata.fallow]`, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<String>,
}

/// Output document for `cargo fallow project boundaries`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ProjectBoundariesReport {
    /// Version of cargo-fallow.
    pub version: &'static str,
    /// Always `project-boundaries`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Total number of boundary rules across all rule kinds.
    pub total_rules: usize,
    /// Named package groups (`@group`).
    pub groups: BTreeMap<String, Vec<String>>,
    /// Crate dependency boundary rules.
    pub crates: Vec<CrateRule>,
    /// Module import boundary rules.
    pub modules: Vec<ModuleRule>,
    /// Source pattern boundary rules.
    pub sources: Vec<SourceRule>,
    /// Item use boundary rules.
    pub items: Vec<ItemRule>,
    /// Glob re-export boundary rules.
    pub reexports: Vec<ReexportRule>,
    /// `cfg` build boundary rules.
    pub cfg: Vec<CfgRule>,
}

/// Totals for `cargo fallow project suppressions`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ProjectSuppressionsSummary {
    /// Number of listed suppression comments.
    pub total: usize,
    /// Number of distinct files containing listed suppression comments.
    pub files: usize,
    /// Number of listed suppression comments without a `-- <reason>` explanation.
    pub without_reason: usize,
    /// Number of listed suppression comments targeting `security` without a reason.
    pub security_without_reason: usize,
    /// True when `--missing-reason` filtered the list.
    pub filtered_missing_reason: bool,
}

/// Output document for `cargo fallow project suppressions`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ProjectSuppressionsReport {
    /// Version of cargo-fallow.
    pub version: &'static str,
    /// Always `project-suppressions`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Summary counts.
    pub summary: ProjectSuppressionsSummary,
    /// Active suppression comments, sorted by path and line.
    pub suppressions: Vec<SuppressionEntry>,
}

/// Runs `cargo fallow project` and writes the output to stdout.
pub fn run(options: &Options) -> Result<u8, CliError> {
    let progress = Progress::new(options.quiet);
    let phase = progress.phase("Loading the workspace");
    let workspace = workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
    drop(phase);

    let text = match options.action {
        Action::Info => {
            let report = build_info(&workspace);
            match options.format {
                Format::Json => report_text(&report)?,
                _ => info_human(&report),
            }
        }
        Action::Boundaries => {
            let report = build_boundaries(&workspace)?;
            match options.format {
                Format::Json => report_text(&report)?,
                _ => boundaries_human(&report),
            }
        }
        Action::Suppressions { missing_reason } => {
            let report = build_suppressions(&workspace, missing_reason);
            match options.format {
                Format::Json => report_text(&report)?,
                _ => suppressions_human(&report),
            }
        }
    };
    console::write_report(&text).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn build_info(workspace: &Workspace) -> ProjectInfoReport {
    let members = workspace
        .members
        .iter()
        .filter(|member| !member.consumer)
        .map(|member| {
            let edition = member
                .targets
                .first()
                .map_or_else(|| "2021".to_owned(), |target| target.edition.clone());
            let mut workspace_dependencies: Vec<String> = member
                .links
                .iter()
                .filter(|link| link.workspace)
                .map(|link| link.package.clone())
                .collect();
            workspace_dependencies.sort();
            workspace_dependencies.dedup();
            ProjectMember {
                name: member.name.clone(),
                version: member.version.clone(),
                manifest_path: member.manifest_path.clone(),
                edition,
                published: member.published,
                targets: member.targets.clone(),
                workspace_dependencies,
            }
        })
        .collect();

    let fallow = workspace
        .metadata
        .get("fallow")
        .and_then(serde_json::Value::as_object);
    let mut configured_sections: Vec<String> =
        fallow.map_or_default(|table| table.keys().cloned().collect());
    configured_sections.sort();
    let baseline = fallow
        .and_then(|table| table.get("baseline"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    ProjectInfoReport {
        version: TOOL_VERSION,
        kind: "project-info",
        language: "rust",
        manifest_path: "Cargo.toml".to_owned(),
        members,
        configured_sections,
        baseline,
    }
}

fn build_boundaries(workspace: &Workspace) -> Result<ProjectBoundariesReport, CliError> {
    let config: Boundaries = config::section(workspace, "boundaries")?;
    let total_rules = config.crates.len()
        + config.modules.len()
        + config.sources.len()
        + config.items.len()
        + config.reexports.len()
        + config.cfg.len();
    Ok(ProjectBoundariesReport {
        version: TOOL_VERSION,
        kind: "project-boundaries",
        language: "rust",
        total_rules,
        groups: config.groups,
        crates: config.crates,
        modules: config.modules,
        sources: config.sources,
        items: config.items,
        reexports: config.reexports,
        cfg: config.cfg,
    })
}

fn build_suppressions(workspace: &Workspace, missing_reason: bool) -> ProjectSuppressionsReport {
    let mut suppressions = suppress::list_workspace(workspace);
    if missing_reason {
        suppressions.retain(|entry| !entry.reason_present);
    }
    let files = suppressions
        .iter()
        .map(|entry| entry.path.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    let without_reason = suppressions
        .iter()
        .filter(|entry| !entry.reason_present)
        .count();
    let security_without_reason = suppressions
        .iter()
        .filter(|entry| entry.security_without_reason)
        .count();
    ProjectSuppressionsReport {
        version: TOOL_VERSION,
        kind: "project-suppressions",
        language: "rust",
        summary: ProjectSuppressionsSummary {
            total: suppressions.len(),
            files,
            without_reason,
            security_without_reason,
            filtered_missing_reason: missing_reason,
        },
        suppressions,
    }
}

fn info_human(report: &ProjectInfoReport) -> String {
    let mut text = format!(
        "cargo fallow project info ({} {})\n",
        report.members.len(),
        if report.members.len() == 1 {
            "member"
        } else {
            "members"
        }
    );
    if !report.configured_sections.is_empty() {
        let _ = writeln!(
            text,
            "Configured sections: {}",
            report.configured_sections.join(", ")
        );
    }
    if let Some(baseline) = &report.baseline {
        let _ = writeln!(text, "Baseline: `{}`", printable(baseline));
    }
    text.push_str("\nMembers:\n");
    for member in &report.members {
        let publish = if member.published {
            "publishable"
        } else {
            "private"
        };
        let _ = writeln!(
            text,
            "  {} {} (edition {}, {}, {})",
            printable(&member.name),
            printable(&member.version),
            printable(&member.edition),
            publish,
            printable(&member.manifest_path)
        );
        if !member.workspace_dependencies.is_empty() {
            let _ = writeln!(
                text,
                "    workspace deps: {}",
                member.workspace_dependencies.join(", ")
            );
        }
    }
    text
}

fn boundaries_human(report: &ProjectBoundariesReport) -> String {
    let mut text = format!(
        "cargo fallow project boundaries ({} {})\n",
        report.total_rules,
        if report.total_rules == 1 {
            "rule"
        } else {
            "rules"
        }
    );
    if !report.groups.is_empty() {
        text.push_str("\nGroups:\n");
        for (name, members) in &report.groups {
            let _ = writeln!(text, "  @{}: {}", printable(name), members.join(", "));
        }
    }
    append_rule_list(&mut text, "Crate rules", &report.crates, format_crate_rule);
    append_rule_list(
        &mut text,
        "Module rules",
        &report.modules,
        format_module_rule,
    );
    append_rule_list(
        &mut text,
        "Source rules",
        &report.sources,
        format_source_rule,
    );
    append_rule_list(&mut text, "Item rules", &report.items, format_item_rule);
    append_rule_list(&mut text, "Re-export rules", &report.reexports, |rule| {
        format!(
            "{}: from [{}] deny [{}]",
            printable(&rule.rule),
            rule.from.join(", "),
            rule.deny.join(", ")
        )
    });
    append_rule_list(&mut text, "Cfg rules", &report.cfg, format_cfg_rule);
    text
}

fn format_crate_rule(rule: &CrateRule) -> String {
    let mut line = format!(
        "{}: from [{}] deny [{}]",
        printable(&rule.rule),
        rule.from.join(", "),
        rule.deny.join(", ")
    );
    if !rule.allow.is_empty() {
        let _ = write!(line, " allow [{}]", rule.allow.join(", "));
    }
    if let Some(kinds) = &rule.kinds {
        let labels: Vec<&str> = kinds
            .iter()
            .map(|kind| match kind {
                config::DependencyKind::Normal => "normal",
                config::DependencyKind::Dev => "dev",
                config::DependencyKind::Build => "build",
            })
            .collect();
        let _ = write!(line, " kinds [{}]", labels.join(", "));
    }
    line
}

fn format_module_rule(rule: &ModuleRule) -> String {
    let mut line = format!(
        "{} ({}): from [{}] deny [{}]",
        printable(&rule.rule),
        printable(&rule.package),
        rule.from.join(", "),
        rule.deny.join(", ")
    );
    if !rule.allow.is_empty() {
        let _ = write!(line, " allow [{}]", rule.allow.join(", "));
    }
    line
}

fn format_source_rule(rule: &SourceRule) -> String {
    let mut line = format!(
        "{}: paths [{}] deny [{}]",
        printable(&rule.rule),
        rule.paths.join(", "),
        rule.deny.join(", ")
    );
    if !rule.exclude.is_empty() {
        let _ = write!(line, " exclude [{}]", rule.exclude.join(", "));
    }
    if !rule.allow.is_empty() {
        let allowed: Vec<String> = rule
            .allow
            .iter()
            .map(|entry| format!("{} (max {})", printable(&entry.path), entry.max))
            .collect();
        let _ = write!(line, " allow [{}]", allowed.join(", "));
    }
    line
}

fn format_item_rule(rule: &ItemRule) -> String {
    let mut line = format!(
        "{}: from [{}] deny [{}]",
        printable(&rule.rule),
        rule.from.join(", "),
        rule.deny.join(", ")
    );
    if !rule.allow_via.is_empty() {
        let _ = write!(line, " allow-via [{}]", rule.allow_via.join(", "));
    }
    line
}

fn format_cfg_rule(rule: &CfgRule) -> String {
    let builds: Vec<String> = rule
        .builds
        .iter()
        .map(|opts| format!("[{}]", opts.join(", ")))
        .collect();
    format!("{}: builds {}", printable(&rule.rule), builds.join(", "))
}

fn append_rule_list<T>(
    out: &mut String,
    heading: &str,
    rules: &[T],
    format_rule: impl Fn(&T) -> String,
) {
    if rules.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{heading} ({}):", rules.len());
    for rule in rules {
        let _ = writeln!(out, "  {}", format_rule(rule));
    }
}

fn suppressions_human(report: &ProjectSuppressionsReport) -> String {
    let summary = &report.summary;
    let mut text = format!(
        "cargo fallow project suppressions ({} in {} {}, {} without reason, {} security without reason)\n",
        summary.total,
        summary.files,
        if summary.files == 1 { "file" } else { "files" },
        summary.without_reason,
        summary.security_without_reason
    );
    if report.suppressions.is_empty() {
        text.push_str("  no matching suppression comments\n");
        return text;
    }
    for entry in &report.suppressions {
        let scope = match entry.scope {
            SuppressionScope::Line => "line",
            SuppressionScope::File => "file",
        };
        let kinds = if entry.kinds.is_empty() {
            "blanket".to_owned()
        } else {
            entry.kinds.join(", ")
        };
        let reason = entry
            .reason
            .as_deref()
            .map_or_else(|| "missing reason".to_owned(), |text| format!("-- {text}"));
        let flag = if entry.security_without_reason {
            " [security-without-reason]"
        } else {
            ""
        };
        let _ = writeln!(
            text,
            "  {}:{} [{}] {} ({}){}",
            printable(&entry.path),
            entry.line,
            scope,
            printable(&kinds),
            printable(&reason),
            flag
        );
    }
    text
}
