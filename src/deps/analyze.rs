//! The rules of the `deps` command.

use crate::fix::deps::fixes;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use cargo_metadata::{DependencyKind, Metadata, Package, PackageId};
use serde_json::Value;

use super::manifest::{self, Entry, Section, normalize_platform};
use super::report::{Action, Finding, Rule, Severity, SkippedPackage};
use super::usage::{self, Context, PackageUsage};
use crate::graph::{Graph, crate_name};
use crate::workspace::{self, Workspace};

/// Why `fix` leaves an entry that turns on features.
const MANUAL_FEATURES: &str = "The entry turns on features, and another dependency can need them through feature unification.";
/// Why `fix` leaves a misplaced entry that a feature names.
const MANUAL_FEATURE_NAMES: &str =
    "A feature of the package names the dependency, and a feature cannot name a dev-dependency.";
/// Why `fix` leaves an entry with an exact version or an upper bound.
const MANUAL_PIN: &str = "The entry can pin the version of the crate for other dependencies.";
/// Why `fix` leaves an entry where a target calls a macro of a crate outside
/// the workspace.
const MANUAL_EXTERNAL_MACRO: &str = "A target uses a macro of a crate outside the workspace, and the code of that macro can use the entry. The macro crate and the entry depend on each other, or the entry is for one platform, so a `cargo check` on this host cannot judge the edit.";
/// What `fix` does for an entry where a target calls a macro of an unrelated
/// crate outside the workspace.
const GUARDED_EXTERNAL_MACRO: &str = "A target uses a macro of a crate outside the workspace, so `cargo fallow fix` runs `cargo check` after the edit and keeps the entry when the build fails.";
/// Why `fix` leaves a workspace entry.
const MANUAL_INHERITED: &str = "A member entry that `fix` keeps inherits it.";

/// The table of the cargo-fallow ignore list in a package.
const PACKAGE_IGNORE_TABLE: &str = "package.metadata.fallow.deps";
/// The table of the cargo-fallow ignore list in the workspace root.
const WORKSPACE_IGNORE_TABLE: &str = "workspace.metadata.fallow.deps";
/// The target kinds that give a crate name to other crates.
const LIB_KINDS: [&str; 6] = ["lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"];

/// The result of the rules.
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    /// The findings, not sorted.
    pub findings: Vec<Finding>,
    /// The packages that the rules did not judge.
    pub skipped: Vec<SkippedPackage>,
}

/// One declared dependency with the facts that the rules need.
#[derive(Clone)]
struct Declared<'a> {
    dependency: &'a cargo_metadata::Dependency,
    key: String,
    section: Section,
    platform: Option<String>,
}

/// The metadata tables of other unused dependency tools whose `ignored` list the
/// run reads.
const MIGRATED_TOOLS: [&str; 2] = ["cargo-shear", "cargo-machete"];

/// The ignore lists of one scope, with the entries that hid a finding.
#[derive(Default)]
struct IgnoreList {
    /// The names of the cargo-fallow list, which the redundant check covers.
    own: Vec<String>,
    /// The names of the cargo-shear and cargo-machete lists, which the run reads
    /// for migration. The redundant check does not cover them.
    migrated: Vec<String>,
    /// The names that hid a finding.
    used: BTreeSet<String>,
}

impl IgnoreList {
    fn from_metadata(value: &Value) -> Self {
        Self {
            own: strings(&value["fallow"]["deps"]["ignored"]),
            migrated: MIGRATED_TOOLS
                .iter()
                .flat_map(|tool| strings(&value[*tool]["ignored"]))
                .collect(),
            used: BTreeSet::new(),
        }
    }

    /// True when the list hides a finding for one of `names`. A hit marks the
    /// entry as used.
    fn hides(&mut self, names: &[&str]) -> bool {
        let mut hit = false;
        for name in names {
            if self.own.iter().any(|own| own == name) {
                self.used.insert((*name).to_owned());
                hit = true;
            }
            hit |= self.migrated.iter().any(|migrated| migrated == name);
        }
        hit
    }

    fn redundant(&self) -> impl Iterator<Item = &String> {
        self.own.iter().filter(|name| !self.used.contains(*name))
    }
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map_or_default(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

/// How the caller's scope treats one candidate finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// Keep the finding in the report.
    Keep,
    /// Drop the finding because a suppression comment or a rule set to `"off"`
    /// hides it. A member entry with a hidden removal finding stays inherited.
    Hidden,
    /// Drop the finding because `--package` excludes its manifest. A member
    /// entry excluded only by `--package` stays inherited in this run, while a
    /// root suppression comment for it stays live.
    OutOfPackage,
    /// Drop the finding because `--changed-since` excludes its manifest. The
    /// member entry is still unused in the workspace.
    OutOfChanged,
}

/// Applies the rules to each member and to the workspace dependency table.
pub fn analyze(workspace: &Workspace, metadata: &Metadata, graph: &Graph) -> Analysis {
    analyze_with(workspace, metadata, graph, |_| Visibility::Keep)
}

/// Applies the rules to each member and to the workspace dependency table.
/// Keeps only the findings that `classify` marks [`Visibility::Keep`].
pub fn analyze_with(
    workspace: &Workspace,
    metadata: &Metadata,
    graph: &Graph,
    mut classify: impl FnMut(&Finding) -> Visibility,
) -> Analysis {
    let mut usage = usage::collect(graph, workspace.root.as_std_path());
    add_codegen_names(metadata, &mut usage);
    add_compile_test_names(metadata, &mut usage);
    let mut analysis = Analysis::default();
    let skipped = skipped_packages(workspace, graph);
    let features = super::features::FeatureRule::new(workspace, metadata);
    let mut workspace_ignores = IgnoreList::from_metadata(&metadata.workspace_metadata);
    let mut member_keys: BTreeSet<String> = BTreeSet::new();
    // The workspace keys whose inheriting member entries are unused, but
    // excluded only by `--package`. The run keeps these workspace entries
    // without marking a live root suppression comment as stale.
    let mut out_of_package_keys: BTreeSet<String> = BTreeSet::new();
    let empty = PackageUsage::default();
    let removed = removed_entries(metadata, &skipped, &usage);
    // The workspace keys that a member entry inherits, where `fix` keeps the
    // member entry. Without the workspace entry, that member entry breaks.
    let mut kept_inherited: BTreeSet<String> = BTreeSet::new();
    // The workspace keys that a member entry with a guarded edit inherits,
    // with the code name of the entry. When the guard keeps the member entry,
    // the workspace entry must stay too.
    let mut guarded_inherited: BTreeMap<String, String> = BTreeMap::new();
    for package in metadata.workspace_packages() {
        let manifest_path = workspace::relative_path(&workspace.root, &package.manifest_path);
        let text = match fs::read_to_string(&package.manifest_path) {
            Ok(text) => text,
            Err(err) => {
                analysis.skipped.push(SkippedPackage {
                    package: package.name.to_string(),
                    reason: format!("cannot read `{manifest_path}`: {err}"),
                });
                continue;
            }
        };
        let entries = manifest::entries(&text);
        if let Some(reason) = skipped.get(package.name.as_str()) {
            member_keys.extend(inherited_keys(&entries, &[]));
            // The rules did not judge the package, so an ignore entry for one of
            // its dependencies is not redundant.
            for dependency in &package.dependencies {
                let key = dependency.rename.as_deref().unwrap_or(&dependency.name);
                workspace_ignores.hides(&[key, dependency.name.as_str()]);
            }
            analysis.skipped.push(SkippedPackage {
                package: package.name.to_string(),
                reason: reason.clone(),
            });
            continue;
        }
        let used = usage.get(package.name.as_str()).unwrap_or(&empty);
        let mut ignores = IgnoreList::from_metadata(&package.metadata);
        let found = package_findings(metadata, package, used, &removed)
            .into_iter()
            .chain(feature_findings(package, &text, &features));
        let (removed, out_of_package) = add_findings(
            &mut analysis,
            found,
            [&mut ignores, &mut workspace_ignores],
            &manifest_path,
            &entries,
            &mut classify,
        );
        let all_removed: Vec<Finding> = removed
            .iter()
            .chain(out_of_package.iter())
            .cloned()
            .collect();
        member_keys.extend(inherited_keys(&entries, &all_removed));
        out_of_package_keys.extend(matched_inherited_keys(&entries, &out_of_package));
        kept_inherited.extend(kept_inherited_keys(&entries, &removed));
        guarded_inherited.extend(guarded_inherited_keys(&entries, &removed));
        for name in ignores.redundant() {
            let finding = redundant_ignore(
                Some(package.name.to_string()),
                &manifest_path,
                PACKAGE_IGNORE_TABLE,
                name,
                manifest::line_in_table(&text, PACKAGE_IGNORE_TABLE, name),
            );
            if classify(&finding) == Visibility::Keep {
                analysis.findings.push(finding);
            }
        }
    }
    root_findings(
        &mut analysis,
        workspace,
        &member_keys,
        &Inherited {
            kept: kept_inherited,
            guarded: guarded_inherited,
            out_of_package: out_of_package_keys,
        },
        &mut workspace_ignores,
        &mut classify,
    );
    analysis
}

/// The workspace keys that member entries inherit, where `fix` keeps the
/// member entry, checks its removal with `cargo check`, or leaves it out
/// because of `--package`.
struct Inherited {
    kept: BTreeSet<String>,
    guarded: BTreeMap<String, String>,
    out_of_package: BTreeSet<String>,
}

/// Adds the findings of the workspace dependency table and of the workspace
/// ignore list.
fn root_findings(
    analysis: &mut Analysis,
    workspace: &Workspace,
    member_keys: &BTreeSet<String>,
    inherited: &Inherited,
    workspace_ignores: &mut IgnoreList,
    classify: &mut impl FnMut(&Finding) -> Visibility,
) {
    let root_manifest = workspace.root.join("Cargo.toml");
    let Ok(text) = fs::read_to_string(&root_manifest) else {
        return;
    };
    let root_path = workspace::relative_path(&workspace.root, &root_manifest);
    for entry in manifest::entries(&text) {
        if entry.section != Section::Workspace
            || member_keys.contains(&entry.key)
            || workspace_ignores.hides(&[entry.key.as_str()])
        {
            continue;
        }
        let finding = workspace_finding(&root_path, &entry, inherited);
        if classify(&finding) == Visibility::Keep && !inherited.out_of_package.contains(&entry.key)
        {
            analysis.findings.push(finding);
        }
    }
    for name in workspace_ignores.redundant() {
        let finding = redundant_ignore(
            None,
            &root_path,
            WORKSPACE_IGNORE_TABLE,
            name,
            manifest::line_in_table(&text, WORKSPACE_IGNORE_TABLE, name),
        );
        if classify(&finding) == Visibility::Keep {
            analysis.findings.push(finding);
        }
    }
}

/// Builds one `unused-workspace-dependency` finding for a root manifest entry.
fn workspace_finding(root_path: &str, entry: &Entry, inherited: &Inherited) -> Finding {
    let mut finding = finding(
        Rule::UnusedWorkspaceDependency,
        None,
        Section::Workspace.label().to_owned(),
        None,
        entry.key.clone(),
    );
    root_path.clone_into(&mut finding.manifest_path);
    finding.line = Some(entry.line);
    finding.manual = inherited
        .kept
        .contains(&entry.key)
        .then_some(MANUAL_INHERITED);
    if finding.manual.is_none() {
        finding.guard = inherited.guarded.get(&entry.key).cloned();
    }
    finding.actions = actions(&finding);
    finding
}

/// Adds the findings of one package that no ignore list hides, with their
/// manifest path, line and actions. Returns the removal findings that remain
/// active in the workspace, and the removal findings excluded only by
/// `--package`.
fn add_findings(
    analysis: &mut Analysis,
    found: impl Iterator<Item = Finding>,
    ignores: [&mut IgnoreList; 2],
    manifest_path: &str,
    entries: &[Entry],
    classify: &mut impl FnMut(&Finding) -> Visibility,
) -> (Vec<Finding>, Vec<Finding>) {
    let [own, above] = ignores;
    let mut removed = Vec::new();
    let mut out_of_package = Vec::new();
    for finding in found {
        let Some(finding) = prepare_finding(finding, own, above, manifest_path, entries) else {
            continue;
        };
        let visibility = classify(&finding);
        if visibility == Visibility::Hidden {
            continue;
        }
        if is_removal(finding.rule) {
            let bucket = if visibility == Visibility::OutOfPackage {
                &mut out_of_package
            } else {
                &mut removed
            };
            bucket.push(finding.clone());
        }
        if visibility == Visibility::Keep {
            analysis.findings.push(finding);
        }
    }
    (removed, out_of_package)
}

/// Sets the manifest path, line and actions of a finding, or returns `None`
/// when an ignore list hides it.
fn prepare_finding(
    mut finding: Finding,
    own: &mut IgnoreList,
    above: &mut IgnoreList,
    manifest_path: &str,
    entries: &[Entry],
) -> Option<Finding> {
    let names = [finding.dependency.as_str(), package_name(&finding)];
    // Each list must see the names, so that each list marks its hits.
    let hidden_here = own.hides(&names);
    let hidden_above = above.hides(&names);
    if hidden_here || hidden_above {
        return None;
    }
    manifest_path.clone_into(&mut finding.manifest_path);
    // A feature finding has the line of its key already.
    if finding.rule != Rule::UnusedFeature {
        finding.line = line_of(entries, &finding);
    }
    finding.actions = actions(&finding);
    Some(finding)
}

/// The `unused-feature` findings of one package, with the line of each key.
fn feature_findings(
    package: &Package,
    manifest: &str,
    features: &super::features::FeatureRule,
) -> Vec<Finding> {
    features
        .unused(package, manifest)
        .into_iter()
        .map(|(name, line)| {
            let mut found = finding(
                Rule::UnusedFeature,
                Some(package.name.to_string()),
                "features".to_owned(),
                None,
                name,
            );
            found.line = line;
            found
        })
        .collect()
}

/// The dev-dependencies that compile test files outside the targets.
const COMPILE_TEST_HARNESSES: [&str; 4] = ["trybuild", "macrotest", "ui_test", "compiletest_rs"];

/// The suffixes of a build dependency that writes code for a runtime crate,
/// for example `prost-build` for `prost`.
const CODEGEN_SUFFIXES: [&str; 4] = ["-build", "_build", "-codegen", "_codegen"];

/// More crates that the code of a generator names, as `(generator, crates)`.
/// Read the source of a generator before you add its row.
const CODEGEN_RUNTIMES: [(&str, &[&str]); 5] = [
    ("grpc-protobuf-build", &["grpc", "protobuf"]),
    ("pbjson-build", &["serde"]),
    ("prost-build", &["prost_types"]),
    // tonic-build runs prost-build in each version before 0.14.
    ("tonic-build", &["prost", "prost_types"]),
    ("tonic-prost-build", &["prost", "prost_types", "tonic"]),
];

/// Adds the runtime crate of each code generator in `[build-dependencies]` to
/// the names that the build script can write.
pub(super) fn add_codegen_names(metadata: &Metadata, usage: &mut BTreeMap<String, PackageUsage>) {
    for package in metadata.workspace_packages() {
        let Some(names) = usage
            .get_mut(package.name.as_str())
            .and_then(|used| used.generated.as_mut())
        else {
            continue;
        };
        for dependency in &package.dependencies {
            if dependency.kind != DependencyKind::Build {
                continue;
            }
            names.extend(generator_crates(&dependency.name));
        }
    }
}

/// The crates that the code of the generator `name` uses.
fn generator_crates(name: &str) -> impl Iterator<Item = String> + '_ {
    let stems = CODEGEN_SUFFIXES
        .iter()
        .filter_map(move |suffix| name.strip_suffix(*suffix));
    let more = CODEGEN_RUNTIMES
        .iter()
        .filter(move |(generator, _)| *generator == name)
        .flat_map(|(_, crates)| crates.iter().map(|&name| name.to_owned()));
    stems.map(crate_name).chain(more)
}

/// Adds the names in the `tests` folder of each package with a compile-test
/// harness.
fn add_compile_test_names(metadata: &Metadata, usage: &mut BTreeMap<String, PackageUsage>) {
    for package in metadata.workspace_packages() {
        let harness = package.dependencies.iter().any(|dependency| {
            dependency.kind == DependencyKind::Development
                && COMPILE_TEST_HARNESSES.contains(&dependency.name.as_str())
        });
        if harness
            && let Some(used) = usage.get_mut(package.name.as_str())
            && let Some(folder) = package.manifest_path.parent()
        {
            used.compile_tests = usage::compile_test_names(folder.as_std_path());
        }
    }
}

/// True for a rule whose fix removes the entry, so that the entry no longer
/// inherits from `[workspace.dependencies]`.
const fn is_removal(rule: Rule) -> bool {
    matches!(
        rule,
        Rule::UnusedDependency | Rule::UnusedDevDependency | Rule::UnusedBuildDependency
    )
}

/// The keys that the entries inherit from `[workspace.dependencies]`, without
/// the entries that a finding in `removed` removes.
/// The keys of the inheriting entries that `fix` keeps.
fn kept_inherited_keys<'a>(
    entries: &'a [Entry],
    removed: &'a [Finding],
) -> impl Iterator<Item = String> + 'a {
    entries
        .iter()
        .filter(|entry| entry.inherits)
        .filter(|entry| {
            removed.iter().any(|finding| {
                finding.manual.is_some() && line_of(std::slice::from_ref(*entry), finding).is_some()
            })
        })
        .map(|entry| entry.key.clone())
}

/// The keys of the inheriting entries whose removal `fix` checks with
/// `cargo check`, with the code name of each entry.
fn guarded_inherited_keys<'a>(
    entries: &'a [Entry],
    removed: &'a [Finding],
) -> impl Iterator<Item = (String, String)> + 'a {
    entries
        .iter()
        .filter(|entry| entry.inherits)
        .filter_map(|entry| {
            removed
                .iter()
                .filter(|finding| finding.manual.is_none())
                .find(|finding| line_of(std::slice::from_ref(entry), finding).is_some())
                .and_then(|finding| finding.guard.clone())
                .map(|name| (entry.key.clone(), name))
        })
}

fn inherited_keys(entries: &[Entry], removed: &[Finding]) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| entry.inherits)
        .filter(|entry| {
            !removed
                .iter()
                .any(|finding| line_of(std::slice::from_ref(*entry), finding).is_some())
        })
        .map(|entry| entry.key.clone())
        .collect()
}

/// The keys of the inheriting entries that match a finding in `matched`.
fn matched_inherited_keys<'a>(
    entries: &'a [Entry],
    matched: &'a [Finding],
) -> impl Iterator<Item = String> + 'a {
    entries
        .iter()
        .filter(|entry| entry.inherits)
        .filter(|entry| {
            matched
                .iter()
                .any(|finding| line_of(std::slice::from_ref(*entry), finding).is_some())
        })
        .map(|entry| entry.key.clone())
}

fn package_name(finding: &Finding) -> &str {
    finding
        .package_name
        .as_deref()
        .unwrap_or(finding.dependency.as_str())
}

/// The packages with a file that did not parse, keyed by package name. The
/// graph does not see the code of such a file, so each rule stays silent.
fn skipped_packages(workspace: &Workspace, graph: &Graph) -> BTreeMap<String, String> {
    let mut skipped = BTreeMap::new();
    for file in graph.unread_files() {
        let owner = workspace
            .members
            .iter()
            .filter(|member| file.path.starts_with(manifest_dir(&member.manifest_path)))
            .max_by_key(|member| member.manifest_path.len());
        if let Some(member) = owner {
            skipped
                .entry(member.name.clone())
                .or_insert_with(|| format!("`{}` is not in the graph: {}", file.path, file.reason));
        }
    }
    skipped
}

fn manifest_dir(manifest_path: &str) -> &str {
    manifest_path
        .strip_suffix("Cargo.toml")
        .unwrap_or(manifest_path)
}

/// The manifest section of a dependency kind.
fn section_of(kind: DependencyKind) -> Section {
    match kind {
        DependencyKind::Development => Section::Dev,
        DependencyKind::Build => Section::Build,
        _ => Section::Normal,
    }
}

/// The entries of the members, as the package id and the index in
/// `dependencies`, that a finding of `fix` removes. The ignore lists do not
/// count, so the set can hold more entries than `fix` removes.
type RemovedEntries<'a> = BTreeSet<(&'a PackageId, usize)>;

/// The entries of the members that `fix` can remove. A skipped package keeps
/// each entry.
fn removed_entries<'a>(
    metadata: &'a Metadata,
    skipped: &BTreeMap<String, String>,
    usage: &BTreeMap<String, PackageUsage>,
) -> RemovedEntries<'a> {
    let empty = PackageUsage::default();
    let mut removed = BTreeSet::new();
    for package in metadata.workspace_packages() {
        if skipped.contains_key(package.name.as_str()) {
            continue;
        }
        let used = usage.get(package.name.as_str()).unwrap_or(&empty);
        for judged in judge_entries(metadata, package, used) {
            if is_removal(judged.rule) {
                removed.insert((&package.id, judged.index));
            }
        }
    }
    removed
}

/// The facts of one entry that can make `fix` leave it.
struct Hazards {
    /// True when the version requirement of the entry can hold the version
    /// that another package in the resolve gets.
    pins: bool,
    /// True when a target that the section of the entry serves calls a macro
    /// of a crate outside the workspace, and that crate and the entry depend
    /// on each other in the resolve, or the entry is in a platform table.
    external_macro: bool,
}

/// Why `fix` leaves the entry of a finding, if it leaves the entry.
fn manual_reason(
    package: &Package,
    entry: &Declared<'_>,
    rule: Rule,
    hazards: &Hazards,
) -> Option<&'static str> {
    if !entry.dependency.features.is_empty() {
        Some(MANUAL_FEATURES)
    } else if rule == Rule::MisplacedDependency && feature_configures(package, &entry.key) {
        Some(MANUAL_FEATURE_NAMES)
    } else if hazards.pins && is_removal(rule) {
        Some(MANUAL_PIN)
    } else if hazards.external_macro && is_macro_rule(rule) {
        Some(MANUAL_EXTERNAL_MACRO)
    } else {
        None
    }
}

/// True for a rule of an entry that the code of an external macro can use.
const fn is_macro_rule(rule: Rule) -> bool {
    matches!(rule, Rule::UnusedDependency | Rule::UnusedDevDependency)
}

/// True when the version is the first version of a semver-compatible range,
/// for example `0.2.0` or `2.0.0`. An upper bound `<` on such a version holds
/// no version below the newest compatible version.
const fn starts_compatible_range(major: u64, minor: u64, patch: u64) -> bool {
    patch == 0 && ((major > 0 && minor == 0) || (major == 0 && minor > 0))
}

/// True when a comparator can hold a crate below its newest compatible
/// version: `=`, `<=`, and `<` or `~` with a bound inside a compatible range.
fn holds_older_version(comparator: &cargo_metadata::semver::Comparator) -> bool {
    use cargo_metadata::semver::Op;
    let major = comparator.major;
    match comparator.op {
        Op::Exact | Op::LessEq => true,
        Op::Less => {
            !comparator.pre.is_empty()
                || !starts_compatible_range(
                    major,
                    comparator.minor.unwrap_or(0),
                    comparator.patch.unwrap_or(0),
                )
        }
        Op::Tilde => comparator.minor.map_or_else(
            || !starts_compatible_range(major + 1, 0, 0),
            |minor| !starts_compatible_range(major, minor + 1, 0),
        ),
        _ => false,
    }
}

/// True when the entry has an exact version or an upper bound, another
/// package in the resolve depends on the same crate, and no other entry that
/// stays after `fix` has the same requirement. Cargo picks one version for
/// each semver-compatible range, so the entry can hold the version of the
/// other package.
fn pins_shared_version(
    metadata: &Metadata,
    package: &Package,
    index: usize,
    resolved: &[&Package],
    removed: &RemovedEntries<'_>,
) -> bool {
    let dependency = &package.dependencies[index];
    if !dependency.req.comparators.iter().any(holds_older_version) {
        return false;
    }
    // The dev-dependencies of a package outside the workspace are not in the
    // resolve, so they hold no version. An entry that `fix` also removes holds
    // no version after the fix.
    let members: BTreeSet<&PackageId> = metadata.workspace_members.iter().collect();
    let kept_elsewhere = metadata.packages.iter().any(|other| {
        let member = members.contains(&other.id);
        other
            .dependencies
            .iter()
            .enumerate()
            .any(|(other_index, declared)| {
                (other.id != package.id || other_index != index)
                    && !removed.contains(&(&other.id, other_index))
                    && (member || declared.kind != DependencyKind::Development)
                    && declared.name == dependency.name
                    && declared.req == dependency.req
            })
    });
    if kept_elsewhere {
        return false;
    }
    let ids: BTreeSet<&PackageId> = resolved.iter().map(|found| &found.id).collect();
    metadata.resolve.as_ref().is_some_and(|resolve| {
        resolve
            .nodes
            .iter()
            .any(|node| node.id != package.id && node.deps.iter().any(|dep| ids.contains(&dep.pkg)))
    })
}

/// The name of a dependency in the code: the rename, the library name of the
/// resolved package, or the package name with `_` for `-`.
fn code_name(dependency: &cargo_metadata::Dependency, resolved: &[&Package]) -> String {
    dependency.rename.as_deref().map_or_else(
        || lib_name(resolved).unwrap_or_else(|| crate_name(&dependency.name)),
        crate_name,
    )
}

/// Crates outside the workspace whose attribute and item macros write paths of
/// the crate itself and of the standard library only, so their output uses no
/// other entry.
const SELF_CONTAINED_MACRO_CRATES: [&str; 10] = [
    "async_trait",
    "bitflags",
    "ctor",
    "lazy_static",
    "pin_project",
    "rust_i18n",
    "serde",
    "thiserror",
    "tokio",
    "tracing",
];

/// A crate outside the workspace whose macro a package uses, with the
/// contexts of the uses.
struct MacroCrate<'a> {
    ids: BTreeSet<&'a PackageId>,
    contexts: BTreeSet<Context>,
}

/// The dependencies outside the workspace whose attribute a package uses, or
/// whose macro it calls in the place of an item, by a path such as
/// `#[krate::name]` or `krate::name!`, with the contexts of the uses. The
/// graph does not see the code that such a macro writes. The crates in
/// [`SELF_CONTAINED_MACRO_CRATES`] do not count.
fn external_macro_crates<'a>(
    metadata: &'a Metadata,
    package: &Package,
    used: &PackageUsage,
) -> Vec<MacroCrate<'a>> {
    let members: BTreeSet<&PackageId> = metadata.workspace_members.iter().collect();
    let mut crates = Vec::new();
    for dependency in &package.dependencies {
        let Some(resolved) = resolved_packages(metadata, package, &dependency.name) else {
            continue;
        };
        if resolved.iter().any(|found| members.contains(&found.id)) {
            continue;
        }
        let name = code_name(dependency, &resolved);
        if SELF_CONTAINED_MACRO_CRATES.contains(&name.as_str()) {
            continue;
        }
        if let Some(found) = used.invoked.get(&name) {
            crates.push(MacroCrate {
                ids: resolved.iter().map(|found| &found.id).collect(),
                contexts: found.iter().copied().collect(),
            });
        }
    }
    crates
}

/// True when the resolve has a direct dependency between a package of
/// `macros` and a package of `entry`, in either direction. The code of a
/// macro can name a crate that its own crate depends on, for example
/// `wasm_bindgen` for `wasm-bindgen-futures`. It can also name a crate that
/// depends on its own crate, for example `#[gpui::bench]` writes
/// `gpui_platform::` paths.
fn related(metadata: &Metadata, macros: &BTreeSet<&PackageId>, entry: &[&Package]) -> bool {
    let entry: BTreeSet<&PackageId> = entry.iter().map(|found| &found.id).collect();
    metadata.resolve.as_ref().is_some_and(|resolve| {
        resolve.nodes.iter().any(|node| {
            let deps = || node.deps.iter().map(|dep| &dep.pkg);
            (macros.contains(&node.id) && deps().any(|id| entry.contains(id)))
                || (entry.contains(&node.id) && deps().any(|id| macros.contains(id)))
        })
    })
}

/// True when the section of an entry serves code of `context`: `[dependencies]`
/// serves libraries and binaries, `[dev-dependencies]` serves tests, benches
/// and examples.
const fn serves(section: Section, context: Context) -> bool {
    match section {
        Section::Normal => context.is_production(),
        Section::Dev => context.is_test(),
        Section::Build | Section::Workspace => false,
    }
}

/// One entry of a package that a rule reports.
struct Judged<'a> {
    /// The index of the entry in `dependencies` of the package.
    index: usize,
    entry: Declared<'a>,
    resolved: Vec<&'a Package>,
    rule: Rule,
    used_by: Vec<&'static str>,
    /// True when a dev entry with the same key, on each platform of the
    /// normal entry, makes the normal entry a plain removal.
    in_dev: bool,
}

/// The entries of one package that a rule reports, with the rule of each.
fn judge_entries<'a>(
    metadata: &'a Metadata,
    package: &'a Package,
    used: &PackageUsage,
) -> Vec<Judged<'a>> {
    let declared: Vec<Declared<'_>> = package
        .dependencies
        .iter()
        .map(|dependency| Declared {
            dependency,
            key: dependency
                .rename
                .clone()
                .unwrap_or_else(|| dependency.name.clone()),
            section: section_of(dependency.kind),
            platform: dependency.target.as_ref().map(ToString::to_string),
        })
        .collect();
    // A compile-test harness builds test files that no target declares, with
    // the dev-dependencies of the package.
    let compile_tests = declared.iter().any(|entry| {
        entry.section == Section::Dev
            && COMPILE_TEST_HARNESSES.contains(&entry.dependency.name.as_str())
    });
    // `ui_test` builds the files with `[dependencies]` only.
    let ui_test = declared
        .iter()
        .any(|entry| entry.section == Section::Dev && entry.dependency.name == "ui_test");
    let mut judged = Vec::new();
    for (index, entry) in declared.iter().enumerate() {
        if compile_tests && entry.section == Section::Dev {
            continue;
        }
        let Some(resolved) = resolved_packages(metadata, package, &entry.dependency.name) else {
            continue;
        };
        let links = resolved.iter().any(|dep| dep.links.is_some());
        let name = code_name(entry.dependency, &resolved);
        let contexts = used.contexts(&name);
        let also_normal = declared.iter().any(|other| {
            other.section == Section::Normal && other.dependency.name == entry.dependency.name
        });
        let Some((rule, used_by)) = rule_of(
            entry,
            &contexts,
            also_normal,
            feature_configures(package, &entry.key),
        ) else {
            continue;
        };
        // A compile test names the entry, and no target uses it. With `ui_test`,
        // the entry must also stay when a test uses it.
        let in_compile_test = entry.section == Section::Normal
            && used.compile_tests.contains(&name)
            && (used_by.is_empty() || ui_test);
        if in_compile_test {
            continue;
        }
        // A package with a `links` key can link a native library, or give facts
        // to the build script of this package, with no name in the code. Only
        // a warning stays.
        if links && rule.severity() == Severity::Error {
            continue;
        }
        let in_dev = declared.iter().any(|other| {
            other.section == Section::Dev
                && other.dependency.name == entry.dependency.name
                && other.key == entry.key
                && (other.platform.is_none() || other.platform == entry.platform)
        });
        judged.push(Judged {
            index,
            entry: entry.clone(),
            resolved,
            rule,
            used_by,
            in_dev,
        });
    }
    judged
}

/// The findings of one package, before the ignore lists. The manifest path,
/// the line and the actions come later.
fn package_findings(
    metadata: &Metadata,
    package: &Package,
    used: &PackageUsage,
    removed: &RemovedEntries<'_>,
) -> Vec<Finding> {
    let macro_crates = external_macro_crates(metadata, package, used);
    judge_entries(metadata, package, used)
        .into_iter()
        .map(|judged| {
            let entry = &judged.entry;
            let mut found = finding(
                judged.rule,
                Some(package.name.to_string()),
                entry.section.label().to_owned(),
                entry.platform.clone(),
                entry.key.clone(),
            );
            found.package_name =
                (entry.dependency.name != entry.key).then(|| entry.dependency.name.clone());
            found.optional = entry.dependency.optional;
            let served: Vec<&MacroCrate<'_>> = macro_crates
                .iter()
                .filter(|found| {
                    found
                        .contexts
                        .iter()
                        .any(|context| serves(entry.section, *context))
                })
                .collect();
            let hazards = Hazards {
                pins: pins_shared_version(
                    metadata,
                    package,
                    judged.index,
                    &judged.resolved,
                    removed,
                ),
                // `cargo check` builds for the host platform only, so the
                // guard cannot judge an entry of a platform table.
                external_macro: served.iter().any(|found| {
                    entry.platform.is_some() || related(metadata, &found.ids, &judged.resolved)
                }),
            };
            found.manual = manual_reason(package, entry, judged.rule, &hazards);
            // The code of an unrelated macro can still name the entry, so
            // `fix` checks the build after the edit.
            found.guard =
                (!served.is_empty() && found.manual.is_none() && is_macro_rule(judged.rule))
                    .then(|| code_name(entry.dependency, &judged.resolved));
            found.used_by = judged.used_by;
            found.in_dev = judged.in_dev;
            found
        })
        .collect()
}

/// The rule for one dependency and the contexts that use it, or `None` when
/// the dependency is in use.
fn rule_of(
    entry: &Declared<'_>,
    contexts: &BTreeSet<Context>,
    also_normal: bool,
    feature_only: bool,
) -> Option<(Rule, Vec<&'static str>)> {
    let optional = entry.dependency.optional;
    let unused = |rule: Rule| {
        let rule = if optional {
            Rule::UnusedOptionalDependency
        } else if feature_only {
            Rule::FeatureOnlyDependency
        } else {
            rule
        };
        Some((rule, Vec::new()))
    };
    match entry.section {
        Section::Normal => {
            if contexts.iter().any(|context| context.is_production()) {
                return None;
            }
            let tests: Vec<&'static str> = contexts
                .iter()
                .filter(|context| context.is_test())
                .map(|context| context.label())
                .collect();
            if tests.is_empty() {
                unused(Rule::UnusedDependency)
            } else if optional {
                // A feature cannot enable a dev-dependency, so the entry stays.
                None
            } else {
                Some((Rule::MisplacedDependency, tests))
            }
        }
        Section::Dev => {
            let used = contexts
                .iter()
                .any(|context| context.is_test() || context.is_production());
            // A dev-dependency that repeats a normal one often turns on more
            // features for the tests.
            if used || also_normal {
                None
            } else {
                unused(Rule::UnusedDevDependency)
            }
        }
        Section::Build => {
            if contexts.contains(&Context::Build) {
                None
            } else {
                unused(Rule::UnusedBuildDependency)
            }
        }
        Section::Workspace => None,
    }
}

/// The resolved packages of a declared dependency, or `None` when the
/// resolve does not have it, for example a package with no library.
pub(super) fn resolved_packages<'a>(
    metadata: &'a Metadata,
    package: &Package,
    name: &str,
) -> Option<Vec<&'a Package>> {
    let node = metadata
        .resolve
        .as_ref()?
        .nodes
        .iter()
        .find(|node| node.id == package.id)?;
    let ids: BTreeSet<&PackageId> = node.deps.iter().map(|dep| &dep.pkg).collect();
    let found: Vec<&Package> = metadata
        .packages
        .iter()
        .filter(|candidate| ids.contains(&candidate.id) && candidate.name.as_str() == name)
        .collect();
    (!found.is_empty()).then_some(found)
}

/// The crate name of the library of a resolved package.
pub(super) fn lib_name(resolved: &[&Package]) -> Option<String> {
    resolved.iter().find_map(|package| {
        package
            .targets
            .iter()
            .find(|target| {
                target
                    .kind
                    .iter()
                    .any(|kind| LIB_KINDS.contains(&kind.to_string().as_str()))
            })
            .map(|target| crate_name(&target.name))
    })
}

/// True when a feature of the package sets a feature of the dependency, as
/// `key/feature` or `key?/feature`.
fn feature_configures(package: &Package, key: &str) -> bool {
    let plain = format!("{key}/");
    let weak = format!("{key}?/");
    package
        .features
        .values()
        .flatten()
        .any(|value| value.starts_with(&plain) || value.starts_with(&weak))
}

fn finding(
    rule: Rule,
    package: Option<String>,
    section: String,
    platform: Option<String>,
    dependency: String,
) -> Finding {
    Finding {
        rule,
        severity: rule.severity(),
        package,
        manifest_path: String::new(),
        line: None,
        section,
        platform,
        dependency,
        package_name: None,
        optional: false,
        used_by: Vec::new(),
        in_dev: false,
        manual: None,
        guard: None,
        version: None,
        workspace_only_features: Vec::new(),
        member_only_features: Vec::new(),
        actions: Vec::new(),
    }
}

fn redundant_ignore(
    package: Option<String>,
    manifest_path: &str,
    table: &str,
    name: &str,
    line: Option<u32>,
) -> Finding {
    let mut found = finding(
        Rule::RedundantIgnore,
        package,
        table.to_owned(),
        None,
        name.to_owned(),
    );
    manifest_path.clone_into(&mut found.manifest_path);
    found.line = line;
    found.actions = actions(&found);
    found
}

fn line_of(entries: &[Entry], finding: &Finding) -> Option<u32> {
    let platform = finding.platform.as_deref().map(normalize_platform);
    entries
        .iter()
        .find(|entry| {
            entry.section.label() == finding.section
                && entry.key == finding.dependency
                && entry.platform.as_deref().map(normalize_platform) == platform
        })
        .map(|entry| entry.line)
}

/// The written table name, for example `[target.'cfg(windows)'.dependencies]`.
fn table_name(finding: &Finding) -> String {
    finding.platform.as_ref().map_or_else(
        || format!("[{}]", finding.section),
        |platform| format!("[target.'{platform}'.{}]", finding.section),
    )
}

fn actions(finding: &Finding) -> Vec<Action> {
    let key = &finding.dependency;
    let table = table_name(finding);
    let (kind, description) = match finding.rule {
        Rule::MisplacedDependency if finding.in_dev => (
            "remove-dependency",
            format!("Remove `{key}` from {table}. [dev-dependencies] has it already."),
        ),
        Rule::MisplacedDependency => (
            "move-to-dev-dependencies",
            format!("Move `{key}` from {table} to [dev-dependencies]."),
        ),
        Rule::UnusedOptionalDependency => (
            "remove-dependency",
            format!("Remove `{key}` from {table} and from each feature that names it."),
        ),
        Rule::FeatureOnlyDependency => (
            "remove-dependency",
            format!(
                "Remove `{key}` from {table} and from each feature that names it. If the \
                 feature must set the features of `{key}`, add `{key}` to `ignored` in \
                 [{PACKAGE_IGNORE_TABLE}]."
            ),
        ),
        Rule::UnusedFeature => (
            "remove-feature",
            format!(
                "Remove the feature `{key}` from [features], or use it in a `cfg`. To keep \
                 it, add `{key}` to `ignored` in [{PACKAGE_IGNORE_TABLE}]."
            ),
        ),
        Rule::RedundantIgnore => (
            "remove-ignore",
            format!("Remove `{key}` from `ignored` in [{}].", finding.section),
        ),
        // The drift module writes its own action.
        Rule::FeatureUnificationDrift => (
            "pin-features",
            format!("Pin the features of `{key}` in the manifest of the member."),
        ),
        Rule::UnusedDependency
        | Rule::UnusedDevDependency
        | Rule::UnusedBuildDependency
        | Rule::UnusedWorkspaceDependency => {
            ("remove-dependency", format!("Remove `{key}` from {table}."))
        }
    };
    let manual = finding.manual.filter(|_| fixes(finding.rule));
    let description = match manual {
        Some(reason) => format!("{description} {reason} So `cargo fallow fix` does not change it."),
        None if finding.guard.is_some() && fixes(finding.rule) => {
            format!("{description} {GUARDED_EXTERNAL_MACRO}")
        }
        None => description,
    };
    vec![Action {
        kind,
        auto_fixable: fixes(finding.rule) && manual.is_none(),
        description,
        file: finding.manifest_path.clone(),
        line: finding.line,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use cargo_metadata::semver::VersionReq;

    fn holds(req: &str) -> bool {
        VersionReq::parse(req)
            .unwrap_or_else(|err| panic!("{req}: {err}"))
            .comparators
            .iter()
            .any(holds_older_version)
    }

    #[test]
    fn a_requirement_pins_only_below_the_newest_compatible_version() {
        for req in [
            "=0.1.0",
            "<=0.1.9",
            ">=0.1, <0.1.5",
            "<1.2",
            "<0.2.0-alpha",
            "~1.2",
            "~1.2.3",
        ] {
            assert!(holds(req), "{req}");
        }
        for req in [
            "0.1",
            "^1.2",
            ">=0.1, <0.2",
            ">=1.0, <2",
            "~0.1",
            "~0.1.2",
            "~1",
            "*",
        ] {
            assert!(!holds(req), "{req}");
        }
    }
}
