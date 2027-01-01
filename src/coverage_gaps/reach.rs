//! The items of the workspace that test code can reach in the module graph.
//!
//! The walk starts at each item that exists only in a test build, at each item
//! of an integration test target, and at the code of the documentation tests.
//! It follows the credits of the resolver. A credit by name reaches each item
//! with the name, so a missing path always means that no name in the reached
//! code can be the item.

use std::collections::VecDeque;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::coverage_gaps::evidence::Evidence;
use crate::graph::credits::Credits;
use crate::graph::extract::{Binding, ItemKind, Origin, UNKNOWN_CFG};
use crate::graph::refs::RefView;
use crate::graph::resolve::{Credit, Resolver};
use crate::graph::{CrateId, CrateKind, Graph, ItemId, ModuleId};

/// What test code reaches.
pub struct TestReach {
    /// True for each item that test code can reach.
    pub reached: Vec<bool>,
    /// True for each crate that code outside the graph can call. The walk
    /// cannot prove that a test does not reach an item of such a crate.
    pub undecided: Vec<bool>,
}

/// Walks the graph from the test code.
pub fn compute(graph: &Graph, evidence: &Evidence) -> TestReach {
    let mut walk = Walk::new(graph);
    walk.seed(evidence);
    walk.run();
    TestReach {
        reached: walk.reached,
        undecided: undecided_crates(graph),
    }
}

struct Walk<'g> {
    graph: &'g Graph,
    /// The items that the code of an item can use through a resolved path.
    direct: FxHashMap<ItemId, Vec<ItemId>>,
    /// The name groups that the code of an item can use.
    sites: FxHashMap<ItemId, Vec<usize>>,
    /// The items of each name group.
    groups: Vec<Vec<ItemId>>,
    /// The groups that the walk has read.
    seen_groups: Vec<bool>,
    /// The items that code with no owner uses: a test in the tokens of a macro
    /// call, or a documentation test.
    loose: Vec<ItemId>,
    loose_groups: Vec<usize>,
    /// The modules that an attribute on an item names. The macro of the attribute
    /// can call each item of the module, as `#[serde(with = "module")]` does.
    attr_modules: FxHashMap<ItemId, Vec<ModuleId>>,
    loose_modules: Vec<ModuleId>,
    /// The items of each module that an attribute names.
    members: FxHashMap<ModuleId, Vec<ItemId>>,
    children: FxHashMap<ItemId, Vec<ItemId>>,
    /// The self type of each `impl` block that resolves to one item.
    impl_types: FxHashMap<ItemId, ItemId>,
    /// The trait `impl` blocks of each type.
    trait_impls: FxHashMap<ItemId, Vec<ItemId>>,
    /// The entry point of each crate that has one.
    mains: Vec<(CrateId, ItemId)>,
    starters: Starters,
    /// True when test code can start a program, so each binary can run.
    starts_programs: bool,
    reached: Vec<bool>,
    queue: VecDeque<ItemId>,
}

impl<'g> Walk<'g> {
    fn new(graph: &'g Graph) -> Self {
        let resolver = Resolver::new(graph);
        let credits = resolver.credits();
        let (mut direct, mut loose) = by_owner(credits.direct.iter().map(|own| (own, own.item)));
        // Code that uses a public re-export uses its target, also under a new name.
        for (index, import) in graph.imports.iter().enumerate() {
            if let Some(item) = import.item {
                let (targets, _) = resolver.import_items(index);
                direct.entry(item).or_default().extend(targets);
            }
        }
        let (sites, loose_groups) =
            by_owner(credits.sites.iter().map(|site| (&site.credit, site.group)));
        let (attr_modules, loose_modules) = attribute_modules(graph, &credits);
        let members = members_of(graph, &credits, &attr_modules, &loose_modules);
        let mut children: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
        let mut impl_types = FxHashMap::default();
        let mut trait_impls: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
        for (id, item) in graph.items.iter().enumerate() {
            if let Some(parent) = item.parent {
                children.entry(parent).or_default().push(id);
            }
            if item.kind != ItemKind::Impl {
                continue;
            }
            let own_type = resolver.impl_self(id);
            if let Some(own_type) = own_type {
                impl_types.insert(id, own_type);
            }
            if item.impl_trait.is_some() {
                match own_type {
                    Some(own_type) => trait_impls.entry(own_type).or_default().push(id),
                    // A blanket or foreign type: the graph does not tell which
                    // code uses the block.
                    None => loose.push(id),
                }
            }
        }
        Self {
            graph,
            direct,
            sites,
            seen_groups: vec![false; credits.groups.len()],
            groups: credits.groups,
            loose,
            loose_groups,
            attr_modules,
            loose_modules,
            members,
            children,
            impl_types,
            trait_impls,
            mains: mains(graph, &resolver),
            starters: Starters::new(graph),
            starts_programs: false,
            reached: vec![false; graph.items.len()],
            queue: VecDeque::new(),
        }
    }

    fn seed(&mut self, evidence: &Evidence) {
        for item in std::mem::take(&mut self.loose) {
            self.reach(item);
        }
        for group in std::mem::take(&mut self.loose_groups) {
            self.reach_group(group);
        }
        for module in std::mem::take(&mut self.loose_modules) {
            self.reach_members(module);
        }
        if self.starters.in_test_module {
            self.start_programs();
        }
        let tested: FxHashSet<&str> = self
            .graph
            .crates
            .iter()
            .filter(|krate| krate.kind == CrateKind::Test)
            .map(|krate| krate.package.as_str())
            .collect();
        for (krate, main) in self.mains.clone() {
            let krate = &self.graph.crates[krate];
            // An integration test can start a binary of its package through a
            // runner that the graph does not read.
            let starts = krate.kind == CrateKind::Bin && tested.contains(krate.package.as_str());
            if starts || evidence.runs_main(krate) {
                self.reach(main);
            }
        }
        for (id, item) in self.graph.items.iter().enumerate() {
            let krate = &self.graph.crates[item.krate];
            // `cfg_attr(condition, test)` can make the function a test.
            let maybe_test = item.kind == ItemKind::Function
                && (evidence.maybe_tests.contains(&item.name)
                    || item.cfg.iter().any(|condition| condition == UNKNOWN_CFG));
            // The compiler runs a proc-macro and a build script while it builds
            // a test. The output of an attribute macro and a foreign caller can
            // use the item from any place.
            let root = maybe_test
                || item.test_only
                || matches!(
                    krate.kind,
                    CrateKind::Test | CrateKind::ProcMacro | CrateKind::Build
                )
                || item.flags.test_fn
                || item.flags.attr_macro
                || item.flags.external
                || evidence.doc_names.contains(&item.name);
            if root {
                self.reach(id);
            }
        }
    }

    /// Reaches the `main` of each binary.
    fn start_programs(&mut self) {
        if std::mem::replace(&mut self.starts_programs, true) {
            return;
        }
        for (krate, main) in self.mains.clone() {
            if self.graph.crates[krate].kind == CrateKind::Bin {
                self.reach(main);
            }
        }
    }

    fn run(&mut self) {
        while let Some(item) = self.queue.pop_front() {
            let module = self.graph.items[item].module;
            if self.starters.items.contains(&item) || self.starters.modules.contains(&module) {
                self.start_programs();
            }
            for target in self.direct.remove(&item).unwrap_or_default() {
                self.reach(target);
            }
            for group in self.sites.remove(&item).unwrap_or_default() {
                self.reach_group(group);
            }
            for module in self.attr_modules.remove(&item).unwrap_or_default() {
                self.reach_members(module);
            }
            self.reach_related(item);
        }
    }

    /// The items that run with `item` and that no name in its code shows.
    fn reach_related(&mut self, item: ItemId) {
        // A value of the type can run each trait method of the type: `Drop`,
        // an operator, or a call through a generic bound.
        for block in self.trait_impls.remove(&item).unwrap_or_default() {
            self.reach(block);
        }
        let entry = &self.graph.items[item];
        let holds_code = entry.kind == ItemKind::Trait
            || (entry.kind == ItemKind::Impl && entry.impl_trait.is_some());
        if holds_code {
            for child in self.children.remove(&item).unwrap_or_default() {
                self.reach(child);
            }
        }
        if let Some(&own_type) = self.impl_types.get(&item) {
            self.reach(own_type);
        }
        // A method runs with its type, and a field or a variant with its
        // struct or enum. A test module does not run its parent module.
        if let Some(parent) = entry.parent
            && self.graph.items[parent].kind != ItemKind::Module
        {
            self.reach(parent);
        }
    }

    fn reach_group(&mut self, group: usize) {
        if std::mem::replace(&mut self.seen_groups[group], true) {
            return;
        }
        for item in std::mem::take(&mut self.groups[group]) {
            self.reach(item);
        }
    }

    fn reach_members(&mut self, module: ModuleId) {
        for item in self.members.remove(&module).unwrap_or_default() {
            self.reach(item);
        }
    }

    fn reach(&mut self, item: ItemId) {
        if !std::mem::replace(&mut self.reached[item], true) {
            self.queue.push_back(item);
        }
    }
}

/// The targets of the credits, by the item that holds the code. The second list has
/// the targets of code with no owner, without imports and links in documentation.
fn by_owner<'a, T>(
    credits: impl Iterator<Item = (&'a Credit, T)>,
) -> (FxHashMap<ItemId, Vec<T>>, Vec<T>) {
    let mut owned: FxHashMap<ItemId, Vec<T>> = FxHashMap::default();
    let mut loose = Vec::new();
    for (credit, target) in credits {
        match credit.owner {
            Some(owner) => owned.entry(owner).or_default().push(target),
            None if !credit.import && credit.origin != Origin::DocLink => loose.push(target),
            None => {}
        }
    }
    (owned, loose)
}

/// The modules that the attributes of each item name, and the modules that
/// attributes with no owner name.
fn attribute_modules(
    graph: &Graph,
    credits: &Credits,
) -> (FxHashMap<ItemId, Vec<ModuleId>>, Vec<ModuleId>) {
    let module_of = |item: ItemId| graph.items[item].child_module;
    let in_group: Vec<Vec<ModuleId>> = credits
        .groups
        .iter()
        .map(|group| group.iter().copied().filter_map(module_of).collect())
        .collect();
    let mut owned: FxHashMap<ItemId, Vec<ModuleId>> = FxHashMap::default();
    let mut loose = Vec::new();
    let mut add = |owner: Option<ItemId>, module: ModuleId| match owner {
        Some(owner) => owned.entry(owner).or_default().push(module),
        None => loose.push(module),
    };
    for credit in &credits.direct {
        if credit.origin == Origin::Attr
            && let Some(module) = module_of(credit.item)
        {
            add(credit.owner, module);
        }
    }
    for site in &credits.sites {
        if site.credit.origin == Origin::Attr {
            for &module in &in_group[site.group] {
                add(site.credit.owner, module);
            }
        }
    }
    (owned, loose)
}

/// The items of each module that an attribute names, with the items that an
/// import of the module re-exports.
fn members_of(
    graph: &Graph,
    credits: &Credits,
    owned: &FxHashMap<ItemId, Vec<ModuleId>>,
    loose: &[ModuleId],
) -> FxHashMap<ModuleId, Vec<ItemId>> {
    let mut members: FxHashMap<ModuleId, Vec<ItemId>> = owned
        .values()
        .flatten()
        .chain(loose)
        .map(|&module| (module, Vec::new()))
        .collect();
    if members.is_empty() {
        return members;
    }
    let items = graph.items.iter().enumerate();
    let imports = credits.direct.iter().filter(|credit| credit.import);
    for (module, item) in items
        .map(|(id, item)| (item.module, id))
        .chain(imports.map(|credit| (credit.module, credit.item)))
    {
        if let Some(items) = members.get_mut(&module) {
            items.push(item);
        }
    }
    members
}

/// The function `main` of each crate root, or the function that an import there names
/// `main`.
fn mains(graph: &Graph, resolver: &Resolver<'_>) -> Vec<(CrateId, ItemId)> {
    let is_root = |krate: CrateId, module: ModuleId| graph.crates[krate].root_module == module;
    let functions = graph.items.iter().enumerate().filter(|(_, item)| {
        item.kind == ItemKind::Function && item.name == "main" && is_root(item.krate, item.module)
    });
    let imports = graph.imports.iter().enumerate().filter(|(_, import)| {
        matches!(&import.binding, Binding::Name(name) if name == "main")
            && is_root(import.krate, import.module)
    });
    let imported = imports.flat_map(|(index, import)| {
        let (items, _) = resolver.import_items(index);
        items.into_iter().map(|item| (import.krate, item))
    });
    functions
        .map(|(id, item)| (item.krate, id))
        .chain(imported)
        .collect()
}

/// The code that can start a program.
struct Starters {
    /// The items whose code names a process type or a test runner for programs.
    items: FxHashSet<ItemId>,
    /// The modules with an import of such a name. The import can have an alias,
    /// so each item of the module counts.
    modules: FxHashSet<ModuleId>,
    /// True when test code outside an item names one.
    in_test_module: bool,
}

/// The names of the standard library and of common test crates that start a
/// program.
const PROGRAM_NAMES: [&str; 13] = [
    "Command",
    "assert_cmd",
    "cargo_bin",
    "cargo_bin_cmd",
    "cmd",
    "duct",
    "escargot",
    "expectrl",
    "get_cargo_bin",
    "rexpect",
    "snapbox",
    "trycmd",
    "xshell",
];

impl Starters {
    fn new(graph: &Graph) -> Self {
        let names_program = |name: &str| PROGRAM_NAMES.contains(&name);
        let starts = |reference: &RefView<'_>| {
            let path = reference.path();
            let in_path = path.is_some_and(|path| path.names().any(names_program));
            // `env!("CARGO_BIN_EXE_name")` is the path of a binary.
            in_path
                || reference
                    .macro_name()
                    .is_some_and(|name| names_program(name) || matches!(name, "env" | "option_env"))
        };
        let mut found = Self {
            items: FxHashSet::default(),
            modules: FxHashSet::default(),
            in_test_module: false,
        };
        for reference in graph.refs().filter(starts) {
            match reference.owner {
                Some(owner) => {
                    found.items.insert(owner);
                }
                None => {
                    found.in_test_module |= reference.test_only
                        || graph.crates[reference.krate].kind == CrateKind::Test;
                }
            }
        }
        for import in &graph.imports {
            if import.path.iter().any(|name| names_program(name)) {
                found.modules.insert(import.module);
            }
        }
        found
    }
}

/// The crates with code that the graph does not have, and each crate that such
/// code can call: the workspace dependencies, also through another crate.
fn undecided_crates(graph: &Graph) -> Vec<bool> {
    let mut undecided = vec![false; graph.crates.len()];
    let mut queue: Vec<CrateId> = graph
        .gaps
        .iter()
        .map(|gap| gap.krate)
        .chain(graph.including_crates.iter().copied())
        .collect();
    while let Some(krate) = queue.pop() {
        if std::mem::replace(&mut undecided[krate], true) {
            continue;
        }
        queue.extend(
            graph.crates[krate]
                .externs
                .iter()
                .filter_map(|dependency| dependency.target),
        );
    }
    undecided
}
