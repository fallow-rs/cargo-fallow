//! The facts of a review brief: the module graph around the change, and the
//! manifests and the public API of both versions.

use std::collections::{BTreeMap, BTreeSet};

use super::brief::{
    AffectedDirectory, CoordinationGap, Decision, DecisionCategory, DiffTriage, ImpactClosure,
    ReviewDeltas, ReviewPartition, ReviewUnit, Signal,
};
use super::report::AuditReport;
use super::{Head, base};
use crate::api::{self, ApiOptions, Change};
use crate::deps::manifest::{Section, entries};
use crate::diff::{member_dirs, owner};
use crate::error::CliError;
use crate::format::Format;
use crate::graph;
use crate::hooks::base::Export;
use crate::policy::GatePolicy;
use crate::scope::ScopeArgs;
use crate::suppress::STALE_RULE;
use crate::workspace::{self, Link, LinkKind, Member, Workspace};

/// The most affected files in the brief.
const AFFECTED_CAP: usize = 10;

/// The most folders, and the most direct uses, in the brief.
const LIST_CAP: usize = 25;

/// The facts of the change.
pub(super) struct Facts {
    pub triage: DiffTriage,
    pub partition: ReviewPartition,
    pub impact: ImpactClosure,
    pub deltas: ReviewDeltas,
    pub decisions: Vec<Decision>,
}

/// Reads the facts of the change.
pub(super) fn facts(
    head: &Head<'_>,
    report: &AuditReport,
    export: &Export,
) -> Result<Facts, CliError> {
    let graph = graph::build(&head.workspace, &graph::Production::default());
    let uses = Uses::new(
        crate::trace::path::file_imports(&graph),
        &head.changed.files,
    );
    let mut deltas = ReviewDeltas::default();
    let mut signals = boundaries(report, &uses, &mut deltas);
    let root = export.workspace();
    let manifest = root.join("Cargo.toml");
    // Each member and each library is new when the base has no workspace.
    let before = manifest
        .is_file()
        .then(|| workspace::load(Some(&manifest), &base::cargo_flags(head, root)))
        .transpose()?;
    let members = before.as_ref().map_or(&[][..], |before| &before.members);
    signals.extend(packages(head, members, &uses, &mut deltas));
    signals.extend(public_api(head, before.as_ref(), &uses, &mut deltas)?);
    let files = &head.diff.listed;
    Ok(Facts {
        triage: DiffTriage::new(files.len(), head.diff.hunks, head.diff.net_lines),
        partition: partition(files, &uses.imports),
        impact: uses.impact(),
        deltas,
        decisions: signals.into_iter().map(Decision::from).collect(),
    })
}

/// The uses between the files of the workspace.
struct Uses<'a> {
    changed: &'a BTreeSet<String>,
    imports: BTreeMap<String, BTreeMap<String, u32>>,
    /// The files that use each file, with the line of the first use.
    users: BTreeMap<String, BTreeMap<String, u32>>,
}

impl<'a> Uses<'a> {
    fn new(
        imports: BTreeMap<String, BTreeMap<String, u32>>,
        changed: &'a BTreeSet<String>,
    ) -> Self {
        let mut users: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
        for (from, targets) in &imports {
            for (to, line) in targets {
                users
                    .entry(to.clone())
                    .or_default()
                    .insert(from.clone(), *line);
            }
        }
        Self {
            changed,
            imports,
            users,
        }
    }

    /// The files outside the diff that use a file for which `anchor` is true:
    /// the number of direct ones, and all of them.
    fn affected(&self, anchor: impl Fn(&str) -> bool) -> (usize, BTreeSet<&str>) {
        let mut open: Vec<&str> = self
            .users
            .keys()
            .map(String::as_str)
            .filter(|file| anchor(file))
            .collect();
        let outside = |file: &str| !anchor(file) && !self.changed.contains(file);
        let direct: BTreeSet<&str> = open
            .iter()
            .flat_map(|file| self.users[*file].keys())
            .map(String::as_str)
            .filter(|file| outside(file))
            .collect();
        let mut seen: BTreeSet<&str> = open.iter().copied().collect();
        while let Some(file) = open.pop() {
            for user in self.users.get(file).into_iter().flat_map(BTreeMap::keys) {
                if seen.insert(user) {
                    open.push(user);
                }
            }
        }
        seen.retain(|file| outside(file));
        (direct.len(), seen)
    }

    fn impact(&self) -> ImpactClosure {
        let (_, affected) = self.affected(|file| self.changed.contains(file));
        let mut dirs: BTreeMap<&str, usize> = BTreeMap::new();
        for file in &affected {
            *dirs.entry(folder(file)).or_default() += 1;
        }
        let mut dirs: Vec<(&str, usize)> = dirs.into_iter().collect();
        dirs.sort_by_key(|(dir, count)| (std::cmp::Reverse(*count), *dir));
        let gaps: Vec<CoordinationGap> = self
            .changed
            .iter()
            .filter_map(|file| Some((file, self.users.get(file)?)))
            .flat_map(|(file, users)| {
                users
                    .iter()
                    .filter(|(user, _)| !self.changed.contains(*user))
                    .map(|(user, line)| CoordinationGap {
                        changed_file: file.clone(),
                        consumer_file: user.clone(),
                        line: *line,
                    })
            })
            .collect();
        ImpactClosure {
            affected_count: affected.len(),
            affected_not_shown: affected
                .iter()
                .take(AFFECTED_CAP)
                .map(|file| (*file).to_owned())
                .collect(),
            affected_by_dir_omitted: dirs.len().saturating_sub(LIST_CAP),
            affected_by_dir: dirs
                .into_iter()
                .take(LIST_CAP)
                .map(|(dir, count)| AffectedDirectory {
                    dir: dir.to_owned(),
                    count,
                })
                .collect(),
            coordination_gap_omitted: gaps.len().saturating_sub(LIST_CAP),
            coordination_gap: gaps.into_iter().take(LIST_CAP).collect(),
        }
    }
}

/// The folder of a path, or an empty string for the workspace root.
fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The number of folders that each folder waits for, directly or through other
/// folders, with itself. The number is equal in a cycle, and larger for a folder
/// that waits for the cycle from outside.
fn reach<'a>(waits: &BTreeMap<&'a str, BTreeSet<&'a str>>) -> BTreeMap<&'a str, usize> {
    let count = |from: &'a str| {
        let mut seen = BTreeSet::from([from]);
        let mut open = vec![from];
        while let Some(unit) = open.pop() {
            for next in waits.get(unit).into_iter().flatten().copied() {
                if seen.insert(next) {
                    open.push(next);
                }
            }
        }
        seen.len()
    };
    waits.keys().map(|&unit| (unit, count(unit))).collect()
}

/// The changed files by folder. A folder comes after each folder that it
/// imports from. In a cycle, the first name comes first.
fn partition(
    files: &BTreeSet<String>,
    imports: &BTreeMap<String, BTreeMap<String, u32>>,
) -> ReviewPartition {
    let mut units: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for file in files {
        units.entry(folder(file)).or_default().push(file.clone());
    }
    let mut waits: BTreeMap<&str, BTreeSet<&str>> = units
        .iter()
        .map(|(&unit, files)| {
            let needs = files
                .iter()
                .filter_map(|file| imports.get(file))
                .flat_map(BTreeMap::keys)
                .filter(|target| files_contain(&units, target))
                .map(|target| folder(target))
                .filter(|target| *target != unit)
                .collect();
            (unit, needs)
        })
        .collect();
    let reach = reach(&waits);
    let mut order = Vec::new();
    // Each folder that a folder waits for from outside its cycle has a smaller
    // reach, so a cycle ends before a folder that waits for it.
    while let Some(next) = waits
        .iter()
        .min_by_key(|(unit, needs)| (reach.get(*unit), !needs.is_empty()))
        .map(|(unit, _)| *unit)
    {
        waits.remove(next);
        for needs in waits.values_mut() {
            needs.remove(next);
        }
        order.push(next.to_owned());
    }
    ReviewPartition {
        order,
        units: units
            .into_iter()
            .map(|(unit, files)| ReviewUnit {
                unit: unit.to_owned(),
                files,
            })
            .collect(),
    }
}

/// True when `file` is a changed file.
fn files_contain(units: &BTreeMap<&str, Vec<String>>, file: &String) -> bool {
    units
        .get(folder(file))
        .is_some_and(|files| files.contains(file))
}

/// The decisions of the introduced boundary violations, one for each rule and
/// file.
fn boundaries(report: &AuditReport, uses: &Uses<'_>, deltas: &mut ReviewDeltas) -> Vec<Signal> {
    let mut found: BTreeMap<String, Signal> = BTreeMap::new();
    for entry in &report.findings {
        let finding = &entry.finding;
        if finding.check != "boundaries"
            || finding.rule == STALE_RULE
            || entry.introduced != Some(true)
        {
            continue;
        }
        let path = &finding.location.path;
        let key = format!("{}::{path}", finding.rule);
        if found.contains_key(&key) {
            continue;
        }
        let (consumers, blast) = uses.affected(|file| file == path);
        let signal = Signal {
            category: DecisionCategory::CouplingBoundary,
            key: format!("boundary:{key}"),
            question: format!("Is the exception to the rule `{}` correct?", finding.rule),
            tradeoff: finding.message.clone(),
            anchor: (path.clone(), finding.location.line.unwrap_or(1)),
            blast: blast.len(),
            consumers,
        };
        found.insert(key, signal);
    }
    deltas.boundary_introduced = found.keys().cloned().collect();
    found.into_values().collect()
}

/// The new members and the new dependencies. A dependency that another member
/// had before the change, and a dev-dependency, is no decision.
fn packages(
    head: &Head<'_>,
    before: &[Member],
    uses: &Uses<'_>,
    deltas: &mut ReviewDeltas,
) -> Vec<Signal> {
    let known: BTreeSet<(&str, bool)> = before.iter().flat_map(linked).collect();
    let mut signals = Vec::new();
    for member in &head.workspace.members {
        let old = before.iter().find(|old| old.name == member.name);
        if old.is_none() {
            deltas.workspace_package_added.push(member.name.clone());
        }
        let had: BTreeSet<(&str, bool)> = old.into_iter().flat_map(linked).collect();
        for link in new_links(member, &had) {
            let key = format!("{}::{}", member.manifest_path, link.package);
            let list = if link.workspace {
                &mut deltas.workspace_dependency_added
            } else {
                &mut deltas.dependency_added
            };
            list.push(key.clone());
            let decides = link.workspace || !known.contains(&identity(link));
            if decides && link.kind != LinkKind::Dev {
                signals.push(dependency(head, member, link, &key, uses));
            }
        }
    }
    signals
}

/// The packages that a member depends on.
fn linked(member: &Member) -> impl Iterator<Item = (&str, bool)> {
    member.links.iter().map(identity)
}

/// The name of the package, and if it is a member. An external package can have
/// the name of a member.
fn identity(link: &Link) -> (&str, bool) {
    (&link.package, link.workspace)
}

/// One link for each package that the member did not depend on. A normal or a
/// build link comes before a dev link of the same package.
fn new_links<'a>(member: &'a Member, had: &BTreeSet<(&str, bool)>) -> Vec<&'a Link> {
    let mut links: Vec<&Link> = member
        .links
        .iter()
        .filter(|link| !had.contains(&identity(link)))
        .collect();
    links.sort_by_key(|link| (identity(link), link.kind == LinkKind::Dev));
    links.dedup_by_key(|link| identity(link));
    links
}

/// The decision of a new dependency.
fn dependency(head: &Head<'_>, member: &Member, link: &Link, key: &str, uses: &Uses<'_>) -> Signal {
    let (name, package) = (&member.name, &link.package);
    let (category, question) = if link.workspace {
        (
            DecisionCategory::CouplingBoundary,
            format!("Must `{name}` depend on `{package}`?"),
        )
    } else {
        (
            DecisionCategory::Dependency,
            format!("Does the workspace need the new package `{package}`?"),
        )
    };
    // The folder of a root package also holds the other members.
    let dirs = member_dirs(&head.workspace);
    let (consumers, blast) = uses.affected(|file| owner(&dirs, file) == member.manifest_path);
    Signal {
        category,
        key: format!(
            "{}:{key}",
            if link.workspace {
                "member"
            } else {
                "dependency"
            }
        ),
        question,
        tradeoff: format!(
            "`{name}` now builds with `{package}`. The number of files outside the diff that use `{name}` directly is {consumers}."
        ),
        anchor: (
            member.manifest_path.clone(),
            manifest_line(head, &member.manifest_path, link),
        ),
        blast: blast.len(),
        consumers,
    }
}

/// The line of the dependency in its table of the manifest, or 1.
fn manifest_line(head: &Head<'_>, manifest: &str, link: &Link) -> u32 {
    let path = head.workspace.root.as_std_path().join(manifest);
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let section = match link.kind {
        LinkKind::Normal => Section::Normal,
        LinkKind::Dev => Section::Dev,
        LinkKind::Build => Section::Build,
    };
    let key = link.rename.as_ref().unwrap_or(&link.package);
    let platform = link.platform.as_deref().map(without_trailing_commas);
    entries(&text)
        .into_iter()
        .find(|entry| {
            entry.section == section
                && entry.key == *key
                && entry.platform.as_deref().map(without_trailing_commas) == platform
        })
        .map_or(1, |entry| entry.line)
}

/// The platform text without spaces and trailing commas. Cargo leaves out such
/// a comma. The text in quotes stays.
fn without_trailing_commas(platform: &str) -> String {
    let mut text = String::new();
    let mut quoted = false;
    for ch in platform.chars() {
        if ch.is_whitespace() && !quoted {
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
        } else if ch == ')' && !quoted && text.ends_with(',') {
            text.pop();
        }
        text.push(ch);
    }
    text
}

/// The changes of the public API, with one decision for each library.
fn public_api(
    head: &Head<'_>,
    before: Option<&Workspace>,
    uses: &Uses<'_>,
    deltas: &mut ReviewDeltas,
) -> Result<Vec<Signal>, CliError> {
    let options = ApiOptions {
        manifest_path: None,
        format: Format::Json,
        quiet: head.options.quiet,
        scope: ScopeArgs {
            packages: head.options.packages.clone(),
            ..ScopeArgs::default()
        },
        cargo_flags: Vec::new(),
        base: head.changed.base.clone(),
        gate_policy: GatePolicy::ReportOnly,
        public_crate: Vec::new(),
        all_published: false,
    };
    let commit = head.changed.base.clone();
    let (_, checked) = api::compare_workspaces(
        &options,
        &head.workspace,
        before,
        commit,
        options.plan(&head.workspace)?,
    );
    let report = checked.report;
    deltas.public_api_added = report.summary.added;
    deltas.public_api_removed = report.summary.removed;
    deltas.public_api_changed = report.summary.changed;
    deltas.public_api_skipped = report
        .summary
        .skipped_packages
        .iter()
        .map(|skipped| format!("{}: {}", skipped.package, skipped.reason))
        .collect();
    let mut crates: BTreeMap<&str, Vec<&api::Finding>> = BTreeMap::new();
    for finding in &report.findings {
        crates.entry(&finding.krate).or_default().push(finding);
    }
    Ok(crates
        .into_iter()
        .filter_map(|(name, findings)| {
            // The first change that can break a user, else the first change.
            let anchor = findings
                .iter()
                .find(|finding| finding.change != Change::Added)
                .or_else(|| findings.first())?;
            let files: BTreeSet<&str> = findings.iter().map(|f| f.file.as_str()).collect();
            let (consumers, blast) = uses.affected(|file| files.contains(file));
            let removed = findings.iter().filter(|f| f.breaking).count();
            Some(Signal {
                category: DecisionCategory::PublicApiContract,
                key: format!("public-api:{name}"),
                question: format!("Must the library `{name}` support this API?"),
                tradeoff: format!(
                    "Changes of the public API: {}. Removals with no breaking version: {removed}. Users outside the workspace are not visible here.",
                    findings.len()
                ),
                anchor: (anchor.file.clone(), anchor.line),
                blast: blast.len(),
                consumers,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn imports(edges: &[(&str, &str)]) -> BTreeMap<String, BTreeMap<String, u32>> {
        let mut map: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
        for (from, to) in edges {
            map.entry((*from).to_owned())
                .or_default()
                .insert((*to).to_owned(), 1);
        }
        map
    }

    #[test]
    fn a_folder_comes_after_its_imports_and_a_cycle_ends() {
        let files = paths(&["a/x.rs", "b/x.rs", "c/x.rs", "d/x.rs"]);
        let edges = imports(&[
            ("a/x.rs", "c/x.rs"),
            ("b/x.rs", "d/x.rs"),
            ("d/x.rs", "b/x.rs"),
            // A file outside the change gives no order.
            ("c/x.rs", "a/other.rs"),
        ]);
        assert_eq!(partition(&files, &edges).order, ["c", "a", "b", "d"]);
    }

    #[test]
    fn a_folder_outside_a_cycle_comes_after_the_cycle() {
        let files = paths(&["a/x.rs", "b/x.rs", "c/x.rs"]);
        let edges = imports(&[
            ("a/x.rs", "b/x.rs"),
            ("b/x.rs", "c/x.rs"),
            ("c/x.rs", "b/x.rs"),
        ]);
        assert_eq!(partition(&files, &edges).order, ["b", "c", "a"]);
    }

    #[test]
    fn the_impact_follows_the_uses_and_leaves_out_the_change() {
        let changed = paths(&["a.rs", "b.rs"]);
        let edges = imports(&[("b.rs", "a.rs"), ("x/c.rs", "b.rs"), ("x/d.rs", "x/c.rs")]);
        let impact = Uses::new(edges, &changed).impact();
        assert_eq!(impact.affected_not_shown, ["x/c.rs", "x/d.rs"]);
        assert_eq!(impact.affected_by_dir[0].count, 2);
        assert_eq!(impact.coordination_gap.len(), 1);
    }
}
