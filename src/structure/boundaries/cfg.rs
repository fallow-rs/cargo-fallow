//! The `cfg` rules: a path from code that a build compiles to an item that
//! the same build does not compile.
//!
//! A rule lists builds. A build is the set of the `cfg` options that are on.
//! An option that a build of the rule names is on in the builds that name it
//! and off in the other builds. Each other option, for example a feature or a
//! target that no build names, is unknown. The logic has three values, so a
//! condition with an unknown option can be unknown.
//!
//! The rule reads each path in a function body or a signature and each `use`
//! item, with the resolution of the module graph. It reports a path only when
//! the path resolves to items with no doubt, the build surely compiles the
//! code, and the build surely compiles none of the items. When the syntax
//! cannot decide, the rule gives credit and does not report.

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::{FxHashMap, FxHashSet};

use super::{Finding, Kind, Spot, invalid, package_of};
use crate::attrs::split_list;
use crate::error::CliError;
use crate::graph::extract::{Binding, ItemKind, Origin, UNKNOWN_CFG, Vis};
use crate::graph::resolve::{Class, PathResolution, Resolver, Source};
use crate::graph::{CrateId, Graph, ImportScope, ItemId, ModuleId};
use crate::structure::config::CfgRule;
use crate::structure::report::Action;
use crate::workspace::Workspace;

/// One build: the options that are on, and the options that the rule names.
struct Build<'r> {
    on: BTreeSet<String>,
    named: &'r BTreeSet<String>,
    label: String,
}

impl Build<'_> {
    /// The value of a condition with no whitespace, or `None` when it is
    /// unknown.
    fn eval(&self, condition: &str) -> Option<bool> {
        if let Some(list) = call(condition, "all") {
            return split_list(list)
                .into_iter()
                .try_fold(true, |all, part| match self.eval(part) {
                    Some(false) => Err(()),
                    Some(true) => Ok(all),
                    None => Ok(false),
                })
                .map_or(Some(false), |all| all.then_some(true));
        }
        if let Some(list) = call(condition, "any") {
            let mut unknown = false;
            for part in split_list(list) {
                match self.eval(part) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => unknown = true,
                }
            }
            return (!unknown).then_some(false);
        }
        if let Some(inner) = call(condition, "not") {
            return self.eval(inner).map(|value| !value);
        }
        if condition == UNKNOWN_CFG || !self.named.contains(condition) {
            return None;
        }
        Some(self.on.contains(condition))
    }

    /// The value of a list of conditions that must all hold.
    fn eval_all(&self, conditions: &[String]) -> Option<bool> {
        let mut unknown = false;
        for condition in conditions {
            match self.eval(condition) {
                Some(false) => return Some(false),
                Some(true) => {}
                None => unknown = true,
            }
        }
        (!unknown).then_some(true)
    }
}

/// The list in `name(list)`.
fn call<'t>(condition: &'t str, name: &str) -> Option<&'t str> {
    condition
        .strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

/// An option of a build with no whitespace: `test` or `feature="x"`.
fn option(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// True for `name` or `name="value"`.
fn is_option(text: &str) -> bool {
    let (name, value) = text.split_once('=').unwrap_or((text, ""));
    let plain = |part: &str| {
        !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    plain(name)
        && (value.is_empty()
            || (value.len() >= 2 && value.starts_with('"') && value.ends_with('"')))
}

/// Checks the build options of the `cfg` rules.
pub fn check_rules(rules: &[CfgRule]) -> Result<(), CliError> {
    for rule in rules {
        if rule.builds.is_empty() || rule.builds.iter().any(Vec::is_empty) {
            return Err(invalid(&format!(
                "rule `{}` needs at least one build, and each build needs an option",
                rule.rule
            )));
        }
        if let Some(bad) = rule
            .builds
            .iter()
            .flatten()
            .find(|text| !is_option(&option(text)))
        {
            return Err(invalid(&format!(
                "rule `{}` has the build option `{bad}`. An option is a name or `name = \"value\"`",
                rule.rule
            )));
        }
    }
    Ok(())
}

/// The findings of the cfg rules on the module graph. `check_rules` must
/// accept the rules first.
pub fn findings(
    workspace: &Workspace,
    graph: &Graph,
    resolver: &Resolver<'_>,
    rules: &[CfgRule],
) -> Vec<Finding> {
    let sites = sites(graph, resolver);
    let mut found = Vec::new();
    for rule in rules {
        let named: BTreeSet<String> = rule.builds.iter().flatten().map(|o| option(o)).collect();
        let builds: Vec<Build<'_>> = rule
            .builds
            .iter()
            .map(|build| Build {
                on: build.iter().map(|o| option(o)).collect(),
                named: &named,
                label: build.join(", "),
            })
            .collect();
        for site in &sites {
            let failed: Vec<&str> = builds
                .iter()
                .filter(|build| {
                    build.eval_all(&site.conditions) == Some(true)
                        && site
                            .items
                            .iter()
                            .all(|item| build.eval_all(item) == Some(false))
                })
                .map(|build| build.label.as_str())
                .collect();
            if !failed.is_empty() {
                found.push(finding(workspace, rule, site, &failed));
            }
        }
    }
    found
}

/// One path of the code with exact targets.
struct Site {
    path: String,
    line: u32,
    /// The name of the deepest target, as `module::item`.
    target: String,
    /// The conditions of the code.
    conditions: Vec<String>,
    /// The conditions of each target, and of each other source of its name.
    items: Vec<Vec<String>>,
}

/// The paths whose credits are all exact, with their conditions.
fn sites(graph: &Graph, resolver: &Resolver<'_>) -> Vec<Site> {
    let doubt = Doubt::new(graph, resolver);
    let mut modules = vec![None; graph.modules.len()];
    let mut sites = Vec::new();
    for ((source, index), (exact, krate, mut items)) in credit_groups(graph, resolver) {
        items.sort_unstable();
        items.dedup();
        if !exact
            || items.is_empty()
            || !items
                .iter()
                .any(|&item| target_has_cfg(graph, item, &doubt.shared, &mut modules))
        {
            continue;
        }
        let mut resolved = resolved_path(graph, resolver, source, index);
        drop_keywords(&mut resolved);
        let Some(others) = doubt.other_sources(graph, krate, &items, &resolved.lookups) else {
            continue;
        };
        // The check for doubt reads the modules of these items, so it is first.
        drop_items_on_the_way(graph, &resolved, &mut items, |item| {
            doubt.reexport_is_sure(graph, resolver, krate, item)
        });
        // A re-export credits its own item, which is not its target.
        if source == 0 {
            items.retain(|&item| Some(item) != graph.imports[index].item);
        }
        // Each build compiles a crate root.
        if items.is_empty() {
            continue;
        }
        let Some((module, own, path, line)) = place(graph, source, index) else {
            continue;
        };
        let mut conditions = own.to_vec();
        conditions.extend_from_slice(module_conditions(
            graph,
            module,
            &doubt.shared,
            &mut modules,
        ));
        let mut targets: Vec<Vec<String>> = items
            .iter()
            .map(|&item| {
                let mut list = graph.items[item].cfg.to_vec();
                let around = graph.items[item].module;
                list.extend_from_slice(module_conditions(
                    graph,
                    around,
                    &doubt.shared,
                    &mut modules,
                ));
                list
            })
            .collect();
        for (module, own) in others {
            let mut list = own.to_vec();
            list.extend_from_slice(module_conditions(
                graph,
                module,
                &doubt.shared,
                &mut modules,
            ));
            targets.push(list);
        }
        sites.push(Site {
            path: path.clone(),
            line,
            // A path credits each item on its way, for example the module and
            // the function. The deepest item names the target.
            target: items
                .iter()
                .map(|&item| graph.item_path(item))
                .max_by_key(String::len)
                .unwrap_or_default(),
            conditions,
            items: targets,
        });
    }
    sites
}

/// The resolution of the path of an import (`0`) or a reference (`1`).
fn resolved_path(
    graph: &Graph,
    resolver: &Resolver<'_>,
    source: u8,
    index: usize,
) -> PathResolution {
    if source == 0 {
        let import = &graph.imports[index];
        return resolver.resolve(import.krate, import.module, &import.path, import.global);
    }
    let reference = graph.reference(index);
    reference
        .path()
        .map_or_else(PathResolution::default, |path| {
            resolver.resolve_ref_path(reference.krate, reference.module, path)
        })
}

/// Removes the lookups of the path keywords. No item and no import can hide
/// these words, so they give no doubt.
fn drop_keywords(path: &mut PathResolution) {
    path.lookups
        .retain(|(_, name)| !matches!(name.as_str(), "crate" | "self" | "super"));
}

/// Removes each module and re-export that only leads to another item. A path
/// credits the items on its way, and a build can compile such an item but not
/// the target. An item that the path names stays: after `pub use spawn::spawn`,
/// the path `crate::spawn` names the module and the function in it. A
/// re-export without a sure target stays too: it can be the only item that a
/// build compiles.
fn drop_items_on_the_way(
    graph: &Graph,
    path: &PathResolution,
    items: &mut Vec<ItemId>,
    reexport_is_sure: impl Fn(ItemId) -> bool,
) {
    let children = path
        .items
        .iter()
        .filter_map(|&item| graph.items[item].child_module);
    let named: FxHashSet<ModuleId> = path.modules.iter().copied().chain(children).collect();
    items.retain(|item| {
        let step = match graph.items[*item].kind {
            ItemKind::Module => true,
            ItemKind::Use => reexport_is_sure(*item),
            _ => false,
        };
        !step
            || !path.through.contains(item)
            || path.items.contains(item)
            || graph.items[*item]
                .child_module
                .is_some_and(|child| named.contains(&child))
    });
}

/// True when `item` or an enclosing module carries a `cfg` condition.
fn target_has_cfg(
    graph: &Graph,
    item: ItemId,
    shared: &FxHashSet<ModuleId>,
    memo: &mut [Option<Vec<String>>],
) -> bool {
    !graph.items[item].cfg.is_empty()
        || !module_conditions(graph, graph.items[item].module, shared, memo).is_empty()
}

/// The credits of each import (`0`) and each reference (`1`): true when each
/// credit is exact, in a body or a signature and inside the workspace, the
/// crate of the code, and the items.
type Groups = BTreeMap<(u8, usize), (bool, CrateId, Vec<ItemId>)>;

fn credit_groups(graph: &Graph, resolver: &Resolver<'_>) -> Groups {
    let imports: Vec<usize> = (0..graph.imports.len())
        .filter(|&index| place(graph, 0, index).is_some())
        .collect();
    let refs: Vec<usize> = graph
        .refs()
        .enumerate()
        .filter(|(index, reference)| {
            matches!(reference.origin, Origin::Body | Origin::Signature)
                && place(graph, 1, *index).is_some()
        })
        .map(|(index, _)| index)
        .collect();
    let credits = resolver.credits_for(&imports, &refs);
    let mut groups = Groups::new();
    let named = credits.sites.iter().map(|site| (&site.credit, None));
    let direct = credits
        .direct
        .iter()
        .map(|credit| (credit, Some(credit.item)));
    for (credit, item) in direct.chain(named) {
        let key = match credit.source {
            Source::Import(index) => (0, index),
            Source::Ref(index) => (1, index),
        };
        let entry = groups
            .entry(key)
            .or_insert((true, credit.krate, Vec::new()));
        // A name credit is never exact, so its source gives credit.
        entry.0 &= item.is_some()
            && credit.class == Class::Exact
            && !credit.outside
            && matches!(credit.origin, Origin::Body | Origin::Signature);
        entry.2.extend(item);
    }
    groups
}

/// The module, the conditions, the file and the line of an anchored import
/// (`source` 0) or path (`source` 1). A `use` in a block can name a local
/// item, which the graph does not see, so an import must be anchored too.
fn place(graph: &Graph, source: u8, index: usize) -> Option<(ModuleId, &[String], &String, u32)> {
    let (module, own, file, line) = if source == 0 {
        let import = &graph.imports[index];
        anchored(import.path.first().map(String::as_str), import.global).then_some(())?;
        (import.module, &*import.cfg, import.file, import.line)
    } else {
        let reference = graph.reference(index);
        let written = reference.path()?;
        anchored(written.first(), written.is_global()).then_some(())?;
        (
            reference.module,
            reference.cfg(),
            reference.file,
            reference.line,
        )
    };
    let path = graph.paths.get(file as usize).filter(|_| line > 0)?;
    Some((module, own, path, line))
}

/// True when the path with the first segment `first` starts at a module:
/// `crate`, `self`, `super` or `::`. A local item or a binding cannot shadow
/// such a path, and the graph does not see local items and bindings.
fn anchored(first: Option<&str>, global: bool) -> bool {
    global || matches!(first, Some("crate" | "self" | "super"))
}

/// What a glob import can give.
enum Glob {
    /// A glob of a workspace path that does not resolve: any name.
    Unknown,
    /// The modules and the enums that the glob reads.
    Sources(Vec<ModuleId>, Vec<ItemId>),
}

/// The visibility and the conditions of a name with no item.
type Hidden<'g> = (&'g Vis, &'g [String]);

/// True when code in the module `from` can see a name of `module`. A
/// `pub(in path)` counts as visible, because the path is not resolved here.
fn sees(graph: &Graph, vis: &Vis, module: ModuleId, from: ModuleId) -> bool {
    let scope = match vis {
        Vis::Private => Some(module),
        Vis::In(path) if path.len() == 1 && path[0] == "self" => Some(module),
        Vis::Super => graph.modules[module].parent,
        Vis::Public | Vis::Crate | Vis::In(_) => None,
    };
    scope.is_none_or(|scope| {
        std::iter::successors(Some(from), |&inner| graph.modules[inner].parent)
            .any(|around| around == scope)
    })
}

/// The modules where the graph can miss an item or a declaration.
struct Doubt<'g> {
    /// A macro call or an `include!` call at the level of the items can make
    /// items that the graph does not see.
    macros: &'g BTreeSet<ModuleId>,
    /// The names that each module can have with no item of the graph: those of
    /// its `extern` blocks and of its imports that are not `pub`.
    without_item: FxHashMap<(ModuleId, &'g str), Vec<Hidden<'g>>>,
    /// The import of each named `pub` re-export.
    reexports: FxHashMap<ItemId, usize>,
    /// Two `mod` declarations, for example under two exclusive `cfg`s, share
    /// one module of the graph.
    shared: FxHashSet<ModuleId>,
    /// The glob imports of each module. An item of the module hides a name of
    /// a glob, so the glob can give the name in a build without the item. The
    /// syntax cannot read a crate outside the workspace. A glob of such a crate
    /// can give any name when it is a re-export, and no name otherwise.
    globs: FxHashMap<ModuleId, Vec<(Glob, &'g [String])>>,
    /// The names of the items of each module, indexed by [`ModuleId`].
    names: Vec<FxHashSet<&'g str>>,
    /// The variant names of each enum targeted by a glob import.
    variants_by_owner: FxHashMap<ItemId, FxHashSet<&'g str>>,
}

impl<'g> Doubt<'g> {
    fn new(graph: &'g Graph, resolver: &Resolver<'_>) -> Self {
        let (globs, mut variants_by_owner) = collect_globs(graph, resolver);
        let mut declared: FxHashMap<ModuleId, usize> = FxHashMap::default();
        let mut names: Vec<FxHashSet<&'g str>> = vec![FxHashSet::default(); graph.modules.len()];
        for item in &graph.items {
            if let Some(child) = item.child_module {
                *declared.entry(child).or_default() += 1;
            }
            match item.parent {
                Some(parent) => {
                    if let Some(variants) = variants_by_owner.get_mut(&parent) {
                        variants.insert(item.name.as_str());
                    }
                }
                None => {
                    names[item.module].insert(item.name.as_str());
                }
            }
        }
        let mut without_item: FxHashMap<(ModuleId, &'g str), Vec<Hidden<'g>>> =
            FxHashMap::default();
        for (module, declared) in &graph.extern_names {
            let names = without_item
                .entry((*module, declared.name.as_str()))
                .or_default();
            names.push((&declared.vis, &declared.cfg));
        }
        for import in &graph.imports {
            if import.item.is_none()
                && import.scope != ImportScope::Block
                && let Binding::Name(name) = &import.binding
            {
                let names = without_item.entry((import.module, name)).or_default();
                names.push((&import.vis, &import.cfg));
            }
        }
        Self {
            macros: &graph.macro_modules,
            shared: declared
                .into_iter()
                .filter(|(_, count)| *count > 1)
                .map(|(module, _)| module)
                .collect(),
            globs,
            names,
            variants_by_owner,
            without_item,
            reexports: graph
                .imports
                .iter()
                .enumerate()
                .filter_map(|(index, import)| Some((import.item?, index)))
                .collect(),
        }
    }

    /// The conditions of each name with no item that code in the module `from`
    /// can see in `module`.
    fn hidden<'a>(
        &'a self,
        graph: &'a Graph,
        module: ModuleId,
        name: &'a str,
        from: ModuleId,
    ) -> impl Iterator<Item = &'g [String]> + 'a {
        self.without_item
            .get(&(module, name))
            .into_iter()
            .flatten()
            .filter(move |(vis, _)| sees(graph, vis, module, from))
            .map(|&(_, cfg)| cfg)
    }

    /// True when a module or a module around it has a macro call or a shared
    /// declaration.
    fn in_chain(&self, graph: &Graph, module: ModuleId) -> bool {
        let mut current = Some(module);
        while let Some(id) = current {
            if self.macros.contains(&id) || self.shared.contains(&id) {
                return true;
            }
            current = graph.modules[id].parent;
        }
        false
    }

    /// The conditions of each glob import of the module that can give the name.
    fn globs_with<'a>(
        &'a self,
        graph: &'a Graph,
        module: ModuleId,
        name: &'a str,
    ) -> impl Iterator<Item = &'g [String]> + 'a {
        self.globs
            .get(&module)
            .into_iter()
            .flatten()
            .filter(move |(glob, _)| match glob {
                Glob::Unknown => true,
                Glob::Sources(modules, items) => {
                    modules.iter().any(|&source| {
                        self.globs.contains_key(&source)
                            || self.in_chain(graph, source)
                            || self.hidden(graph, source, name, module).next().is_some()
                            || self.names[source].contains(name)
                    }) || items.iter().any(|&owner| {
                        self.variants_by_owner
                            .get(&owner)
                            .is_some_and(|variants| variants.contains(name))
                    })
                }
            })
            .map(|&(_, cfg)| cfg)
    }

    /// The names of a lookup that the graph has no item for, each as its module
    /// and its conditions. A build that can compile one of them gives credit.
    /// `None` when the graph can miss a variant in each build: a target is in
    /// another crate or is a member of a type or a trait, or a module of a
    /// lookup has a macro call or a shared declaration. `cfg(test)` and the
    /// features are options of one crate and one package, so a target in
    /// another crate gives credit.
    fn other_sources(
        &self,
        graph: &Graph,
        krate: CrateId,
        items: &[ItemId],
        lookups: &[(ModuleId, String)],
    ) -> Option<Vec<(ModuleId, &'g [String])>> {
        let mut found = Vec::new();
        for &item in items {
            let target = &graph.items[item];
            if target.krate != krate
                || target.parent.is_some()
                || self.in_chain(graph, target.child_module.unwrap_or(target.module))
            {
                return None;
            }
            // A path can reach an item through an import, so each module on
            // the way to the item counts, with the name that it gives.
            let around = std::iter::successors(Some(target), |inner| {
                graph.modules[inner.module]
                    .item
                    .map(|around| &graph.items[around])
            });
            for inner in around {
                let globs = self.globs_with(graph, inner.module, &inner.name);
                found.extend(globs.map(|cfg| (inner.module, cfg)));
            }
        }
        for (module, name) in lookups {
            if self.in_chain(graph, *module) {
                return None;
            }
            let globs = self.globs_with(graph, *module, name);
            let hidden = self.hidden(graph, *module, name, *module);
            found.extend(globs.chain(hidden).map(|cfg| (*module, cfg)));
        }
        Some(found)
    }

    /// True when the graph surely sees each target of a re-export.
    fn reexport_is_sure(
        &self,
        graph: &Graph,
        resolver: &Resolver<'_>,
        krate: CrateId,
        item: ItemId,
    ) -> bool {
        let Some(&index) = self.reexports.get(&item) else {
            return false;
        };
        let mut found = resolver.resolve_import(index);
        drop_keywords(&mut found);
        found.exact
            && !found.outside
            && !(found.items.is_empty() && found.modules.is_empty())
            && self
                .other_sources(graph, krate, &found.items, &found.lookups)
                .is_some_and(|others| others.is_empty())
    }
}

/// The glob imports of each module and the enum owners they target.
type GlobIndex<'g> = (
    FxHashMap<ModuleId, Vec<(Glob, &'g [String])>>,
    FxHashMap<ItemId, FxHashSet<&'g str>>,
);

/// Collects each workspace glob import and prepares variant sets for its enum
/// owners.
fn collect_globs<'g>(graph: &'g Graph, resolver: &Resolver<'_>) -> GlobIndex<'g> {
    let mut globs: FxHashMap<ModuleId, Vec<(Glob, &'g [String])>> = FxHashMap::default();
    let mut variants_by_owner: FxHashMap<ItemId, FxHashSet<&'g str>> = FxHashMap::default();
    for (index, import) in graph.imports.iter().enumerate() {
        if import.binding != Binding::Glob || import.scope == ImportScope::Block {
            continue;
        }
        let (modules, items) = resolver.glob_sources(index);
        let reexport = import.vis != Vis::Private;
        let known = !modules.is_empty() || !items.is_empty();
        // A `cfg` can select a workspace source or an outside source.
        let glob = if known && !(reexport && resolver.resolve_import(index).outside) {
            for &owner in &items {
                variants_by_owner.entry(owner).or_default();
            }
            Glob::Sources(modules, items)
        } else if reexport || in_workspace(graph, import) {
            Glob::Unknown
        } else {
            continue;
        };
        globs
            .entry(import.module)
            .or_default()
            .push((glob, &import.cfg));
    }
    (globs, variants_by_owner)
}

/// True for a glob import of a workspace path: it starts with `crate`,
/// `self` or `super`, or with the name of a workspace crate.
fn in_workspace(graph: &Graph, import: &crate::graph::Import) -> bool {
    let Some(first) = import.path.first() else {
        return true;
    };
    matches!(first.as_str(), "crate" | "self" | "super")
        || graph.crates[import.krate]
            .externs
            .iter()
            .any(|known| known.target.is_some() && known.name == *first)
}

/// The conditions of a module: those of its `mod` item and of the modules
/// around it.
fn module_conditions<'m>(
    graph: &Graph,
    module: ModuleId,
    shared: &FxHashSet<ModuleId>,
    memo: &'m mut [Option<Vec<String>>],
) -> &'m [String] {
    if memo[module].is_none() {
        // A module of two declarations keeps the item of one of them, so its
        // conditions are not known.
        let conditions = if shared.contains(&module) {
            vec![UNKNOWN_CFG.to_owned()]
        } else if let Some(item) = graph.modules[module].item {
            let mut list = graph.items[item].cfg.to_vec();
            list.extend_from_slice(module_conditions(
                graph,
                graph.items[item].module,
                shared,
                memo,
            ));
            list
        } else {
            Vec::new()
        };
        memo[module] = Some(conditions);
    }
    memo[module].as_deref().unwrap_or_default()
}

fn finding(workspace: &Workspace, rule: &CfgRule, site: &Site, builds: &[&str]) -> Finding {
    let build = builds.join("; ");
    let message = rule.message.as_deref().map_or_else(
        || {
            format!(
                "{} uses {} in the build with {build}, but that build does not compile {}",
                site.path, site.target, site.target
            )
        },
        |template| {
            super::fill(
                template,
                &[
                    ("path", &site.path),
                    ("item", &site.target),
                    ("build", &build),
                ],
            )
        },
    );
    Finding {
        rule: rule.rule.clone(),
        kind: Kind::CfgPath,
        spot: Spot::Line,
        from: package_of(workspace, &site.path),
        to: site.target.clone(),
        path: site.path.clone(),
        line: site.line,
        col: 1,
        pattern: None,
        dependency_kinds: Vec::new(),
        origin: None,
        message,
        actions: vec![Action::manual(
            "align-cfg",
            format!(
                "Put the `cfg` of {} on the code, or compile {} in the build with {build}",
                site.target, site.target
            ),
        )],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build<'r>(on: &[&str], named: &'r BTreeSet<String>) -> Build<'r> {
        Build {
            on: on.iter().map(|o| (*o).to_owned()).collect(),
            named,
            label: String::new(),
        }
    }

    #[test]
    fn the_logic_has_three_values() {
        let named: BTreeSet<String> = ["test", "miri"].map(str::to_owned).into();
        let miri = build(&["test", "miri"], &named);
        assert_eq!(miri.eval("test"), Some(true));
        assert_eq!(miri.eval("not(miri)"), Some(false));
        assert_eq!(miri.eval("all(test,not(miri))"), Some(false));
        assert_eq!(miri.eval("unix"), None);
        assert_eq!(miri.eval("all(test,unix)"), None);
        assert_eq!(miri.eval("all(not(miri),unix)"), Some(false));
        assert_eq!(miri.eval("any(miri,unix)"), Some(true));
        assert_eq!(miri.eval("any(not(test),unix)"), None);
        assert_eq!(miri.eval("not(unix)"), None);
        assert_eq!(miri.eval("?"), None);
        assert_eq!(miri.eval_all(&["test".to_owned(), "unix".to_owned()]), None);
        assert_eq!(
            miri.eval_all(&["unix".to_owned(), "not(test)".to_owned()]),
            Some(false)
        );
    }

    #[test]
    fn a_comma_in_a_value_gives_no_wrong_value() {
        let named: BTreeSet<String> = [option("feature = \"a,b\"")].into();
        let on = build(&["feature=\"a,b\""], &named);
        assert_ne!(on.eval("all(feature=\"a,b\",unix)"), Some(false));
    }

    #[test]
    fn an_option_is_a_name_or_a_name_with_a_value() {
        assert!(is_option("test"));
        assert!(is_option("feature=\"x\""));
        assert!(!is_option(""));
        assert!(!is_option("not(miri)"));
        assert!(!is_option("feature=x"));
    }

    #[test]
    fn a_feature_option_matches_without_whitespace() {
        let named: BTreeSet<String> = [option("feature = \"x\"")].into();
        let on = build(&["feature=\"x\""], &named);
        assert_eq!(on.eval("feature=\"x\""), Some(true));
        assert_eq!(on.eval("feature=\"y\""), None);
    }
}
