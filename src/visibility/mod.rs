//! The visibility check on the module graph.
//!
//! The model is the closed-world model of hawk: the workspace is the only user
//! of its libraries. Two kinds of library are an exception: a library that
//! `exclude-crates` names, and a public library. A public library is a
//! library that `public-crates` names, or without `public-crates` a library
//! that a registry can publish. Their exported items are an external API, so
//! they are entry points.
//!
//! - `dead_public`: a `pub` item that the library exports, and that no
//!   production root and no test, bench, example or doctest reaches.
//! - `unnecessary_public`: an exported `pub` item that code reaches, but that
//!   no other crate uses. It can be `pub(crate)`.
//! - `unnecessary_restricted_visibility`: a `pub(crate)`, `pub(super)` or
//!   `pub(in path)` item that only its own module and its child modules use.
//!
//! Each rule gives credit when the syntax cannot decide. The `undecided` list
//! holds the findings that only an untyped credit stops: a method call, a field
//! access, or a name in macro tokens, in an attribute or in a doc code block.

pub mod config;
pub mod consumers;
mod live;
pub mod precise;
pub mod report;
mod shared;
pub mod trace;

use std::collections::BTreeSet;
use std::path::PathBuf;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::graph::credits::{Credits, Site};
use crate::graph::extract::{Binding, ItemFlags, ItemKind, Origin, Vis};
use crate::graph::gaps::{Gap, GapKind};
use crate::graph::resolve::{Class, Credit, Resolver};
use crate::graph::{CrateId, CrateKind, Graph, Import, ItemId, ModuleId};

use self::live::{Live, live_items};

/// The options of the check.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The crate names whose public items are an external API.
    pub exclude: Vec<String>,
    /// The libraries whose exported items are an external API, or `None` for
    /// each library that a registry can publish.
    pub public: Option<Vec<String>>,
    /// True when the fields of a struct with one written visibility change as
    /// a group, as hawk's `preserve-uniform-field-visibility`.
    pub uniform_fields: bool,
    /// The workspace root, for the files of the build scripts.
    pub root: PathBuf,
}

/// The kind of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FindingKind {
    /// An exported `pub` item that nothing reaches.
    DeadPublic,
    /// An exported `pub` item that only its own crate uses.
    UnnecessaryPublic,
    /// A restricted item that only its own module uses.
    UnnecessaryRestricted,
}

impl FindingKind {
    /// Each kind.
    pub const ALL: [Self; 3] = [
        Self::DeadPublic,
        Self::UnnecessaryPublic,
        Self::UnnecessaryRestricted,
    ];

    /// The rule id in the report: the hawk name in kebab-case.
    pub const fn label(self) -> &'static str {
        match self {
            Self::DeadPublic => "dead-public",
            Self::UnnecessaryPublic => "unnecessary-public",
            Self::UnnecessaryRestricted => "unnecessary-restricted-visibility",
        }
    }

    /// The kind with this report name. The snake_case form of hawk, for
    /// example `dead_public`, names the same kind.
    pub fn from_label(label: &str) -> Option<Self> {
        let label = label.replace('_', "-");
        [
            Self::DeadPublic,
            Self::UnnecessaryPublic,
            Self::UnnecessaryRestricted,
        ]
        .into_iter()
        .find(|kind| kind.label() == label)
    }
}

/// One finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Finding {
    /// The kind.
    pub kind: FindingKind,
    /// The item.
    pub item: ItemId,
    /// True when the check sees only test code that reaches the item. The step is
    /// `#[cfg(test)]`, not a smaller keyword. A module, an enum or a trait keeps the
    /// smaller keyword as its step, because other code can still need it. So does an item
    /// that another target with the file needs, and a `pub use` that the header of an
    /// `impl` outside `cfg(test)` names. An
    /// `unnecessary-restricted-visibility` finding on an item that exists only in test
    /// builds has `false`.
    pub test_only: bool,
    /// True for a `test_only` finding on an item that code outside `cfg(test)`
    /// names. That code needs the attribute too.
    pub named_outside_tests: bool,
    /// True for a `test_only` finding on an item that a build without tests can need.
    /// The smaller keyword is then the step, and `#[cfg(test)]` a second choice.
    pub needed_outside_tests: bool,
}

/// The result of the check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Analysis {
    /// The findings, sorted by item.
    pub findings: Vec<Finding>,
    /// The findings that only untyped credits stop.
    pub undecided: Vec<Finding>,
    /// The items with a use in code under a `cfg` other than a test condition,
    /// or in a consumer workspace. rust-analyzer does not see such code, so
    /// `--precise` mode does not decide these items. Sorted.
    pub cfg_used: Vec<ItemId>,
    /// The undecided candidates that code in a gap of the graph can use.
    /// rust-analyzer does not decide these candidates in `--precise` mode.
    /// Sorted.
    pub opaque: Vec<Finding>,
}

impl Analysis {
    /// Keeps only the findings and candidates of these kinds. An empty list
    /// keeps each kind.
    pub fn retain_kinds(&mut self, kinds: &[FindingKind]) {
        if kinds.is_empty() {
            return;
        }
        self.findings
            .retain(|finding| kinds.contains(&finding.kind));
        self.undecided
            .retain(|finding| kinds.contains(&finding.kind));
        self.opaque.retain(|finding| kinds.contains(&finding.kind));
    }

    /// Keeps only the findings and candidates of items in a file of `scope`,
    /// and the findings that the baseline of `scope` does not hold. Call it
    /// after [`refine`] and [`Self::retain_kinds`]: a re-export finding
    /// outside the scope still holds back its target.
    ///
    /// The copies of an item in a shared file are one finding of the report. So
    /// one suppression comment hides one finding, and the baseline hides each copy
    /// when it holds the id of one of them.
    pub fn retain_scope(&mut self, graph: &Graph, scope: &crate::scope::Scope) {
        let in_files = |finding: &Finding| scope.keeps(graph.item_file(&graph.items[finding.item]));
        let mut shown: FxHashMap<shared::Key<'_>, bool> = FxHashMap::default();
        self.findings.retain(|finding| {
            *shown.entry(shared::key(graph, finding)).or_insert_with(|| {
                let item = &graph.items[finding.item];
                in_files(finding)
                    && !scope.hides(
                        "visibility",
                        finding.kind.label(),
                        graph.item_file(item),
                        Some(&(item.line..=item.line)),
                    )
            })
        });
        let twins = std::cell::OnceCell::new();
        let entry = |finding: &Finding| {
            let twins = twins.get_or_init(|| shared::Twins::new(graph, self.findings.iter()));
            report::baseline_entry(graph, twins, finding)
        };
        // The baseline sees each copy, so no saved id of a copy is stale.
        let saved: FxHashSet<shared::Key<'_>> = self
            .findings
            .iter()
            .filter(|finding| !scope.keeps_entry_of(|| entry(finding)))
            .map(|finding| shared::key(graph, finding))
            .collect();
        self.findings
            .retain(|finding| !saved.contains(&shared::key(graph, finding)));
        self.undecided.retain(in_files);
        self.opaque.retain(in_files);
    }
}

/// True when the exported items of the crate are an external API: an
/// excluded crate, or a library that [`is_api_library`] accepts.
pub fn is_api(krate: &crate::graph::Crate, exclude: &[String], public: Option<&[String]>) -> bool {
    exclude.contains(&krate.name)
        || (krate.kind.is_library()
            && is_api_library(
                &krate.name,
                &krate.package,
                krate.published,
                exclude,
                public,
            ))
}

/// True when the exported items of a library are an external API: an
/// excluded library, a library that `public` names, or without `public` a
/// library that a registry can publish.
pub fn is_api_library(
    name: &str,
    package: &str,
    published: bool,
    exclude: &[String],
    public: Option<&[String]>,
) -> bool {
    exclude.iter().any(|excluded| excluded == name)
        || public.map_or(published, |patterns| {
            patterns
                .iter()
                .any(|pattern| name_matches(pattern, name) || name_matches(pattern, package))
        })
}

/// True when `name` matches `pattern`. A `*` in the pattern matches any text.
pub fn name_matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// The options of the analysis for the resolved command options.
pub fn check_options(
    options: &crate::visibility::config::VisibilityOptions,
    root: PathBuf,
) -> Options {
    Options {
        exclude: options.exclude.clone(),
        public: options.public.clone(),
        uniform_fields: options.uniform_fields,
        root,
    }
}

/// The report of a fast-mode run with the resolved command options.
pub fn fast_report(
    graph: &Graph,
    options: &crate::visibility::config::VisibilityOptions,
    workspace: &crate::workspace::Workspace,
    scope: &crate::scope::Scope,
) -> report::VisibilityReport {
    let check_options = check_options(options, workspace.root.clone().into_std_path_buf());
    report::fast(graph, options, scope, analyze(graph, &check_options))
}

/// Runs the check.
pub fn analyze(graph: &Graph, options: &Options) -> Analysis {
    analyze_with_context(graph, options).0
}

/// Runs the check and returns the resolved credits and public surface so
/// `visibility --trace` can reuse them without a second resolution pass.
fn analyze_with_context(graph: &Graph, options: &Options) -> (Analysis, Credits, Surface) {
    // Each item that a name can mean is a use. An exported item must be the one
    // that the re-export means.
    let wide = Resolver::wide(graph);
    let credits = wide.credits();
    let surface = Surface::new(graph, &Resolver::new(graph), &wide, options);
    // The resolver is large, and the check does not read it again.
    drop(wide);
    let findings = decide(graph, &surface, &credits, options, |_| true);
    // A doc block credit and a doc link credit stay: a type-aware check of
    // the crate cannot see the doc tests and the doc links either.
    let typed = decide(graph, &surface, &credits, options, |credit| {
        credit.class != Class::Untyped || matches!(credit.origin, Origin::Doc | Origin::DocLink)
    });
    let known: FxHashSet<(ItemId, FindingKind)> = findings
        .iter()
        .map(|finding| (finding.item, finding.kind))
        .collect();
    let undecided = typed
        .into_iter()
        .filter(|finding| !known.contains(&(finding.item, finding.kind)))
        .collect();
    // rust-analyzer does not read a consumer workspace either.
    let unseen = |credit: &Credit| credit.under_cfg || graph.crates[credit.krate].consumer;
    let mut cfg_used: Vec<ItemId> = credits
        .direct
        .iter()
        .filter(|credit| unseen(credit))
        .map(|credit| credit.item)
        .collect();
    for site in credits.sites.iter().filter(|site| unseen(&site.credit)) {
        cfg_used.extend_from_slice(credits.targets(site));
    }
    cfg_used.sort_unstable();
    cfg_used.dedup();
    let mut analysis = Analysis {
        findings,
        undecided,
        cfg_used,
        opaque: Vec::new(),
    };
    hold_opaque(graph, options, &credits, &mut analysis);
    // A crate of a consumer workspace is not part of the workspace, so it
    // gets no finding.
    let own = |finding: &Finding| !graph.crates[graph.items[finding.item].krate].consumer;
    analysis.findings.retain(own);
    analysis.undecided.retain(own);
    analysis.opaque.retain(own);
    (analysis, credits, surface)
}

/// Removes the findings and candidates in a generated file. The generator
/// writes the visibility, so a change by hand does not last. Call it last: a
/// re-export finding in a generated file still holds back its target in
/// [`refine`].
pub fn skip_generated(graph: &Graph, analysis: &mut Analysis) {
    if graph.generated_files.is_empty() {
        return;
    }
    let keep = |finding: &Finding| {
        !graph
            .generated_files
            .contains(graph.item_file(&graph.items[finding.item]))
    };
    analysis.findings.retain(keep);
    analysis.undecided.retain(keep);
    analysis.opaque.retain(keep);
}

/// How far code that the graph does not have reaches into a crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    /// The code can have a value of the crate, so it can use each `pub`
    /// member: a field, a method or a variant.
    Members,
    /// The code can name each `pub` item of the crate.
    Public,
    /// The code is in the crate, so it can name each item.
    All,
}

impl Reach {
    /// True when the code can make `finding` wrong.
    fn holds(self, graph: &Graph, finding: &Finding) -> bool {
        let restricted = finding.kind == FindingKind::UnnecessaryRestricted;
        match self {
            Self::All => true,
            Self::Public => !restricted,
            Self::Members => !restricted && graph.items[finding.item].parent.is_some(),
        }
    }
}

/// The crates that the code of a gap can name, with the reach of that code.
///
/// An unread file and a direct `include!` call open their own crate for each
/// kind. A macro call opens its own crate only when its module has other code,
/// the build script writes a crate-local path or the package has no build
/// script. The code can name the `pub` items of each dependency. When the
/// package has a build script, the code of an `include!` or macro call can name
/// only the crates that the build script text names as `name::`, as in the
/// `deps` check. Other code can also have a value of an indirect dependency.
fn opaque_crates(graph: &Graph, options: &Options) -> FxHashMap<CrateId, Reach> {
    let mut open = FxHashMap::default();
    if graph.gaps.is_empty() {
        return open;
    }
    let generated = crate::graph::build_names::build_script_names(graph, &options.root);
    let build_gaps: FxHashSet<&str> = graph
        .gaps
        .iter()
        .filter(|gap| graph.crates[gap.krate].kind == CrateKind::Build)
        .map(|gap| graph.crates[gap.krate].package.as_str())
        .collect();
    let shared = named_modules(graph);
    for gap in &graph.gaps {
        let entry = &graph.crates[gap.krate];
        let names = match gap.kind {
            GapKind::UnreadFile => None,
            GapKind::OpaqueInclude | GapKind::MacroInclude => (!build_gaps
                .contains(entry.package.as_str()))
            .then(|| generated.get(&entry.package))
            .flatten(),
        };
        if !apart(gap, names, &shared) {
            raise(&mut open, gap.krate, Reach::All);
        }
        for dependency in &entry.externs {
            if let Some(target) = dependency.target
                && names.is_none_or(|names| names.contains(&dependency.name))
            {
                raise(&mut open, target, Reach::Public);
            }
        }
        if names.is_none() {
            open_members(graph, gap.krate, &mut open);
        }
    }
    open
}

/// The modules with an item other than a module declaration, an import, or a
/// child module that has one. Included code in such a module can use those
/// names without a crate-local path.
fn named_modules(graph: &Graph) -> FxHashSet<ModuleId> {
    let mut named: FxHashSet<ModuleId> = graph
        .items
        .iter()
        .filter(|item| item.kind != ItemKind::Module)
        .map(|item| item.module)
        .chain(graph.imports.iter().map(|import| import.module))
        .collect();
    let mut waiting: Vec<ModuleId> = named.iter().copied().collect();
    while let Some(module) = waiting.pop() {
        if let Some(parent) = graph.modules[module].parent
            && named.insert(parent)
        {
            waiting.push(parent);
        }
    }
    named
}

/// True when the code behind a macro cannot name an item of its own crate. The
/// code is alone in its module, and the build script writes no path of the
/// crate. A direct `include!` call always opens its own crate.
fn apart(gap: &Gap, names: Option<&BTreeSet<String>>, shared: &FxHashSet<ModuleId>) -> bool {
    gap.kind == GapKind::MacroInclude
        && gap.module.is_some_and(|module| !shared.contains(&module))
        && names.is_some_and(|names| {
            !["crate", "super", "self"]
                .iter()
                .any(|name| names.contains(*name))
        })
}

/// The `mod` items that hold some of the macro calls of their crate, but not
/// all. The code of another call can name such a module, because a generator
/// can write a `super::` path from one of its files to another.
fn generated_modules(graph: &Graph) -> FxHashSet<ItemId> {
    let mut total: FxHashMap<CrateId, usize> = FxHashMap::default();
    let mut calls: FxHashMap<ItemId, usize> = FxHashMap::default();
    for gap in graph
        .gaps
        .iter()
        .filter(|gap| gap.kind == GapKind::MacroInclude)
    {
        *total.entry(gap.krate).or_default() += 1;
        let mut next = gap.module;
        while let Some(module) = next.map(|id| &graph.modules[id]) {
            if let Some(item) = module.item {
                *calls.entry(item).or_default() += 1;
            }
            next = module.parent;
        }
    }
    calls.retain(|item, count| *count < total[&graph.items[*item].krate]);
    calls.into_keys().collect()
}

/// Records `reach` for `krate`, or keeps the known reach when it is wider.
fn raise(open: &mut FxHashMap<CrateId, Reach>, krate: CrateId, reach: Reach) {
    let known = open.entry(krate).or_insert(reach);
    *known = reach.max(*known);
}

/// Opens the members of each crate that `krate` depends on, also through
/// another crate. Code can use a member of a value without the crate name.
/// Dev-dependencies of a dependency are skipped because `krate` cannot build
/// against them.
fn open_members(graph: &Graph, krate: CrateId, open: &mut FxHashMap<CrateId, Reach>) {
    let mut seen = FxHashSet::default();
    let mut waiting = vec![krate];
    while let Some(next) = waiting.pop() {
        for dependency in &graph.crates[next].externs {
            if next != krate && dependency.dev {
                continue;
            }
            if let Some(target) = dependency.target
                && seen.insert(target)
            {
                raise(open, target, Reach::Members);
                waiting.push(target);
            }
        }
    }
}

/// The items that the signatures of `held` items name, also through other
/// signatures. Narrowing such a type triggers `private_interfaces`.
fn signature_targets(credits: &Credits, held: &[Finding]) -> FxHashSet<ItemId> {
    let mut by_owner: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    for credit in &credits.direct {
        if credit.origin == Origin::Signature
            && let Some(owner) = credit.owner
        {
            by_owner.entry(owner).or_default().push(credit.item);
        }
    }
    for site in &credits.sites {
        if site.credit.origin == Origin::Signature
            && let Some(owner) = site.credit.owner
        {
            by_owner
                .entry(owner)
                .or_default()
                .extend_from_slice(credits.targets(site));
        }
    }
    let mut targets = FxHashSet::default();
    let mut waiting: Vec<ItemId> = held.iter().map(|finding| finding.item).collect();
    while let Some(owner) = waiting.pop() {
        for &target in by_owner.get(&owner).into_iter().flatten() {
            if targets.insert(target) {
                waiting.push(target);
            }
        }
    }
    targets
}

/// Drops findings on shared files whose sibling instance was held, and appends
/// them to `held`.
fn hold_shared_files(graph: &Graph, kept: &mut Vec<Finding>, held: &mut Vec<Finding>) {
    let before = kept.clone();
    keep_shared_files(graph, kept);
    let remaining: FxHashSet<Finding> = kept.iter().copied().collect();
    held.extend(
        before
            .into_iter()
            .filter(|finding| !remaining.contains(finding)),
    );
}

/// Moves each finding that code the graph cannot read can make wrong to the
/// undecided list, and records those candidates in [`Analysis::opaque`].
fn hold_opaque(graph: &Graph, options: &Options, credits: &Credits, analysis: &mut Analysis) {
    let open = opaque_crates(graph, options);
    let modules = generated_modules(graph);
    if open.is_empty() && modules.is_empty() {
        return;
    }
    let is_opaque = |finding: &Finding| {
        let named =
            finding.kind != FindingKind::UnnecessaryPublic && modules.contains(&finding.item);
        named
            || open
                .get(&graph.items[finding.item].krate)
                .is_some_and(|reach| reach.holds(graph, finding))
    };
    let (mut held, mut kept): (Vec<Finding>, Vec<Finding>) = analysis
        .findings
        .drain(..)
        .partition(|finding| is_opaque(finding));
    if !held.is_empty() {
        let required = signature_targets(credits, &held);
        let (sig_held, remaining): (Vec<Finding>, Vec<Finding>) = kept
            .into_iter()
            .partition(|finding| required.contains(&finding.item));
        held.extend(sig_held);
        kept = remaining;
        hold_shared_files(graph, &mut kept, &mut held);
    }
    analysis.findings = kept;
    analysis.undecided.extend(held.iter().copied());
    analysis.undecided.sort();
    analysis.undecided.dedup();
    let held_set: FxHashSet<Finding> = held.into_iter().collect();
    analysis.opaque = analysis
        .undecided
        .iter()
        .copied()
        .filter(|finding| is_opaque(finding) || held_set.contains(finding))
        .collect();
}

/// Runs the filters that keep each reported change valid alone, again, after
/// `--precise` mode added findings: a re-export before its target, field
/// groups, and files in more than one crate.
pub fn refine(graph: &Graph, options: &Options, analysis: &mut Analysis) {
    let resolver = Resolver::new(graph);
    let surface = Surface::new(graph, &resolver, &Resolver::wide(graph), options);
    wait_for_reexports(graph, &surface, &mut analysis.findings);
    if options.uniform_fields {
        keep_field_groups(graph, &surface, &mut analysis.findings);
    }
    keep_shared_files(graph, &mut analysis.findings);
    analysis.findings.sort();
}

/// Module-indexed item lists built once during [`Surface::new`].
struct ModuleIndex {
    pub_items: Vec<Vec<ItemId>>,
    decls: Vec<Vec<ItemId>>,
}

/// The exported surface of the libraries.
#[derive(Default)]
struct Surface {
    exported_modules: FxHashSet<ModuleId>,
    /// The `use` items that re-export one local item or module.
    local_reexports: FxHashSet<ItemId>,
    /// The items that a `pub use` in an exported module names. The re-export
    /// is the candidate for the item, but the members of the item are
    /// candidates too.
    reexported: FxHashSet<ItemId>,
    glob_exported: FxHashSet<ItemId>,
    /// The items and modules that a named `pub use` re-exports. A module target
    /// is its `mod` item.
    reexport_targets: FxHashMap<ItemId, Vec<ItemId>>,
    modules_with_reexports: FxHashSet<ModuleId>,
    /// The items that a `use` with a written visibility re-exports by name, and the
    /// enums whose variants it re-exports.
    /// rustc rejects the `use` when the item becomes less visible.
    use_targets: FxHashSet<ItemId>,
    /// The items that a `pub use` needs, but that do not wait for a finding on the `use`:
    /// an enum with a re-exported variant, the target of `as _`, each target of a `use`
    /// that has one for each `cfg`, and an item that an example or another target
    /// re-exports from a shared file.
    needed_by_use: FxHashSet<ItemId>,
    excluded: FxHashSet<usize>,
    /// The library crates whose exported items are an external API: the
    /// excluded crates and the libraries that a registry can publish.
    api: FxHashSet<usize>,
    /// The types of each crate by name, for the self type of an `impl` block.
    types: FxHashMap<(usize, String), Vec<ItemId>>,
    /// The result of [`Surface::exported`] for each item.
    exported: Vec<bool>,
    /// True for each item that an attribute macro covers: on the item, on an
    /// enclosing item or on an enclosing module. The output of the macro can
    /// use the item from any place, and the macro can need its visibility.
    macro_covered: Vec<bool>,
    /// True for each item that an `allow(dead_code)` covers, also through an
    /// enclosing item or module.
    dead_allowed: Vec<bool>,
}

impl Surface {
    /// Fills [`Self::use_targets`] and [`Self::needed_by_use`]. `wide` gives each item
    /// that a `use` can name in one of the builds.
    fn add_use_targets(
        &mut self,
        graph: &Graph,
        resolver: &Resolver<'_>,
        wide: &Resolver<'_>,
        module_items: &[Vec<ItemId>],
    ) {
        for (index, import) in graph.imports.iter().enumerate() {
            if import.vis == Vis::Private {
                continue;
            }
            let (items, through, limited) = wide.import_trail(index);
            let glob = import.binding == Binding::Glob;
            if import.vis == Vis::Public && !glob {
                let kind = |item: &&ItemId| graph.items[**item].kind;
                let targets = items.iter().filter(|item| kind(item) != ItemKind::Use);
                let library = graph.crates[import.krate].kind.is_library();
                let unexported = !self.exported_modules.contains(&import.module);
                if !library
                    || unexported
                    || import.binding == Binding::Underscore
                    || targets.count() > 1
                    || limited
                {
                    let uses = through
                        .iter()
                        .copied()
                        .filter(|&item| graph.items[item].kind == ItemKind::Use);
                    let mods = wide
                        .import_items(index)
                        .1
                        .into_iter()
                        .flat_map(|module| module_items[module].iter().copied());
                    self.needed_by_use
                        .extend(items.iter().copied().chain(uses).chain(mods));
                }
            }
            let mut enums = if glob {
                items
            } else {
                self.use_targets.extend(resolver.import_items(index).0);
                let parents: FxHashSet<ItemId> = items
                    .iter()
                    .filter_map(|&item| graph.items[item].parent)
                    .collect();
                let owners = through.into_iter();
                owners.filter(|owner| parents.contains(owner)).collect()
            };
            enums.retain(|&item| graph.items[item].kind == ItemKind::Enum);
            if import.vis == Vis::Public {
                self.needed_by_use.extend(enums.iter().copied());
            }
            self.use_targets.extend(enums);
        }
        self.hold_reexport_chains(graph);
    }

    /// Adds the copies of each needed item, and the targets of each `pub use` that another
    /// `pub use` needs. Without a finding on the `use`, [`wait_for_reexports`] does not hold
    /// its targets.
    fn hold_reexport_chains(&mut self, graph: &Graph) {
        if self.needed_by_use.is_empty() {
            return;
        }
        let mut copies: FxHashMap<_, Vec<ItemId>> = FxHashMap::default();
        for item in 0..graph.items.len() {
            copies
                .entry(live::place(graph, item))
                .or_default()
                .push(item);
        }
        let mut waiting: Vec<ItemId> = self.needed_by_use.drain().collect();
        while let Some(item) = waiting.pop() {
            if self.needed_by_use.insert(item) {
                waiting.extend(self.reexport_targets.get(&item).into_iter().flatten());
                // The first copy takes the list, because it adds each other copy.
                let others = copies.remove(&live::place(graph, item));
                waiting.extend(others.into_iter().flatten());
            }
        }
    }

    fn new(graph: &Graph, resolver: &Resolver<'_>, wide: &Resolver<'_>, options: &Options) -> Self {
        let excluded: FxHashSet<usize> = graph
            .crates
            .iter()
            .enumerate()
            .filter(|(_, entry)| options.exclude.contains(&entry.name))
            .map(|(id, _)| id)
            .collect();
        let api: FxHashSet<usize> = graph
            .crates
            .iter()
            .enumerate()
            .filter(|(id, entry)| {
                excluded.contains(id) || is_api(entry, &[], options.public.as_deref())
            })
            .map(|(id, _)| id)
            .collect();
        let mut surface = Self {
            exported_modules: graph
                .crates
                .iter()
                .filter(|entry| entry.kind.is_library())
                .map(|entry| entry.root_module)
                .collect(),
            excluded,
            api,
            ..Self::default()
        };
        let mut modules = ModuleIndex {
            pub_items: vec![Vec::new(); graph.modules.len()],
            decls: vec![Vec::new(); graph.modules.len()],
        };
        for (id, entry) in graph.items.iter().enumerate() {
            if let Some(child) = entry.child_module {
                modules.decls[child].push(id);
            }
            if entry.parent.is_none() && entry.vis == Vis::Public {
                modules.pub_items[entry.module].push(id);
            }
            let is_type = matches!(
                entry.kind,
                ItemKind::Struct | ItemKind::Enum | ItemKind::Union | ItemKind::TypeAlias
            );
            if is_type && entry.parent.is_none() {
                surface
                    .types
                    .entry((entry.krate, entry.name.clone()))
                    .or_default()
                    .push(id);
            }
        }
        let mut processed_reexports = vec![false; graph.imports.len()];
        let mut glob_expanded: FxHashSet<ModuleId> = FxHashSet::default();
        loop {
            let before = surface.exported_modules.len();
            surface.grow(
                graph,
                resolver,
                &modules,
                &mut processed_reexports,
                &mut glob_expanded,
            );
            if before == surface.exported_modules.len() {
                break;
            }
        }
        surface.add_use_targets(graph, resolver, wide, &modules.decls);
        surface.exported = (0..graph.items.len())
            .map(|item| surface.compute_exported(graph, item))
            .collect();
        surface.macro_covered = inherited(graph, |flags| flags.attr_macro, |_| false);
        surface.dead_allowed =
            inherited(graph, |flags| flags.allow_dead, |module| module.allow_dead);
        surface
    }

    fn grow(
        &mut self,
        graph: &Graph,
        resolver: &Resolver<'_>,
        modules: &ModuleIndex,
        processed_reexports: &mut [bool],
        glob_expanded: &mut FxHashSet<ModuleId>,
    ) {
        self.grow_modules(graph);
        for (index, import) in graph.imports.iter().enumerate() {
            if import.vis != Vis::Public || processed_reexports[index] {
                continue;
            }
            self.modules_with_reexports.insert(import.module);
            if !self.exported_modules.contains(&import.module) {
                continue;
            }
            processed_reexports[index] = true;
            if import.binding == Binding::Glob {
                self.add_glob_reexport(resolver, index, &modules.pub_items, glob_expanded);
            } else {
                self.add_named_reexport(graph, resolver, &modules.decls, import, index);
            }
        }
    }

    /// Marks each `pub` module as exported when its parent is exported.
    fn grow_modules(&mut self, graph: &Graph) {
        for (id, module) in graph.modules.iter().enumerate() {
            let public = module
                .item
                .is_some_and(|item| graph.items[item].vis == Vis::Public);
            if public
                && module
                    .parent
                    .is_some_and(|parent| self.exported_modules.contains(&parent))
            {
                self.exported_modules.insert(id);
            }
        }
    }

    /// Records the modules and the top-level `pub` items that a `pub use`
    /// glob in an exported module re-exports.
    fn add_glob_reexport(
        &mut self,
        resolver: &Resolver<'_>,
        index: usize,
        pub_items_by_module: &[Vec<ItemId>],
        glob_expanded: &mut FxHashSet<ModuleId>,
    ) {
        let (modules, enums) = resolver.glob_sources(index);
        for module in modules {
            self.exported_modules.insert(module);
            if glob_expanded.insert(module) {
                self.glob_exported
                    .extend(pub_items_by_module[module].iter().copied());
            }
        }
        self.glob_exported.extend(enums);
    }

    /// Records the items that a named `pub use` in an exported module
    /// re-exports.
    fn add_named_reexport(
        &mut self,
        graph: &Graph,
        resolver: &Resolver<'_>,
        module_items: &[Vec<ItemId>],
        import: &Import,
        index: usize,
    ) {
        let (items, modules) = resolver.import_items(index);
        self.reexported.extend(items.iter().copied());
        let Some(own) = import.item else {
            return;
        };
        let all_modules_have_items = modules.iter().all(|&m| !module_items[m].is_empty());
        let mut targets = items;
        targets.extend(
            modules
                .iter()
                .flat_map(|&m| module_items[m].iter().copied()),
        );
        targets.sort_unstable();
        targets.dedup();
        let local = all_modules_have_items
            && !targets.is_empty()
            && targets
                .iter()
                .all(|item| graph.items[*item].krate == import.krate);
        if local {
            self.local_reexports.insert(own);
        }
        self.reexport_targets.insert(own, targets);
    }

    /// True when another crate can name the item.
    fn exported(&self, item: ItemId) -> bool {
        self.exported.get(item).copied().unwrap_or(false)
    }

    fn compute_exported(&self, graph: &Graph, item: ItemId) -> bool {
        let entry = &graph.items[item];
        if entry.vis != Vis::Public && entry.kind != ItemKind::Variant {
            return false;
        }
        match entry.parent.map(|parent| (parent, &graph.items[parent])) {
            None if entry.kind == ItemKind::Use => {
                self.exported_modules.contains(&entry.module)
                    && self.local_reexports.contains(&item)
            }
            None => self.exported_modules.contains(&entry.module),
            Some((parent, owner)) => match owner.kind {
                ItemKind::Impl => {
                    !owner.impl_trait && self.type_exported(graph, owner, entry.krate)
                }
                ItemKind::Trait => false,
                _ => self.reachable(graph, parent),
            },
        }
    }

    /// True when another crate can reach the item by a path: through its
    /// module chain or through a re-export.
    fn reachable(&self, graph: &Graph, item: ItemId) -> bool {
        self.reexported.contains(&item) || self.compute_exported(graph, item)
    }

    fn type_exported(&self, graph: &Graph, block: &crate::graph::Item, krate: usize) -> bool {
        let Some(name) = block.impl_self.as_ref().and_then(|path| path.last()) else {
            return false;
        };
        self.types
            .get(&(krate, name.clone()))
            .into_iter()
            .flatten()
            .any(|&id| self.reachable(graph, id))
    }

    /// True when the item is a `pub` candidate of a library.
    fn public_candidate(&self, graph: &Graph, item: ItemId) -> bool {
        let entry = &graph.items[item];
        let krate = &graph.crates[entry.krate];
        if krate.kind != CrateKind::Lib || self.api.contains(&entry.krate) {
            return false;
        }
        if entry.flags.macro_export
            || entry.flags.in_macro
            || only_doc_tests(graph, item)
            || self.macro_covered[item]
            || matches!(entry.kind, ItemKind::Impl | ItemKind::Macro)
        {
            return false;
        }
        if self.glob_exported.contains(&item) {
            return false;
        }
        if entry.kind == ItemKind::Module
            && entry
                .child_module
                .is_some_and(|module| self.modules_with_reexports.contains(&module))
        {
            return false;
        }
        self.exported(item)
    }

    /// True for a `pub` item of a library that other crates cannot name, so
    /// its effective visibility is the crate. `pub(crate)` adds nothing there,
    /// and `clippy::redundant_pub_crate` rejects it. The item can only become
    /// private, as a restricted item.
    fn crate_public(&self, graph: &Graph, item: ItemId) -> bool {
        let entry = &graph.items[item];
        entry.vis == Vis::Public
            && graph.crates[entry.krate].kind == CrateKind::Lib
            && !self.exported(item)
            && entry
                .parent
                .is_none_or(|parent| graph.items[parent].kind == ItemKind::Impl)
            && restricted_kind(entry)
    }
}

/// The facts of one item, from the credits.
#[derive(Debug, Clone, Default)]
struct Uses {
    cross_crate: bool,
    from_modules: Vec<ModuleId>,
    /// True when the signature of an item with a written visibility names the
    /// item. A private type in that signature makes rustc warn.
    exposed: bool,
}

fn decide(
    graph: &Graph,
    surface: &Surface,
    credits: &Credits,
    options: &Options,
    keep: impl Fn(&Credit) -> bool,
) -> Vec<Finding> {
    let sites: Vec<&Site> = credits
        .sites
        .iter()
        .filter(|site| keep(&site.credit))
        .collect();
    let credits_one: Vec<&Credit> = credits
        .direct
        .iter()
        .filter(|credit| keep(credit))
        .collect();
    let mut uses: Vec<Uses> = vec![Uses::default(); graph.items.len()];
    for credit in &credits_one {
        add_use(graph, &mut uses, credit);
    }
    add_site_uses(graph, credits, &sites, &mut uses);
    let live = live_items(graph, surface, &credits_one, &sites, credits);
    let names = Names {
        sites: &sites,
        all: credits,
    };
    let credits = credits_one;
    let live_modules = modules_with_live_items(graph, &live.any);
    let facts = Facts {
        uses: &uses,
        live: &live,
        live_modules: &live_modules,
    };
    // A filter can keep a candidate `pub`. The candidate then holds the types
    // of its signature, so the findings are computed again with it held.
    let mut held: FxHashSet<ItemId> = FxHashSet::default();
    loop {
        let required = required_items(graph, surface, &credits, &names, &uses, &held);
        let findings = judge(graph, surface, options, &facts, &required);
        let public: FxHashSet<ItemId> = findings
            .iter()
            .filter(|finding| finding.kind != FindingKind::UnnecessaryRestricted)
            .map(|finding| finding.item)
            .collect();
        let kept: Vec<ItemId> = (0..graph.items.len())
            .filter(|&item| {
                graph.items[item].kind != ItemKind::Variant
                    && !required.contains(&item)
                    && !public.contains(&item)
                    && !held.contains(&item)
                    && surface.public_candidate(graph, item)
            })
            .collect();
        if kept.is_empty() {
            return findings;
        }
        held.extend(kept);
    }
}

/// Adds the facts of one credit to the uses of its item.
fn add_use(graph: &Graph, uses: &mut [Uses], credit: &Credit) {
    let target = &graph.items[credit.item];
    let entry = &mut uses[credit.item];
    if credit.origin == Origin::Signature
        && let Some(owner) = credit.owner
        && owner != credit.item
        && signature_visible(graph, owner)
    {
        entry.exposed = true;
    }
    let from_macro_export = credit
        .owner
        .is_some_and(|owner| graph.items[owner].flags.macro_export);
    if credit.krate != target.krate || credit.origin == Origin::Doc || from_macro_export {
        entry.cross_crate = true;
    } else if credit.owner != Some(credit.item) || credit.module != target.module {
        // Code in the item can use it through a glob import of another module,
        // and the item must be visible in that module.
        entry.from_modules.push(use_module(graph, credit));
    }
}

/// The module that a credit uses the item from. A `macro_rules!` body
/// expands at each call site, in any module.
fn use_module(graph: &Graph, credit: &Credit) -> ModuleId {
    let in_macro = credit
        .owner
        .is_some_and(|owner| graph.items[owner].kind == ItemKind::Macro);
    if in_macro {
        graph.crates[credit.krate].root_module
    } else {
        credit.module
    }
}

/// The name sites of a run, with their groups.
struct Names<'a> {
    sites: &'a [&'a Site],
    all: &'a Credits,
}

/// What one site gives to the items of its group.
#[derive(Default)]
struct SiteFacts {
    /// The crate and the module of the use, for a site in a workspace crate.
    places: Vec<(usize, ModuleId)>,
    /// The number of sites in a signature with a visibility.
    exposed: usize,
}

/// How many distinct workspace crates appear among the sites of a group.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum CrateSpread {
    /// No in-crate site recorded yet.
    #[default]
    None,
    /// Every in-crate site belongs to one crate.
    One(CrateId),
    /// Sites belong to at least two distinct crates.
    Many,
}

impl CrateSpread {
    fn add(&mut self, krate: CrateId) {
        *self = match *self {
            Self::None => Self::One(krate),
            Self::One(existing) if existing == krate => Self::One(existing),
            Self::One(_) | Self::Many => Self::Many,
        };
    }
}

/// The facts of the sites of one name group, once for the group.
#[derive(Default)]
struct GroupUse {
    /// The crate and the module of each site, with the number of sites.
    /// Empty when `outside` is true or `crates` is [`CrateSpread::Many`],
    /// because every item in the group is then marked `cross_crate`.
    places: FxHashMap<(usize, ModuleId), usize>,
    /// Distinct workspace crates among the non-outside sites of the group.
    crates: CrateSpread,
    /// True when a site is a doc test or the body of a `#[macro_export]`
    /// macro: such code is in another crate for each item.
    outside: bool,
    /// The number of sites in a signature with a visibility.
    exposed: usize,
    /// The facts of the sites whose owner is an item of the group. The old
    /// rule gives an item no module and no exposure from code inside the item.
    own: FxHashMap<ItemId, SiteFacts>,
}

/// Adds the facts of the name sites to the uses of the items of their groups.
/// Each group gets the union of its sites once, so the work grows with the
/// sites and the items, not with their product. A site inside an item of its
/// own group does not count for that item, the same as a direct credit.
fn add_site_uses(graph: &Graph, credits: &Credits, sites: &[&Site], uses: &mut [Uses]) {
    for (group, facts) in group_uses(graph, credits, sites) {
        for &item in &credits.groups[group] {
            apply_group_use(graph, &facts, item, &mut uses[item]);
        }
    }
}

impl GroupUse {
    /// Updates crate spread and records the site place when all sites of the
    /// group still belong to one workspace crate.
    fn record_place(
        &mut self,
        graph: &Graph,
        credit: &Credit,
        outside: bool,
    ) -> Option<(usize, ModuleId)> {
        if !outside {
            self.crates.add(credit.krate);
        }
        if self.outside || self.crates == CrateSpread::Many {
            self.places.clear();
            return None;
        }
        let place = (credit.krate, use_module(graph, credit));
        *self.places.entry(place).or_default() += 1;
        Some(place)
    }
}

/// The facts of the sites of each group.
fn group_uses(graph: &Graph, credits: &Credits, sites: &[&Site]) -> FxHashMap<usize, GroupUse> {
    let mut groups: FxHashMap<usize, GroupUse> = FxHashMap::default();
    for site in sites {
        let credit = &site.credit;
        let group = groups.entry(site.group).or_default();
        let outside = credit.origin == Origin::Doc
            || credit
                .owner
                .is_some_and(|owner| graph.items[owner].flags.macro_export);
        group.outside |= outside;
        let exposed = usize::from(
            credit.origin == Origin::Signature
                && credit
                    .owner
                    .is_some_and(|owner| signature_visible(graph, owner)),
        );
        group.exposed += exposed;
        let place = group.record_place(graph, credit, outside);
        if (exposed > 0 || place.is_some())
            && let Some(owner) = credit.owner
            && credits.groups[site.group].binary_search(&owner).is_ok()
        {
            let own = group.own.entry(owner).or_default();
            own.exposed += exposed;
            own.places.extend(place);
        }
    }
    groups
}

/// Adds the facts of one group to one of its items, without the sites
/// inside the item.
fn apply_group_use(graph: &Graph, facts: &GroupUse, item: ItemId, entry: &mut Uses) {
    let krate = graph.items[item].krate;
    let own = facts.own.get(&item);
    entry.exposed |= facts.exposed > own.map_or(0, |own| own.exposed);
    if facts.outside {
        entry.cross_crate = true;
        return;
    }
    match facts.crates {
        CrateSpread::None => {}
        CrateSpread::Many => {
            entry.cross_crate = true;
        }
        CrateSpread::One(site_krate) if site_krate != krate => {
            entry.cross_crate = true;
        }
        CrateSpread::One(_) => {
            if entry.cross_crate {
                return;
            }
            for (&place, &count) in &facts.places {
                if count > own.map_or(0, |own| own.count(place)) {
                    entry.from_modules.push(place.1);
                }
            }
        }
    }
}

impl SiteFacts {
    /// The number of sites at one place.
    fn count(&self, place: (usize, ModuleId)) -> usize {
        self.places.iter().filter(|&&other| other == place).count()
    }
}

/// The facts of [`decide`] that do not change when more items are held.
struct Facts<'a> {
    uses: &'a [Uses],
    live: &'a Live,
    live_modules: &'a FxHashSet<ModuleId>,
}

/// The findings for one set of required items, after the filters that keep
/// each change valid alone.
fn judge(
    graph: &Graph,
    surface: &Surface,
    options: &Options,
    facts: &Facts<'_>,
    required: &FxHashSet<ItemId>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    for item in 0..graph.items.len() {
        // No step is always correct for such an item. Production code can use the `impl`
        // block and not name the item: `#[cfg(test)]` then removes the block, and rustc
        // can reject a smaller keyword. A module, a `use` and an implemented trait are
        // only names for the code that uses the block, so the smaller keyword stays their
        // step. An `impl` block outside tests cannot name an item that has `#[cfg(test)]`.
        let only_name = matches!(
            graph.items[item].kind,
            ItemKind::Trait | ItemKind::Use | ItemKind::Module
        );
        if !only_name && !graph.items[item].test_only && facts.live.test_only_in_header(item) {
            continue;
        }
        let test_only = facts.live.test_only(item);
        let named_outside_tests = facts.live.test_only_named(item);
        let needed_outside_tests = facts.live.test_only_needed(item);
        findings.extend(
            public_kind(graph, surface, facts, required, item).map(|kind| Finding {
                kind,
                item,
                test_only,
                named_outside_tests,
                needed_outside_tests,
            }),
        );
        if restricted_finding(graph, surface, facts.uses, item) {
            // An item that exists only in test builds already has its
            // `#[cfg(test)]`, and the compiler already checks it for dead code.
            // So the keyword change is its step.
            let in_test_build = graph.items[item].test_only;
            findings.push(Finding {
                kind: FindingKind::UnnecessaryRestricted,
                item,
                test_only: test_only && !in_test_build,
                named_outside_tests: named_outside_tests && !in_test_build,
                needed_outside_tests: needed_outside_tests && !in_test_build,
            });
        }
    }
    wait_for_reexports(graph, surface, &mut findings);
    if options.uniform_fields {
        keep_field_groups(graph, surface, &mut findings);
    }
    keep_shared_files(graph, &mut findings);
    findings.sort();
    findings
}

/// The public finding kind of an item, or `None` when the item keeps `pub`.
fn public_kind(
    graph: &Graph,
    surface: &Surface,
    facts: &Facts<'_>,
    required: &FxHashSet<ItemId>,
    item: ItemId,
) -> Option<FindingKind> {
    let entry = &graph.items[item];
    // A consumer path to a required item can go through the re-export, and
    // the syntax cannot show which path it took.
    let reexports_required = entry.kind == ItemKind::Use
        && surface
            .reexport_targets
            .get(&item)
            .is_some_and(|targets| targets.iter().any(|target| required.contains(target)));
    if !surface.public_candidate(graph, item)
        || required.contains(&item)
        || reexports_required
        || surface.needed_by_use.contains(&item)
    {
        return None;
    }
    let live = facts.live.any.contains(&item)
        || entry
            .child_module
            .is_some_and(|module| facts.live_modules.contains(&module));
    match (live, entry.kind) {
        // A variant has the visibility of its enum.
        (true, ItemKind::Variant) => None,
        (true, _) => Some(FindingKind::UnnecessaryPublic),
        (false, _) => Some(FindingKind::DeadPublic),
    }
}

/// True when a restricted item, or a test helper that other crates cannot
/// name, can be private: only its own module and its child modules use it.
fn restricted_finding(graph: &Graph, surface: &Surface, uses: &[Uses], item: ItemId) -> bool {
    let entry = &graph.items[item];
    // A test helper is the only `pub` item that the check judges outside the
    // exported surface.
    let crate_public = entry.test_only && surface.crate_public(graph, item);
    let candidate = restricted_candidate(entry) || crate_public;
    candidate
        && !surface.excluded.contains(&entry.krate)
        && !surface.use_targets.contains(&item)
        && !surface.macro_covered[item]
        && !uses[item].exposed
        && !uses[item].cross_crate
        && only_own_module(graph, item, &uses[item])
}

/// True when the signature of `owner` has a visibility wider than private. An
/// item of a trait impl and an enum variant have no keyword, but the compiler
/// checks their signatures against the type, the trait and the enum.
fn signature_visible(graph: &Graph, owner: ItemId) -> bool {
    let mut current = Some(owner);
    while let Some(id) = current {
        let entry = &graph.items[id];
        if entry.flags.trait_impl {
            return true;
        }
        match entry.kind {
            // A trait item has the visibility of its trait.
            _ if entry.flags.trait_item => {}
            ItemKind::Variant => {}
            ItemKind::Field
                if entry
                    .parent
                    .is_some_and(|parent| graph.items[parent].kind == ItemKind::Variant) => {}
            _ => return entry.vis != Vis::Private,
        }
        current = entry.parent;
    }
    false
}

fn restricted_candidate(entry: &crate::graph::Item) -> bool {
    entry.vis.is_restricted() && restricted_kind(entry)
}

/// True for an item kind with a visibility keyword that a change can remove.
fn restricted_kind(entry: &crate::graph::Item) -> bool {
    !matches!(
        entry.kind,
        ItemKind::Use | ItemKind::Impl | ItemKind::Variant | ItemKind::Macro
    ) && !entry.flags.trait_impl
        && !entry.flags.in_macro
}

/// True for an item that only a build with `cfg(doctest)` compiles, because of
/// a condition on the item or on a module around it. rustdoc runs the code
/// blocks of its documentation, and no code names the item.
fn only_doc_tests(graph: &Graph, item: ItemId) -> bool {
    let in_doc_tests = |item: ItemId| {
        graph.items[item]
            .cfg
            .iter()
            .any(|condition| crate::attrs::only_in_doc_tests(condition))
    };
    let mut around = Some(graph.items[item].module);
    in_doc_tests(item)
        || std::iter::from_fn(|| {
            let module = &graph.modules[around?];
            around = module.parent;
            Some(module.item)
        })
        .flatten()
        .any(in_doc_tests)
}

/// True when each use of the item is in the module of the item or below it.
fn only_own_module(graph: &Graph, item: ItemId, uses: &Uses) -> bool {
    let home = graph.items[item].module;
    uses.from_modules.iter().all(|&from| {
        let mut current = Some(from);
        while let Some(module) = current {
            if module == home {
                return true;
            }
            current = graph.modules[module].parent;
        }
        false
    })
}

/// The modules that hold a live item, with their parent modules. A module
/// counts as live when an item in it is live or when code names it.
fn modules_with_live_items(graph: &Graph, live: &FxHashSet<ItemId>) -> FxHashSet<ModuleId> {
    let mut modules = FxHashSet::default();
    for &item in live {
        let mut current = Some(graph.items[item].module);
        while let Some(id) = current {
            if !modules.insert(id) {
                break;
            }
            current = graph.modules[id].parent;
        }
    }
    modules
}

/// The items that must stay `pub`: another crate uses them, a required
/// signature names them, or a required item is inside them.
///
/// An item in `held` keeps `pub`, but no other crate needs a path to it, for
/// example an item that an attribute macro covers. It needs no enclosing item,
/// only the types of its signature and the targets of its doc links. Each
/// exported item that is no candidate is held too.
fn required_items(
    graph: &Graph,
    surface: &Surface,
    credits: &[&Credit],
    names: &Names<'_>,
    uses: &[Uses],
    held: &FxHashSet<ItemId>,
) -> FxHashSet<ItemId> {
    let (signature, mut work) = signature_map(graph, credits);
    let groups = SignatureGroups::new(graph, names);
    let mut expanded: FxHashSet<usize> = FxHashSet::default();
    work.extend(groups.seeds(graph, names, &mut expanded));
    let members = members_of_types(graph);
    work.extend(start_work(graph, surface, uses, held));
    let mut required: FxHashSet<ItemId> = FxHashSet::default();
    let mut holding: FxHashSet<ItemId> = FxHashSet::default();
    while let Some(next) = work.pop() {
        let item = match next {
            Work::Require(item) if required.insert(item) => item,
            Work::Hold(item) if !required.contains(&item) && holding.insert(item) => item,
            _ => continue,
        };
        work.extend(
            signature
                .get(&item)
                .into_iter()
                .flatten()
                .copied()
                .map(Work::Require),
        );
        // A group needs its items once, for the first owner that needs it.
        for &group in groups.by_owner.get(&item).into_iter().flatten() {
            if expanded.insert(group) {
                work.extend(names.all.groups[group].iter().copied().map(Work::Require));
            }
        }
        // rustc checks the members of a type that stays `pub` against the
        // visibility of the type. A member that is no candidate keeps its
        // visibility, so it holds the types of its signature.
        work.extend(
            members
                .get(&item)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&member| keeps_visibility(graph, surface, member))
                .map(Work::Hold),
        );
        if matches!(next, Work::Hold(_)) {
            continue;
        }
        work.extend(
            surface
                .reexport_targets
                .get(&item)
                .into_iter()
                .flatten()
                .copied()
                .map(Work::Require),
        );
        let mut module = Some(graph.items[item].module);
        while let Some(id) = module {
            work.extend(graph.modules[id].item.map(Work::Require));
            module = graph.modules[id].parent;
        }
        work.extend(graph.items[item].parent.map(Work::Require));
    }
    required
}

/// True for a kind that can be a type in a signature.
const fn is_type(kind: ItemKind) -> bool {
    matches!(
        kind,
        ItemKind::Struct | ItemKind::Enum | ItemKind::Union | ItemKind::Trait | ItemKind::TypeAlias
    )
}

/// The items that a signature or a doc link of each owner names, and the
/// items that the run requires before the walk: a type that macro tokens with
/// `pub` name, and the target of a doc link of a library root.
fn signature_map(
    graph: &Graph,
    credits: &[&Credit],
) -> (FxHashMap<ItemId, Vec<ItemId>>, Vec<Work>) {
    // rustdoc warns when the documentation of an item that stays `pub` links
    // to a less visible item, so a doc link holds its target as a signature
    // does. The inner documentation of a file belongs to its `mod` item. The
    // documentation of a library root is always public.
    let mut signature: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    let mut work: Vec<Work> = Vec::new();
    for credit in credits {
        // The output of a macro can hold a `pub` item that names the type,
        // and the syntax cannot show its signature.
        if credit.origin == Origin::PublicMacro && is_type(graph.items[credit.item].kind) {
            work.push(Work::Require(credit.item));
        }
        if !matches!(credit.origin, Origin::Signature | Origin::DocLink) {
            continue;
        }
        let owner = credit.owner.or_else(|| {
            (credit.origin == Origin::DocLink)
                .then(|| graph.modules[credit.module].item)
                .flatten()
        });
        let Some(owner) = owner else {
            let root = graph.crates[credit.krate].root_module == credit.module;
            if credit.origin == Origin::DocLink
                && root
                && graph.crates[credit.krate].kind.is_library()
            {
                work.push(Work::Require(credit.item));
            }
            continue;
        };
        signature.entry(owner).or_default().push(credit.item);
        // A field of a variant is as visible as its enum, so a required
        // enum needs the types of its variant fields.
        if let Some(enumeration) = variant_enum(graph, owner) {
            signature.entry(enumeration).or_default().push(credit.item);
        }
    }
    (signature, work)
}

/// The first steps of [`required_items`]: each item that another crate uses,
/// each glob re-export, the API surface, and each item that stays `pub`
/// without a path.
fn start_work(
    graph: &Graph,
    surface: &Surface,
    uses: &[Uses],
    held: &FxHashSet<ItemId>,
) -> Vec<Work> {
    let mut work: Vec<Work> = (0..graph.items.len())
        .filter(|&item| uses[item].cross_crate || surface.glob_exported.contains(&item))
        .map(Work::Require)
        .collect();
    work.extend(surface.api_surface(graph).into_iter().map(Work::Require));
    work.extend(
        (0..graph.items.len())
            .filter(|&item| held.contains(&item) || surface.stays_exported(graph, item))
            .map(Work::Hold),
    );
    work
}

/// The name groups that [`required_items`] reads: the groups that a
/// signature or a doc link of an owner names, the groups of a doc link of a
/// library root, and the groups of macro tokens that can write a `pub` item.
#[derive(Default)]
struct SignatureGroups {
    by_owner: FxHashMap<ItemId, Vec<usize>>,
    required: Vec<usize>,
    types: FxHashSet<usize>,
}

impl SignatureGroups {
    /// The items that the groups require before the walk: each item of a
    /// group of a library root doc link, and each type that macro tokens
    /// with `pub` name.
    fn seeds(
        &self,
        graph: &Graph,
        names: &Names<'_>,
        expanded: &mut FxHashSet<usize>,
    ) -> Vec<Work> {
        let mut work = Vec::new();
        for &group in &self.required {
            if expanded.insert(group) {
                work.extend(names.all.groups[group].iter().copied().map(Work::Require));
            }
        }
        for &group in &self.types {
            work.extend(
                names.all.groups[group]
                    .iter()
                    .copied()
                    .filter(|&item| is_type(graph.items[item].kind))
                    .map(Work::Require),
            );
        }
        work
    }

    fn new(graph: &Graph, names: &Names<'_>) -> Self {
        let mut groups = Self::default();
        for site in names.sites {
            let credit = &site.credit;
            if credit.origin == Origin::PublicMacro {
                groups.types.insert(site.group);
            }
            if !matches!(credit.origin, Origin::Signature | Origin::DocLink) {
                continue;
            }
            let owner = credit.owner.or_else(|| {
                (credit.origin == Origin::DocLink)
                    .then(|| graph.modules[credit.module].item)
                    .flatten()
            });
            let Some(owner) = owner else {
                let root = graph.crates[credit.krate].root_module == credit.module;
                if credit.origin == Origin::DocLink
                    && root
                    && graph.crates[credit.krate].kind.is_library()
                {
                    groups.required.push(site.group);
                }
                continue;
            };
            groups.by_owner.entry(owner).or_default().push(site.group);
            if let Some(enumeration) = variant_enum(graph, owner) {
                groups
                    .by_owner
                    .entry(enumeration)
                    .or_default()
                    .push(site.group);
            }
        }
        groups
    }
}

/// One step of [`required_items`].
#[derive(Debug, Clone, Copy)]
enum Work {
    /// The item must stay `pub`, with a path from outside.
    Require(ItemId),
    /// The item keeps `pub`, but needs no path.
    Hold(ItemId),
}

/// True when a member of a type keeps its visibility when the type stays
/// `pub`: it has no keyword, as the items of a trait or a trait impl and a
/// variant, or it is `pub` and no candidate of a finding.
fn keeps_visibility(graph: &Graph, surface: &Surface, member: ItemId) -> bool {
    let entry = &graph.items[member];
    let in_variant = entry
        .parent
        .is_some_and(|parent| graph.items[parent].kind == ItemKind::Variant);
    entry.flags.trait_impl
        || entry.flags.trait_item
        || in_variant
        || matches!(entry.kind, ItemKind::Variant | ItemKind::Impl)
        || (entry.vis == Vis::Public && !surface.public_candidate(graph, member))
}

/// The enum of a variant field, or `None` for another item.
fn variant_enum(graph: &Graph, field: ItemId) -> Option<ItemId> {
    let entry = &graph.items[field];
    if entry.kind != ItemKind::Field {
        return None;
    }
    let variant = entry.parent?;
    if graph.items[variant].kind != ItemKind::Variant {
        return None;
    }
    graph.items[variant].parent
}

/// The members of each item: the fields of a struct, the variants of an enum,
/// the fields of a variant and the items of a trait. A type also has each
/// `impl` block with the type as self type, and the items of those blocks.
fn members_of_types(graph: &Graph) -> FxHashMap<ItemId, Vec<ItemId>> {
    let types = types_by_name(graph);
    let types_of = |block: &crate::graph::Item| -> Vec<ItemId> {
        block
            .impl_self
            .as_ref()
            .and_then(|path| path.last())
            .and_then(|name| types.get(&(block.krate, name.as_str())))
            .cloned()
            .unwrap_or_default()
    };
    let mut members: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    let mut add = |owners: &[ItemId], member: ItemId| {
        for &owner in owners {
            members.entry(owner).or_default().push(member);
        }
    };
    for (id, entry) in graph.items.iter().enumerate() {
        if entry.kind == ItemKind::Impl {
            add(&types_of(entry), id);
        }
        let Some(parent) = entry.parent else {
            continue;
        };
        let owner = &graph.items[parent];
        if owner.kind == ItemKind::Impl {
            add(&types_of(owner), id);
        } else {
            add(&[parent], id);
        }
    }
    members
}

/// The structs, enums and unions of each crate by name, at module level.
fn types_by_name(graph: &Graph) -> FxHashMap<(usize, &str), Vec<ItemId>> {
    let mut types: FxHashMap<(usize, &str), Vec<ItemId>> = FxHashMap::default();
    for (id, entry) in graph.items.iter().enumerate() {
        let is_type = matches!(
            entry.kind,
            ItemKind::Struct | ItemKind::Enum | ItemKind::Union
        );
        if is_type && entry.parent.is_none() {
            types
                .entry((entry.krate, entry.name.as_str()))
                .or_default()
                .push(id);
        }
    }
    types
}

impl Surface {
    /// True when the item is exported and keeps `pub`, because it is no
    /// candidate of a public finding: for example an attribute macro covers
    /// it. Its signature then needs each type that it names.
    fn stays_exported(&self, graph: &Graph, item: ItemId) -> bool {
        let entry = &graph.items[item];
        entry.vis == Vis::Public
            && !matches!(entry.kind, ItemKind::Use | ItemKind::Impl)
            && graph.crates[entry.krate].kind.is_library()
            && self.exported(item)
            && !self.public_candidate(graph, item)
    }

    /// The exported items of the API crates. They are an external API.
    fn api_surface(&self, graph: &Graph) -> Vec<ItemId> {
        (0..graph.items.len())
            .filter(|&item| self.api.contains(&graph.items[item].krate))
            .filter(|&item| self.exported(item))
            .collect()
    }
}

/// A flag of each item that an enclosing item or module passes on: the item
/// has it when the item, an enclosing item, the `mod` item of an enclosing
/// module, or an enclosing module itself has it.
fn inherited(
    graph: &Graph,
    item_flag: impl Fn(&ItemFlags) -> bool,
    module_flag: impl Fn(&crate::graph::Module) -> bool,
) -> Vec<bool> {
    let mut modules: Vec<Option<bool>> = vec![None; graph.modules.len()];
    let mut module_has = |start: ModuleId| -> bool {
        let mut chain = Vec::new();
        let mut current = Some(start);
        let mut found = false;
        while let Some(id) = current {
            if let Some(known) = modules[id] {
                found = known;
                break;
            }
            let module = &graph.modules[id];
            if module_flag(module)
                || module
                    .item
                    .is_some_and(|item| item_flag(&graph.items[item].flags))
            {
                found = true;
                chain.push(id);
                break;
            }
            chain.push(id);
            current = module.parent;
        }
        for id in chain {
            modules[id] = Some(found);
        }
        found
    };
    (0..graph.items.len())
        .map(|item| {
            let mut current = Some(item);
            while let Some(id) = current {
                if item_flag(&graph.items[id].flags) {
                    return true;
                }
                current = graph.items[id].parent;
            }
            module_has(graph.items[item].module)
        })
        .collect()
}

/// A `pub use` of an item needs the item to stay `pub`. When the re-export has
/// a public finding, the item gets no public finding in this run, so each
/// reported change compiles alone. The next run reports the item.
fn wait_for_reexports(graph: &Graph, surface: &Surface, findings: &mut Vec<Finding>) {
    let public = |kind: FindingKind| kind != FindingKind::UnnecessaryRestricted;
    let waiting: FxHashSet<ItemId> = findings
        .iter()
        .filter(|finding| public(finding.kind) && graph.items[finding.item].kind == ItemKind::Use)
        .filter_map(|finding| surface.reexport_targets.get(&finding.item))
        .flatten()
        .copied()
        .collect();
    findings.retain(|finding| !(public(finding.kind) && waiting.contains(&finding.item)));
}

/// A file can be in more than one crate, for example a `mod data;` in each
/// bench target. A change of a keyword holds for each of those crates, so a
/// restricted finding needs the same finding in each crate that holds the
/// item. A public finding needs a public finding in each library that holds
/// it, and the weaker kind wins.
fn keep_shared_files(graph: &Graph, findings: &mut Vec<Finding>) {
    type Place<'a> = (&'a str, u32, u32);
    let place = |item: ItemId| -> Place<'_> {
        let entry = &graph.items[item];
        (graph.item_file(entry), entry.line, entry.column)
    };
    let mut instances: FxHashMap<Place<'_>, Vec<ItemId>> = FxHashMap::default();
    for (id, entry) in graph.items.iter().enumerate() {
        if entry.kind != ItemKind::Impl {
            instances.entry(place(id)).or_default().push(id);
        }
    }
    let by_item: FxHashMap<ItemId, Vec<FindingKind>> =
        findings
            .iter()
            .fold(FxHashMap::default(), |mut map, finding| {
                map.entry(finding.item).or_default().push(finding.kind);
                map
            });
    let has = |item: ItemId, test: &dyn Fn(FindingKind) -> bool| {
        by_item
            .get(&item)
            .is_some_and(|kinds| kinds.iter().any(|kind| test(*kind)))
    };
    let mut weaker: FxHashSet<ItemId> = FxHashSet::default();
    findings.retain(|finding| {
        let Some(others) = instances.get(&place(finding.item)) else {
            return true;
        };
        if others.len() < 2 {
            return true;
        }
        match finding.kind {
            FindingKind::UnnecessaryRestricted => others
                .iter()
                .all(|&other| has(other, &|kind| kind == FindingKind::UnnecessaryRestricted)),
            FindingKind::DeadPublic | FindingKind::UnnecessaryPublic => {
                let libraries: Vec<ItemId> = others
                    .iter()
                    .copied()
                    .filter(|&other| graph.crates[graph.items[other].krate].kind.is_library())
                    .collect();
                let all_public = libraries
                    .iter()
                    .all(|&other| has(other, &|kind| kind != FindingKind::UnnecessaryRestricted));
                if all_public
                    && finding.kind == FindingKind::DeadPublic
                    && libraries
                        .iter()
                        .any(|&other| has(other, &|kind| kind == FindingKind::UnnecessaryPublic))
                {
                    weaker.insert(finding.item);
                }
                all_public
            }
        }
    });
    for finding in findings.iter_mut() {
        if weaker.contains(&finding.item) {
            finding.kind = FindingKind::UnnecessaryPublic;
        }
    }
}

/// With uniform field groups, the fields of one struct with one written
/// visibility change together. When one field must keep its visibility, the
/// other fields of the group keep it too.
fn keep_field_groups(graph: &Graph, surface: &Surface, findings: &mut Vec<Finding>) {
    let mut groups: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    for (item, entry) in graph.items.iter().enumerate() {
        if entry.kind == ItemKind::Field
            && let Some(parent) = entry.parent
        {
            groups.entry(parent).or_default().push(item);
        }
    }
    let reduced: FxHashSet<ItemId> = findings
        .iter()
        .filter(|finding| finding.kind != FindingKind::DeadPublic)
        .map(|finding| finding.item)
        .collect();
    let dead: FxHashSet<ItemId> = findings
        .iter()
        .filter(|finding| finding.kind == FindingKind::DeadPublic)
        .map(|finding| finding.item)
        .collect();
    let mut blocked = FxHashSet::default();
    for fields in groups.values() {
        let uniform = fields
            .windows(2)
            .all(|pair| graph.items[pair[0]].vis == graph.items[pair[1]].vis);
        if !uniform || graph.items[fields[0]].vis == Vis::Private {
            continue;
        }
        let all_reduced = fields
            .iter()
            .all(|field| reduced.contains(field) || dead.contains(field));
        let any_cfg = fields
            .iter()
            .any(|field| graph.items[*field].under_cfg || surface.dead_allowed[*field]);
        if !all_reduced || any_cfg {
            blocked.extend(fields.iter().copied());
        }
    }
    findings.retain(|finding| {
        finding.kind == FindingKind::DeadPublic || !blocked.contains(&finding.item)
    });
}

#[cfg(test)]
mod tests;
