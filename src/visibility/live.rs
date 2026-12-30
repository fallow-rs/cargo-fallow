//! The items that the roots of the workspace reach.

use rustc_hash::{FxHashMap, FxHashSet};

use super::Surface;
use crate::graph::credits::{Credits, Site};
use crate::graph::extract::{ItemKind, Origin};
use crate::graph::resolve::{Class, Credit, Source};
use crate::graph::test_code::{import_is_test, is_test_module};
use crate::graph::{CrateKind, Graph, ImportScope, ItemId, ModuleId};

/// The items that a walk from the roots reaches.
pub(super) struct Live {
    /// The items that a production root reaches.
    production: FxHashSet<ItemId>,
    /// The items that any root reaches.
    pub(super) any: FxHashSet<ItemId>,
    /// The items that code outside `cfg(test)` names, also when only a test
    /// reaches that code.
    named: FxHashSet<ItemId>,
    /// The items that a build without tests needs or can need in one of the crates that
    /// hold the file of the item.
    needed: FxHashSet<ItemId>,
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

    /// True when only tests reach the item, but a build without tests can need it.
    pub(super) fn test_only_needed(&self, item: ItemId) -> bool {
        self.test_only(item) && self.needed.contains(&item)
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
            Some(Root::Other) => {
                let example = graph.crates[graph.items[item].krate].kind == CrateKind::Example;
                let roots = if example {
                    &mut walk.plain_roots
                } else {
                    &mut walk.other_roots
                };
                roots.push(item);
            }
            None => {}
        }
    }
    // An external user can call each item of an external API.
    walk.production_roots.extend(surface.api_surface(graph));
    let mut production = reach(&walk.edges, walk.production_roots.iter().copied(), false);
    let all_roots = [&walk.production_roots, &walk.other_roots, &walk.plain_roots];
    let mut any = reach(&walk.edges, all_roots.into_iter().flatten().copied(), true);
    production.extend(built_without_tests(graph, &walk, &any));
    // The group nodes are no items.
    production.retain(|&node| node < graph.items.len());
    any.retain(|&node| node < graph.items.len());
    let holders = needed_holders(graph, credits, &production);
    production.extend(holders.into_iter().filter(|holder| any.contains(holder)));
    let needed = needed_items(graph, surface, &walk, all, &production, &any);
    add_copies(graph, &mut named);
    Live {
        production,
        any,
        named,
        needed,
    }
}

/// Adds the copies of each item in the other crates that hold its file. A change in the
/// file applies to all of them.
pub(super) fn add_copies(graph: &Graph, items: &mut FxHashSet<ItemId>) {
    // An `automod::dir!` call gives each of its modules the same place.
    let place = |item: ItemId| {
        let entry = &graph.items[item];
        (
            graph.item_file(entry),
            entry.line,
            entry.column,
            entry.name.as_str(),
        )
    };
    let places: FxHashSet<_> = items.iter().map(|&item| place(item)).collect();
    items.extend((0..graph.items.len()).filter(|&item| places.contains(&place(item))));
}

/// The items that a build without tests needs or can need: the production items, and the
/// items that the headers of the `impl` blocks outside `cfg(test)` reach.
///
/// A block without a trait does not count when only tests need its type. `#[cfg(test)]`
/// applies to such a block together with the type.
fn needed_items(
    graph: &Graph,
    surface: &Surface,
    walk: &LiveWalk,
    all: &Credits,
    production: &FxHashSet<ItemId>,
    any: &FxHashSet<ItemId>,
) -> FxHashSet<ItemId> {
    let mut needed = production.clone();
    let mut waiting: Vec<_> = impl_headers(graph, all).into_iter().collect();
    loop {
        // The header of one block can name the type of another block.
        let (ready, rest): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|(block, _)| {
            let types = surface.impl_types.get(block);
            let types = types.filter(|types| !types.is_empty() && !graph.items[*block].impl_trait);
            types.is_none_or(|types| {
                types.iter().any(|item| {
                    let kind = graph.items[*item].kind;
                    !matches!(kind, ItemKind::Struct | ItemKind::Union)
                        || !any.contains(item)
                        || needed.contains(item)
                })
            })
        });
        if ready.is_empty() {
            break;
        }
        // Many headers can share one group, so read each group one time.
        let named: FxHashSet<HeaderName> = ready.into_iter().map(|(_, name)| name).collect();
        let items: FxHashSet<ItemId> = named
            .iter()
            .flat_map(|name| match name {
                HeaderName::Item(item) => std::slice::from_ref(item),
                HeaderName::Group(group) => all.groups[*group].as_slice(),
            })
            .copied()
            .collect();
        needed.extend(reach(&walk.edges, items.into_iter(), false));
        waiting = rest;
    }
    // The group nodes are no items.
    needed.retain(|&node| node < graph.items.len());
    add_copies(graph, &mut needed);
    needed
}

/// What a name in the header of an `impl` block can mean.
#[derive(PartialEq, Eq, Hash)]
enum HeaderName {
    /// One item.
    Item(ItemId),
    /// The items of one group in [`Credits::groups`].
    Group(usize),
}

/// Each `impl` block outside `cfg(test)` with each name in its header. It reads each
/// credit, also when the walk has only the credits with a type: `--precise` mode does not
/// judge the step.
fn impl_headers(graph: &Graph, all: &Credits) -> FxHashSet<(ItemId, HeaderName)> {
    let direct = all
        .direct
        .iter()
        .filter(|credit| in_impl_header(graph, credit, &[credit.item]))
        .filter_map(|credit| Some((credit.owner?, HeaderName::Item(credit.item))));
    let sites = all
        .sites
        .iter()
        .filter(|site| in_impl_header(graph, &site.credit, all.targets(site)))
        .filter_map(|site| Some((site.credit.owner?, HeaderName::Group(site.group))));
    direct.chain(sites).collect()
}

/// True when the header of an `impl` block outside `cfg(test)` names `items`, but not as
/// the self type. Production code can use the block and not name the item, and the
/// check does not see that. An alias or a `use .. as ..` as the self type is such a name
/// too: the block belongs to another type.
fn in_impl_header(graph: &Graph, credit: &Credit, items: &[ItemId]) -> bool {
    let (Some(owner), Source::Ref(index)) = (credit.owner, credit.source) else {
        return false;
    };
    let block = &graph.items[owner];
    if block.kind != ItemKind::Impl || !names_outside_tests(graph, credit) {
        return false;
    }
    let path = graph.reference(index).path();
    let self_type = block
        .impl_self
        .as_ref()
        .is_some_and(|self_path| path.is_some_and(|path| path.names().eq(self_path)));
    let alias =
        |&item: &ItemId| matches!(graph.items[item].kind, ItemKind::TypeAlias | ItemKind::Use);
    !self_type || items.iter().any(alias)
}

/// The items that an example, a documentation test or a test of another crate needs.
/// Cargo builds them without `cfg(test)`.
fn built_without_tests(
    graph: &Graph,
    walk: &LiveWalk,
    any: &FxHashSet<ItemId>,
) -> FxHashSet<ItemId> {
    let items = &graph.items;
    let mut roots = walk.plain_roots.clone();
    for (&owner, nexts) in &walk.edges {
        if owner >= items.len() || !any.contains(&owner) {
            continue;
        }
        for next in nexts {
            let group = walk.edges.get(&next.0).filter(|_| next.0 >= items.len());
            let targets = group.map_or_else(|| std::slice::from_ref(next), Vec::as_slice);
            roots.extend(
                targets
                    .iter()
                    .map(|&(target, _)| target)
                    .filter(|&target| items[target].krate != items[owner].krate),
            );
        }
    }
    reach(&walk.edges, roots.into_iter(), false)
}

/// The modules and enums that hold an item which production code outside them uses.
/// A production build needs them, also when only a test names them, because
/// `cfg(test)` on one of them removes the item too. The walk has no edge to them
/// when an import supplies the name of the item.
fn needed_holders(
    graph: &Graph,
    credits: &[&Credit],
    production: &FxHashSet<ItemId>,
) -> Vec<ItemId> {
    // Two `mod` items with opposite `cfg` conditions share one module.
    let mut declared: FxHashMap<ModuleId, Vec<ItemId>> = FxHashMap::default();
    for (item, entry) in graph.items.iter().enumerate() {
        if let Some(module) = entry.child_module {
            declared.entry(module).or_default().push(item);
        }
    }
    let mut holders = Vec::new();
    for credit in credits {
        let live = production.contains(&credit.item)
            && credit.owner.is_none_or(|owner| production.contains(&owner));
        let written = matches!(credit.source, Source::Ref(_))
            && credit.class == Class::Exact
            && !matches!(credit.origin, Origin::Doc | Origin::DocLink);
        if !live || !written || credit_test_only(graph, credit) {
            continue;
        }
        let entry = &graph.items[credit.item];
        // An `impl` of a trait for the enum is a root, so it does not tell that
        // other code uses the enum.
        let in_trait_impl = credit
            .owner
            .is_some_and(|owner| graph.items[owner].flags.trait_impl);
        holders.extend(
            entry
                .parent
                .filter(|&parent| !in_trait_impl && graph.items[parent].kind == ItemKind::Enum),
        );
        holders.extend(
            module_chain(graph, entry.module)
                .take_while(|&module| {
                    module_chain(graph, credit.module).all(|outer| outer != module)
                })
                .filter_map(|module| declared.get(&module))
                .flatten()
                .copied(),
        );
    }
    holders
}

/// The module, its parent, and so on up to the crate root.
fn module_chain(graph: &Graph, module: ModuleId) -> impl Iterator<Item = ModuleId> {
    std::iter::successors(Some(module), |&module| graph.modules[module].parent)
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
    /// The roots in examples and documentation tests, which have no `cfg(test)`.
    plain_roots: Vec<ItemId>,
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
            (_, Origin::Doc) => self.plain_roots.push(node),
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
