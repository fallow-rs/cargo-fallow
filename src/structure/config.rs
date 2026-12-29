//! The configuration of the structure checks.
//!
//! The configuration is in the root `Cargo.toml`, in one table for each check:
//!
//! ```toml
//! [workspace.metadata.fallow.boundaries]
//! [workspace.metadata.fallow.health]
//! [workspace.metadata.fallow.duplication]
//! ```
//!
//! Cargo already parses the manifest, so `cargo metadata` gives the tables as
//! JSON and the tool needs no TOML parser. Each check reads only its own table,
//! so another check can add a table under `fallow` without a change here. An
//! unknown key in a table of this module is an error, because a misspelled
//! limit must not pass without notice.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};

use crate::error::{CliError, ErrorCode};
use crate::workspace::Workspace;

/// The key of the tool under `[workspace.metadata]`.
const ROOT_KEY: &str = "fallow";

/// Reads the table `[workspace.metadata.fallow.<key>]`, or the default when the
/// table is not there.
pub fn section<T: DeserializeOwned + Default>(
    workspace: &Workspace,
    key: &str,
) -> Result<T, CliError> {
    let Some(value) = workspace
        .metadata
        .get(ROOT_KEY)
        .and_then(|root| root.get(key))
    else {
        return Ok(T::default());
    };
    serde_json::from_value(value.clone()).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidConfig,
            format!("`[workspace.metadata.{ROOT_KEY}.{key}]` is not valid: {err}"),
        )
        .with_help("Correct the table in the root Cargo.toml.")
    })
}

/// Rejects removed v3/0.8 configuration tables with migration guidance.
pub fn reject_removed_table(
    workspace: &Workspace,
    old_key: &str,
    new_key: &str,
) -> Result<(), CliError> {
    let present = workspace
        .metadata
        .get(ROOT_KEY)
        .and_then(|root| root.get(old_key))
        .is_some();
    if present {
        return Err(CliError::new(
            ErrorCode::InvalidConfig,
            format!(
                "`[workspace.metadata.{ROOT_KEY}.{old_key}]` was replaced by `[workspace.metadata.{ROOT_KEY}.{new_key}]`"
            ),
        )
        .with_help(format!(
            "Move the keys to `[workspace.metadata.{ROOT_KEY}.{new_key}]` in the root Cargo.toml."
        )));
    }
    Ok(())
}

/// Reads `[workspace.metadata.fallow.health]` and rejects legacy `size` and
/// `complexity` tables.
pub fn health_section(workspace: &Workspace) -> Result<HealthConfig, CliError> {
    reject_removed_table(workspace, "complexity", "health")?;
    reject_removed_table(workspace, "size", "health")?;
    let config: HealthConfig = section(workspace, "health")?;
    config.validate()?;
    Ok(config)
}

/// Reads `[workspace.metadata.fallow.duplication]` and rejects the legacy
/// `dupes` table.
pub fn duplication_section(workspace: &Workspace) -> Result<Duplication, CliError> {
    reject_removed_table(workspace, "dupes", "duplication")?;
    let config: Duplication = section(workspace, "duplication")?;
    config.validate()?;
    Ok(config)
}

/// `[workspace.metadata.fallow.boundaries]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Boundaries {
    /// Named sets of package names. A rule names a set as `@name`.
    pub groups: BTreeMap<String, Vec<String>>,
    /// The rules on the dependencies between workspace packages.
    pub crates: Vec<CrateRule>,
    /// The rules on code patterns in source folders.
    pub sources: Vec<SourceRule>,
    /// The rules on paths between the modules of one package.
    pub modules: Vec<ModuleRule>,
    /// The rules on the items that code may use, with resolved paths.
    pub items: Vec<ItemRule>,
    /// The rules on `pub use <path>::*` re-exports.
    pub reexports: Vec<ReexportRule>,
    /// The rules on paths between the code and the items of each `cfg` build.
    pub cfg: Vec<CfgRule>,
}

/// A rule that checks each path of the code in a set of `cfg` builds.
#[derive(Debug, Clone, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CfgRule {
    /// The rule name in the findings.
    pub rule: String,
    /// The builds. A build is the list of the `cfg` options that are on, for
    /// example `["test", "miri"]` or `["feature = \"x\""]`. An option that
    /// a build of the rule names, but that this build does not name, is off.
    /// Each other option is unknown.
    pub builds: Vec<Vec<String>>,
    /// The message, with `{path}`, `{item}` and `{build}` as placeholders.
    #[serde(default)]
    pub message: Option<String>,
}

/// A rule on the workspace items that the code of some packages must not use.
#[derive(Debug, Clone, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ItemRule {
    /// The rule name in the findings.
    pub rule: String,
    /// The packages that the rule checks: names, `@group` or `*`.
    pub from: Vec<String>,
    /// The items that they must not use, as `crate_name::module::item`. A
    /// module or a type includes its items.
    pub deny: Vec<String>,
    /// The modules or items that a use can go through to stay allowed, for
    /// example a session module that re-exports a denied function.
    #[serde(default)]
    pub allow_via: Vec<String>,
    /// The message, with `{from}` and `{to}` as placeholders.
    #[serde(default)]
    pub message: Option<String>,
}

/// A rule on the glob re-exports of some packages.
#[derive(Debug, Clone, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ReexportRule {
    /// The rule name in the findings.
    pub rule: String,
    /// The packages that the rule checks: names, `@group` or `*`.
    pub from: Vec<String>,
    /// The crates or modules that a `pub use <path>::*` must not read, as
    /// `crate_name` or `crate_name::module`. A module includes its child
    /// modules.
    pub deny: Vec<String>,
    /// The message, with `{from}` and `{to}` as placeholders.
    #[serde(default)]
    pub message: Option<String>,
}

/// The section of `Cargo.toml` that a crate rule checks.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Deserialize,
    serde::Serialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum DependencyKind {
    /// `[dependencies]`.
    Normal,
    /// `[dev-dependencies]`.
    Dev,
    /// `[build-dependencies]`.
    Build,
}

/// A rule on the dependencies between workspace packages.
#[derive(Debug, Clone, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CrateRule {
    /// The rule name in the findings.
    pub rule: String,
    /// The packages that the rule checks: names, `@group` or `*`.
    pub from: Vec<String>,
    /// The workspace packages that they must not depend on: names, `@group` or
    /// `*` for each workspace package.
    pub deny: Vec<String>,
    /// The packages that `deny` names but that stay allowed.
    #[serde(default)]
    pub allow: Vec<String>,
    /// The sections that the rule checks. The default is all three.
    #[serde(default)]
    pub kinds: Option<Vec<DependencyKind>>,
    /// The message, with `{from}` and `{to}` as placeholders.
    #[serde(default)]
    pub message: Option<String>,
}

/// A rule that keeps code patterns out of source folders.
#[derive(Debug, Clone, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SourceRule {
    /// The rule name in the findings.
    pub rule: String,
    /// The folders and files that the rule checks, relative to the workspace root.
    pub paths: Vec<String>,
    /// The folders and files that the rule does not check.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// The patterns. A pattern is Rust code. It matches the same token sequence;
    /// whitespace and comments do not count.
    pub deny: Vec<String>,
    /// How a pattern matches. The default is `tokens`.
    #[serde(default, rename = "match")]
    pub matching: Matching,
    /// The package that owns the code, for the message.
    #[serde(default)]
    pub owner: Option<String>,
    /// The message, with `{path}`, `{pattern}` and `{owner}` as placeholders.
    #[serde(default)]
    pub message: Option<String>,
    /// The code that the rule reads. The default is `all`.
    #[serde(default)]
    pub scope: SourceScope,
    /// The files that can hold matches, each up to its count.
    #[serde(default)]
    pub allow: Vec<AllowedFile>,
}

/// The code that a source rule reads.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SourceScope {
    /// All the code of each file.
    #[default]
    All,
    /// Production code only: the rule skips the files of test targets, the
    /// files below a test module and the items with a test attribute.
    Production,
}

/// A file that a source rule allows, up to `max` matches.
#[derive(Debug, Clone, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AllowedFile {
    /// The file, relative to the workspace root.
    pub path: String,
    /// The most matches of all patterns of the rule in the file. A file
    /// with fewer matches is a finding, so the count stays exact.
    pub max: u32,
    /// The patterns that the file must contain, with the matching and the
    /// scope of the rule.
    #[serde(default)]
    pub require: Vec<String>,
}

/// How a source pattern matches.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Matching {
    /// The same token sequence. Whitespace and comments do not count, and a
    /// pattern in a string or a comment does not match.
    #[default]
    Tokens,
    /// The same text, anywhere in the file, also in comments and strings.
    Text,
}

/// A rule on the paths between the modules of one package.
#[derive(Debug, Clone, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ModuleRule {
    /// The rule name in the findings.
    pub rule: String,
    /// The package. The rule checks each target of the package.
    pub package: String,
    /// The modules that the rule checks, as `crate::a::b`. A module includes
    /// its child modules.
    pub from: Vec<String>,
    /// The modules that they must not use, as `crate::a::b`.
    pub deny: Vec<String>,
    /// The modules that `deny` names but that stay allowed.
    #[serde(default)]
    pub allow: Vec<String>,
    /// The message, with `{from}` and `{to}` as placeholders.
    #[serde(default)]
    pub message: Option<String>,
}

/// `[workspace.metadata.fallow.health]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct HealthConfig {
    /// A function over this cyclomatic complexity is a finding.
    pub max_cyclomatic: u32,
    /// A function over this cognitive complexity is a finding.
    pub max_cognitive: u32,
    /// With `--coverage`, a function with a CRAP score at or over this value
    /// is a finding. The value 0 turns the CRAP check off.
    pub max_crap: f64,
    /// How the `max-cyclomatic` limit counts the cyclomatic complexity.
    pub cyclomatic_policy: CyclomaticPolicy,
    /// A file over this line count must not grow.
    pub max_file_lines: u32,
    /// A function over this line count is a hotspot.
    #[serde(alias = "max-unit-size")]
    pub max_function_lines: u32,
    /// The folders and files that the health check skips.
    pub exclude: Vec<String>,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            max_cyclomatic: 20,
            max_cognitive: 15,
            max_crap: 30.0,
            cyclomatic_policy: CyclomaticPolicy::Standard,
            max_file_lines: 2000,
            max_function_lines: 60,
            exclude: Vec::new(),
        }
    }
}

impl HealthConfig {
    /// Stops a run with a CRAP limit that is not a finite value of 0 or more.
    pub fn validate(&self) -> Result<(), CliError> {
        if self.max_crap.is_finite() && self.max_crap >= 0.0 {
            return Ok(());
        }
        Err(CliError::new(
            ErrorCode::InvalidConfig,
            format!(
                "`[workspace.metadata.{ROOT_KEY}.health]` is not valid: `max-crap` is {}, but it must be 0 or more",
                self.max_crap
            ),
        )
        .with_help("Set `max-crap` to a number, for example 30. The value 0 turns the CRAP check off."))
    }

    /// The size settings derived from `[workspace.metadata.fallow.health]`.
    pub fn to_size(&self) -> Size {
        Size {
            max_file_lines: self.max_file_lines,
            max_function_lines: self.max_function_lines,
            exclude: self.exclude.clone(),
        }
    }

    /// The complexity settings derived from `[workspace.metadata.fallow.health]`.
    pub fn to_complexity(&self) -> Complexity {
        Complexity {
            max_cyclomatic: self.max_cyclomatic,
            max_cognitive: self.max_cognitive,
            max_crap: self.max_crap,
            cyclomatic_policy: self.cyclomatic_policy,
            exclude: self.exclude.clone(),
        }
    }
}

/// The size settings of `health`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Size {
    /// A file over this line count must not grow.
    pub max_file_lines: u32,
    /// A function over this line count is a hotspot.
    pub max_function_lines: u32,
    /// The folders and files that the check skips.
    pub exclude: Vec<String>,
}

impl Default for Size {
    fn default() -> Self {
        Self {
            max_file_lines: 2000,
            max_function_lines: 60,
            exclude: Vec::new(),
        }
    }
}

/// The complexity settings of `health`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Complexity {
    /// A function over this cyclomatic complexity is a finding.
    pub max_cyclomatic: u32,
    /// A function over this cognitive complexity is a finding.
    pub max_cognitive: u32,
    /// With `--coverage`, a function with a CRAP score at or over this value
    /// is a finding. The value 0 turns the CRAP check off.
    pub max_crap: f64,
    /// How the `max-cyclomatic` limit counts the cyclomatic complexity.
    pub cyclomatic_policy: CyclomaticPolicy,
    /// The folders and files that the check skips.
    pub exclude: Vec<String>,
}

impl Default for Complexity {
    fn default() -> Self {
        Self {
            max_cyclomatic: 20,
            max_cognitive: 15,
            max_crap: 30.0,
            cyclomatic_policy: CyclomaticPolicy::Standard,
            exclude: Vec::new(),
        }
    }
}

impl Complexity {
    /// Stops a run with a CRAP limit that is not a finite value of 0 or more.
    pub fn validate(&self) -> Result<(), CliError> {
        if self.max_crap.is_finite() && self.max_crap >= 0.0 {
            return Ok(());
        }
        Err(CliError::new(
            ErrorCode::InvalidConfig,
            format!(
                "`[workspace.metadata.{ROOT_KEY}.health]` is not valid: `max-crap` is {}, but it must be 0 or more",
                self.max_crap
            ),
        )
        .with_help("Set `max-crap` to a number, for example 30. The value 0 turns the CRAP check off."))
    }
}

/// How the `max-cyclomatic` limit counts the cyclomatic complexity. The health
/// score always uses the standard count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CyclomaticPolicy {
    /// Each decision adds 1: each `match` arm whose pattern is not `_` too.
    #[default]
    Standard,
    /// A flat `match` adds at most 1. A `match` is flat when no arm has a
    /// guard and no arm has a decision, also no nested `match`.
    FlatMatch,
}

/// Replacement hint for a v3 duplication mode name removed in v4.
pub fn removed_v3_mode_replacement(mode: &str) -> Option<&'static str> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "strict" | "mild" => Some("exact"),
        "weak" => Some("exact with ignore-string-values = true"),
        "semantic" => Some("loose"),
        _ => None,
    }
}

/// The token normalization of the clone search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Compare tokens with their names and literals intact.
    #[default]
    Exact,
    /// Allow consistent local variable renames while preserving API names and
    /// literals.
    Structural,
    /// Normalize all identifiers, lifetimes, strings and numeric literals.
    Loose,
}

impl Mode {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Structural => "structural",
            Self::Loose => "loose",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Mode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "exact" => Ok(Self::Exact),
            "structural" => Ok(Self::Structural),
            "loose" => Ok(Self::Loose),
            other => {
                if let Some(replacement) = removed_v3_mode_replacement(other) {
                    Err(format!(
                        "duplication mode `{other}` was removed in v4. Use `{replacement}`."
                    ))
                } else {
                    Err(format!(
                        "unknown duplication mode `{other}`; use `exact`, `structural`, or `loose`"
                    ))
                }
            }
        }
    }
}

impl<'de> Deserialize<'de> for Mode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        raw.parse::<Self>().map_err(serde::de::Error::custom)
    }
}

/// `[workspace.metadata.fallow.duplication]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Duplication {
    /// The token normalization.
    pub mode: Mode,
    /// The smallest clone, in tokens.
    pub min_tokens: u32,
    /// The smallest clone, in lines.
    pub min_lines: u32,
    /// The smallest number of instances of a clone group.
    pub min_occurrences: u32,
    /// The largest duplicated line percentage (0 to 100). `None` turns the
    /// threshold gate off; `0.0` permits no duplication.
    pub threshold: Option<f64>,
    /// Skip a clone group when all instances are in one folder.
    pub skip_local: bool,
    /// Leave `use` items and `extern crate` items out of the token streams.
    pub ignore_imports: bool,
    /// Blind string and character literal values in `exact` and `structural`
    /// modes.
    pub ignore_string_values: bool,
    /// Leave out test code: test targets, test modules
    /// and items with a test attribute.
    pub production: bool,
    /// The folders and files that the check skips.
    pub exclude: Vec<String>,
}

impl Default for Duplication {
    fn default() -> Self {
        Self {
            mode: Mode::Exact,
            min_tokens: 50,
            min_lines: 5,
            min_occurrences: 2,
            threshold: None,
            skip_local: false,
            ignore_imports: true,
            ignore_string_values: false,
            production: false,
            exclude: Vec::new(),
        }
    }
}

impl Duplication {
    /// Stops a run with a threshold that is not a finite value between 0 and 100.
    pub fn validate(&self) -> Result<(), CliError> {
        let Some(threshold) = self.threshold else {
            return Ok(());
        };
        if threshold.is_finite() && (0.0..=100.0).contains(&threshold) {
            return Ok(());
        }
        Err(CliError::new(
            ErrorCode::InvalidConfig,
            format!(
                "`[workspace.metadata.{ROOT_KEY}.duplication]` is not valid: `threshold` is {threshold}, but it must be between 0 and 100"
            ),
        )
        .with_help(
            "Set `threshold` to a finite number between 0 and 100, or omit it to turn the threshold gate off.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn workspace(metadata: serde_json::Value) -> Workspace {
        Workspace {
            root: "/w".into(),
            target_dir: "/w/target".into(),
            members: Vec::new(),
            metadata,
        }
    }

    #[test]
    fn a_missing_table_gives_the_defaults() {
        let health = health_section(&workspace(serde_json::Value::Null)).unwrap_or_default();
        assert_eq!(health.max_file_lines, 2000);
        let other = workspace(json!({ "fallow": { "unused-dependencies": { "x": 1 } } }));
        let health = health_section(&other).unwrap_or_default();
        assert_eq!(health.max_function_lines, 60);
    }

    #[test]
    fn a_table_overrides_the_defaults_in_kebab_case() {
        let ws = workspace(
            json!({ "fallow": { "health": { "max-file-lines": 10, "max-unit-size": 40 } } }),
        );
        let health = health_section(&ws).unwrap_or_default();
        assert_eq!((health.max_file_lines, health.max_function_lines), (10, 40));
    }

    #[test]
    fn an_unknown_key_is_an_invalid_config_error() {
        let ws = workspace(json!({ "fallow": { "health": { "max-lines": 10 } } }));
        let Err(err) = health_section(&ws) else {
            panic!("an unknown key is an error");
        };
        assert_eq!(err.code, ErrorCode::InvalidConfig);
        assert!(err.message.contains("max-lines"), "{}", err.message);

        let dupes_ws = workspace(json!({ "fallow": { "duplication": { "min-token": 30 } } }));
        let Err(err) = duplication_section(&dupes_ws) else {
            panic!("an unknown duplication key is an error");
        };
        assert_eq!(err.code, ErrorCode::InvalidConfig);
        assert!(err.message.contains("min-token"), "{}", err.message);
    }

    #[test]
    fn removed_legacy_tables_and_v3_modes_report_replacements() {
        let legacy_dupes = workspace(json!({ "fallow": { "dupes": { "min-tokens": 30 } } }));
        let Err(err) = duplication_section(&legacy_dupes) else {
            panic!("legacy dupes table must fail");
        };
        assert_eq!(err.code, ErrorCode::InvalidConfig);
        assert!(err.message.contains("duplication"), "{}", err.message);

        for (old, expected) in [
            ("strict", "exact"),
            ("mild", "exact"),
            ("weak", "ignore-string-values"),
            ("semantic", "loose"),
        ] {
            let Err(err) = old.parse::<Mode>() else {
                panic!("expected `{old}` to fail parsing as a v4 duplication mode");
            };
            assert!(err.contains(expected), "{old}: {err}");
        }
    }

    #[test]
    fn duplication_threshold_must_be_finite_and_between_zero_and_hundred() {
        for valid in [None, Some(0.0), Some(0.5), Some(100.0)] {
            let settings = Duplication {
                threshold: valid,
                ..Duplication::default()
            };
            assert!(settings.validate().is_ok(), "{valid:?}");
        }
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1, 100.1] {
            let settings = Duplication {
                threshold: Some(invalid),
                ..Duplication::default()
            };
            let Err(err) = settings.validate() else {
                panic!("{invalid} must fail validation");
            };
            assert_eq!(err.code, ErrorCode::InvalidConfig);
        }
    }
}
