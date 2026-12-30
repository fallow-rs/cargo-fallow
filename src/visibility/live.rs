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
    /// The items that the header of an `impl` block outside `cfg(test)` reaches.
    in_headers: FxHashSet<ItemId>,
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

    /// True when only tests reach the item, but the header of an `impl` block outside
    /// `cfg(test)` needs it.
    pub(super) fn test_only_in_header(&self, item: ItemId) -> bool {
        self.test_only(item) && self.in_headers.contains(&item)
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
    let headers = impl_header_items(graph, all);
    let mut in_headers = reach(&walk.edges, headers.into_iter(), false);
    in_headers.retain(|&node| node < graph.items.len());
    add_copies(graph, &mut in_headers);
    let mut needed: FxHashSet<ItemId> = production.union(&in_headers).copied().collect();
    add_import_aliases(graph, all, &mut needed);
    add_copies(graph, &mut needed);
    add_copies(graph, &mut named);
    Live {
        production,
        any,
        named,
        needed,
        in_headers,
    }
}

/// Adds each `use` item that an import outside `cfg(test)` goes through to a needed item,
/// for example `Alias` in `use Alias::A`. The code that uses `A` does not name `Alias`, so
/// the walk has no edge to it.
fn add_import_aliases(graph: &Graph, all: &Credits, needed: &mut FxHashSet<ItemId>) {
    let mut named: FxHashMap<usize, Vec<ItemId>> = FxHashMap::default();
    for credit in &all.direct {
        if let Source::Import(index) = credit.source
            && !import_is_test(graph, &graph.imports[index])
        {
            named.entry(index).or_default().push(credit.item);
        }
    }
    named.retain(|&index, items| {
        let own = graph.imports[index].item;
        items.iter().any(|&item| is_other_use(graph, own, item))
    });
    loop {
        let before = needed.len();
        for (&index, items) in &named {
            let import = &graph.imports[index];
            // A module on the way to the target tells nothing about the target.
            let supplies = |&&item: &&ItemId| {
                let entry = &graph.items[item];
                needed.contains(&item)
                    && (entry.kind != ItemKind::Module || import.path.last() == Some(&entry.name))
            };
            if items.iter().any(|item| supplies(&item)) {
                let aliases = items.iter().copied();
                needed.extend(aliases.filter(|&item| is_other_use(graph, import.item, item)));
            }
        }
        if needed.len() == before {
            return;
        }
    }
}

/// True for a `use` item that is not `own`, the item of the import that names it.
fn is_other_use(graph: &Graph, own: Option<ItemId>, item: ItemId) -> bool {
    graph.items[item].kind == ItemKind::Use && own != Some(item)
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

/// The items that the headers of the `impl` blocks outside `cfg(test)` name. It reads each
/// credit, also when the walk has only the credits with a type: `--precise` mode does not
/// judge the step.
fn impl_header_items(graph: &Graph, all: &Credits) -> FxHashSet<ItemId> {
    let direct = all.direct.iter();
    let mut items: FxHashSet<ItemId> = direct
        .filter(|credit| in_impl_header(graph, credit, &[credit.item]))
        .map(|credit| credit.item)
        .collect();
    let sites = all.sites.iter();
    let groups: FxHashSet<usize> = sites
        .filter(|site| in_impl_header(graph, &site.credit, all.targets(site)))
        .map(|site| site.group)
        .collect();
    items.extend(groups.into_iter().flat_map(|group| &all.groups[group]));
    items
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
/// know the function, and the code of that function names the item too. Cargo sets
/// `cfg(test)` for the crate of an integration test or a bench.
fn names_outside_tests(graph: &Graph, credit: &Credit) -> bool {
    if matches!(
        graph.crates[credit.krate].kind,
        CrateKind::Test | CrateKind::Bench
    ) {
        return false;
    }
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
