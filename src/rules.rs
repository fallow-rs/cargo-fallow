//! The severity of each rule: `[workspace.metadata.fallow.rules]`.
//!
//! A team sets a rule to `error`, `warn` or `off`. `warning` is an alias of
//! `warn`. An `off` rule gives no finding. An `error` rule counts for the gate
//! of its check, and a `warn` rule does not. A rule that the table does not
//! name keeps its own severity and gate.
//!
//! ```toml
//! [workspace.metadata.fallow.rules]
//! unused-optional-dependency = "error"
//! dead-public = "warn"
//! code-duplication = "off"
//! ```

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::error::{CliError, ErrorCode};
use crate::finding::{Finding, Severity};
use crate::workspace::Workspace;

/// The command surface that accepts `--only-rules` and `--skip-rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleSurface {
    /// `dead-code`: unused dependencies, unused files and visibility rules.
    DeadCode,
    /// `architecture`: boundary rules.
    Architecture,
    /// `health`: complexity and size rules.
    Health,
    /// `duplication`: clone rules.
    Duplication,
    /// `security`: the categories of security candidates.
    Security,
    /// `flags`: the flag rules.
    Flags,
}

/// Rule group expansions accepted by `--only-rules` and `--skip-rules`.
const RULE_GROUPS: &[(&str, RuleSurface, &[&str])] = &[
    (
        "unused-deps",
        RuleSurface::DeadCode,
        &[
            "unused-dependency",
            "unused-dev-dependency",
            "unused-build-dependency",
            "unused-workspace-dependency",
            "unused-optional-dependency",
            "feature-only-dependency",
            "unused-feature",
            "feature-unification-drift",
            "redundant-ignore",
        ],
    ),
    (
        "misplaced-deps",
        RuleSurface::DeadCode,
        &["misplaced-dependency"],
    ),
    (
        "deps",
        RuleSurface::DeadCode,
        &[
            "unused-dependency",
            "unused-dev-dependency",
            "unused-build-dependency",
            "unused-workspace-dependency",
            "misplaced-dependency",
            "unused-optional-dependency",
            "feature-only-dependency",
            "unused-feature",
            "feature-unification-drift",
            "redundant-ignore",
        ],
    ),
    ("files", RuleSurface::DeadCode, &["unused-file"]),
    (
        "visibility",
        RuleSurface::DeadCode,
        &[
            "dead-public",
            "unnecessary-public",
            "unnecessary-restricted-visibility",
        ],
    ),
    (
        "boundaries",
        RuleSurface::Architecture,
        &[
            "crate-dependency",
            "source-pattern",
            "module-path",
            "item-path",
            "glob-reexport",
            "cfg-path",
            "allow-entry",
        ],
    ),
    (
        "complexity",
        RuleSurface::Health,
        &["complexity", "complexity-crap"],
    ),
    (
        "size",
        RuleSurface::Health,
        &["grown-file", "new-large-file"],
    ),
    (
        "coverage-gaps",
        RuleSurface::Health,
        &["untested-file", "untested-export"],
    ),
];

impl RuleSurface {
    /// The CLI subcommand name of this surface.
    pub const fn command(self) -> &'static str {
        match self {
            Self::DeadCode => "dead-code",
            Self::Architecture => "architecture",
            Self::Health => "health",
            Self::Duplication => "duplication",
            Self::Security => "security",
            Self::Flags => "flags",
        }
    }

    /// True when the check belongs to this surface.
    pub fn owns_check(self, check: &str) -> bool {
        match self {
            Self::DeadCode => matches!(check, "deps" | "files" | "visibility"),
            Self::Architecture => matches!(check, "boundaries"),
            Self::Health => matches!(check, "size" | "complexity" | "coverage-gaps"),
            Self::Duplication => matches!(check, "duplication"),
            Self::Security => matches!(check, "security"),
            Self::Flags => matches!(check, "flags"),
        }
    }

    /// Valid group and rule names accepted by this surface.
    pub fn valid_names(self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = RULE_GROUPS
            .iter()
            .filter(|(_, surface, _)| *surface == self)
            .map(|(name, _, _)| *name)
            .collect();
        names.push("suppressions");
        for rule in crate::registry::RULES {
            if self.owns_check(rule.check) && rule.id != "boundaries" {
                names.push(rule.id);
            }
        }
        names.push(crate::suppress::STALE_RULE);
        names
    }

    /// Expands one group or rule name on this surface, if known.
    fn expand(self, token: &str) -> Option<Vec<&'static str>> {
        if token == "suppressions" || token == crate::suppress::STALE_RULE {
            return Some(vec![crate::suppress::STALE_RULE]);
        }
        if let Some((_, _, members)) = RULE_GROUPS
            .iter()
            .find(|(name, surface, _)| *surface == self && *name == token)
        {
            return Some(members.to_vec());
        }
        crate::registry::RULES
            .iter()
            .find(|rule| rule.id == token && self.owns_check(rule.check))
            .map(|rule| vec![rule.id])
    }

    /// The surface that owns `token`, for cross-command hints.
    pub fn owner_of(token: &str) -> Option<Self> {
        let normalized = normalize(token);
        [
            Self::DeadCode,
            Self::Architecture,
            Self::Health,
            Self::Duplication,
            Self::Security,
            Self::Flags,
        ]
        .into_iter()
        .find(|surface| surface.expand(&normalized).is_some())
    }
}

/// Active rule filter from `--only-rules` or `--skip-rules`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RuleSelection {
    /// Keep all rules of the command.
    #[default]
    All,
    /// Keep only these normalized rule IDs (an empty set keeps nothing).
    Only(BTreeSet<String>),
    /// Keep all rules except these normalized rule IDs.
    Skip(BTreeSet<String>),
}

impl RuleSelection {
    /// Parses `--only-rules` or `--skip-rules` values for `surface`.
    /// `custom_rules` are configured boundary rule names for `architecture`.
    pub fn resolve(
        surface: RuleSurface,
        only: &[String],
        skip: &[String],
        custom_rules: &[String],
    ) -> Result<Self, CliError> {
        if only.is_empty() && skip.is_empty() {
            return Ok(Self::All);
        }
        let (flag, values, is_only) = if only.is_empty() {
            ("--skip-rules", skip, false)
        } else {
            ("--only-rules", only, true)
        };
        if values.len() == 1 && values[0].is_empty() {
            return Ok(if is_only {
                Self::Only(BTreeSet::new())
            } else {
                Self::Skip(BTreeSet::new())
            });
        }
        let custom: BTreeSet<String> = custom_rules.iter().map(|rule| normalize(rule)).collect();
        let mut set = BTreeSet::new();
        for raw in values {
            resolve_rule_token(surface, flag, raw, &custom, &mut set)?;
        }
        Ok(if is_only {
            Self::Only(set)
        } else {
            Self::Skip(set)
        })
    }

    /// True when no rule filter is active.
    pub const fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    /// True when a finding with any of `names` (rule ID, or boundary rule name
    /// plus kind) passes the selection.
    pub fn keeps(&self, names: &[&str]) -> bool {
        match self {
            Self::All => true,
            Self::Only(allowed) => names.iter().any(|name| allowed.contains(&normalize(name))),
            Self::Skip(excluded) => !names.iter().any(|name| excluded.contains(&normalize(name))),
        }
    }

    /// True when stale-suppression checks should run for the selected rules.
    ///
    /// `--only-rules` keeps stale-suppression active for the selected rules
    /// (unless empty); `--skip-rules stale-suppression` (or `suppressions`)
    /// turns it off.
    pub fn keeps_stale_suppression(&self) -> bool {
        match self {
            Self::All => true,
            Self::Only(allowed) => !allowed.is_empty(),
            Self::Skip(excluded) => !excluded.contains(crate::suppress::STALE_RULE),
        }
    }

    /// True when `--only-rules` selected only `stale-suppression`.
    pub fn is_stale_suppression_only(&self) -> bool {
        match self {
            Self::Only(allowed) => {
                allowed.len() == 1 && allowed.contains(crate::suppress::STALE_RULE)
            }
            Self::All | Self::Skip(_) => false,
        }
    }

    /// True when every rule belonging to `check` is active under this selection.
    pub fn keeps_all_of_check(&self, check: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(allowed) => {
                self.is_stale_suppression_only()
                    || crate::registry::RULES
                        .iter()
                        .filter(|rule| rule.check == check && rule.id != "boundaries")
                        .all(|rule| allowed.contains(rule.id))
            }
            Self::Skip(excluded) => crate::registry::RULES
                .iter()
                .filter(|rule| rule.check == check && rule.id != "boundaries")
                .all(|rule| !excluded.contains(rule.id)),
        }
    }

    /// True when `--only-rules` names a rule of `check`. An opt-in check runs
    /// then without its own flag.
    pub fn names_rule_of(&self, check: &str) -> bool {
        matches!(self, Self::Only(allowed) if crate::registry::RULES
            .iter()
            .any(|rule| rule.check == check && allowed.contains(rule.id)))
    }

    /// True when a check can still produce findings under this selection.
    pub fn needs_check(&self, check: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(allowed) => {
                allowed.contains(crate::suppress::STALE_RULE)
                    || crate::registry::RULES
                        .iter()
                        .any(|rule| rule.check == check && allowed.contains(rule.id))
            }
            Self::Skip(excluded) => {
                !excluded.contains(crate::suppress::STALE_RULE)
                    || crate::registry::RULES
                        .iter()
                        .any(|rule| rule.check == check && !excluded.contains(rule.id))
            }
        }
    }
}

fn resolve_rule_token(
    surface: RuleSurface,
    flag: &str,
    raw: &str,
    custom: &BTreeSet<String>,
    set: &mut BTreeSet<String>,
) -> Result<(), CliError> {
    let token = normalize(raw.trim());
    if token.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("{flag}: empty rule name"),
        )
        .with_help("Remove the empty entry from the comma-separated list."));
    }
    if let Some(members) = surface.expand(&token) {
        set.extend(members.into_iter().map(str::to_owned));
        return Ok(());
    }
    if surface == RuleSurface::Architecture && custom.contains(&token) {
        set.insert(token);
        return Ok(());
    }
    Err(unknown_rule_error(flag, &token, surface))
}

fn unknown_rule_error(flag: &str, token: &str, surface: RuleSurface) -> CliError {
    if token == "dupes" {
        return CliError::new(
            ErrorCode::InvalidArgument,
            format!("{flag}: `dupes` was renamed to `duplication`"),
        )
        .with_help("Use `--only-analyses duplication` or `--skip-analyses duplication`.");
    }
    if matches!(
        token,
        "dead-code" | "architecture" | "health" | "duplication" | "test-integrity"
    ) {
        return CliError::new(
            ErrorCode::InvalidArgument,
            format!("{flag}: `{token}` is an analysis, not a rule"),
        )
        .with_help(format!(
            "Use `--only-analyses {token}` or `--skip-analyses {token}` on bare `cargo fallow`."
        ));
    }
    if let Some(owner) = RuleSurface::owner_of(token) {
        return CliError::new(
            ErrorCode::InvalidArgument,
            format!("{flag}: `{token}` belongs to `{}`", owner.command()),
        )
        .with_help(format!(
            "Use `cargo fallow {} {flag} {token}`.",
            owner.command()
        ));
    }
    CliError::new(
        ErrorCode::InvalidArgument,
        format!(
            "{flag}: `{token}` is not a rule or group of `{}`",
            surface.command()
        ),
    )
    .with_help(format!(
        "Valid names: {}.",
        surface.valid_names().join(", ")
    ))
}

/// The configured level of a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The finding has the `error` severity and counts for the gate.
    Error,
    /// The finding has the `warn` severity and does not count for the gate.
    Warn,
    /// The rule gives no finding.
    Off,
}

/// The rule levels of the workspace, keyed by the rule name with `-` for
/// each `_`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    levels: BTreeMap<String, Level>,
}

/// The table name.
const TABLE: &str = "rules";

impl Rules {
    /// Reads the table. An unknown rule or an unknown level is an error.
    /// `boundary_rules` are the rule names of the boundaries configuration.
    pub fn load(workspace: &Workspace, boundary_rules: &[String]) -> Result<Self, CliError> {
        let Some(table) = workspace
            .metadata
            .get("fallow")
            .and_then(|root| root.get(TABLE))
        else {
            return Ok(Self::default());
        };
        let Value::Object(entries) = table else {
            return Err(invalid("must be a table of rule names"));
        };
        let mut levels = BTreeMap::new();
        for (rule, value) in entries {
            let key = normalize(rule);
            let entry = crate::registry::find(&key);
            let known = entry.is_some() || boundary_rules.iter().any(|name| normalize(name) == key);
            if !known {
                return Err(invalid(&format!("names `{rule}`, which is not a rule"))
                    .with_help("Run `cargo fallow explain <rule>`, or see `cargo fallow explain --help`, for the rule names. A boundary rule uses the `rule` name of its table."));
            }
            if entry.is_some_and(|row| row.fixed) {
                let fixed: Vec<&str> = crate::registry::RULES
                    .iter()
                    .filter(|row| row.fixed)
                    .map(|row| row.id)
                    .collect();
                return Err(
                    invalid(&format!("names `{rule}`, whose level cannot change")).with_help(
                        format!(
                            "Remove `{rule}` from the table. The rules {} have a fixed level.",
                            fixed.join(", ")
                        ),
                    ),
                );
            }
            let level = match value.as_str() {
                Some("error") => Level::Error,
                Some("warn" | "warning") => Level::Warn,
                Some("off") => Level::Off,
                _ => {
                    return Err(invalid(&format!(
                        "sets `{rule}` to {value}, but a level is \"error\", \"warn\" or \"off\""
                    )));
                }
            };
            levels.insert(key, level);
        }
        Ok(Self { levels })
    }

    /// True when the table names no rule.
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty()
    }

    /// The level of the first name that the table has: the rule, then the
    /// other names of the finding, for example the kind of a boundary rule.
    pub fn level(&self, names: &[&str]) -> Option<Level> {
        names
            .iter()
            .find_map(|name| self.levels.get(&normalize(name)).copied())
    }

    /// True when the table turns the rule off.
    pub fn is_off(&self, names: &[&str]) -> bool {
        self.level(names) == Some(Level::Off)
    }

    /// True when a finding counts for its gate, promoting `warn` findings when
    /// `fail_on_findings` is active.
    pub fn counts_with_promotion(
        &self,
        names: &[&str],
        default: bool,
        fail_on_findings: bool,
    ) -> bool {
        match self.level(names) {
            Some(Level::Error) => true,
            Some(Level::Warn) => fail_on_findings,
            Some(Level::Off) => false,
            None => default || fail_on_findings,
        }
    }

    /// The severity of a finding with the configured level.
    pub fn severity(&self, names: &[&str], default: Severity) -> Severity {
        match self.level(names) {
            Some(Level::Error) => Severity::Error,
            Some(Level::Warn) => Severity::Warn,
            _ => default,
        }
    }

    /// Sets the severity of each finding of a configured rule.
    pub fn apply(&self, findings: &mut [Finding]) {
        if self.is_empty() {
            return;
        }
        for finding in findings {
            finding.severity = self.severity(&[&finding.rule], finding.severity);
        }
    }
}

/// The rule name with `-` for each `_`, so `dead_public` and `dead-public`
/// are one rule.
fn normalize(rule: &str) -> String {
    rule.replace('_', "-")
}

fn invalid(detail: &str) -> CliError {
    CliError::new(
        ErrorCode::InvalidConfig,
        format!("`[workspace.metadata.fallow.{TABLE}]` {detail}"),
    )
    .with_help("Correct the table in the root Cargo.toml.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(pairs: &[(&str, Level)]) -> Rules {
        Rules {
            levels: pairs
                .iter()
                .map(|(rule, level)| (normalize(rule), *level))
                .collect(),
        }
    }

    #[test]
    fn a_level_changes_the_count_and_the_severity() {
        let rules = rules(&[("dead_public", Level::Error), ("complexity", Level::Warn)]);
        assert!(rules.counts_with_promotion(&["dead-public"], false, false));
        assert!(!rules.counts_with_promotion(&["complexity"], true, false));
        assert!(rules.counts_with_promotion(&["complexity"], true, true));
        assert!(rules.counts_with_promotion(&["code-duplication"], true, false));
        assert_eq!(
            rules.severity(&["dead_public"], Severity::Error),
            Severity::Error
        );
        assert_eq!(
            rules.severity(&["complexity"], Severity::Error),
            Severity::Warn
        );
        assert_eq!(
            rules.severity(&["unused-file"], Severity::Error),
            Severity::Error
        );
    }

    #[test]
    fn the_first_configured_name_wins() {
        let rules = rules(&[("crate-dependency", Level::Off)]);
        assert!(rules.is_off(&["process-stays-a-leaf", "crate-dependency"]));
        assert!(!rules.is_off(&["process-stays-a-leaf"]));
    }
}
