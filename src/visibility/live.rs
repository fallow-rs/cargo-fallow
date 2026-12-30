//! The items that the roots of the workspace reach.

use rustc_hash::{FxHashMap, FxHashSet};

use super::Surface;
use crate::graph::credits::{Credits, Site};
use crate::graph::extract::{ItemKind, Origin};
use crate::graph::resolve::{Credit, Source};
use crate::graph::test_code::{import_is_test, is_test_module};
use crate::graph::{CrateKind, Graph, ImportScope, ItemId};

/// The items that a walk from the roots reaches.
pub(super) struct Live {
    /// The items that a production root reaches.
    production: FxHashSet<ItemId>,
    /// The items that any root reaches.
    pub(super) any: FxHashSet<ItemId>,
    /// The items that code outside `cfg(test)` names, also when only a test
    /// reaches that code.
    named: FxHashSet<ItemId>,
}

impl Live {
    /// True when only tests reach the item.
    pub(super) fn test_only(&self, item: ItemId) -> bool {
        self.any.contains(&item) && !self.production.contains(&item)
    }

    /// True when only tests reach the item, but `#[cfg(test)]` on it alone breaks
    /// the code that names it.
    pub(super) fn test_only_named(&self, item: ItemId) -> bool {
        self.test_only(item) && self.named.contains(&item)
    }
}

/// Walks from the roots. A name group is one more node of the walk, after the
/// items: each site reaches the group, and the group reaches its items.
pub(super) fn live_items(
    graph: &Graph,
    surface: &Surface,
    credits: &[&Credit],
    sites: &[&Site],
    all: &Credits,
) -> Live {
    let mut walk = LiveWalk::default();
    let mut named = FxHashSet::default();
    let group_node = |group: usize| graph.items.len() + group;
    for credit in credits {
        walk.add(graph, credit, credit.item);
        if names_outside_tests(graph, credit) {
            named.insert(credit.item);
        }
    }
    for site in sites {
        walk.add(graph, &site.credit, group_node(site.group));
        if names_outside_tests(graph, &site.credit) {
            named.extend(all.targets(site).iter().copied());
        }
        walk.edges.entry(group_node(site.group)).or_insert_with(|| {
            all.targets(site)
                .iter()
                .map(|&item| (item, false))
                .collect()
        });
    }
    for item in 0..graph.items.len() {
        match item_root(graph, surface, item) {
            Some(Root::Production) => walk.production_roots.push(item),
            Some(Root::Other) => walk.other_roots.push(item),
            None => {}
        }
    }
    // An external user can call each item of an external API.
    walk.production_roots.extend(surface.api_surface(graph));
    let mut production = reach(&walk.edges, walk.production_roots.iter().copied(), false);
    let mut all_roots = walk.production_roots;
    all_roots.extend(walk.other_roots);
    let mut any = reach(&walk.edges, all_roots.into_iter(), true);
    // The group nodes are no items.
    production.retain(|&node| node < graph.items.len());
    any.retain(|&node| node < graph.items.len());
    let paths = imported_paths(graph, credits, sites, all, &production);
    production.extend(paths.into_iter().filter(|module| any.contains(module)));
    Live {
        production,
        any,
        named,
    }
}

/// The modules in the path of an import that a production build needs, because the
/// import brings an item of `production` into scope. The walk has no edge for an
/// import, so it does not reach these modules.
fn imported_paths(
    graph: &Graph,
    credits: &[&Credit],
    sites: &[&Site],
    all: &Credits,
    production: &FxHashSet<ItemId>,
) -> Vec<ItemId> {
    let direct = credits
        .iter()
        .map(|credit| (credit.source, std::slice::from_ref(&credit.item)));
    let grouped = sites
        .iter()
        .map(|site| (site.credit.source, all.targets(site)));
    let needed: FxHashSet<usize> = direct
        .chain(grouped)
        .filter(|(_, items)| items.iter().any(|item| production.contains(item)))
        .filter_map(|(source, _)| match source {
            Source::Import(index) => Some(index),
            Source::Ref(_) => None,
        })
        .collect();
    credits
        .iter()
        .filter(|credit| matches!(credit.source, Source::Import(index) if needed.contains(&index)))
        .filter(|credit| graph.items[credit.item].kind == ItemKind::Module)
        .filter(|credit| names_outside_tests(graph, credit))
        .map(|credit| credit.item)
        .collect()
}

/// True for a use in code that a build without tests compiles. The code of an
/// item can name the item itself. For a `use` item in a block, the graph does not
/// know the function, and the code of that function names the item too.
fn names_outside_tests(graph: &Graph, credit: &Credit) -> bool {
    let test = match credit.source {
        Source::Import(index) => {
            let import = &graph.imports[index];
            import.scope == ImportScope::Block
                || import.item == Some(credit.item)
                || import_is_test(graph, import)
        }
        Source::Ref(_) => {
            credit.owner == Some(credit.item)
                || credit_test_only(graph, credit)
                || is_test_module(graph, credit.module)
        }
    };
    credit.origin != Origin::DocLink && !test
}

/// The edges and the roots of the walk of live items.
#[derive(Default)]
struct LiveWalk {
    edges: FxHashMap<ItemId, Vec<(ItemId, bool)>>,
    production_roots: Vec<ItemId>,
    other_roots: Vec<ItemId>,
}

impl LiveWalk {
    /// Adds the use of one credit: an edge from its owner to `node`, or a
    /// root. `node` is the item, or the node of a name group.
    fn add(&mut self, graph: &Graph, credit: &Credit, node: ItemId) {
        if credit.import {
            return;
        }
        match (credit.owner, credit.origin) {
            // A doc link is no use in code, so it makes nothing live.
            (_, Origin::DocLink) => {}
            (_, Origin::Doc) => self.other_roots.push(node),
            (Some(owner), _) => self
                .edges
                .entry(owner)
                .or_default()
                .push((node, credit_test_only(graph, credit))),
            (None, _) => self.production_roots.push(node),
        }
    }
}

/// The kind of root of the walk of live items.
enum Root {
    /// Production code reaches the item.
    Production,
    /// A test, a bench, an example or a doc test reaches the item.
    Other,
}

/// The root kind of an item without a use, or `None` when the item is no
/// root.
fn item_root(graph: &Graph, surface: &Surface, item: ItemId) -> Option<Root> {
    let entry = &graph.items[item];
    let krate = &graph.crates[entry.krate];
    let main = entry.name == "main"
        && entry.kind == ItemKind::Function
        && entry.parent.is_none()
        && entry.module == krate.root_module;
    let derived_field =
        entry.kind == ItemKind::Field && entry.parent.is_some_and(|parent| derived(graph, parent));
    // A derive outside the standard library, for example `Deserialize`, can
    // construct each variant.
    let derived_variant = entry.kind == ItemKind::Variant
        && entry
            .parent
            .map(|parent| graph.items[parent].flags)
            .is_some_and(|flags| flags.helper_derive || flags.cfg_helper_derive);
    let flags = &entry.flags;
    let held = flags.external
        || flags.trait_impl
        || flags.trait_item
        || flags.proc_macro
        || surface.dead_allowed[item]
        || surface.macro_covered[item];
    // Each build of the package runs its build script.
    let production = krate.production || krate.kind == CrateKind::Build;
    if (main && production) || held || derived_field || derived_variant {
        Some(Root::Production)
    } else if main || flags.test_fn {
        Some(Root::Other)
    } else {
        None
    }
}

pub(super) fn derived(graph: &Graph, item: ItemId) -> bool {
    let mut current = Some(item);
    while let Some(id) = current {
        if graph.items[id].flags.derive {
            return true;
        }
        current = graph.items[id].parent;
    }
    false
}

fn credit_test_only(graph: &Graph, credit: &Credit) -> bool {
    credit.test_only
        || credit
            .owner
            .is_some_and(|owner| graph.items[owner].test_only || graph.items[owner].flags.test_fn)
}

fn reach(
    edges: &FxHashMap<ItemId, Vec<(ItemId, bool)>>,
    roots: impl Iterator<Item = ItemId>,
    with_tests: bool,
) -> FxHashSet<ItemId> {
    let mut seen = FxHashSet::default();
    let mut queue: Vec<ItemId> = roots.collect();
    while let Some(item) = queue.pop() {
        if !seen.insert(item) {
            continue;
        }
        for &(next, test_only) in edges.get(&item).into_iter().flatten() {
            if with_tests || !test_only {
                queue.push(next);
            }
        }
    }
    seen
}
