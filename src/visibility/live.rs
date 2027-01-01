//! The items that the roots of the workspace reach.

use rustc_hash::{FxHashMap, FxHashSet};

use super::Surface;
use crate::graph::credits::{Credits, Site};
use crate::graph::extract::{ItemKind, Origin};
use crate::graph::resolve::{Class, Credit, Source};
use crate::graph::test_code::{import_is_test, is_test_module};
use crate::graph::{CrateId, CrateKind, Graph, ImportScope, ItemId, ModuleId};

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
    /// The implemented traits of `impl` blocks outside `cfg(test)`.
    header_traits: FxHashSet<ItemId>,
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

    /// True when the header of an `impl` block outside `cfg(test)` names the
    /// item, including as the implemented trait.
    pub(super) fn in_any_header(&self, item: ItemId) -> bool {
        self.in_headers.contains(&item) || self.header_traits.contains(&item)
    }

    /// The items that a build without tests needs or can need in one of the crates that
    /// hold the file of the item.
    pub(super) fn precise_needed(
        &self,
        graph: &Graph,
        surface: &Surface,
        all: &Credits,
    ) -> FxHashSet<ItemId> {
        let mut needed = shared_copy_needed(graph, self);
        if has_untyped_macro_credits(all) {
            let credits: Vec<&Credit> = all
                .direct
                .iter()
                .filter(|credit| keep_for_macro_needed(credit))
                .collect();
            let sites: Vec<&Site> = all
                .sites
                .iter()
                .filter(|site| keep_for_macro_needed(&site.credit))
                .collect();
            let macro_live = live_items(graph, surface, &credits, &sites, all, None);
            needed.extend(macro_live.production);
        }
        needed
    }

    /// The items named in the header of an `impl` block outside `cfg(test)`,
    /// including implemented traits.
    pub(super) fn all_headers(&self) -> impl Iterator<Item = ItemId> + '_ {
        self.in_headers.iter().chain(&self.header_traits).copied()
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
    extra_needed: Option<&FxHashSet<ItemId>>,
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
    let (mut headers, mut header_traits) = impl_header_items(graph, all);
    headers.extend(impl_holders(graph));
    let mut in_headers = reach(&walk.edges, headers.into_iter(), false);
    in_headers.retain(|&node| node < graph.items.len());
    add_copies(graph, &mut in_headers);
    add_copies(graph, &mut header_traits);
    let mut needed: FxHashSet<ItemId> = production.union(&in_headers).copied().collect();
    needed.extend(header_traits.iter().copied());
    needed.extend(import_aliases(graph, all));
    any.extend(surface.glob_reexport_uses.iter().copied());
    needed.extend(surface.glob_reexport_uses.iter().copied());
    if let Some(extra) = extra_needed {
        needed.extend(extra.iter().copied());
    }
    add_copies(graph, &mut needed);
    add_copies(graph, &mut named);
    add_copies(graph, &mut any);
    Live {
        production,
        any,
        named,
        needed,
        in_headers,
        header_traits,
    }
}

/// Items in shared files whose sibling copy in another crate is reached by
/// production code or a non-test `impl` header.
fn shared_copy_needed(graph: &Graph, fast_live: &Live) -> FxHashSet<ItemId> {
    let mut by_place: FxHashMap<_, Vec<ItemId>> = FxHashMap::default();
    for item in 0..graph.items.len() {
        by_place.entry(place(graph, item)).or_default().push(item);
    }
    let mut needed = FxHashSet::default();
    for copies in by_place.values() {
        if copies.len() < 2 {
            continue;
        }
        let live_copies: Vec<ItemId> = copies
            .iter()
            .copied()
            .filter(|item| {
                fast_live.production.contains(item)
                    || fast_live.in_headers.contains(item)
                    || fast_live.header_traits.contains(item)
            })
            .collect();
        for &item in copies {
            if live_copies.iter().any(|&other| other != item) {
                needed.insert(item);
            }
        }
    }
    needed
}

fn has_untyped_macro_credits(all: &Credits) -> bool {
    let is_untyped_macro = |credit: &Credit| {
        credit.class == Class::Untyped
            && matches!(credit.origin, Origin::Macro | Origin::PublicMacro)
    };
    all.direct.iter().any(is_untyped_macro)
        || all.sites.iter().any(|site| is_untyped_macro(&site.credit))
}

fn keep_for_macro_needed(credit: &Credit) -> bool {
    credit.class != Class::Untyped
        || matches!(
            credit.origin,
            Origin::Doc | Origin::DocLink | Origin::Macro | Origin::PublicMacro
        )
}

/// The `use` items that an import outside `cfg(test)` goes through, for example `Alias` in
/// `use Alias::A`. The code that uses `A` does not name `Alias`, so the walk has no edge to
/// it. For a `use` in a block, the graph does not know if the function is a test.
fn import_aliases(graph: &Graph, all: &Credits) -> impl Iterator<Item = ItemId> {
    let direct = all.direct.iter();
    direct
        .filter(|credit| {
            let Source::Import(index) = credit.source else {
                return false;
            };
            let import = &graph.imports[index];
            graph.items[credit.item].kind == ItemKind::Use
                && import.item != Some(credit.item)
                && !is_test_target(graph, import.krate)
                && !import_is_test(graph, import)
        })
        .map(|credit| credit.item)
}

/// True for an integration test or a bench. Cargo sets `cfg(test)` for its crate.
fn is_test_target(graph: &Graph, krate: CrateId) -> bool {
    matches!(graph.crates[krate].kind, CrateKind::Test | CrateKind::Bench)
}

/// The place of the item in the code. The copies of an item in the other crates that hold
/// its file have the same place. An `automod::dir!` call gives each of its modules one place,
/// so the name is a part of it.
pub(super) fn place(graph: &Graph, item: ItemId) -> (&str, u32, u32, &str) {
    let entry = &graph.items[item];
    (
        graph.item_file(entry),
        entry.line,
        entry.column,
        &entry.name,
    )
}

/// Adds the copies of each item in the other crates that hold its file. A change in the
/// file applies to all of them.
fn add_copies(graph: &Graph, items: &mut FxHashSet<ItemId>) {
    let places: FxHashSet<_> = items.iter().map(|&item| place(graph, item)).collect();
    items.extend((0..graph.items.len()).filter(|&item| places.contains(&place(graph, item))));
}

/// How an item appears in the header of an `impl` block outside `cfg(test)`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderRole {
    /// A type argument, trait argument, bound, const argument, or alias self type.
    Header,
    /// The implemented trait of an `impl Trait for Type` block.
    Trait,
}

/// The items that the headers of the `impl` blocks outside `cfg(test)` name,
/// split into non-trait-head header items and implemented traits. It reads each
/// credit, also when the walk has only the credits with a type: `--precise` mode
/// does not judge the step.
fn impl_header_items(graph: &Graph, all: &Credits) -> (FxHashSet<ItemId>, FxHashSet<ItemId>) {
    let mut items = FxHashSet::default();
    let mut traits = FxHashSet::default();
    for credit in &all.direct {
        match impl_header_role(graph, credit, &[credit.item]) {
            Some(HeaderRole::Header) => {
                items.insert(credit.item);
            }
            Some(HeaderRole::Trait) => {
                traits.insert(credit.item);
            }
            None => {}
        }
    }
    let mut header_groups = FxHashSet::default();
    let mut trait_groups = FxHashSet::default();
    for site in &all.sites {
        match impl_header_role(graph, &site.credit, all.targets(site)) {
            Some(HeaderRole::Header) => {
                header_groups.insert(site.group);
            }
            Some(HeaderRole::Trait) => {
                trait_groups.insert(site.group);
            }
            None => {}
        }
    }
    items.extend(
        header_groups
            .into_iter()
            .flat_map(|group| &all.groups[group]),
    );
    traits.extend(
        trait_groups
            .into_iter()
            .flat_map(|group| &all.groups[group]),
    );
    (items, traits)
}

/// The role of `items` when the header of an `impl` block outside `cfg(test)`
/// names them. The self type is excluded unless it is an alias. The implemented
/// trait is separated from a trait in a generic argument or bound.
fn impl_header_role(graph: &Graph, credit: &Credit, items: &[ItemId]) -> Option<HeaderRole> {
    let (Some(owner), Source::Ref(index)) = (credit.owner, credit.source) else {
        return None;
    };
    let block = &graph.items[owner];
    if block.kind != ItemKind::Impl || !names_outside_tests(graph, credit) {
        return None;
    }
    let path = graph.reference(index).path();
    let matches_path = |target: Option<&Vec<String>>| {
        target.is_some_and(|want| path.is_some_and(|p| p.names().eq(want)))
    };
    let alias =
        |&item: &ItemId| matches!(graph.items[item].kind, ItemKind::TypeAlias | ItemKind::Use);
    if matches_path(block.impl_self.as_ref()) {
        return items.iter().any(alias).then_some(HeaderRole::Header);
    }
    if matches_path(block.impl_trait.as_ref()) {
        let role = if items.iter().any(alias) {
            HeaderRole::Header
        } else {
            HeaderRole::Trait
        };
        return Some(role);
    }
    Some(HeaderRole::Header)
}

/// The enclosing items of `impl` blocks outside `cfg(test)`, for example a
/// `const` whose body declares a trait impl. Putting `#[cfg(test)]` on the
/// holder removes the `impl` block from production builds.
fn impl_holders(graph: &Graph) -> Vec<ItemId> {
    let mut holders = Vec::new();
    for entry in &graph.items {
        if entry.kind != ItemKind::Impl
            || entry.test_only
            || is_test_target(graph, entry.krate)
            || is_test_module(graph, entry.module)
        {
            continue;
        }
        let mut current = entry.parent;
        while let Some(parent) = current {
            holders.push(parent);
            current = graph.items[parent].parent;
        }
    }
    holders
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
    if is_test_target(graph, credit.krate) {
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
