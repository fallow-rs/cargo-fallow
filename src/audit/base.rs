//! The base of an audit: the ref, the findings of the base commit, and the
//! match between the findings of the two versions.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::cache::{self, BaseData};
use super::complexity::extract_complexity;
use super::{Head, PARSE};
use crate::baseline::{Entry, File, Loaded};
use crate::check::{self, report::CheckReport};
use crate::diff::git;
use crate::error::{CliError, ErrorCode};
use crate::finding::{Call, Finding, Location};
use crate::hooks::base::Export;
use crate::suppress::STALE_RULE;
use crate::workspace::crate_name;

/// The variable that names the base ref when no flag does.
const BASE_VARIABLE: &str = "FALLOW_AUDIT_BASE";

/// The help of an error in the run on the base commit.
pub(super) const HELP: &str = "The audit compares with the findings of the base commit. Use `--gate all` to judge each finding in the changed files without that commit.";

/// The ref that the change starts from.
pub(super) struct BaseRef {
    /// The ref.
    pub reference: String,
    /// How the run found the ref, when no flag names it.
    pub description: Option<String>,
    /// The source of the ref, for the error messages.
    pub flag: &'static str,
}

impl BaseRef {
    /// The ref of the flag, else of [`BASE_VARIABLE`], else the branch that a
    /// pull request starts from.
    pub fn resolve(root: &Path, flag: Option<&str>) -> Result<Self, CliError> {
        if let Some(reference) = flag {
            return Ok(Self {
                reference: reference.to_owned(),
                description: None,
                flag: "--base",
            });
        }
        if let Some(value) = std::env::var_os(BASE_VARIABLE).filter(|value| !value.is_empty()) {
            let reference = value.to_string_lossy().into_owned();
            return Ok(Self {
                description: Some(format!("{BASE_VARIABLE}={reference}")),
                reference,
                flag: BASE_VARIABLE,
            });
        }
        let git = Git(root);
        let (upstream, own) = git.upstream();
        let on_default = matches!(
            git.line(&["symbolic-ref", "--quiet", "HEAD"]).as_deref(),
            Some("refs/heads/main" | "refs/heads/master")
        );
        let remote = upstream
            .clone()
            .filter(|_| !own)
            .or_else(|| {
                let head = ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"];
                git.short(&git.line(&head)?)
            })
            .or_else(|| git.short("refs/remotes/origin/main"))
            .or_else(|| git.short("refs/remotes/origin/master"))
            // The default branch of a remote with another name.
            .or_else(|| upstream.filter(|_| on_default));
        if let Some(reference) = remote {
            return Ok(Self {
                description: Some(format!("merge-base with {reference}")),
                reference,
                flag: "--base",
            });
        }
        let has_origin = git
            .line(&["config", "--get", "remote.origin.url"])
            .is_some();
        let local = if has_origin {
            None
        } else {
            git.short("refs/heads/main")
                .or_else(|| git.short("refs/heads/master"))
        };
        local
            .map(|reference| Self {
                description: Some(format!("local {reference}")),
                reference,
                flag: "--base",
            })
            .ok_or_else(|| {
                CliError::new(
                    ErrorCode::InvalidArgument,
                    "git has no default branch to compare with",
                )
                .with_help(format!(
                    "Give the base with `--base <REF>` or `{BASE_VARIABLE}`. Run `git fetch` when the branch is on a remote."
                ))
            })
    }
}

/// The refs of a repository.
struct Git<'a>(&'a Path);

impl Git<'_> {
    /// The output of a git command, or nothing when it fails or prints nothing.
    fn line(&self, args: &[&str]) -> Option<String> {
        let output = git(self.0, args).ok()?;
        let text = String::from_utf8_lossy(&output).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// The name of the ref `full`, when the ref exists. It is the short name,
    /// except when git reads another commit from that name: a local branch can
    /// have the name `origin/main`, `@` or a commit hash.
    fn short(&self, full: &str) -> Option<String> {
        // `rev-parse` also finds a branch that has the full name as its name.
        let wanted = self.line(&["show-ref", "--verify", "--hash", full])?;
        let name = ["refs/heads/", "refs/remotes/"]
            .iter()
            .find_map(|prefix| full.strip_prefix(prefix))
            .filter(|name| self.line(&["rev-parse", "--verify", "--quiet", name]) == Some(wanted));
        Some(name.unwrap_or(full).to_owned())
    }

    /// The upstream of the current branch, and true when it is the pushed copy
    /// of that branch. The merge base with that copy leaves out each pushed
    /// commit of the change.
    fn upstream(&self) -> (Option<String>, bool) {
        let read = || {
            let branch = self.line(&["symbolic-ref", "--quiet", "HEAD"])?;
            let format = "--format=%(upstream) %(upstream:remotename) %(upstream:remoteref)";
            let line = self.line(&["for-each-ref", format, &branch])?;
            let mut parts = line.split(' ');
            let short = self.short(parts.next()?)?;
            // The remote `.` is this repository.
            let own = parts.next() != Some(".") && parts.next() == Some(&branch);
            Some((Some(short), own))
        };
        read().unwrap_or_default()
    }
}

/// A temporary folder.
pub(super) fn folder() -> Result<tempfile::TempDir, CliError> {
    tempfile::tempdir().map_err(|err| CliError::output(&err))
}

/// The result of the checks on one version.
pub(super) struct Side {
    /// The findings and the gates.
    pub report: CheckReport,
    /// The clone groups behind the duplication findings.
    pub clones: Clones,
}

/// The clone groups of a run, with the lines and the functions of each copy.
pub(super) struct Clones {
    entries: Vec<Entry>,
    /// The index of each group, by fingerprint.
    groups: BTreeMap<String, usize>,
}

impl Clones {
    /// Reads the groups from the baseline file of a run.
    pub fn read(path: &Path) -> Result<Self, CliError> {
        let text = std::fs::read_to_string(path).map_err(|err| CliError::output(&err))?;
        let file: File = serde_json::from_str(&text)
            .map_err(|err| CliError::output(&std::io::Error::other(err)))?;
        let entries: Vec<Entry> = file
            .findings
            .into_iter()
            .filter(|entry| !entry.instances.is_empty())
            .collect();
        let ids = entries.iter().map(|entry| entry.id.clone());
        let groups = ids.zip(0..).collect();
        Ok(Self { entries, groups })
    }

    /// The group of a duplication finding. The fingerprint of the group is the
    /// first part of the identity.
    fn index(&self, finding: &Finding) -> Option<usize> {
        let group = finding.identity.first().filter(|_| is_clone(finding))?;
        self.groups.get(group).copied()
    }

    /// The fingerprint of the clone group of a duplication finding.
    pub fn group(&self, finding: &Finding) -> Option<&str> {
        self.index(finding)
            .map(|index| self.entries[index].id.as_str())
    }

    /// For each finding, returns the matched saved group id when `saved` holds
    /// it. A clone group also matches a saved group after an edit of its copies.
    pub fn matched_ids(&self, saved: &Loaded, findings: &[Finding]) -> Vec<Option<String>> {
        let mut groups: Vec<Option<String>> = self
            .entries
            .iter()
            .map(|entry| saved.absorbs_entry(entry).then(|| entry.id.clone()))
            .collect();
        let open: Vec<usize> = (0..groups.len())
            .filter(|&index| groups[index].is_none())
            .collect();
        let refused: Vec<Entry> = open.iter().map(|&i| self.entries[i].clone()).collect();
        for (index, edited_id) in open.into_iter().zip(saved.match_edited_clones(&refused)) {
            groups[index] = edited_id;
        }
        findings
            .iter()
            .map(|finding| match self.index(finding) {
                Some(index) => groups[index].clone(),
                // Each copy asks, so each saved id counts as matched.
                None => {
                    let mut matched = None;
                    for copy in finding.in_each_crate() {
                        let entry = Entry::of(copy);
                        if saved.absorbs_entry(&entry) && matched.is_none() {
                            matched = Some(entry.id);
                        }
                    }
                    matched
                }
            })
            .collect()
    }

    /// For each finding, true when `saved` holds it. A clone group also
    /// matches a saved group after an edit of its copies.
    pub fn absorbed(&self, saved: &Loaded, findings: &[Finding]) -> Vec<bool> {
        self.matched_ids(saved, findings)
            .into_iter()
            .map(|matched| matched.is_some())
            .collect()
    }
}

/// Each place of a finding, the main one first.
pub(super) fn places(finding: &Finding) -> impl Iterator<Item = &Location> {
    std::iter::once(&finding.location).chain(&finding.related_locations)
}

/// Loads the base-commit data, reading from the content-addressed cache when
/// enabled and available, or exporting and analyzing the base commit on a miss.
pub(super) fn load_base(head: &Head<'_>) -> Result<(BaseData, Option<Export>), CliError> {
    let target_dir = head.cache_target_dir();
    let base_sha = &head.changed.base;
    let use_cache = !cache::disabled(head.options.no_cache);
    let key = use_cache.then(|| cache::cache_key(head));
    if let Some(key) = &key
        && let Some(cached) = cache::read(target_dir, key, base_sha)
    {
        return Ok((cached, None));
    }

    let export = head.export()?;
    let data = compute_base(head, &export)?;
    if let Some(key) = &key {
        cache::write(target_dir, key, base_sha, &data);
    }
    Ok((data, Some(export)))
}

/// Runs the checks on the exported base tree and collects all data needed for
/// finding pairing and cleared-complexity detection.
fn compute_base(head: &Head<'_>, export: &Export) -> Result<BaseData, CliError> {
    let root = export.workspace();
    if !root.join("Cargo.toml").is_file() {
        return Ok(BaseData {
            has_workspace: false,
            findings: Vec::new(),
            baseline_entries: Vec::new(),
            finding_lines: BTreeMap::new(),
            manifest_packages: BTreeMap::new(),
            complexity: Vec::new(),
        });
    }
    let temp = folder()?;
    let saved = temp.path().join("base.json");
    let mut options = head.options.check_options(saved.clone());
    options.manifest_path = Some(root.join("Cargo.toml"));
    options.cargo_flags = cargo_flags(head, root);
    let report = check::execute(&options).map_err(|err| {
        CliError::new(
            err.code,
            format!("the check of the base commit stopped: {}", err.message),
        )
        .with_help(HELP)
    })?;
    let baseline_text = std::fs::read_to_string(&saved).map_err(|err| CliError::output(&err))?;
    let baseline_file: File = serde_json::from_str(&baseline_text)
        .map_err(|err| CliError::output(&std::io::Error::other(err)))?;
    let complexity = extract_complexity(&report);
    let finding_lines = collect_finding_lines(root, &report.findings);
    let manifest_packages = report
        .workspace
        .members
        .iter()
        .map(|member| (member.manifest_path.clone(), member.name.clone()))
        .collect();
    Ok(BaseData {
        has_workspace: true,
        findings: report.findings,
        baseline_entries: baseline_file.findings,
        finding_lines,
        manifest_packages,
        complexity,
    })
}

/// Collects the source line text for each finding location in `root`.
fn collect_finding_lines(root: &Path, findings: &[Finding]) -> BTreeMap<(String, u32), String> {
    let mut by_file: BTreeMap<&str, BTreeSet<u32>> = BTreeMap::new();
    for (_, copy) in copies(findings) {
        if let Some(line) = copy.location.line {
            by_file
                .entry(copy.location.path.as_str())
                .or_default()
                .insert(line);
        }
    }
    let mut out = BTreeMap::new();
    for (path, lines) in by_file {
        let Ok(bytes) = std::fs::read(root.join(path)) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for (idx, content) in text.lines().enumerate() {
            let one_based = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            if lines.contains(&one_based) {
                out.insert((path.to_owned(), one_based), content.to_owned());
            }
        }
    }
    out
}

/// The pairing outcome for one head finding against the base commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MatchResult {
    /// `Some(true)` when introduced, `Some(false)` when inherited, `None` when
    /// base comparison was skipped (`--gate all`).
    pub introduced: Option<bool>,
    /// When inherited and strictly worse than base: `(base_metric, head_metric)`.
    pub worsened: Option<(u64, u64)>,
}

impl MatchResult {
    pub const SKIPPED: Self = Self {
        introduced: None,
        worsened: None,
    };
}

/// Compares `findings` against the base-commit data. For each finding, returns
/// `introduced: Some(true)` when the base commit does not have it, and
/// `worsened: Some((base, head))` when an inherited finding became strictly worse.
pub(super) fn compare(
    head: &Head<'_>,
    base: &BaseData,
    clones: &Clones,
    findings: &[Finding],
) -> Vec<MatchResult> {
    if !base.has_workspace {
        return vec![
            MatchResult {
                introduced: Some(true),
                worsened: None,
            };
            findings.len()
        ];
    }
    let loaded = Loaded::from_entries("base.json".to_owned(), base.baseline_entries.clone());
    let matched_clones = clones.matched_ids(&loaded, findings);
    let paired = paired(head, base, findings);
    findings
        .iter()
        .zip(matched_clones.into_iter().zip(paired))
        .map(|(finding, (matched_clone_id, base_idx))| {
            let inherited = if is_clone(finding) {
                matched_clone_id.is_some()
            } else {
                base_idx.is_some()
            };
            let worsened = if inherited {
                if is_clone(finding) {
                    matched_clone_id
                        .as_deref()
                        .and_then(|id| find_base_clone_by_id(base, id))
                        .and_then(|base_finding| worsened_metrics(base_finding, finding))
                } else {
                    base_idx.and_then(|idx| worsened_metrics(&base.findings[idx], finding))
                }
            } else {
                None
            };
            MatchResult {
                introduced: Some(!inherited),
                worsened,
            }
        })
        .collect()
}

fn find_base_clone_by_id<'a>(base: &'a BaseData, base_group_id: &str) -> Option<&'a Finding> {
    base.findings.iter().find(|candidate| {
        is_clone(candidate)
            && candidate
                .identity
                .first()
                .is_some_and(|fp| fp == base_group_id)
    })
}

/// Compares measured metrics of a paired `(base, head)` finding. Returns
/// `Some((base_metric, head_metric))` when `head` is strictly worse than `base`.
fn worsened_metrics(base: &Finding, head: &Finding) -> Option<(u64, u64)> {
    match head.check {
        "complexity" => compare_complexity_metrics(&base.message, &head.message),
        "duplication" => compare_duplication_metrics(&base.message, &head.message),
        "size" => compare_size_metrics(&base.message, &head.message),
        _ => None,
    }
}

fn compare_complexity_metrics(base_msg: &str, head_msg: &str) -> Option<(u64, u64)> {
    if let (Some(b), Some(h)) = (
        extract_u64_after(base_msg, "cognitive complexity "),
        extract_u64_after(head_msg, "cognitive complexity "),
    ) && h > b
    {
        return Some((b, h));
    }
    if let (Some(b), Some(h)) = (
        extract_u64_after(base_msg, "cyclomatic complexity "),
        extract_u64_after(head_msg, "cyclomatic complexity "),
    ) && h > b
    {
        return Some((b, h));
    }
    if let (Some(b), Some(h)) = (extract_crap_tenths(base_msg), extract_crap_tenths(head_msg))
        && h > b
    {
        return Some((b / 10, h / 10));
    }
    None
}

fn compare_duplication_metrics(base_msg: &str, head_msg: &str) -> Option<(u64, u64)> {
    if let (Some(b), Some(h)) = (
        extract_u64_before(base_msg, " tokens"),
        extract_u64_before(head_msg, " tokens"),
    ) && h > b
    {
        return Some((b, h));
    }
    if let (Some(b), Some(h)) = (
        extract_u64_before(base_msg, " lines"),
        extract_u64_before(head_msg, " lines"),
    ) && h > b
    {
        return Some((b, h));
    }
    if let (Some(b), Some(h)) = (
        extract_u64_before(base_msg, " instances"),
        extract_u64_before(head_msg, " instances"),
    ) && h > b
    {
        return Some((b, h));
    }
    None
}

fn compare_size_metrics(base_msg: &str, head_msg: &str) -> Option<(u64, u64)> {
    let b = extract_u64_before(base_msg, " lines")?;
    let h = extract_u64_before(head_msg, " lines")?;
    (h > b).then_some((b, h))
}

fn extract_u64_after(text: &str, marker: &str) -> Option<u64> {
    let rest = text.split_once(marker)?.1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn extract_u64_before(text: &str, marker: &str) -> Option<u64> {
    let prefix = text.split_once(marker)?.0;
    let digits: String = prefix
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse().ok()
}

fn extract_crap_tenths(text: &str) -> Option<u64> {
    let rest = text.split_once("CRAP score of ")?.1;
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let mut parts = token.split('.');
    let whole: u64 = parts.next()?.parse().ok()?;
    let frac: u64 = parts
        .next()
        .and_then(|s| s.chars().next())
        .and_then(|c| c.to_digit(10))
        .map_or(0, u64::from);
    Some(whole * 10 + frac)
}

/// The Cargo flags for the base commit. Its lock file can be missing or old,
/// so the run does not lock it.
pub(super) fn cargo_flags(head: &Head<'_>, base: &Path) -> Vec<String> {
    const LOCK: &str = "Cargo.lock";
    let lock = head.git_root().join(LOCK);
    if lock.is_file() && !base.join(LOCK).exists() {
        // Without the copy, Cargo resolves the versions again.
        let _ = std::fs::copy(lock, base.join(LOCK));
    }
    let mut flags: Vec<String> = head
        .options
        .cargo_flags
        .iter()
        .filter(|flag| *flag != "--locked")
        .map(|flag| {
            if flag == "--frozen" {
                "--offline"
            } else {
                flag
            }
            .to_owned()
        })
        .collect();
    flags.dedup();
    flags
}

/// True for a finding of a clone group. The groups have their own match.
fn is_clone(finding: &Finding) -> bool {
    finding.check == "duplication" && finding.rule != STALE_RULE
}

/// What the match of two findings compares.
struct Traits<'a> {
    finding: &'a Finding,
    /// The identity with the base path of each renamed file.
    identity: Vec<String>,
    /// The base path.
    path: &'a str,
    /// True when the file has a new path.
    moved: bool,
    /// True when the change adds the line.
    added: bool,
    /// The name that the package of the item had in the
    /// base commit, when the change gives the package another name.
    old_package: Option<String>,
    /// The source line, when it has text.
    line: Option<Line>,
    /// The call that breaks a boundary rule. It can have more lines.
    call: Option<&'a Call>,
}

/// A source line, without the indent and the space at its end.
#[derive(PartialEq, Eq)]
struct Line {
    /// The text in front of the column.
    before: String,
    /// The text from the column on.
    after: String,
}

impl Traits<'_> {
    /// True when both findings have the same rule and the same identity. The
    /// identity of a parse error is only its file, so its reason counts too.
    fn same(&self, other: &Self) -> bool {
        let (one, two) = (self.finding, other.finding);
        self.same_rule(other)
            && (self.identity == other.identity || self.same_renamed_item(other))
            && self.same_package(other)
            && (one.check != PARSE || one.message == two.message)
    }

    fn same_rule(&self, other: &Self) -> bool {
        self.finding.check == other.finding.check && self.finding.rule == other.finding.rule
    }

    fn package(&self) -> Option<&str> {
        self.finding
            .owner
            .as_ref()
            .map(|owner| owner.package.as_str())
    }

    fn same_package(&self, new: &Self) -> bool {
        self.package() == new.old_package.as_deref().or_else(|| new.package())
    }

    fn same_source(&self, other: &Self) -> bool {
        self.line.is_some() && self.line == other.line
    }

    fn same_call(&self, other: &Self) -> bool {
        self.call == other.call && self.call.is_some_and(|call| !call.text.is_empty())
    }

    /// How much two places have in common: the receiver of the call, then the
    /// call, then the function around it, then the number of equal characters
    /// next to the column.
    fn likeness(&self, other: &Self) -> (bool, bool, bool, usize) {
        let calls = self.call.zip(other.call);
        let lines = self.line.as_ref().zip(other.line.as_ref());
        let near = lines.map_or(0, |(one, two)| {
            let equal = |(a, b): &(char, char)| a == b;
            let after = one.after.chars().zip(two.after.chars());
            let before = one.before.chars().rev().zip(two.before.chars().rev());
            after.take_while(equal).count() + before.take_while(equal).count()
        });
        (
            calls.is_some_and(|(one, two)| one.receiver == two.receiver),
            calls.is_some_and(|(one, two)| one.text == two.text),
            calls.is_some_and(|(one, two)| one.function == two.function),
            near,
        )
    }

    /// The crate, the module path with the name, and the kind of an item.
    fn item(&self) -> Option<(&str, &str, &str)> {
        match self.identity.as_slice() {
            [krate, item, kind] if self.finding.check == "visibility" => Some((krate, item, kind)),
            _ => None,
        }
    }

    /// True when only the new name of the package changes the identity of an
    /// item. The name of the crate follows the package, or the item is in the
    /// same file.
    fn same_renamed_item(&self, new: &Self) -> bool {
        let (Some(old_name), Some(new_name)) = (&new.old_package, new.package()) else {
            return false;
        };
        let (Some(one), Some(two)) = (self.item(), new.item()) else {
            return false;
        };
        let follows = one.0 == crate_name(old_name) && two.0 == crate_name(new_name);
        (one.1, one.2) == (two.1, two.2) && (follows || self.path == new.path)
    }

    /// True when only the new path of the file changes the module of an item.
    fn same_moved_item(&self, new: &Self) -> bool {
        let (Some(one), Some(two)) = (&self.finding.owner, &new.finding.owner) else {
            return false;
        };
        new.moved
            && new.item().is_some()
            && self.same_package(new)
            && self.path == new.path
            && self.same_rule(new)
            && self.identity.last() == new.identity.last()
            && one.path_in_file == two.path_in_file
            && self.same_source(new)
    }
}

/// The files of one version, read once.
struct Sources<'a> {
    root: &'a Path,
    texts: BTreeMap<String, String>,
}

impl<'a> Sources<'a> {
    const fn new(root: &'a Path) -> Self {
        Self {
            root,
            texts: BTreeMap::new(),
        }
    }

    fn text(&mut self, path: &str) -> &str {
        self.texts.entry(path.to_owned()).or_insert_with(|| {
            std::fs::read(self.root.join(path))
                .map_or_default(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        })
    }

    /// The line of a place.
    fn line(&mut self, place: &Location) -> Option<Line> {
        let index = usize::try_from(place.line?).ok()?.checked_sub(1)?;
        let line = self.text(&place.path).lines().nth(index)?;
        split_line(line, place.column)
    }

    fn traits<'f>(
        &mut self,
        finding: &'f Finding,
        renames: &'f BTreeMap<String, String>,
    ) -> Traits<'f> {
        let line = self.line(&finding.location);
        build_traits(finding, renames, line)
    }
}

fn split_line(line: &str, column: Option<u32>) -> Option<Line> {
    let skipped = usize::try_from(column.unwrap_or(1)).ok()?.checked_sub(1)?;
    let column = line.char_indices().nth(skipped);
    let (before, after) = line.split_at(column.map_or(line.len(), |(column, _)| column));
    let line = Line {
        before: before.trim_start().to_owned(),
        after: after.trim_end().to_owned(),
    };
    let blank = line.before.is_empty() && line.after.is_empty();
    (!blank).then_some(line)
}

fn build_traits<'f>(
    finding: &'f Finding,
    renames: &'f BTreeMap<String, String>,
    line: Option<Line>,
) -> Traits<'f> {
    let mut identity = finding.identity.clone();
    // The manifest names the package of a dependency. An empty part stays
    // for the workspace table.
    if finding.check == "deps"
        && finding.rule != STALE_RULE
        && let Some(package) = identity.get_mut(1).filter(|name| !name.is_empty())
    {
        "package".clone_into(package);
    }
    // The third part of a boundary violation is the text of the rule.
    let pattern = (finding.check == "boundaries").then_some(2);
    for place in places(finding) {
        if let Some(old) = renames.get(&place.path) {
            let parts = identity.iter_mut().enumerate();
            for (_, part) in parts.filter(|(index, _)| Some(*index) != pattern) {
                *part = part.replace(&place.path, old);
            }
        }
    }
    let place = &finding.location;
    let old = renames.get(&place.path);
    Traits {
        finding,
        identity,
        path: old.unwrap_or(&place.path),
        moved: old.is_some(),
        added: false,
        old_package: None,
        line,
        call: finding.call.as_ref(),
    }
}

/// The old name of each package that has another name in the same manifest.
fn renamed_packages(
    head: &Head<'_>,
    manifest_packages: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let members = &head.workspace.members;
    members
        .iter()
        .filter_map(|member| {
            let path = &member.manifest_path;
            let path = head.diff.renames.get(path).unwrap_or(path);
            let old = manifest_packages.get(path)?;
            let gone = members.iter().all(|member| member.name != *old);
            gone.then(|| (member.name.clone(), old.clone()))
        })
        .collect()
}

/// For each finding of `now`, true when it has a base finding. One base finding
/// pairs with one finding. The surest signs pair first, so a new violation next
/// to an old one does not take its place.
///
/// The copies of a finding in a shared file pair one by one. One pair is sufficient
/// for the finding, because the crate of its id can be new. When each crate gets its
/// own file, the copies of one base finding pair with two findings. When one file
/// replaces two files, two base findings pair with one finding. But two findings in
/// one module are two items, so they never pair with the same finding.
fn paired(head: &Head<'_>, base: &BaseData, now: &[Finding]) -> Vec<Option<usize>> {
    type Test = fn(&Traits<'_>, &Traits<'_>) -> bool;
    const TESTS: [Test; 6] = [
        // A line that the change does not touch goes before each added line.
        |old, new| old.same(new) && old.same_source(new) && !new.added && old.call == new.call,
        |old, new| old.same(new) && old.same_source(new) && !new.added,
        |old, new| old.same(new) && old.same_source(new) && old.call == new.call,
        |old, new| old.same(new) && old.same_call(new),
        |old, new| old.same(new),
        |old, new| old.same_moved_item(new),
    ];
    let unchanged = BTreeMap::new();
    let mut sources = Sources::new(head.head_root());
    let renamed = renamed_packages(head, &base.manifest_packages);
    let (old_findings, new_findings) = (base.findings.as_slice(), now);
    let now: Vec<(usize, Traits<'_>)> = copies(new_findings)
        .map(|(index, finding)| {
            let mut traits = sources.traits(finding, &head.diff.renames);
            let old = |name: &str| renamed.get(name).cloned();
            traits.old_package = traits.package().and_then(old);
            let place = &finding.location;
            traits.added = place
                .line
                .is_some_and(|line| head.diff.first_added(&place.path, line, line).is_some());
            (index, traits)
        })
        .collect();
    let all = || now.iter().map(|(_, new)| new);
    let paths: BTreeSet<&str> = all().map(|new| new.path).collect();
    let ids: BTreeSet<&str> = all().map(|new| new.finding.id.as_str()).collect();
    let items: BTreeSet<&str> = all().filter_map(Traits::item).map(|i| i.1).collect();
    let mut open: Vec<(usize, Traits<'_>)> = copies(old_findings)
        .filter(|(_, finding)| !is_clone(finding))
        // An item can move to another file and keep its name.
        .filter(|(_, finding)| {
            paths.contains(finding.location.path.as_str())
                || ids.contains(finding.id.as_str())
                || finding
                    .identity
                    .get(1)
                    .is_some_and(|item| items.contains(item.as_str()))
        })
        .map(|(index, finding)| {
            let line = finding.location.line.and_then(|line_no| {
                let text = base
                    .finding_lines
                    .get(&(finding.location.path.clone(), line_no))?;
                split_line(text, finding.location.column)
            });
            (index, build_traits(finding, &unchanged, line))
        })
        .collect();
    // For each base finding the findings that it pairs with, and the other way round.
    let mut news: Vec<Vec<usize>> = vec![Vec::new(); old_findings.len()];
    let mut olds: Vec<Vec<usize>> = vec![Vec::new(); new_findings.len()];
    let fits = |findings: &[Finding], pairs: &[usize], one: usize| {
        let mut others = pairs.iter().filter(|&&other| other != one);
        others.all(|&other| !findings[other].shares_a_module(&findings[one]))
    };
    let mut used = vec![false; now.len()];
    for test in TESTS {
        open.retain(|(from, old)| {
            let left = now.iter().zip(&mut used);
            // A new line can have the text of an old one, and a new call can
            // stand on the line of an old one.
            let best = left
                .filter(|((to, new), used)| {
                    !**used
                        && test(old, new)
                        && fits(new_findings, &news[*from], *to)
                        && fits(old_findings, &olds[*to], *from)
                })
                .min_by_key(|((_, new), _)| {
                    let elsewhere = old.path != new.path;
                    (new.added, Reverse(old.likeness(new)), elsewhere)
                });
            let Some(((to, _), used)) = best else {
                return true;
            };
            *used = true;
            news[*from].push(*to);
            olds[*to].push(*from);
            false
        });
    }
    olds.iter().map(|olds| olds.first().copied()).collect()
}

/// Each finding in each crate that holds its file, with the index of the finding.
fn copies(findings: &[Finding]) -> impl Iterator<Item = (usize, &Finding)> {
    let findings = findings.iter().enumerate();
    findings.flat_map(|(index, finding)| finding.in_each_crate().map(move |copy| (index, copy)))
}
