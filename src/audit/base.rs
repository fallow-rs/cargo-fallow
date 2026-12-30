//! The base of an audit: the ref, the findings of the base commit, and the
//! match between the findings of the two versions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{Head, PARSE};
use crate::baseline::{Entry, File, Loaded};
use crate::check::{self, report::CheckReport};
use crate::deps::manifest::normalize_platform;
use crate::diff::git;
use crate::error::{CliError, ErrorCode};
use crate::finding::{Finding, Location, fingerprint, id_rule};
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
        let line = |args: &[&str]| {
            let output = git(root, args).ok()?;
            let text = String::from_utf8_lossy(&output).trim().to_owned();
            (!text.is_empty()).then_some(text)
        };
        let known = |name: &str| line(&["rev-parse", "--verify", "--quiet", name]).is_some();
        let upstream = line(&[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            concat!("@", "{upstream}"),
        ]);
        let branch = line(&["branch", "--show-current"]);
        let remote = upstream
            .clone()
            .filter(|name| !tracks_itself(name, branch.as_deref()))
            .or_else(|| {
                line(&[
                    "symbolic-ref",
                    "--quiet",
                    "--short",
                    "refs/remotes/origin/HEAD",
                ])
            })
            .filter(|name| known(name))
            .or_else(|| find(&["origin/main", "origin/master"], known))
            // The default branch of a remote with another name.
            .or_else(|| upstream.filter(|_| matches!(branch.as_deref(), Some("main" | "master"))));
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
    branch == Some(name)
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
    let paired = paired(head, root, &report.findings, findings);
    Ok(findings
        .iter()
        .zip(absorbed.into_iter().zip(paired))
        .map(|(finding, (absorbed, paired))| {
            let inherited = if is_clone(finding) { absorbed } else { paired };
            Some(!inherited)
        })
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

/// True for a finding of a clone group. The groups have their own match.
fn is_clone(finding: &Finding) -> bool {
    finding.check == "duplication" && finding.rule != STALE_RULE
}

/// What the match of two findings compares.
struct Traits<'a> {
    finding: &'a Finding,
    /// The identity with the base path of each renamed file, and without the
    /// part of [`position`].
    identity: Vec<String>,
    /// The base path.
    path: &'a str,
    /// True when the file has a new path.
    moved: bool,
    /// The name that the package of the item had in the
    /// base commit, when the change gives the package another name.
    old_package: Option<String>,
    /// The declaration of the dependency.
    target: Option<Target>,
    /// The trimmed source line, and its text from the column on.
    line: Option<(String, String)>,
}

impl Traits<'_> {
    /// True when both findings have the same rule and the same identity. The
    /// identity of a parse error is only its file, so its reason counts too.
    fn same(&self, other: &Self) -> bool {
        let (one, two) = (self.finding, other.finding);
        self.same_rule(other)
            && (self.identity == other.identity
                || self.same_renamed_item(other)
                || self.same_renamed_dependency(other))
            && self.same_target(other)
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

    /// True when both dependencies name the same package.
    fn same_target(&self, other: &Self) -> bool {
        match (&self.target, &other.target) {
            (Some(one), Some(two)) => one.same(two),
            _ => true,
        }
    }

    /// True when only the new name of a package changes the identity of a
    /// dependency: the package of the manifest, or the key of a path dependency.
    fn same_renamed_dependency(&self, new: &Self) -> bool {
        let (
            [file, package, table, platform, key, rest @ ..],
            [new_file, new_package, new_rest @ ..],
        ) = (self.identity.as_slice(), new.identity.as_slice())
        else {
            return false;
        };
        let [new_table, new_platform, new_key, new_rest @ ..] = new_rest else {
            return false;
        };
        let same_key = key == new_key
            || matches!((&self.target, &new.target), (Some(one), Some(two))
                if one.path.is_some() && !one.alias && !two.alias);
        self.finding.check == "deps"
            && (file, table, platform, rest) == (new_file, new_table, new_platform, new_rest)
            && package.is_empty() == new_package.is_empty()
            && same_key
    }

    fn same_source(&self, other: &Self) -> bool {
        self.line.is_some() && self.line == other.line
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

/// What a dependency declaration names.
struct Target {
    /// The package name.
    package: String,
    /// The folder of a path dependency, from the workspace root.
    path: Option<String>,
    /// The repository or the registry, when the declaration names one.
    source: Option<String>,
    /// True when the key is not the package name.
    alias: bool,
    /// True for `workspace = true`.
    inherited: bool,
}

impl Target {
    /// Reads the declaration of `key` in a table of a manifest.
    fn read(text: &str, file: &str, table: &str, platform: &str, key: &str) -> Option<Self> {
        let manifest: toml_edit::DocumentMut = text.parse().ok()?;
        let mut scope = manifest.as_item();
        if !platform.is_empty() {
            let platform = normalize_platform(platform);
            let platforms = scope.get("target")?.as_table_like()?;
            let mut platforms = platforms.iter();
            scope = platforms
                .find(|(name, _)| normalize_platform(name) == platform)?
                .1;
        }
        let entry = match table.strip_prefix("workspace.") {
            Some(table) => scope.get("workspace")?.get(table),
            // Cargo also reads the old spelling `dev_dependencies`.
            None => scope
                .get(table)
                .or_else(|| scope.get(table.replace('-', "_").as_str())),
        }?
        .get(key)?;
        let field = |name: &str| entry.get(name).and_then(toml_edit::Item::as_str);
        let package = field("package").unwrap_or(key);
        let inherited = entry.get("workspace").and_then(toml_edit::Item::as_bool);
        Some(Self {
            package: package.to_owned(),
            path: field("path").map(|path| resolve(folder_of(file), path)),
            source: field("git")
                .or_else(|| field("registry"))
                .map(str::to_owned),
            alias: package != key,
            inherited: inherited == Some(true),
        })
    }

    /// A path names a package better than its name: the name can change, and
    /// two packages can share it.
    fn same(&self, other: &Self) -> bool {
        match (&self.path, &other.path) {
            (Some(one), Some(two)) => one == two,
            (None, None) => (&self.package, &self.source) == (&other.package, &other.source),
            // A package of a registry can have the name of a local package.
            _ => false,
        }
    }
}

/// The folder of a path with `/` separators.
fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The path of the manifest in a folder.
fn manifest_in(folder: &str) -> String {
    if folder.is_empty() {
        "Cargo.toml".to_owned()
    } else {
        format!("{folder}/Cargo.toml")
    }
}

/// The path from `folder`, without `.` and inner `..` parts.
fn resolve(folder: &str, path: &str) -> String {
    let absolute = path.starts_with('/');
    let start = if absolute { "" } else { folder };
    // The empty first part keeps the `/` of an absolute path.
    let mut parts: Vec<&str> = if absolute { vec![""] } else { Vec::new() };
    for part in start.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// The index of the identity part that an edit above the finding changes: a
/// line, or the place among the findings with the same other parts.
fn position(finding: &Finding) -> Option<usize> {
    match finding.check {
        _ if finding.rule == STALE_RULE => Some(2),
        "complexity" => Some(2),
        "boundaries" => Some(3),
        _ => None,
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
    fn line(&mut self, place: &Location) -> Option<&str> {
        let index = usize::try_from(place.line?).ok()?.checked_sub(1)?;
        self.text(&place.path).lines().nth(index)
    }

    /// The path of a folder in this version with each link resolved.
    fn real_folder(&self, folder: &str) -> Option<String> {
        let root = crate::fsio::canonical(self.root).ok()?;
        let real = crate::fsio::canonical(&self.root.join(folder)).ok()?;
        let parts = real.strip_prefix(root).ok()?.iter();
        let parts: Option<Vec<&str>> = parts.map(std::ffi::OsStr::to_str).collect();
        Some(parts?.join("/"))
    }

    /// The declaration of the dependency of a finding, with the base path.
    fn target(&mut self, finding: &Finding, renames: &BTreeMap<String, String>) -> Option<Target> {
        let [file, _, table, platform, key, ..] = finding.identity.as_slice() else {
            return None;
        };
        if finding.check != "deps" {
            return None;
        }
        let mut target = Target::read(self.text(file), file, table, platform, key)?;
        if target.inherited {
            let root = "Cargo.toml";
            target = Target::read(self.text(root), root, "workspace.dependencies", "", key)?;
        }
        if let Some(path) = &mut target.path {
            if let Some(real) = self.real_folder(path) {
                *path = real;
            }
            if let Some(old) = renames.get(&manifest_in(path)) {
                folder_of(old).clone_into(path);
            }
        }
        Some(target)
    }

    fn traits<'f>(
        &mut self,
        finding: &'f Finding,
        renames: &'f BTreeMap<String, String>,
    ) -> Traits<'f> {
        let mut identity = finding.identity.clone();
        if let Some(index) = position(finding).filter(|index| *index < identity.len()) {
            identity.remove(index);
        }
        for place in places(finding) {
            if let Some(old) = renames.get(&place.path) {
                for part in &mut identity {
                    *part = part.replace(&place.path, old);
                }
            }
        }
        let place = &finding.location;
        let old = renames.get(&place.path);
        let skipped = place.column.map_or(0, |column| column.saturating_sub(1));
        let line = self.line(place).map(|line| {
            let rest = line.chars().skip(usize::try_from(skipped).unwrap_or(0));
            (
                line.trim().to_owned(),
                rest.collect::<String>().trim_end().to_owned(),
            )
        });
        Traits {
            finding,
            identity,
            path: old.unwrap_or(&place.path),
            moved: old.is_some(),
            old_package: None,
            target: self.target(finding, renames),
            line: line.filter(|(line, _)| !line.is_empty()),
        }
    }
}

/// The old name of each package that has another name in the same manifest.
fn renamed_packages(head: &Head<'_>, root: &Path) -> BTreeMap<String, String> {
    let members = &head.workspace.members;
    members
        .iter()
        .filter_map(|member| {
            let path = &member.manifest_path;
            let path = head.diff.renames.get(path).unwrap_or(path);
            let text = std::fs::read_to_string(root.join(path)).ok()?;
            let manifest: toml_edit::DocumentMut = text.parse().ok()?;
            let old = manifest.get("package")?.get("name")?.as_str()?;
            let gone = members.iter().all(|member| member.name != old);
            gone.then(|| (member.name.clone(), old.to_owned()))
        })
        .collect()
}

/// For each finding of `now`, true when it has a base finding. One base finding
/// pairs with one finding. The surest signs pair first, so a new violation next
/// to an old one does not take its place.
fn paired(head: &Head<'_>, root: &Path, base: &[Finding], now: &[Finding]) -> Vec<bool> {
    type Test = fn(&Traits<'_>, &Traits<'_>) -> bool;
    const TESTS: [Test; 3] = [
        |old, new| old.same(new) && old.same_source(new),
        |old, new| old.same(new),
        |old, new| old.same_moved_item(new),
    ];
    let unchanged = BTreeMap::new();
    let mut sources = Sources::new(head.workspace.root.as_std_path());
    let renamed = renamed_packages(head, root);
    let now: Vec<Traits<'_>> = now
        .iter()
        .map(|finding| {
            let mut traits = sources.traits(finding, &head.diff.renames);
            let old = |name: &str| renamed.get(name).cloned();
            traits.old_package = traits.package().and_then(old);
            traits
        })
        .collect();
    let paths: BTreeSet<&str> = now.iter().map(|new| new.path).collect();
    let ids: BTreeSet<&str> = now.iter().map(|new| new.finding.id.as_str()).collect();
    let items: BTreeSet<&str> = now.iter().filter_map(Traits::item).map(|i| i.1).collect();
    let mut sources = Sources::new(root);
    let mut open: Vec<Traits<'_>> = base
        .iter()
        .filter(|finding| !is_clone(finding))
        // An item can move to another file and keep its name.
        .filter(|finding| {
            paths.contains(finding.location.path.as_str())
                || ids.contains(finding.id.as_str())
                || finding
                    .identity
                    .get(1)
                    .is_some_and(|item| items.contains(item.as_str()))
        })
        .map(|finding| sources.traits(finding, &unchanged))
        .collect();
    let mut paired = vec![false; now.len()];
    for test in TESTS {
        for (new, paired) in now.iter().zip(&mut paired).filter(|(_, paired)| !**paired) {
            if let Some(index) = open.iter().position(|old| test(old, new)) {
                open.remove(index);
                *paired = true;
            }
        }
    }
    paired
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pushed_copy_of_a_branch_is_not_its_base() {
        assert!(tracks_itself("origin/feat/a", Some("feat/a")));
        assert!(!tracks_itself("origin/main", Some("feat/a")));
        assert!(!tracks_itself("origin/main", None));
    }
}
