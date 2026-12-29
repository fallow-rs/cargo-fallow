//! The base of an audit: the ref, the findings of the base commit, and the
//! match between the findings of the two versions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::Head;
use crate::baseline::{Entry, File, Loaded};
use crate::check::{self, report::CheckReport};
use crate::diff::git;
use crate::error::{CliError, ErrorCode};
use crate::finding::{Finding, Location, fingerprint, id_rule};
use crate::hooks::base::Export;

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
        let line = |args: &[&str]| {
            let output = git(root, args).ok()?;
            let text = String::from_utf8_lossy(&output).trim().to_owned();
            (!text.is_empty()).then_some(text)
        };
        let known = |name: &str| line(&["rev-parse", "--verify", "--quiet", name]).is_some();
        let remote = line(&[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ])
        .filter(|name| !tracks_itself(name, line(&["branch", "--show-current"]).as_deref()))
        .or_else(|| {
            line(&[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ])
        })
        .filter(|name| known(name))
        .or_else(|| find(&["origin/main", "origin/master"], known));
        if let Some(reference) = remote {
            return Ok(Self {
                description: Some(format!("merge-base with {reference}")),
                reference,
                flag: "--base",
            });
        }
        let has_origin = line(&["config", "--get", "remote.origin.url"]).is_some();
        let local = if has_origin {
            None
        } else {
            find(&["main", "master"], known)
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

/// True when the upstream is the pushed copy of the current branch. The merge
/// base with that copy leaves out each pushed commit of the change.
fn tracks_itself(upstream: &str, branch: Option<&str>) -> bool {
    let name = upstream.split_once('/').map_or(upstream, |(_, name)| name);
    branch == Some(name) && !matches!(name, "main" | "master")
}

fn find(names: &[&str], known: impl Fn(&str) -> bool) -> Option<String> {
    names
        .iter()
        .find(|name| known(name))
        .map(|name| (*name).to_owned())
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
    /// The index of the group of each duplication finding, by finding id.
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
        let mut groups = BTreeMap::new();
        for (index, entry) in entries.iter().enumerate() {
            for copy in &entry.instances {
                let line = copy.start_line.to_string();
                let parts = [
                    entry.check.as_str(),
                    id_rule(&entry.rule),
                    &entry.id,
                    &copy.file,
                    &line,
                ];
                groups.insert(fingerprint(&parts), index);
            }
        }
        Ok(Self { entries, groups })
    }

    /// The group of a duplication finding. A second copy on the same line has
    /// its column in the id, so its place finds the group.
    fn index(&self, finding: &Finding) -> Option<usize> {
        if finding.check != "duplication" {
            return None;
        }
        self.groups.get(&finding.id).copied().or_else(|| {
            self.entries
                .iter()
                .position(|entry| finding.message.contains(&entry.id))
        })
    }

    /// The fingerprint of the clone group of a duplication finding.
    pub fn group(&self, finding: &Finding) -> Option<&str> {
        self.index(finding)
            .map(|index| self.entries[index].id.as_str())
    }

    /// For each finding, true when `saved` holds it. A clone group also
    /// matches a saved group after an edit of its copies.
    pub fn absorbed(&self, saved: &Loaded, findings: &[Finding]) -> Vec<bool> {
        let mut groups: Vec<bool> = self
            .entries
            .iter()
            .map(|entry| saved.absorbs_entry(entry))
            .collect();
        let open: Vec<usize> = (0..groups.len()).filter(|&index| !groups[index]).collect();
        let refused: Vec<Entry> = open.iter().map(|&i| self.entries[i].clone()).collect();
        for (index, edited) in open.into_iter().zip(saved.absorbs_edited_clones(&refused)) {
            groups[index] = edited;
        }
        findings
            .iter()
            .map(|finding| match self.index(finding) {
                Some(index) => groups[index],
                None => saved.absorbs_entry(&Entry::of(finding)),
            })
            .collect()
    }
}

/// Each place of a finding, the main one first.
pub(super) fn places(finding: &Finding) -> impl Iterator<Item = &Location> {
    std::iter::once(&finding.location).chain(&finding.related_locations)
}

/// Runs the checks on the base commit. For each finding of `findings`, true
/// when the base commit does not have it.
pub(super) fn compare(
    head: &Head<'_>,
    export: &Export,
    clones: &Clones,
    findings: &[Finding],
) -> Result<Vec<Option<bool>>, CliError> {
    let root = export.workspace();
    if !root.join("Cargo.toml").is_file() {
        return Ok(vec![Some(true); findings.len()]);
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
    let absorbed = clones.absorbed(&Loaded::read(&saved)?, findings);
    let mut leftovers = Leftovers::new(head, root, &report.findings, findings);
    Ok(findings
        .iter()
        .zip(absorbed)
        .map(|(finding, absorbed)| Some(!absorbed && !leftovers.take(finding)))
        .collect())
}

/// The Cargo flags for the base commit. Its lock file can be missing or old,
/// so the run does not lock it.
pub(super) fn cargo_flags(head: &Head<'_>, base: &Path) -> Vec<String> {
    const LOCK: &str = "Cargo.lock";
    let lock = head.workspace.root.as_std_path().join(LOCK);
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

/// The parts that name a finding without its id: the check, the rule, the
/// base path and a text.
type Key = (&'static str, String, String, String);

/// The base findings, for the pairs that the baseline file does not give. The
/// file has no parse error and no stale suppression. The id of a stale
/// suppression has its line, and most ids have the path of the file, so a move
/// changes them. The message and the source line find these pairs.
struct Leftovers<'a> {
    head: &'a Head<'a>,
    /// The ids of the base findings.
    ids: BTreeSet<&'a str>,
    messages: BTreeMap<Key, usize>,
    lines: BTreeMap<Key, usize>,
}

impl<'a> Leftovers<'a> {
    fn new(head: &'a Head<'a>, root: &Path, base: &'a [Finding], now: &[Finding]) -> Self {
        let mut leftovers = Self {
            head,
            ids: base.iter().map(|finding| finding.id.as_str()).collect(),
            messages: BTreeMap::new(),
            lines: BTreeMap::new(),
        };
        let renamed: Vec<&str> = head.diff.renames.values().map(String::as_str).collect();
        let known: BTreeSet<&str> = now.iter().map(|finding| finding.id.as_str()).collect();
        for finding in base {
            if known.contains(finding.id.as_str()) || finding.check == "duplication" {
                continue;
            }
            let path = finding.location.path.as_str();
            let key = key(finding, path, finding.message.clone());
            *leftovers.messages.entry(key).or_default() += 1;
            if renamed.contains(&path)
                && let Some(line) = source_line(root, path, finding.location.line)
            {
                let key = self::key(finding, path, line);
                *leftovers.lines.entry(key).or_default() += 1;
            }
        }
        leftovers
    }

    /// True when a base finding is the same finding. A base finding matches
    /// one finding of each kind of key.
    fn take(&mut self, finding: &Finding) -> bool {
        if finding.check == "duplication" {
            return false;
        }
        if self.ids.contains(finding.id.as_str()) {
            return true;
        }
        let path = finding.location.path.as_str();
        let old = self.head.diff.renames.get(path);
        let base = old.map_or(path, String::as_str);
        let message = finding.message.replace(path, base);
        let line = old.and_then(|_| {
            let root = self.head.workspace.root.as_std_path();
            source_line(root, path, finding.location.line)
        });
        let by_message = spend(&mut self.messages, &key(finding, base, message));
        let by_line = line.is_some_and(|line| spend(&mut self.lines, &key(finding, base, line)));
        by_message || by_line
    }
}

fn key(finding: &Finding, path: &str, text: String) -> Key {
    (finding.check, finding.rule.clone(), path.to_owned(), text)
}

/// Uses one entry of the key. False when none is left.
fn spend(counts: &mut BTreeMap<Key, usize>, key: &Key) -> bool {
    match counts.get_mut(key) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    }
}

/// The trimmed text of a line of a file.
fn source_line(root: &Path, path: &str, line: Option<u32>) -> Option<String> {
    let index = usize::try_from(line?).ok()?.checked_sub(1)?;
    let text = std::fs::read_to_string(root.join(path)).ok()?;
    text.lines()
        .nth(index)
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pushed_copy_of_a_branch_is_not_its_base() {
        assert!(tracks_itself("origin/feat/a", Some("feat/a")));
        assert!(!tracks_itself("origin/main", Some("feat/a")));
        assert!(!tracks_itself("origin/main", Some("main")));
    }
}
