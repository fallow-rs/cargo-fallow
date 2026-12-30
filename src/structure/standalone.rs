//! The options and the report steps that a check with its own command shares.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cargo_metadata::{Metadata, Package};
use fallow_report_protocol::GateOutcome;

use crate::console::{Progress, warn};
use crate::error::CliError;
use crate::finding::{Finding, Severity};
use crate::format::Format;
use crate::gates::{self, count_gate};
use crate::policy::GatePolicy;
use crate::report::RustGateName;
use crate::rules::{Level, RuleSelection, RuleSurface};
use crate::scope::{Scope, ScopeArgs};
use crate::section::{Checked, Facts, Section};
use crate::structure::RuleFilterArgs;
use crate::structure::report::Report;
use crate::structure::visit::{Sources, Visited};
use crate::workspace::{self, Workspace};

/// The resolved options of one command.
#[derive(Debug, Clone)]
pub struct Options {
    /// Path to the Cargo.toml of the workspace.
    pub manifest_path: Option<PathBuf>,
    /// The output format.
    pub format: Format,
    /// Hide progress lines on stderr.
    pub quiet: bool,
    /// Cargo flags (`--locked`, `--offline`, `--frozen`).
    pub cargo_flags: Vec<String>,
    /// The scope arguments.
    pub scope: ScopeArgs,
    /// Gate enforcement policy.
    pub gate_policy: GatePolicy,
    /// Fail the run when a target root file does not parse.
    pub fail_on_parse_error: bool,
    /// The values of `--only-rules` and `--skip-rules`.
    pub rules: RuleFilterArgs,
}

impl Options {
    /// Reads the workspace, its raw metadata and the scope for the rules of `surface`.
    pub fn load(
        &self,
        surface: RuleSurface,
        progress: Progress,
    ) -> Result<(Workspace, Metadata, Scope), CliError> {
        progress.step("Reading cargo metadata");
        let (workspace, metadata) =
            workspace::load_declared(self.manifest_path.as_deref(), &self.cargo_flags)?;
        let selection =
            RuleSelection::resolve(surface, &self.rules.only_rules, &self.rules.skip_rules, &[])?;
        let scope = Scope::load(&workspace, &self.scope, true)?
            .with_rule_selection(selection)
            .with_fail_on_findings(self.gate_policy.promotes_warnings())
            .with_report_only(!self.gate_policy.enforces_explicit());
        Ok((workspace, metadata, scope))
    }

    /// The `parse-error` gate for `--fail-on-parse-error`, or no gate without
    /// the flag. A target root file that is no text gives a warning in each run.
    pub fn parse_gate<T>(&self, workspace: &Workspace, files: &Sources<T>, scope: &Scope) -> Gates {
        let enforced = scope.enforces(self.gate_policy.enforces_explicit());
        let judged = gates::evaluate(workspace, enforced, &|path, edition| {
            files.outcome(path, edition)
        });
        for file in &judged.unreadable {
            warn(&format!(
                "cannot read `{}`, so the parse-error gate does not judge it: {}",
                file.path, file.error
            ));
        }
        if self.fail_on_parse_error {
            judged.outcomes
        } else {
            Gates::new()
        }
    }
}

/// The package of each member, in the order of `Workspace::members`.
pub fn packages<'a>(workspace: &Workspace, metadata: &'a Metadata) -> Vec<Option<&'a Package>> {
    let by_manifest: BTreeMap<String, &Package> = metadata
        .packages
        .iter()
        .map(|package| {
            let path = workspace::relative_path(&workspace.root, &package.manifest_path);
            (path, package)
        })
        .collect();
    let members = workspace.members.iter();
    members
        .map(|member| by_manifest.get(&member.manifest_path).copied())
        .collect()
}

/// The texts of the Cargo configuration files that a build of a member can
/// read: Cargo looks in the folder of the build and in each folder above it.
fn cargo_configs(workspace: &Workspace) -> Vec<String> {
    let root = workspace.root.as_std_path();
    let folders: BTreeSet<PathBuf> = workspace
        .members
        .iter()
        .map(|member| root.join(&member.manifest_path))
        .chain([root.join("Cargo.toml")])
        .flat_map(|manifest| {
            manifest
                .ancestors()
                .skip(1)
                .map(Path::to_path_buf)
                .collect::<Vec<_>>()
        })
        .collect();
    folders
        .iter()
        .flat_map(|folder| ["config.toml", "config"].map(|name| folder.join(".cargo").join(name)))
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect()
}

/// What can set a feature with no step of Cargo. Cargo then does not turn on the
/// features that it implies.
pub struct Setters {
    /// The Cargo configuration files.
    pub configs: Vec<String>,
    /// The members with a `cfg` from a build script whose name is not in its
    /// text.
    pub unknown: BTreeSet<usize>,
    /// True when a build script or the configuration sets a feature by name. A
    /// build script can call a helper of another member.
    by_name: bool,
}

impl Setters {
    /// Reads the configuration and the texts of the build scripts.
    pub fn of<T>(workspace: &Workspace, files: &[Visited<T>]) -> Self {
        let configs = cargo_configs(workspace);
        let mut by_name = configs
            .iter()
            .any(|text| text.contains("--cfg") && text.contains("feature"));
        let mut unknown = BTreeSet::new();
        for file in files {
            for text in file.cargo_cfgs() {
                match cargo_cfg(text) {
                    CargoCfg::Feature => by_name = true,
                    CargoCfg::Unknown => unknown.extend(&file.members),
                    CargoCfg::Other => {}
                }
            }
        }
        Self {
            configs,
            unknown,
            by_name,
        }
    }

    /// True when a build of the member can have a feature without the ones that
    /// it implies.
    pub fn sets_features(&self, member: usize) -> bool {
        self.by_name || self.unknown.contains(&member)
    }
}

/// What a text for Cargo in a build script sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CargoCfg {
    /// A value of `feature`.
    Feature,
    /// A `cfg` whose name, or whose value of `feature`, is not in the text.
    Unknown,
    /// Another `cfg`, or a `check-cfg` text.
    Other,
}

fn cargo_cfg(text: &str) -> CargoCfg {
    let mut found = CargoCfg::Other;
    for rest in text.split("rustc-cfg").skip(1) {
        let rest = rest.trim_start_matches(['=', ' ']);
        if let Some(value) = rest.strip_prefix("feature") {
            let value = value.trim_start_matches(['=', ' ', '"', '\\']);
            if value.is_empty() || value.starts_with('{') {
                return CargoCfg::Unknown;
            }
            found = CargoCfg::Feature;
        } else if !rest.starts_with(|c: char| c.is_alphabetic() || c == '_') {
            return CargoCfg::Unknown;
        }
    }
    found
}

type Gates = BTreeMap<RustGateName, GateOutcome>;

/// The severity of the finding of `rule` at a path and a line, with the
/// default `warn`. The result is `None` when a comment, the rules table or the
/// rule filter hides the finding. `--only-rules suppressions` judges the
/// comments and the baseline of each rule, so [`checked`] then removes the
/// finding.
pub fn severity(
    scope: &Scope,
    check: &str,
    rule: &str,
    (path, line): (&str, u32),
) -> Option<Severity> {
    if !scope.keeps_rule(&[rule]) && !scope.judges_only_suppressions() {
        return None;
    }
    if scope.hides(check, rule, path, Some(&(line..=line))) {
        return None;
    }
    match scope.rules().level(&[rule]) {
        Some(Level::Off) => None,
        Some(Level::Error) => Some(Severity::Error),
        Some(Level::Warn) | None => Some(Severity::Warn),
    }
}

/// Removes the baseline findings, counts the gate and joins the report with
/// its section. `shared` has one finding for each finding of the report.
pub fn checked<S, F>(
    mut report: Report<S, F>,
    mut shared: Vec<Finding>,
    gate: RustGateName,
    scope: &Scope,
    policy: GatePolicy,
) -> Checked<Report<S, F>> {
    report.retain_baseline(scope, &mut shared);
    let counted = shared
        .iter()
        .filter(|finding| scope.counts_for_gate(&[&finding.rule], false))
        .count();
    let enforced = scope.enforces(policy.enforces_findings());
    report
        .gate_outcomes
        .insert(gate, count_gate(counted, enforced));
    let section = Section {
        facts: Facts::new(report.kind, report.total_issues),
        findings: shared,
        gates: report.gate_outcomes.clone(),
    };
    Checked { report, section }
}
