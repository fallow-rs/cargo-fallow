//! The `config` command: inspect effective configuration and prune stale
//! baseline entries.

mod cache;
mod prune;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use fallow_report_protocol::exit_code::EXIT_OK;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::console::{self, Progress, printable};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::report::TOOL_VERSION;
use crate::rules::{Level, Rules};
use crate::section::report_text;
use crate::structure::config::{self as structure_config, CyclomaticPolicy};
use crate::visibility::FindingKind;
use crate::workspace::{self, Workspace};

pub use cache::CacheAction;
#[cfg(test)]
pub use cache::ConfigCacheReport;
pub use prune::BaselinePruneOptions;
#[cfg(test)]
pub use prune::BaselinePruneReport;

/// The selected `config` subcommand.
#[derive(Debug, Clone)]
pub enum Action {
    /// Show `[workspace.metadata.fallow]` and optional resolved rule severities.
    Show {
        /// Include effective severities for every rule and resolved defaults.
        resolved: bool,
    },
    /// Prune stale entries from a baseline file.
    BaselinesPrune(BaselinePruneOptions),
    /// Inspect, prune, or clear the audit base-commit cache.
    Cache(CacheAction),
}

/// Options for running `cargo fallow config`.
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
    /// Which subcommand to run.
    pub action: Action,
}

/// Output document for `cargo fallow config show`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigShowReport {
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `config-show`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Workspace root manifest path, relative to the workspace root.
    pub manifest_path: String,
    /// True when `[workspace.metadata.fallow]` is present in the manifest.
    pub configured: bool,
    /// Configured baseline path under `[workspace.metadata.fallow]`, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<String>,
    /// True when `--resolved` was requested.
    pub resolved: bool,
    /// Raw or resolved `[workspace.metadata.fallow]` configuration table.
    pub settings: Value,
    /// Effective severity (`error`, `warn`, or `off`) of each rule when `--resolved` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<BTreeMap<String, String>>,
}

/// Runs `cargo fallow config` and writes the report to stdout.
pub fn run(options: &Options) -> Result<u8, CliError> {
    match &options.action {
        Action::Show { resolved } => run_show(options, *resolved),
        Action::BaselinesPrune(prune_options) => prune::run(options, prune_options),
        Action::Cache(cache_action) => cache::run(options, cache_action),
    }
}

fn run_show(options: &Options, resolved: bool) -> Result<u8, CliError> {
    let progress = Progress::new(options.quiet);
    let phase = progress.phase("Loading the workspace");
    let workspace = workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
    drop(phase);

    let report = build_show(&workspace, resolved)?;
    let text = match options.format {
        Format::Json => report_text(&report)?,
        _ => show_human(&report),
    };
    console::write_report(&text).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn build_show(workspace: &Workspace, resolved: bool) -> Result<ConfigShowReport, CliError> {
    let raw_fallow = workspace.metadata.get("fallow");
    let configured = raw_fallow.is_some();

    if let Some(root) = raw_fallow
        && !root.is_object()
    {
        return Err(CliError::new(
            ErrorCode::InvalidConfig,
            "`[workspace.metadata.fallow]` must be a table",
        )
        .with_help(
            "Define `[workspace.metadata.fallow]` as a TOML table in the root Cargo.toml.",
        ));
    }

    let baseline = match raw_fallow.and_then(|root| root.get("baseline")) {
        None => None,
        Some(Value::String(path)) => Some(path.clone()),
        Some(_) => {
            return Err(CliError::new(
                ErrorCode::InvalidConfig,
                "`baseline` in `[workspace.metadata.fallow]` must be a string",
            )
            .with_help("Set `baseline = \"fallow-baseline.json\"` in the root Cargo.toml."));
        }
    };

    // Validate all supported sections using the existing loaders.
    let boundary_rules = crate::scope::boundary_rules_of(workspace);
    let rules_table = Rules::load(workspace, &boundary_rules)?;
    let files: crate::files::Settings = structure_config::section(workspace, "files")?;
    let health = structure_config::health_section(workspace)?;
    let duplication = structure_config::duplication_section(workspace)?;
    let boundaries: structure_config::Boundaries =
        structure_config::section(workspace, "boundaries")?;
    let _validated_boundaries = crate::structure::boundaries::settings(workspace)?;
    let visibility = crate::visibility::config::resolve(
        workspace,
        &crate::visibility::config::VisibilityOptions::table_only(),
    )?;
    let _watch = crate::watch::inputs::ignore_patterns(workspace)?;

    let (settings, rules) = if resolved {
        let effective_rules = resolve_rule_severities(&rules_table, &boundaries, &visibility);
        let resolved_settings = build_resolved_settings(&ResolvedSections {
            raw_fallow,
            baseline: baseline.as_deref(),
            files: &files,
            health: &health,
            duplication: &duplication,
            visibility: &visibility,
            effective_rules: &effective_rules,
        });
        (resolved_settings, Some(effective_rules))
    } else {
        let raw = raw_fallow.cloned().unwrap_or_else(|| json!({}));
        (raw, None)
    };

    Ok(ConfigShowReport {
        schema_version: 1,
        version: TOOL_VERSION,
        kind: "config-show",
        language: "rust",
        manifest_path: "Cargo.toml".to_owned(),
        configured,
        baseline,
        resolved,
        settings,
        rules,
    })
}

fn level_str(level: Level) -> &'static str {
    match level {
        Level::Error => "error",
        Level::Warn => "warn",
        Level::Off => "off",
    }
}

fn resolve_rule_severities(
    rules_table: &Rules,
    boundaries: &structure_config::Boundaries,
    visibility: &crate::visibility::config::VisibilityOptions,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for rule in crate::registry::RULES {
        let level = if rule.check == "visibility"
            && !visibility.kinds.is_empty()
            && !visibility.kinds.iter().any(|kind| kind.label() == rule.id)
        {
            "off"
        } else if rule.check == "boundaries" && rule.id != "boundaries" {
            rules_table
                .level(&[rule.id, "boundaries"])
                .map_or_else(|| rule.level.as_str(), level_str)
        } else {
            match rules_table.level(&[rule.id]) {
                Some(configured) => level_str(configured),
                None if rule.preview => "off",
                None => rule.level.as_str(),
            }
        };
        map.insert(rule.id.to_owned(), level.to_owned());
    }
    for (name, kind) in custom_boundary_rules(boundaries) {
        let level = rules_table
            .level(&[name, kind, "boundaries"])
            .map_or("error", level_str);
        map.insert(name.replace('_', "-"), level.to_owned());
    }
    map
}

fn custom_boundary_rules(boundaries: &structure_config::Boundaries) -> Vec<(&str, &'static str)> {
    let mut out = Vec::new();
    for rule in &boundaries.crates {
        out.push((rule.rule.as_str(), "crate-dependency"));
    }
    for rule in &boundaries.modules {
        out.push((rule.rule.as_str(), "module-path"));
    }
    for rule in &boundaries.sources {
        out.push((rule.rule.as_str(), "source-pattern"));
    }
    for rule in &boundaries.items {
        out.push((rule.rule.as_str(), "item-path"));
    }
    for rule in &boundaries.reexports {
        out.push((rule.rule.as_str(), "glob-reexport"));
    }
    for rule in &boundaries.cfg {
        out.push((rule.rule.as_str(), "cfg-path"));
    }
    out
}

struct ResolvedSections<'a> {
    raw_fallow: Option<&'a Value>,
    baseline: Option<&'a str>,
    files: &'a crate::files::Settings,
    health: &'a structure_config::HealthConfig,
    duplication: &'a structure_config::Duplication,
    visibility: &'a crate::visibility::config::VisibilityOptions,
    effective_rules: &'a BTreeMap<String, String>,
}

fn build_resolved_settings(sections: &ResolvedSections<'_>) -> Value {
    let ResolvedSections {
        raw_fallow,
        baseline,
        files,
        health,
        duplication,
        visibility,
        effective_rules,
    } = *sections;
    let mut root = Map::new();
    if let Some(path) = baseline {
        root.insert("baseline".to_owned(), Value::String(path.to_owned()));
    }
    root.insert(
        "rules".to_owned(),
        serde_json::to_value(effective_rules).unwrap_or_else(|_| json!({})),
    );
    root.insert("files".to_owned(), json!({ "exclude": files.exclude }));
    let size = health.to_size();
    let complexity = health.to_complexity();
    let cyclomatic_policy = match complexity.cyclomatic_policy {
        CyclomaticPolicy::Standard => "standard",
        CyclomaticPolicy::FlatMatch => "flat-match",
    };
    root.insert(
        "health".to_owned(),
        json!({
            "max-file-lines": size.max_file_lines,
            "max-function-lines": size.max_function_lines,
            "max-cyclomatic": complexity.max_cyclomatic,
            "max-cognitive": complexity.max_cognitive,
            "max-crap": complexity.max_crap,
            "cyclomatic-policy": cyclomatic_policy,
            "exclude": health.exclude,
        }),
    );
    root.insert(
        "duplication".to_owned(),
        json!({
            "mode": duplication.mode.as_str(),
            "min-tokens": duplication.min_tokens,
            "min-lines": duplication.min_lines,
            "min-occurrences": duplication.min_occurrences,
            "skip-local": duplication.skip_local,
            "ignore-imports": duplication.ignore_imports,
            "ignore-string-values": duplication.ignore_string_values,
            "threshold": duplication.threshold,
            "production": duplication.production,
            "exclude": duplication.exclude,
        }),
    );
    let production_bins: Vec<String> = visibility
        .production
        .iter()
        .map(|(pkg, bin)| format!("{pkg}:{bin}"))
        .collect();
    let visibility_kinds: Vec<&str> = if visibility.kinds.is_empty() {
        FindingKind::ALL.iter().map(|kind| kind.label()).collect()
    } else {
        visibility.kinds.iter().map(|kind| kind.label()).collect()
    };
    root.insert(
        "visibility".to_owned(),
        json!({
            "production": production_bins,
            "exclude-crates": visibility.exclude,
            "public-crates": visibility.public,
            "consumers": visibility.consumers,
            "uniform-fields": visibility.uniform_fields,
            "kinds": visibility_kinds,
        }),
    );
    for section in ["deps", "boundaries", "watch"] {
        if let Some(value) = raw_fallow.and_then(|table| table.get(section)) {
            root.insert(section.to_owned(), value.clone());
        }
    }
    Value::Object(root)
}

fn show_human(report: &ConfigShowReport) -> String {
    let mut text = format!(
        "cargo fallow config show ({}, {})\n",
        printable(&report.manifest_path),
        if report.configured {
            "configured"
        } else {
            "defaults"
        }
    );
    if let Some(baseline) = &report.baseline {
        let _ = writeln!(text, "Baseline: `{}`", printable(baseline));
    }
    if let Some(rules) = &report.rules {
        let _ = writeln!(text, "\nEffective rule severities ({}):", rules.len());
        for (rule, level) in rules {
            let _ = writeln!(text, "  {rule}: {level}");
        }
    } else if let Some(table) = report.settings.as_object() {
        if table.is_empty() {
            text.push_str("No `[workspace.metadata.fallow]` table configured; using defaults.\n");
        } else {
            let keys: Vec<&str> = table.keys().map(String::as_str).collect();
            let _ = writeln!(text, "Configured sections: {}", keys.join(", "));
        }
    }
    text
}
