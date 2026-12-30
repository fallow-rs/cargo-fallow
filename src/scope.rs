//! The scope of a run: the findings that the report keeps.
//!
//! The analysis always reads the whole workspace. The scope only removes
//! findings from the report, before the gates count them. A full scope keeps
//! each finding. Two flags narrow the scope: `--changed-since` keeps the
//! findings in the changed files, and `--baseline` leaves out the findings of
//! an earlier run.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use clap::Args;
use serde_json::Value;

use crate::baseline::{self, Entry, Loaded, Recorder};
use crate::diff::{ChangedFiles, CommittedFiles, member_dirs, owner};
use crate::error::{CliError, ErrorCode};
use crate::finding::Finding;
use crate::rules::{RuleSelection, Rules};
use crate::section::{Detail, Facts, Section};
use crate::suppress::{Registry, Stale};
use crate::workspace::{Workspace, text_map};

/// The flag that scopes a run to the changed files.
pub const CHANGED_SINCE_FLAG: &str = "--changed-since";

/// The scope flags of `check` and of each static command.
#[derive(Debug, Clone, Default, Args)]
pub struct ScopeArgs {
    /// Report only the findings in the files that changed since the fork point
    /// of this ref and `HEAD`. Uncommitted and untracked files count. The
    /// analysis still reads the whole workspace.
    #[arg(long, visible_alias = "base", value_name = "REF")]
    pub changed_since: Option<String>,
    /// Leave out each finding whose id is in this baseline file, from
    /// `--save-baseline`.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["save_baseline", "no_baseline"])]
    pub baseline: Option<PathBuf>,
    /// Write the id, the check and the rule of each finding to this file, and
    /// exit 0. A later run with `--baseline` leaves out these findings.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["changed_since", "no_baseline"])]
    pub save_baseline: Option<PathBuf>,
    /// Ignore the `baseline` key in `[workspace.metadata.fallow]` for this run.
    #[arg(long)]
    pub no_baseline: bool,
    /// Exit 1 when the baseline has an entry with no finding in the run. The
    /// run needs `--baseline` or the `baseline` key of the configuration.
    #[arg(long)]
    pub fail_on_stale_baseline: bool,
    /// Add `_meta` to the JSON report: the meaning, an example and the fix of
    /// each rule with a finding. Only the JSON format has it. `cargo fallow
    /// explain <rule>` gives one rule.
    #[arg(long)]
    pub explain: bool,
    /// Report only the findings of this workspace member. The flag can repeat.
    /// The analysis still reads the whole workspace.
    #[arg(
        long = "package",
        short = 'p',
        value_name = "NAME",
        conflicts_with = "save_baseline"
    )]
    pub packages: Vec<String>,
}

/// The members of `--package`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packages {
    /// The names, sorted.
    pub names: Vec<String>,
    /// The manifests of the named members.
    manifests: BTreeSet<String>,
    /// The folder and the manifest of each member.
    dirs: Vec<(String, String)>,
}

impl Packages {
    /// The members with these names. A name that no member has is an error.
    pub fn new(workspace: &Workspace, names: &[String]) -> Result<Self, CliError> {
        let mut sorted: Vec<String> = names.to_vec();
        sorted.sort();
        sorted.dedup();
        let mut manifests = BTreeSet::new();
        for name in &sorted {
            let Some(member) = workspace.members.iter().find(|member| &member.name == name) else {
                let known: Vec<&str> = workspace
                    .members
                    .iter()
                    .map(|member| member.name.as_str())
                    .collect();
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("`--package {name}` names no workspace member"),
                )
                .with_help(format!("The members are: {}.", known.join(", "))));
            };
            manifests.insert(member.manifest_path.clone());
        }
        let dirs = member_dirs(workspace)
            .into_iter()
            .map(|(dir, manifest)| (dir.to_owned(), manifest.to_owned()))
            .collect();
        Ok(Self {
            names: sorted,
            manifests,
            dirs,
        })
    }

    /// True when a named member owns `path`: the member with the deepest
    /// folder that holds the path.
    pub fn keeps(&self, path: &str) -> bool {
        let dirs: Vec<(&str, &str)> = self
            .dirs
            .iter()
            .map(|(dir, manifest)| (dir.as_str(), manifest.as_str()))
            .collect();
        self.manifests.contains(&owner(&dirs, path))
    }
}

/// The key of the baseline file in `[workspace.metadata.fallow]`.
const BASELINE_KEY: &str = "baseline";

/// Loads the explicit baseline or the baseline from the workspace root.
/// A run with `--save-baseline` ignores the configuration key.
pub fn load_baseline(workspace: &Workspace, args: &ScopeArgs) -> Result<Option<Loaded>, CliError> {
    if args.no_baseline {
        return Ok(None);
    }
    if args.baseline.is_some() || args.save_baseline.is_some() {
        return args.baseline.as_deref().map(Loaded::read).transpose();
    }
    let Some(value) = workspace
        .metadata
        .get("fallow")
        .and_then(|root| root.get(BASELINE_KEY))
    else {
        return Ok(None);
    };
    let Some(path) = value.as_str() else {
        return Err(CliError::new(
            crate::error::ErrorCode::InvalidConfig,
            "`baseline` in `[workspace.metadata.fallow]` is not a path",
        )
        .with_help("Set `baseline = \"fallow-baseline.json\"`, a path from the workspace root."));
    };
    let full = resolve_baseline_key(workspace.root.as_std_path(), path)?;
    Loaded::read_as(&full, Some(path)).map(Some)
}

/// Resolves each existing component of the manifest path inside the workspace.
/// A missing suffix is valid because `init` can create the baseline.
pub fn resolve_baseline_key(root: &Path, path: &str) -> Result<PathBuf, CliError> {
    let invalid = || {
        CliError::new(
            ErrorCode::InvalidConfig,
            format!(
                "the baseline `{path}` of `[workspace.metadata.fallow]` leaves the workspace root"
            ),
        )
        .with_help(
            "Use a path inside the workspace with no `..` part. \
             Use `--baseline <PATH>` for a file outside the workspace.",
        )
    };
    let relative = Path::new(path);
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(invalid());
    }
    let root = root.canonicalize().map_err(|_| invalid())?;
    let mut resolved = root.clone();
    let mut parts = relative.components();
    while let Some(part) = parts.next() {
        resolved.push(part);
        match resolved.symlink_metadata() {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                resolved.extend(parts);
                break;
            }
            Err(_) => return Err(invalid()),
            Ok(_) => {
                // A dangling link exists, but it has no safe destination.
                resolved = resolved.canonicalize().map_err(|_| invalid())?;
                if !resolved.starts_with(&root) {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(resolved)
}

/// The findings that a run keeps.
#[derive(Debug, Default)]
pub struct Scope {
    /// The changed files of `--changed-since`, or `None` for each file.
    pub changed: Option<ChangedFiles>,
    /// The members of `--package`, or `None` for each member.
    pub packages: Option<Packages>,
    /// The baseline of `--baseline`.
    baseline: Option<Loaded>,
    /// The entries for `--save-baseline`.
    recorder: Option<Recorder>,
    /// True when a stale baseline entry fails the run.
    fail_on_stale: bool,
    /// True when a flag of the command narrows the findings, for example
    /// `dupes --mode`. A baseline entry then can be stale with no change
    /// of the code, so the run does not judge stale entries.
    narrowed: bool,
    /// The visibility kinds that the run looks for. Empty means each kind.
    visibility_kinds: Vec<&'static str>,
    /// True when the JSON report gets `_meta` with the rules of its findings.
    explain: bool,
    /// The suppression comments of the workspace.
    suppressions: Registry,
    /// The files whose suppression comments can be stale: the `.rs` files of
    /// the target folders and the manifests.
    marked_files: Vec<String>,
    /// The folder of each member, by package name.
    member_folders: BTreeMap<String, String>,
    /// The levels of `[workspace.metadata.fallow.rules]`.
    rules: Rules,
    /// The active rule selection from `--only-rules` or `--skip-rules`.
    rule_selection: RuleSelection,
    /// True when `--fail-on-findings` or `--ci` promotes warnings to gate failures.
    fail_on_findings: bool,
    /// True when `--report-only` keeps every gate advisory.
    report_only: bool,
}

impl Scope {
    /// The scope of the flags. `baselines` is false when the run reads no
    /// baseline.
    pub fn load(
        workspace: &Workspace,
        args: &ScopeArgs,
        baselines: bool,
    ) -> Result<Self, CliError> {
        Ok(Self {
            changed: args
                .changed_since
                .as_deref()
                .map(|reference| ChangedFiles::load(workspace, CHANGED_SINCE_FLAG, reference))
                .transpose()?,
            packages: if args.packages.is_empty() {
                None
            } else {
                Some(Packages::new(workspace, &args.packages)?)
            },
            baseline: {
                let loaded = if baselines {
                    load_baseline(workspace, args)?
                } else {
                    None
                };
                if args.fail_on_stale_baseline && loaded.is_none() {
                    return Err(CliError::new(
                        crate::error::ErrorCode::InvalidArgument,
                        "`--fail-on-stale-baseline` needs a baseline",
                    )
                    .with_help(
                        "Add `--baseline <PATH>`, or set `baseline` in `[workspace.metadata.fallow]`.",
                    ));
                }
                loaded
            },
            recorder: args.save_baseline.clone().map(Recorder::new),
            fail_on_stale: args.fail_on_stale_baseline,
            narrowed: false,
            visibility_kinds: Vec::new(),
            explain: args.explain,
            rules: Rules::load(workspace, &boundary_rules(workspace))?,
            rule_selection: RuleSelection::All,
            fail_on_findings: false,
            report_only: false,
            suppressions: Registry::new(workspace.root.as_std_path(), boundary_rules(workspace)),
            marked_files: marked_files(workspace),
            member_folders: text_map(&mut workspace.members.iter().map(|member| {
                let folder = member
                    .manifest_path
                    .rsplit_once('/')
                    .map_or("", |(folder, _)| folder);
                (member.name.clone(), folder.to_owned())
            })),
        })
    }

    /// True when a suppression comment hides the finding of `check` and
    /// `rule` at `lines` of `path`. `lines` is `None` for a finding of the
    /// whole file.
    pub fn hides(
        &self,
        check: &str,
        rule: &str,
        path: &str,
        lines: Option<&std::ops::RangeInclusive<u32>>,
    ) -> bool {
        self.suppressions.hides(check, rule, path, lines)
    }

    /// Reads the suppression comments for the findings of `check` in `path`
    /// from `text`, a version of the file that is not in the working tree.
    pub fn read_suppressions_from(&self, check: &str, path: &str, text: &str) {
        self.suppressions.read_from(check, path, text);
    }

    /// True when a suppression comment hides a finding in the shared shape.
    pub fn hides_finding(&self, finding: &Finding) -> bool {
        let lines = finding
            .location
            .line
            .map(|line| line..=finding.location.end_line.unwrap_or(line).max(line));
        self.hides(
            finding.check,
            &finding.rule,
            &finding.location.path,
            lines.as_ref(),
        )
    }

    /// The number of findings hidden by suppression comments of `check`.
    pub fn hidden(&self, check: &str) -> usize {
        self.suppressions.hidden(check)
    }

    /// The suppression comments of `check` that hid no finding in this run. A
    /// scoped run judges only the comments in the files of its scope.
    pub fn stale_suppressions(&self, check: &'static str, section: &Section) -> Vec<Stale> {
        if self.narrowed || !self.rule_selection.keeps_stale_suppression() {
            return Vec::new();
        }
        let unjudged = unjudged_folders(&section.facts.skipped_packages, &self.member_folders);
        let files = self
            .marked_files
            .iter()
            .map(String::as_str)
            .filter(|path| self.keeps(path))
            .filter(|path| !crate::modules::matches_prefix(path, &unjudged));
        let mut stale = self.suppressions.stale(check, files);
        stale.retain(|marker| {
            marker
                .kinds
                .iter()
                .all(|kind| self.looks_for(&section.facts, kind))
        });
        stale
    }

    /// The scope of a run in which a flag narrows the findings.
    #[must_use]
    pub const fn narrowed(mut self, narrowed: bool) -> Self {
        self.narrowed = narrowed;
        self
    }

    /// Records the visibility rule labels that the run looks for. Empty means
    /// each kind.
    #[must_use]
    pub fn with_visibility_kinds(mut self, kinds: Vec<&'static str>) -> Self {
        self.visibility_kinds = kinds;
        self
    }

    /// Applies `--only-rules` or `--skip-rules` to this scope.
    #[must_use]
    pub fn with_rule_selection(mut self, selection: RuleSelection) -> Self {
        self.rule_selection = selection;
        self
    }

    /// Sets whether `--fail-on-findings` or `--ci` promotes warnings to gate
    /// failures.
    #[must_use]
    pub const fn with_fail_on_findings(mut self, fail_on_findings: bool) -> Self {
        self.fail_on_findings = fail_on_findings;
        self
    }

    /// Sets whether `--report-only` keeps every gate advisory.
    #[must_use]
    pub const fn with_report_only(mut self, report_only: bool) -> Self {
        self.report_only = report_only;
        self
    }

    /// True when the active rule selection keeps a finding with any of `names`.
    pub fn keeps_rule(&self, names: &[&str]) -> bool {
        self.rule_selection.keeps(names)
    }

    /// True when the run judges only the suppression comments, with
    /// `--only-rules suppressions`.
    pub fn judges_only_suppressions(&self) -> bool {
        self.rule_selection.is_stale_suppression_only()
    }

    /// True when a finding with `names` counts for its gate, respecting
    /// `[workspace.metadata.fallow.rules]` and `--fail-on-findings`.
    pub fn counts_for_gate(&self, names: &[&str], default: bool) -> bool {
        self.rules
            .counts_with_promotion(names, default, self.fail_on_findings)
    }

    /// True when `--fail-on-findings` or `--ci` is active.
    pub const fn fail_on_findings(&self) -> bool {
        self.fail_on_findings
    }

    /// True when `[workspace.metadata.fallow.rules]` turns off `rule`, or one
    /// rule of the check with the name `rule`.
    fn is_off(&self, check: &str, rule: &str) -> bool {
        self.rules.is_off(&[rule])
            || (rule == check
                && crate::registry::RULES
                    .iter()
                    .any(|row| row.check == check && self.rules.is_off(&[row.id])))
    }

    /// True when the run looks for findings of `rule` in the check described by
    /// `facts`. A baseline entry or suppression comment for a rule that the run
    /// does not look for is not stale.
    fn looks_for(&self, facts: &Facts, rule: &str) -> bool {
        let rule = rule.replace('_', "-");
        let selected = if rule == facts.kind {
            self.rule_selection.keeps_all_of_check(facts.kind)
        } else {
            self.rule_selection.is_stale_suppression_only()
                || self.rule_selection.keeps(&[rule.as_str()])
        };
        if !selected {
            return false;
        }
        match facts.kind {
            // Each finding has a rule that can be off, and the check then
            // leaves the finding out.
            "security" | "flags" => !self.is_off(facts.kind, &rule),
            "visibility" => {
                self.visibility_kinds.is_empty() || self.visibility_kinds.contains(&rule.as_str())
            }
            "size" => false,
            "complexity" if rule == crate::registry::CRAP_RULE => matches!(
                facts.detail,
                Detail::Complexity {
                    crap_limit: Some(limit),
                    ..
                } if limit > 0.0
            ),
            "test-integrity" => matches!(
                &facts.detail,
                Detail::TestIntegrity { active_rules } if active_rules.contains(&rule.as_str())
            ),
            _ => true,
        }
    }

    /// True when the run can judge stale baseline entries: it has no file
    /// filter and no flag that narrows the findings.
    const fn judges_stale(&self) -> bool {
        self.is_full() && !self.narrowed
    }

    /// The `_meta` member of a JSON report with these findings, when the run
    /// has `--explain`.
    pub fn meta<'a>(
        &self,
        findings: impl IntoIterator<Item = &'a Finding>,
    ) -> Result<Option<Value>, CliError> {
        if !self.explain {
            return Ok(None);
        }
        crate::rule_texts::meta(
            findings
                .into_iter()
                .map(|finding| (finding.check, finding.rule.as_str())),
        )
        .map(Some)
    }

    /// True when the run removes the findings of a baseline.
    pub const fn has_baseline(&self) -> bool {
        self.baseline.is_some()
    }

    /// True when no file filter narrows the scope. A baseline does not
    /// count: it removes known findings, and the rest of the report still
    /// covers the whole workspace.
    pub const fn is_full(&self) -> bool {
        self.changed.is_none() && self.packages.is_none()
    }

    /// The name of the file filter of the run: `changed` for
    /// `--changed-since`, `package` for `--package`, or `None`.
    pub const fn filter(&self) -> Option<&'static str> {
        if self.changed.is_some() {
            Some("changed")
        } else if self.packages.is_some() {
            Some("package")
        } else {
            None
        }
    }

    /// True when the scope keeps a finding at `path`.
    pub fn keeps(&self, path: &str) -> bool {
        self.changed
            .as_ref()
            .is_none_or(|changed| changed.keeps(path))
            && self.keeps_package_of(path)
    }

    /// True when `--package` keeps a finding at `path`. This does not apply
    /// `--changed-since`.
    pub fn keeps_package_of(&self, path: &str) -> bool {
        self.packages
            .as_ref()
            .is_none_or(|packages| packages.keeps(path))
    }

    /// The files that `HEAD` changed since the fork point of `--changed-since`,
    /// or no file without the flag.
    pub fn committed_files(&self, root: &Path) -> Result<CommittedFiles, CliError> {
        self.changed.as_ref().map_or_else(
            || Ok(CommittedFiles::default()),
            |changed| changed.committed(root, CHANGED_SINCE_FLAG),
        )
    }

    /// True when the scope keeps a finding with one of these places: one
    /// place passes each filter of the scope.
    pub fn keeps_any<'a>(&self, mut paths: impl Iterator<Item = &'a str>) -> bool {
        self.is_full() || paths.any(|path| self.keeps(path))
    }

    /// True when the baseline does not hold the entry. The entry then goes to
    /// the baseline file of `--save-baseline`.
    pub fn keeps_entry(&self, entry: Entry) -> bool {
        // A rule that is off or filtered out gives no finding.
        if !self.rule_selection.keeps(&[&entry.rule]) || self.rules.is_off(&[&entry.rule]) {
            // These checks give each finding to a run that judges only the
            // suppressions, so the run can also judge the baseline.
            if matches!(entry.check.as_str(), "security" | "flags")
                && self.judges_only_suppressions()
                && let Some(baseline) = &self.baseline
            {
                baseline.absorbs_entry(&entry);
            }
            return false;
        }
        if self
            .baseline
            .as_ref()
            .is_some_and(|baseline| baseline.absorbs_entry(&entry))
        {
            return false;
        }
        if let Some(recorder) = &self.recorder {
            recorder.record(entry);
        }
        true
    }

    /// True when the run reads or saves a baseline.
    pub const fn uses_baseline(&self) -> bool {
        self.baseline.is_some() || self.recorder.is_some()
    }

    /// For each clone group, true when a saved clone group of the baseline
    /// matches it after an edit.
    pub fn absorbs_edited_clones(&self, groups: &[crate::baseline::Entry]) -> Vec<bool> {
        self.baseline.as_ref().map_or_else(
            || vec![false; groups.len()],
            |baseline| baseline.absorbs_edited_clones(groups),
        )
    }

    /// True when the baseline does not hold the entry that `entry` builds.
    /// A run without a baseline and without `--save-baseline` builds no
    /// entry.
    pub fn keeps_entry_of(&self, entry: impl FnOnce() -> Entry) -> bool {
        if self.baseline.is_none()
            && self.recorder.is_none()
            && self.rules.is_empty()
            && self.rule_selection.is_all()
        {
            return true;
        }
        self.keeps_entry(entry())
    }

    /// True when the baseline does not hold the finding.
    pub fn keeps_finding(&self, finding: &Finding) -> bool {
        if self.baseline.is_none()
            && self.recorder.is_none()
            && self.rules.is_empty()
            && self.rule_selection.is_all()
        {
            return true;
        }
        self.keeps_entry(Entry::of(finding))
    }

    /// Keeps the items whose finding in the shared shape the baseline does not
    /// hold. `shared` has one finding for each item, in the same order.
    pub fn retain_pairs<T>(&self, items: &mut Vec<T>, shared: &mut Vec<Finding>) {
        debug_assert_eq!(
            items.len(),
            shared.len(),
            "one shared finding for each item"
        );
        // A suppressed finding goes before the baseline sees it, so a saved
        // baseline does not hold it.
        let keep: Vec<bool> = shared
            .iter()
            .map(|finding| !self.hides_finding(finding) && self.keeps_finding(finding))
            .collect();
        let mut flags = keep.iter();
        items.retain(|_| flags.next().copied().unwrap_or(true));
        let mut flags = keep.iter();
        shared.retain(|_| flags.next().copied().unwrap_or(true));
    }

    /// Keeps the items for which `keep` is true. `shared` has one finding for
    /// each item, in the same order, and loses the same entries.
    pub fn retain_where<T>(
        items: &mut Vec<T>,
        shared: &mut Vec<Finding>,
        keep: impl Fn(&T) -> bool,
    ) {
        let flags: Vec<bool> = items.iter().map(&keep).collect();
        let mut kept = flags.iter();
        items.retain(|_| kept.next().copied().unwrap_or(true));
        let mut kept = flags.iter();
        shared.retain(|_| kept.next().copied().unwrap_or(true));
    }

    /// The levels of `[workspace.metadata.fallow.rules]`.
    pub const fn rules(&self) -> &Rules {
        &self.rules
    }

    /// The `baseline` member of a report on `sections`, or `None` without
    /// `--baseline`.
    pub fn baseline_summary(&self, sections: &[&Facts]) -> Option<baseline::Summary> {
        self.baseline.as_ref().map(|baseline| {
            let stale = if self.judges_stale() {
                // The kind of a boundaries report is `architecture`.
                let check =
                    |facts: &Facts| crate::suppress::check_name(facts.kind).unwrap_or(facts.kind);
                let checks: Vec<&str> = sections.iter().map(|facts| check(facts)).collect();
                let mut stale = baseline.stale(&checks);
                stale.retain(|entry| {
                    // The entry of a boundary rule does not tell the kind of the
                    // rule, and a flag or a level can leave out a kind.
                    let is_judged = entry.check != "boundaries"
                        || (self.rule_selection.is_all()
                            && !self.is_off("boundaries", &entry.rule)
                            && !self.is_off("boundaries", "boundaries"));
                    is_judged
                        && sections
                            .iter()
                            .find(|facts| check(facts) == entry.check)
                            .is_some_and(|facts| self.looks_for(facts, &entry.rule))
                });
                stale
            } else {
                Vec::new()
            };
            baseline::Summary {
                path: baseline.path.clone(),
                matched: baseline.matched(),
                stale,
            }
        })
    }

    /// The `stale-baseline` gate of a report with this baseline member.
    pub fn stale_gate(&self, summary: &baseline::Summary) -> fallow_report_protocol::GateOutcome {
        baseline::stale_gate(
            summary.stale.len(),
            self.judges_stale(),
            self.fail_on_stale && !self.report_only,
        )
    }

    /// True when the run writes a baseline file. Such a run exits 0.
    pub const fn saves(&self) -> bool {
        self.recorder.is_some()
    }

    /// True when a gate with `flag` fails the run. A run with `--save-baseline`
    /// enforces no gate.
    pub const fn enforces(&self, flag: bool) -> bool {
        flag && !self.saves()
    }

    /// Writes the baseline file of `--save-baseline`. `kind` is the command.
    pub fn save(&self, kind: &str) -> Result<(), CliError> {
        self.recorder
            .as_ref()
            .map_or(Ok(()), |recorder| recorder.write(kind))
    }
}

/// The folders of the packages that the check did not judge. A comment there is
/// not stale.
fn unjudged_folders(skipped: &[String], folders: &BTreeMap<String, String>) -> Vec<String> {
    skipped
        .iter()
        .filter_map(|package| folders.get(package))
        // The root package has the folder `""`, which holds each path.
        .cloned()
        .collect()
}

/// The names of the boundary rules in the configuration. The rules table and a
/// suppression comment can name one. Each array of the `boundaries` table is a
/// list of rules, so a new kind of rule needs no change here.
pub fn boundary_rules_of(workspace: &Workspace) -> Vec<String> {
    boundary_rules(workspace)
}

fn boundary_rules(workspace: &Workspace) -> Vec<String> {
    workspace
        .metadata
        .get("fallow")
        .and_then(|root| root.get("boundaries"))
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(serde_json::Map::values)
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|rule| rule.get("rule").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

/// The files whose suppression comments a run judges: the `.rs` files in the
/// target folders of each member, and each manifest.
fn marked_files(workspace: &Workspace) -> Vec<String> {
    let mut files: Vec<String> =
        crate::modules::target_files(workspace.root.as_std_path(), workspace)
            .into_keys()
            .collect();
    files.push("Cargo.toml".to_owned());
    files.extend(
        workspace
            .members
            .iter()
            .map(|member| member.manifest_path.clone()),
    );
    files.sort();
    files.dedup();
    files
}
