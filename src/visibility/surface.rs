//! The exported surface of the libraries and the items that must stay `pub`.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::graph::credits::Credits;
use crate::graph::extract::{Binding, ItemFlags, ItemKind, Origin, Vis};
use crate::graph::resolve::{Credit, Resolver, Source};
use crate::graph::test_code::import_is_test;
use crate::graph::{CrateKind, Graph, Import, ItemId, ItemMacroCall, ModuleId};

use super::{Names, Options, Uses, is_api, live, restricted_kind};

/// Module-indexed item lists built once during [`Surface::new`].
struct ModuleIndex {
    pub_items: Vec<Vec<ItemId>>,
    decls: Vec<Vec<ItemId>>,
}

/// The exported surface of the libraries.
#[derive(Default)]
pub(super) struct Surface {
    exported_modules: FxHashSet<ModuleId>,
    /// The `use` items that re-export one local item or module.
    local_reexports: FxHashSet<ItemId>,
    /// The items that a `pub use` in an exported module names. The re-export
    /// is the candidate for the item, but the members of the item are
    /// candidates too.
    reexported: FxHashSet<ItemId>,
    pub(super) glob_exported: FxHashSet<ItemId>,
    /// The items and modules that a named `pub use` re-exports. A module target
    /// is its `mod` item.
    pub(super) reexport_targets: FxHashMap<ItemId, Vec<ItemId>>,
    pub(super) modules_with_reexports: FxHashSet<ModuleId>,
    /// The items that a `use` with a written visibility re-exports by name, and the
    /// enums whose variants it re-exports.
    /// rustc rejects the `use` when the item becomes less visible.
    pub(super) use_targets: FxHashSet<ItemId>,
    /// The items that a `pub use` needs, but that do not wait for a finding on the `use`:
    /// an enum with a re-exported variant, the target of `as _`, each target of a `use`
    /// that has one for each `cfg`, and an item that an example or another target
    /// re-exports from a shared file.
    pub(super) needed_by_use: FxHashSet<ItemId>,
    pub(super) excluded: FxHashSet<usize>,
    /// The library crates whose exported items are an external API: the
    /// excluded crates and the libraries that a registry can publish.
    pub(super) api: FxHashSet<usize>,
    /// Resolved self type targets of each `impl` block, following `use` and `type` aliases.
    impl_self_targets: FxHashMap<ItemId, Vec<ItemId>>,
    /// Resolved trait targets of each `impl Trait for Type` block.
    impl_trait_targets: FxHashMap<ItemId, Vec<ItemId>>,
    /// Resolved items named in the right-hand type of each `type` alias.
    alias_rhs_targets: FxHashMap<ItemId, Vec<ItemId>>,
    /// The result of [`Surface::exported`] for each item.
    exported: Vec<bool>,
    /// True for each item that an attribute macro covers: on the item, on an
    /// enclosing item or on an enclosing module. The output of the macro can
    /// use the item from any place, and the macro can need its visibility.
    pub(super) macro_covered: Vec<bool>,
    /// True for each item that an `allow(dead_code)` covers, also through an
    /// enclosing item or module.
    pub(super) dead_allowed: Vec<bool>,
    /// Items passed to an item-position macro call whose macro writes `pub use`.
    pub_use_macro_targets: FxHashSet<ItemId>,
    /// Visible `use` items inside modules that a non-test glob import reads.
    pub(super) glob_reexport_uses: Vec<ItemId>,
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
    /// `pub use` needs. Without a finding on the `use`, `wait_for_reexports` does not hold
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

    pub(super) fn new(
        graph: &Graph,
        resolver: &Resolver<'_>,
        wide: &Resolver<'_>,
        credits: Option<&Credits>,
        options: &Options,
    ) -> Self {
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
        if let Some(credits) = credits {
            surface.add_pub_use_macro_targets(graph, wide, credits);
        }
        surface.glob_reexport_uses = collect_glob_reexport_uses(graph, wide);
        surface.resolve_impl_targets(graph, wide);
        surface.resolve_alias_rhs_targets(graph, wide);
        surface.exported = (0..graph.items.len())
            .map(|item| surface.compute_exported(graph, item))
            .collect();
        surface.macro_covered = inherited(graph, |flags| flags.attr_macro, |_| false);
        surface.dead_allowed =
            inherited(graph, |flags| flags.allow_dead, |module| module.allow_dead);
        surface
    }

    /// Resolves the self type and implemented trait of each `impl` block,
    /// following `use .. as ..` and `type` aliases.
    fn resolve_impl_targets(&mut self, graph: &Graph, wide: &Resolver<'_>) {
        let types = types_by_name(graph);
        let traits = traits_by_name(graph);
        for (id, entry) in graph.items.iter().enumerate() {
            if entry.kind != ItemKind::Impl {
                continue;
            }
            if let Some(path) = &entry.impl_self {
                let targets = self.resolve_type_path(graph, wide, &types, entry, path);
                if !targets.is_empty() {
                    self.impl_self_targets.insert(id, targets);
                }
            }
            if let Some(path) = &entry.impl_trait {
                let targets = self.resolve_trait_path(graph, wide, &traits, entry, path);
                if !targets.is_empty() {
                    self.impl_trait_targets.insert(id, targets);
                }
            }
        }
    }

    /// Resolves the type paths on the right-hand side of each `type` alias,
    /// ignoring generic bounds, default arguments, and doc links.
    fn resolve_alias_rhs_targets(&mut self, graph: &Graph, wide: &Resolver<'_>) {
        for (id, entry) in graph.items.iter().enumerate() {
            if entry.kind != ItemKind::TypeAlias || entry.alias_rhs.is_empty() {
                continue;
            }
            let mut targets = Vec::new();
            for path in &entry.alias_rhs {
                let found = wide.resolve(entry.krate, entry.module, path, false);
                targets.extend(found.items);
            }
            targets.sort_unstable();
            targets.dedup();
            if !targets.is_empty() {
                self.alias_rhs_targets.insert(id, targets);
            }
        }
    }

    /// Propagates signature exposure through `type` alias right-hand sides so a
    /// restricted type named through a private alias keeps its visibility.
    pub(super) fn propagate_alias_exposure(&self, uses: &mut [Uses]) {
        let mut work: Vec<ItemId> = self
            .alias_rhs_targets
            .keys()
            .copied()
            .filter(|&item| uses[item].exposed)
            .collect();
        while let Some(alias) = work.pop() {
            for &target in self.alias_rhs_targets.get(&alias).into_iter().flatten() {
                if !uses[target].exposed {
                    uses[target].exposed = true;
                    if self.alias_rhs_targets.contains_key(&target) {
                        work.push(target);
                    }
                }
            }
        }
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
    pub(super) fn exported(&self, item: ItemId) -> bool {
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
                ItemKind::Impl => owner.impl_trait.is_none() && self.type_exported(graph, parent),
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

    fn type_exported(&self, graph: &Graph, block: ItemId) -> bool {
        self.impl_self_targets
            .get(&block)
            .into_iter()
            .flatten()
            .any(|&id| self.reachable(graph, id))
    }

    /// True when the item is a `pub` candidate of a library.
    pub(super) fn public_candidate(&self, graph: &Graph, item: ItemId) -> bool {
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
    pub(super) fn crate_public(&self, graph: &Graph, item: ItemId) -> bool {
        let entry = &graph.items[item];
        entry.vis == Vis::Public
            && graph.crates[entry.krate].kind == CrateKind::Lib
            && !self.exported(item)
            && entry
                .parent
                .is_none_or(|parent| graph.items[parent].kind == ItemKind::Impl)
            && restricted_kind(entry)
    }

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
    pub(super) fn api_surface(&self, graph: &Graph) -> Vec<ItemId> {
        (0..graph.items.len())
            .filter(|&item| self.api.contains(&graph.items[item].krate))
            .filter(|&item| self.exported(item))
            .collect()
    }

    /// True when `credit` is in the header of an `impl` block that code outside
    /// the module can use, and `credit` is not the self type or implemented
    /// trait itself.
    pub(super) fn impl_header_exposed(&self, graph: &Graph, credit: &Credit) -> bool {
        let (Some(owner), Source::Ref(index)) = (credit.owner, credit.source) else {
            return false;
        };
        let block = &graph.items[owner];
        if block.kind != ItemKind::Impl {
            return false;
        }
        let path = graph.reference(index).path();
        let matches_path = |target: Option<&Vec<String>>| {
            target.is_some_and(|want| path.is_some_and(|p| p.names().eq(want)))
        };
        let alias = matches!(
            graph.items[credit.item].kind,
            ItemKind::TypeAlias | ItemKind::Use
        );
        if !alias
            && (matches_path(block.impl_self.as_ref()) || matches_path(block.impl_trait.as_ref()))
        {
            return false;
        }
        let self_visible = self.impl_targets_visible(graph, owner, true);
        if block.impl_trait.is_some() {
            self_visible && self.impl_targets_visible(graph, owner, false)
        } else {
            self_visible
        }
    }

    /// True when the resolved self type or trait of `block` is visible outside
    /// its module, or is an external or primitive item.
    fn impl_targets_visible(&self, graph: &Graph, block: ItemId, is_self: bool) -> bool {
        let targets = if is_self {
            self.impl_self_targets.get(&block)
        } else {
            self.impl_trait_targets.get(&block)
        };
        match targets {
            None => true,
            Some(ids) => ids.iter().any(|&id| graph.items[id].vis != Vis::Private),
        }
    }
    /// Resolves a type path to concrete local types, following `use` and `type`
    /// aliases with cycle detection.
    fn resolve_type_path(
        &self,
        graph: &Graph,
        wide: &Resolver<'_>,
        fallback: &FxHashMap<(usize, &str), Vec<ItemId>>,
        entry: &crate::graph::Item,
        path: &[String],
    ) -> Vec<ItemId> {
        let found = wide.resolve(entry.krate, entry.module, path, false);
        let mut queue = found.items;
        let mut visited = FxHashSet::default();
        let mut resolved = Vec::new();
        while let Some(item) = queue.pop() {
            if !visited.insert(item) {
                continue;
            }
            let target_entry = &graph.items[item];
            match target_entry.kind {
                ItemKind::Struct | ItemKind::Enum | ItemKind::Union => resolved.push(item),
                ItemKind::TypeAlias => {
                    if let Some(target) = &target_entry.alias_target {
                        let next =
                            wide.resolve(target_entry.krate, target_entry.module, target, false);
                        queue.extend(next.items);
                    }
                }
                ItemKind::Use => {
                    queue.extend(
                        self.reexport_targets
                            .get(&item)
                            .into_iter()
                            .flatten()
                            .copied(),
                    );
                }
                _ => {}
            }
        }
        if resolved.is_empty()
            && !found.exact
            && let Some(last) = path.last()
            && let Some(ids) = fallback.get(&(entry.krate, last.as_str()))
        {
            resolved.extend(ids.iter().copied());
        }
        resolved.sort_unstable();
        resolved.dedup();
        resolved
    }

    /// Resolves a trait path to local traits, following `use` aliases.
    fn resolve_trait_path(
        &self,
        graph: &Graph,
        wide: &Resolver<'_>,
        fallback: &FxHashMap<(usize, &str), Vec<ItemId>>,
        entry: &crate::graph::Item,
        path: &[String],
    ) -> Vec<ItemId> {
        let found = wide.resolve(entry.krate, entry.module, path, false);
        let mut queue = found.items;
        let mut visited = FxHashSet::default();
        let mut resolved = Vec::new();
        while let Some(item) = queue.pop() {
            if !visited.insert(item) {
                continue;
            }
            match graph.items[item].kind {
                ItemKind::Trait => resolved.push(item),
                ItemKind::Use => {
                    queue.extend(
                        self.reexport_targets
                            .get(&item)
                            .into_iter()
                            .flatten()
                            .copied(),
                    );
                }
                _ => {}
            }
        }
        if resolved.is_empty()
            && !found.exact
            && let Some(last) = path.last()
            && let Some(ids) = fallback.get(&(entry.krate, last.as_str()))
        {
            resolved.extend(ids.iter().copied());
        }
        resolved.sort_unstable();
        resolved.dedup();
        resolved
    }

    /// Collects all items referenced in arguments of item-position calls to
    /// macros that write `pub use` (including through aliases and forwarding
    /// macros).
    fn add_pub_use_macro_targets(&mut self, graph: &Graph, wide: &Resolver<'_>, credits: &Credits) {
        if graph.item_macro_calls.is_empty() {
            return;
        }
        let mut pub_use_macros: FxHashSet<ItemId> = (0..graph.items.len())
            .filter(|&id| {
                let entry = &graph.items[id];
                entry.kind == ItemKind::Macro && entry.flags.writes_pub_use
            })
            .collect();
        if pub_use_macros.is_empty() {
            return;
        }
        propagate_pub_use_macros(graph, credits, &mut pub_use_macros);
        let mut matching_refs: FxHashSet<usize> = FxHashSet::default();
        for call in &graph.item_macro_calls {
            if macro_call_writes_pub_use(graph, wide, call, &pub_use_macros) {
                matching_refs.extend(call.refs.clone());
            }
        }
        if matching_refs.is_empty() {
            return;
        }
        for credit in &credits.direct {
            if let Source::Ref(idx) = credit.source
                && matching_refs.contains(&idx)
            {
                self.pub_use_macro_targets.insert(credit.item);
            }
        }
        for site in &credits.sites {
            if let Source::Ref(idx) = site.credit.source
                && matching_refs.contains(&idx)
            {
                self.pub_use_macro_targets
                    .extend(credits.targets(site).iter().copied());
            }
        }
    }
}

/// Propagates `pub_use_macros` across macro-to-macro forwarding chains.
fn propagate_pub_use_macros(
    graph: &Graph,
    credits: &Credits,
    pub_use_macros: &mut FxHashSet<ItemId>,
) {
    let callers = macro_caller_edges(graph, credits);
    let mut work: Vec<ItemId> = pub_use_macros.iter().copied().collect();
    while let Some(target) = work.pop() {
        for &caller in callers.get(&target).into_iter().flatten() {
            if pub_use_macros.insert(caller) {
                work.push(caller);
            }
        }
    }
}

/// Maps each callee macro to the caller macros whose bodies reference it.
fn macro_caller_edges(graph: &Graph, credits: &Credits) -> FxHashMap<ItemId, Vec<ItemId>> {
    let mut callers: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    let is_macro = |id: ItemId| graph.items[id].kind == ItemKind::Macro;
    for credit in &credits.direct {
        if let Some(owner) = credit.owner
            && is_macro(owner)
            && is_macro(credit.item)
        {
            callers.entry(credit.item).or_default().push(owner);
        }
    }
    for site in &credits.sites {
        let Some(owner) = site.credit.owner.filter(|&id| is_macro(id)) else {
            continue;
        };
        let owner_krate = graph.items[owner].krate;
        let targets = credits.targets(site).iter().copied().filter(|&id| {
            let entry = &graph.items[id];
            entry.kind == ItemKind::Macro
                && (entry.krate == owner_krate || entry.flags.macro_export)
        });
        for target in targets {
            callers.entry(target).or_default().push(owner);
        }
    }
    callers
}

/// True when `call` resolves to a macro in `pub_use_macros`.
fn macro_call_writes_pub_use(
    graph: &Graph,
    wide: &Resolver<'_>,
    call: &ItemMacroCall,
    pub_use_macros: &FxHashSet<ItemId>,
) -> bool {
    let found = wide.resolve(call.krate, call.module, &call.path, call.global);
    let mut resolved_macros = found
        .items
        .iter()
        .copied()
        .filter(|&item| graph.items[item].kind == ItemKind::Macro)
        .peekable();
    if resolved_macros.peek().is_some() {
        return resolved_macros.any(|item| pub_use_macros.contains(&item));
    }
    if call.global || call.path.len() != 1 {
        return false;
    }
    let name = call.path[0].as_str();
    if let Some(matches) = ancestor_macro_writes_pub_use(graph, call.module, name, pub_use_macros) {
        return matches;
    }
    let has_macro_use = graph
        .imports
        .iter()
        .any(|imp| imp.krate == call.krate && imp.macro_use);
    pub_use_macros.iter().any(|&id| {
        let entry = &graph.items[id];
        entry.name == name
            && (entry.flags.macro_export || (has_macro_use && entry.krate == call.krate))
    })
}

/// Checks enclosing modules for a macro named `name`, returning `Some(true)` if
/// the nearest enclosing macro writes `pub use`, `Some(false)` if it does not,
/// or `None` if no enclosing module defines one.
fn ancestor_macro_writes_pub_use(
    graph: &Graph,
    start: ModuleId,
    name: &str,
    pub_use_macros: &FxHashSet<ItemId>,
) -> Option<bool> {
    let mut current = Some(start);
    while let Some(module) = current {
        let mut macros = graph
            .items
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.kind == ItemKind::Macro && entry.module == module && entry.name == name
            })
            .peekable();
        if macros.peek().is_some() {
            return Some(macros.any(|(id, _)| pub_use_macros.contains(&id)));
        }
        current = graph.modules[module].parent;
    }
    None
}

/// Visible `use` items inside modules that a non-test glob import reads,
/// following non-test visible nested glob re-exports.
fn collect_glob_reexport_uses(graph: &Graph, wide: &Resolver<'_>) -> Vec<ItemId> {
    let mut globbed: FxHashSet<ModuleId> = FxHashSet::default();
    let mut work: Vec<ModuleId> = Vec::new();
    for (index, import) in graph.imports.iter().enumerate() {
        if is_non_test_glob(graph, import) {
            enqueue_glob_sources(wide, index, &mut globbed, &mut work);
        }
    }
    if work.is_empty() {
        return Vec::new();
    }
    let nested = nested_non_test_globs(graph);
    while let Some(module) = work.pop() {
        for &index in nested.get(&module).into_iter().flatten() {
            enqueue_glob_sources(wide, index, &mut globbed, &mut work);
        }
    }
    (0..graph.items.len())
        .filter(|&item| {
            let entry = &graph.items[item];
            entry.kind == ItemKind::Use
                && entry.vis != Vis::Private
                && globbed.contains(&entry.module)
        })
        .collect()
}

fn is_non_test_glob(graph: &Graph, import: &Import) -> bool {
    import.binding == Binding::Glob
        && !matches!(
            graph.crates[import.krate].kind,
            CrateKind::Test | CrateKind::Bench
        )
        && !import_is_test(graph, import)
}

fn nested_non_test_globs(graph: &Graph) -> FxHashMap<ModuleId, Vec<usize>> {
    let mut nested: FxHashMap<ModuleId, Vec<usize>> = FxHashMap::default();
    for (index, import) in graph.imports.iter().enumerate() {
        if import.vis != Vis::Private && is_non_test_glob(graph, import) {
            nested.entry(import.module).or_default().push(index);
        }
    }
    nested
}

fn enqueue_glob_sources(
    wide: &Resolver<'_>,
    index: usize,
    globbed: &mut FxHashSet<ModuleId>,
    work: &mut Vec<ModuleId>,
) {
    for module in wide.glob_sources(index).0 {
        if globbed.insert(module) {
            work.push(module);
        }
    }
}

/// True for an item that only a build with `cfg(doctest)` compiles, because of
/// a condition on the item or on a module around it. rustdoc runs the code
/// blocks of its documentation, and no code names the item.
pub(super) fn only_doc_tests(graph: &Graph, item: ItemId) -> bool {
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

/// The sets of items held `pub` across fixpoint iterations of `decide`.
#[derive(Clone, Copy)]
pub(super) struct HoldSets<'a> {
    /// Items kept `pub` by a filter, whose signatures must stay `pub`.
    pub(super) held: &'a FxHashSet<ItemId>,
    /// Automatic candidates guarded by a manual finding's signature.
    pub(super) guarded: &'a FxHashSet<ItemId>,
}

/// The items that must stay `pub`: another crate uses them, a required
/// signature names them, or a required item is inside them.
///
/// An item in `holds.held` keeps `pub`, but no other crate needs a path to it,
/// for example an item that an attribute macro covers. It needs no enclosing
/// item, only the types of its signature and the targets of its doc links. Each
/// exported item that is no candidate is held too.
pub(super) fn required_items(
    graph: &Graph,
    surface: &Surface,
    credits: &[&Credit],
    names: &Names<'_>,
    uses: &[Uses],
    holds: HoldSets<'_>,
) -> FxHashSet<ItemId> {
    let (signature, mut work) = signature_map(graph, credits);
    let groups = SignatureGroups::new(graph, names);
    let mut expanded: FxHashSet<usize> = FxHashSet::default();
    work.extend(groups.seeds(graph, names, &mut expanded));
    let members = members_of_types(graph, surface);
    let copies = copies_by_place(graph);
    work.extend(start_work(graph, surface, uses, holds.held, holds.guarded));
    let mut required: FxHashSet<ItemId> = FxHashSet::default();
    let mut holding: FxHashSet<ItemId> = FxHashSet::default();
    while let Some(next) = work.pop() {
        let item = match next {
            Work::Require(item) if required.insert(item) => item,
            Work::Hold(item) if !required.contains(&item) && holding.insert(item) => item,
            _ => continue,
        };
        if exposes_pub_signature(graph, item) {
            enqueue_signature_work(
                graph,
                surface,
                item,
                &signature,
                &groups,
                names,
                &members,
                &mut expanded,
                &mut work,
            );
        } else if graph.items[item].kind == ItemKind::TypeAlias {
            work.extend(
                surface
                    .alias_rhs_targets
                    .get(&item)
                    .into_iter()
                    .flatten()
                    .copied()
                    .map(Work::Require),
            );
        }
        if matches!(next, Work::Require(_)) {
            enqueue_enclosing_work(graph, surface, item, &copies, &mut work);
        }
    }
    add_required_copies(graph, &mut required);
    required
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper sharing the worklist state of required_items"
)]
fn enqueue_signature_work(
    graph: &Graph,
    surface: &Surface,
    item: ItemId,
    signature: &FxHashMap<ItemId, Vec<ItemId>>,
    groups: &SignatureGroups,
    names: &Names<'_>,
    members: &FxHashMap<ItemId, Vec<ItemId>>,
    expanded: &mut FxHashSet<usize>,
    work: &mut Vec<Work>,
) {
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
}

fn enqueue_enclosing_work(
    graph: &Graph,
    surface: &Surface,
    item: ItemId,
    copies: &FxHashMap<(&str, u32, u32, &str), Vec<ItemId>>,
    work: &mut Vec<Work>,
) {
    if let Some(siblings) = copies.get(&live::place(graph, item)) {
        work.extend(
            siblings
                .iter()
                .copied()
                .filter(|&copy| copy != item)
                .map(Work::Hold),
        );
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

/// True when `item` can force the types in its signature, doc links, or
/// members to stay `pub`. A private type alias or private trait does not
/// expose its bounds, defaults, or doc links to other crates.
fn exposes_pub_signature(graph: &Graph, item: ItemId) -> bool {
    let entry = &graph.items[item];
    if entry.vis == Vis::Public {
        return true;
    }
    let in_variant = entry
        .parent
        .is_some_and(|parent| graph.items[parent].kind == ItemKind::Variant);
    entry.flags.trait_impl
        || entry.flags.trait_item
        || in_variant
        || matches!(entry.kind, ItemKind::Variant | ItemKind::Impl)
}

/// Items named in the `Origin::Signature` of `sig_owners`, or in
/// `Origin::DocLink` of `doc_owners`, transitively through signatures and
/// private type alias right-hand sides. Used to keep automatic `pub(crate)`
/// steps from making a type more private than a `pub` item with a manual step.
pub(super) fn signature_guarded_targets(
    graph: &Graph,
    surface: &Surface,
    credits: &[&Credit],
    names: &Names<'_>,
    sig_owners: &[ItemId],
    doc_owners: &[ItemId],
) -> FxHashSet<ItemId> {
    let (sig_edges, doc_edges, sig_groups, doc_groups) = guarded_edges(credits, names);
    let mut seen: FxHashSet<ItemId> = FxHashSet::default();
    let mut expanded_sig: FxHashSet<usize> = FxHashSet::default();
    let mut expanded_doc: FxHashSet<usize> = FxHashSet::default();
    let mut work: Vec<ItemId> = sig_owners.to_vec();
    for &owner in doc_owners {
        enqueue_direct_targets(owner, &doc_edges, &mut seen, &mut work);
        enqueue_signature_groups(
            owner,
            &doc_groups,
            names,
            &mut expanded_doc,
            &mut seen,
            &mut work,
        );
    }
    while let Some(owner) = work.pop() {
        if exposes_pub_signature(graph, owner) {
            enqueue_direct_targets(owner, &sig_edges, &mut seen, &mut work);
            enqueue_signature_groups(
                owner,
                &sig_groups,
                names,
                &mut expanded_sig,
                &mut seen,
                &mut work,
            );
        } else if graph.items[owner].kind == ItemKind::TypeAlias {
            enqueue_direct_targets(owner, &surface.alias_rhs_targets, &mut seen, &mut work);
        }
    }
    seen
}

fn enqueue_direct_targets(
    owner: ItemId,
    edges: &FxHashMap<ItemId, Vec<ItemId>>,
    seen: &mut FxHashSet<ItemId>,
    work: &mut Vec<ItemId>,
) {
    for &target in edges.get(&owner).into_iter().flatten() {
        if seen.insert(target) {
            work.push(target);
        }
    }
}

type EdgeMaps = (
    FxHashMap<ItemId, Vec<ItemId>>,
    FxHashMap<ItemId, Vec<ItemId>>,
    FxHashMap<ItemId, Vec<usize>>,
    FxHashMap<ItemId, Vec<usize>>,
);

fn guarded_edges(credits: &[&Credit], names: &Names<'_>) -> EdgeMaps {
    let mut sig_edges: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    let mut doc_edges: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    for credit in credits {
        let Some(owner) = credit.owner else {
            continue;
        };
        match credit.origin {
            Origin::Signature => sig_edges.entry(owner).or_default().push(credit.item),
            Origin::DocLink => doc_edges.entry(owner).or_default().push(credit.item),
            _ => {}
        }
    }
    let mut sig_groups: FxHashMap<ItemId, Vec<usize>> = FxHashMap::default();
    let mut doc_groups: FxHashMap<ItemId, Vec<usize>> = FxHashMap::default();
    for site in names.sites {
        let Some(owner) = site.credit.owner else {
            continue;
        };
        match site.credit.origin {
            Origin::Signature => sig_groups.entry(owner).or_default().push(site.group),
            Origin::DocLink => doc_groups.entry(owner).or_default().push(site.group),
            _ => {}
        }
    }
    (sig_edges, doc_edges, sig_groups, doc_groups)
}

fn enqueue_signature_groups(
    owner: ItemId,
    groups_by_owner: &FxHashMap<ItemId, Vec<usize>>,
    names: &Names<'_>,
    expanded: &mut FxHashSet<usize>,
    seen: &mut FxHashSet<ItemId>,
    work: &mut Vec<ItemId>,
) {
    for &group in groups_by_owner.get(&owner).into_iter().flatten() {
        if !expanded.insert(group) {
            continue;
        }
        for &target in &names.all.groups[group] {
            if seen.insert(target) {
                work.push(target);
            }
        }
    }
}

/// Maps each item place to all copies of that item in shared files.
fn copies_by_place(graph: &Graph) -> FxHashMap<(&str, u32, u32, &str), Vec<ItemId>> {
    let mut copies: FxHashMap<_, Vec<ItemId>> = FxHashMap::default();
    for item in 0..graph.items.len() {
        copies
            .entry(live::place(graph, item))
            .or_default()
            .push(item);
    }
    copies.retain(|_, list| list.len() > 1);
    copies
}

/// Adds every shared-file copy of each required item so another target's public
/// signature keeps the item `pub` in the library too.
fn add_required_copies(graph: &Graph, required: &mut FxHashSet<ItemId>) {
    let places: FxHashSet<_> = required
        .iter()
        .map(|&item| live::place(graph, item))
        .collect();
    for item in 0..graph.items.len() {
        if places.contains(&live::place(graph, item)) {
            required.insert(item);
        }
    }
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
        let Some(owner) = signature_owner(graph, credit) else {
            if is_library_root_doc_link(graph, credit) {
                work.push(Work::Require(credit.item));
            }
            continue;
        };
        if trait_impl_self_ref(graph, owner, credit) {
            continue;
        }
        signature.entry(owner).or_default().push(credit.item);
        // A field of a variant is as visible as its enum, so a required
        // enum needs the types of its variant fields.
        if let Some(enumeration) = variant_enum(graph, owner) {
            signature.entry(enumeration).or_default().push(credit.item);
        }
    }
    (signature, work)
}

fn signature_owner(graph: &Graph, credit: &Credit) -> Option<ItemId> {
    credit.owner.or_else(|| {
        (credit.origin == Origin::DocLink)
            .then(|| graph.modules[credit.module].item)
            .flatten()
    })
}

fn is_library_root_doc_link(graph: &Graph, credit: &Credit) -> bool {
    credit.origin == Origin::DocLink
        && graph.crates[credit.krate].root_module == credit.module
        && graph.crates[credit.krate].kind.is_library()
}

/// True when `credit` is the self type of a trait `impl` block. Implementing a
/// public trait for a local type does not require the self type to stay `pub`.
fn trait_impl_self_ref(graph: &Graph, owner: ItemId, credit: &Credit) -> bool {
    let block = &graph.items[owner];
    if block.kind != ItemKind::Impl || block.impl_trait.is_none() {
        return false;
    }
    let Source::Ref(index) = credit.source else {
        return false;
    };
    let path = graph.reference(index).path();
    block
        .impl_self
        .as_ref()
        .is_some_and(|want| path.is_some_and(|p| p.names().eq(want)))
}

/// The first steps of [`required_items`]: each item that another crate uses,
/// each glob re-export, the API surface, each guarded automatic candidate, each
/// item that stays `pub` without a path, and exposed non-library items and
/// trait `impl` blocks.
fn start_work(
    graph: &Graph,
    surface: &Surface,
    uses: &[Uses],
    held: &FxHashSet<ItemId>,
    guarded: &FxHashSet<ItemId>,
) -> Vec<Work> {
    let candidate_places: FxHashSet<_> = (0..graph.items.len())
        .filter(|&item| surface.public_candidate(graph, item))
        .map(|item| live::place(graph, item))
        .collect();
    let mut work: Vec<Work> = (0..graph.items.len())
        .filter(|&item| {
            uses[item].cross_crate
                || surface.glob_exported.contains(&item)
                || surface.pub_use_macro_targets.contains(&item)
                || guarded.contains(&item)
        })
        .map(Work::Require)
        .collect();
    work.extend(surface.api_surface(graph).into_iter().map(Work::Require));
    work.extend(
        (0..graph.items.len())
            .filter(|&item| {
                held.contains(&item)
                    || surface.stays_exported(graph, item)
                    || stays_public_in_non_library(graph, surface, &candidate_places, item)
            })
            .map(Work::Hold),
    );
    work
}

/// True for a `pub` item in a non-library crate (for example an example or
/// binary) that is not a copy of a library `public_candidate`, or a trait
/// `impl` (or its item) in a non-library crate for a non-private trait.
fn stays_public_in_non_library(
    graph: &Graph,
    surface: &Surface,
    candidate_places: &FxHashSet<(&str, u32, u32, &str)>,
    item: ItemId,
) -> bool {
    let entry = &graph.items[item];
    if graph.crates[entry.krate].kind.is_library() {
        return false;
    }
    if entry.kind == ItemKind::Impl && entry.impl_trait.is_some() {
        return surface.impl_targets_visible(graph, item, false);
    }
    if entry.flags.trait_impl
        && let Some(parent) = entry.parent
    {
        return surface.impl_targets_visible(graph, parent, false);
    }
    entry.vis == Vis::Public
        && !matches!(entry.kind, ItemKind::Use | ItemKind::Impl)
        && !candidate_places.contains(&live::place(graph, item))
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
            if trait_impl_self_ref(graph, owner, credit) {
                continue;
            }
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
/// the fields of a variant and the items of a trait. A type or trait also has
/// each `impl` block that names it as self type or implemented trait, and the
/// items of those blocks.
fn members_of_types(graph: &Graph, surface: &Surface) -> FxHashMap<ItemId, Vec<ItemId>> {
    let mut members: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    for (id, entry) in graph.items.iter().enumerate() {
        if entry.kind == ItemKind::Impl {
            add_impl_member(surface, &mut members, id, id);
        }
        let Some(parent) = entry.parent else {
            continue;
        };
        if graph.items[parent].kind == ItemKind::Impl {
            add_impl_member(surface, &mut members, parent, id);
        } else {
            members.entry(parent).or_default().push(id);
        }
    }
    members
}

fn add_impl_member(
    surface: &Surface,
    members: &mut FxHashMap<ItemId, Vec<ItemId>>,
    block: ItemId,
    member: ItemId,
) {
    let self_owners = surface.impl_self_targets.get(&block).into_iter().flatten();
    let trait_owners = surface.impl_trait_targets.get(&block).into_iter().flatten();
    for &owner in self_owners.chain(trait_owners) {
        members.entry(owner).or_default().push(member);
    }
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

/// The traits of each crate by name, at module level.
fn traits_by_name(graph: &Graph) -> FxHashMap<(usize, &str), Vec<ItemId>> {
    let mut traits: FxHashMap<(usize, &str), Vec<ItemId>> = FxHashMap::default();
    for (id, entry) in graph.items.iter().enumerate() {
        if entry.kind == ItemKind::Trait && entry.parent.is_none() {
            traits
                .entry((entry.krate, entry.name.as_str()))
                .or_default()
                .push(id);
        }
    }
    traits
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
