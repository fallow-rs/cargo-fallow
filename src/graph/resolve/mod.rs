//! Name resolution on the module graph.
//!
//! The resolver follows paths through modules, imports, glob imports,
//! re-exports, crate names and `impl` blocks. When a path does not resolve,
//! the last segment counts as a reference to each item with that name in the
//! visible crates. A method call, a field access and a name in macro tokens
//! work the same way, because the syntax does not show the type.
//!
//! A proc-macro writes its output tokens, for example the tokens of `quote!`,
//! into the crate that calls the macro. A name in the output tokens of a
//! proc-macro crate therefore counts in each crate that can call the macro,
//! and in the crates that those crates can use. The output tokens of a helper
//! crate of the proc-macro crate count in the same crates.

mod origins;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::graph::credits::{Credits, NameFilter, Scope, Site};
use crate::graph::expansion::{Expansion, expansions, exported_macros};
use crate::graph::extract::{ALL_FIELDS, Binding, ItemKind, Origin, RefKind, UNKNOWN_CFG};
use crate::graph::{CrateId, Extern, Graph, ImportScope, Item, ItemId, ModuleId};
use crate::parse::Edition;

/// The names that resolve outside the workspace when no item has them.
const OUTSIDE_ROOTS: [&str; 5] = ["std", "core", "alloc", "proc_macro", "test"];

/// The deepest chain of glob imports that a lookup follows.
const MAX_GLOB_DEPTH: usize = 16;

/// The most rounds of [`Resolver::settle_globs`]. Each round settles one more
/// glob path whose first name only another glob import gives. Real chains of
/// such paths are short. The limit keeps a run bounded when the rounds do not
/// settle.
const MAX_SETTLE_ROUNDS: usize = MAX_GLOB_DEPTH;

/// What a name resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Target {
    Item(ItemId),
    Module(ModuleId),
    Outside,
}

/// An explicit name of a module: an item, or an import with an index into
/// [`Graph::imports`].
#[derive(Debug, Clone, Copy)]
enum Explicit {
    Item(ItemId),
    Import(usize),
}

/// A namespace. rustc looks up a type, a value and a macro with one name apart
/// from each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Namespace {
    Type,
    Value,
    Macro,
}

impl Namespace {
    const ALL: [Self; 3] = [Self::Type, Self::Value, Self::Macro];

    /// True when `item` is in the namespace, or `None` for a re-export, which
    /// can be in each one.
    fn holds(self, item: &Item) -> Option<bool> {
        let held: &[Self] = match item.kind {
            ItemKind::Use => return None,
            ItemKind::Struct | ItemKind::Variant if item.flags.record => &[Self::Type],
            ItemKind::Struct | ItemKind::Variant => &[Self::Type, Self::Value],
            ItemKind::Module
            | ItemKind::Enum
            | ItemKind::Union
            | ItemKind::Trait
            | ItemKind::TypeAlias
            | ItemKind::AssocType
            | ItemKind::Impl => &[Self::Type],
            ItemKind::Function
            | ItemKind::Method
            | ItemKind::Const
            | ItemKind::AssocConst
            | ItemKind::Static
            | ItemKind::Field => &[Self::Value],
            ItemKind::Macro => &[Self::Macro],
        };
        Some(held.contains(&self))
    }
}

/// How sure a credit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// The path resolved to the item.
    Exact,
    /// The path did not resolve, so each item with the last name gets credit.
    Fallback,
    /// The syntax cannot decide: a method call, a field access, or a name in
    /// macro tokens, in an attribute or in a documentation code block.
    Untyped,
}

/// The code that gives a credit: an index into [`Graph::imports`] or into
/// [`Graph::refs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// An import.
    Import(usize),
    /// A reference.
    Ref(usize),
}

/// One credit: a place in code that can use an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Credit {
    /// The item.
    pub item: ItemId,
    /// The crate of the code.
    pub krate: CrateId,
    /// The module of the code.
    pub module: ModuleId,
    /// The item that holds the code. `None` for an import, for code at module
    /// level and for documentation.
    pub owner: Option<ItemId>,
    /// How sure the credit is.
    pub class: Class,
    /// Where the code is.
    pub origin: Origin,
    /// True for an import.
    pub import: bool,
    /// True in test code.
    pub test_only: bool,
    /// True when a `cfg` other than a test condition is on the code.
    pub under_cfg: bool,
    /// The code that gives the credit.
    pub source: Source,
    /// True when the path can also resolve to a name outside the workspace.
    pub outside: bool,
}

/// The result of one path for a rule that names items: what the path names,
/// and the items that it goes through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathResolution {
    /// The items that the path names.
    pub items: Vec<ItemId>,
    /// The modules that the path names.
    pub modules: Vec<ModuleId>,
    /// The modules, re-exports and types that the path goes through.
    pub through: Vec<ItemId>,
    /// True when the path resolved to its end.
    pub exact: bool,
    /// True when the first name is not in scope, so the resolver guessed it.
    pub guessed: bool,
}

/// What a path goes through on the way to its targets.
#[derive(Debug, Default)]
struct Trail<'a> {
    /// The modules, re-exports and types that the path goes through.
    items: Vec<ItemId>,
    /// Each module that the path looks a name up in, with that name.
    lookups: Vec<(ModuleId, &'a str)>,
    /// True when a steppable branch of a wide lookup failed to resolve a
    /// segment.
    missed: bool,
}

/// The items that a name gives through imports, each with the module of the
/// import.
type Seen = Rc<[(ItemId, ModuleId)]>;

/// Compact bitset of workspace crate IDs for O(1) visibility checks.
#[derive(Default)]
struct CrateSet {
    ids: Vec<CrateId>,
    words: Vec<u64>,
}

impl CrateSet {
    fn from_ids(ids: Vec<CrateId>) -> Self {
        let Some(&max_id) = ids.iter().max() else {
            return Self::default();
        };
        let mut words = vec![0_u64; (max_id / 64) + 1];
        for &id in &ids {
            words[id / 64] |= 1_u64 << (id % 64);
        }
        Self { ids, words }
    }

    fn contains(&self, id: CrateId) -> bool {
        self.words
            .get(id / 64)
            .is_some_and(|word| (word & (1_u64 << (id % 64))) != 0)
    }

    fn iter(&self) -> std::slice::Iter<'_, CrateId> {
        self.ids.iter()
    }
}

/// The resolver. Build it once for a graph.
pub struct Resolver<'g> {
    graph: &'g Graph,
    /// True for [`Resolver::wide`].
    wide: bool,
    declared: Vec<FxHashMap<&'g str, Vec<ItemId>>>,
    members: FxHashMap<(CrateId, &'g str), Vec<ItemId>>,
    /// The type names that have at least one entry in [`Self::members`].
    member_owners: FxHashSet<&'g str>,
    by_name: FxHashMap<&'g str, Vec<ItemId>>,
    /// The traits that declare a member of each name.
    traits: FxHashMap<&'g str, Vec<ItemId>>,
    named: FxHashMap<(ModuleId, &'g str), Vec<usize>>,
    globs: Vec<Vec<usize>>,
    /// The crates visible to each crate in code and in doc tests.
    visible_code: Vec<CrateSet>,
    visible_doc: Vec<CrateSet>,
    /// Pre-indexed extern targets per crate for code and doc tests.
    extern_code: Vec<FxHashMap<&'g str, Rc<[Target]>>>,
    extern_doc: Vec<FxHashMap<&'g str, Rc<[Target]>>>,
    /// Names bound by `extern crate ... as alias;` in each crate root.
    crate_alias_names: Vec<FxHashSet<&'g str>>,
    /// The names of the crates in the code of the other crates.
    crate_names: FxHashSet<&'g str>,
    /// For each name that an import gives with `as`, the names before `as`.
    renames: FxHashMap<&'g str, Vec<&'g str>>,
    /// For each proc-macro crate and each helper crate, the crates where its
    /// output can be.
    expansion: FxHashMap<CrateId, Expansion>,
    expansion_crates: FxHashMap<CrateId, CrateSet>,
    /// The crates that can call the exported macros of a crate.
    exported_macros: FxHashMap<CrateId, Expansion>,
    caller_crates: FxHashMap<CrateId, CrateSet>,
    empty_crates: CrateSet,
    memo: RefCell<FxHashMap<usize, Rc<[Target]>>>,
    glob_memo: RefCell<FxHashMap<usize, Rc<[Target]>>>,
    lookup_memo: RefCell<Vec<FxHashMap<String, Rc<[Target]>>>>,
    /// The results of [`Resolver::seen_through`] by module and name.
    seen_memo: RefCell<Vec<FxHashMap<String, Seen>>>,
    active: RefCell<FxHashSet<usize>>,
    /// True when a cycle cut an [`Self::import_targets`] walk that runs now
    /// short.
    import_cut: Cell<bool>,
    /// For each lookup at depth 0 that runs now, the modules that its glob walk
    /// expanded, with the smallest depth. A nested lookup gets its own map.
    expanded: RefCell<Vec<FxHashMap<ModuleId, usize>>>,
    /// For each module and name, the crates outside the workspace that can
    /// give the name. See [`Resolver::outside_origins`].
    origin_memo: RefCell<FxHashMap<(ModuleId, String), Vec<String>>>,
    /// The module and name of each origin walk that runs now.
    origin_active: RefCell<FxHashSet<(ModuleId, String)>>,
    /// True when a cycle cut an origin walk that runs now short.
    origin_cut: Cell<bool>,
}

/// The declared items of each module, the members of each type name and the
/// items of each name.
type ItemIndexes<'g> = (
    Vec<FxHashMap<&'g str, Vec<ItemId>>>,
    FxHashMap<(CrateId, &'g str), Vec<ItemId>>,
    FxHashMap<&'g str, Vec<ItemId>>,
);

/// Indexes the items of the graph. Skips impl blocks.
fn item_indexes(graph: &Graph) -> ItemIndexes<'_> {
    let mut declared: Vec<FxHashMap<&str, Vec<ItemId>>> =
        vec![FxHashMap::default(); graph.modules.len()];
    let mut members: FxHashMap<(CrateId, &str), Vec<ItemId>> = FxHashMap::default();
    let mut by_name: FxHashMap<&str, Vec<ItemId>> = FxHashMap::default();
    for (id, item) in graph.items.iter().enumerate() {
        if item.kind == ItemKind::Impl {
            continue;
        }
        by_name.entry(item.name.as_str()).or_default().push(id);
        match item.parent.map(|parent| &graph.items[parent]) {
            None if item.kind != ItemKind::Use => declared[item.module]
                .entry(item.name.as_str())
                .or_default()
                .push(id),
            None => {}
            Some(parent) => {
                if let Some(owner) = member_owner(parent) {
                    members
                        .entry((item.krate, owner.as_str()))
                        .or_default()
                        .push(id);
                }
            }
        }
    }
    (declared, members, by_name)
}

/// Indexes the traits by the names of their members.
fn trait_index(graph: &Graph) -> FxHashMap<&str, Vec<ItemId>> {
    let mut traits: FxHashMap<&str, Vec<ItemId>> = FxHashMap::default();
    for item in &graph.items {
        if let Some(parent) = item.parent
            && graph.items[parent].kind == ItemKind::Trait
        {
            traits.entry(item.name.as_str()).or_default().push(parent);
        }
    }
    traits
}

/// The type name that owns the members of a parent item: the self type of an
/// impl block, or else the name of the parent.
fn member_owner(parent: &Item) -> Option<&String> {
    match parent.kind {
        ItemKind::Impl => parent.impl_self.as_ref().and_then(|path| path.last()),
        _ => Some(&parent.name),
    }
}

/// The named imports by module and name, and the glob imports of each module.
type ImportIndexes<'g> = (FxHashMap<(ModuleId, &'g str), Vec<usize>>, Vec<Vec<usize>>);

/// The crate and the workspace crates that it depends on, also through
/// other crates: a re-export can give a type of a deeper crate, and the code
/// can call its methods.
pub fn visible_crates(graph: &Graph, krate: CrateId, doc: bool) -> Vec<CrateId> {
    let entry = &graph.crates[krate];
    let externs = if doc {
        &entry.doc_externs
    } else {
        &entry.externs
    };
    let mut crates: Vec<CrateId> = externs.iter().filter_map(|name| name.target).collect();
    if !doc {
        crates.push(krate);
    }
    let mut index = 0;
    while let Some(&next) = crates.get(index) {
        for name in &graph.crates[next].externs {
            if let Some(target) = name.target
                && !crates.contains(&target)
            {
                crates.push(target);
            }
        }
        index += 1;
    }
    crates
}

/// Indexes the imports of the graph by their binding.
fn import_indexes(graph: &Graph) -> ImportIndexes<'_> {
    let mut named: FxHashMap<(ModuleId, &str), Vec<usize>> = FxHashMap::default();
    let mut globs = vec![Vec::new(); graph.modules.len()];
    for (index, import) in graph.imports.iter().enumerate() {
        match &import.binding {
            Binding::Name(name) => named
                .entry((import.module, name.as_str()))
                .or_default()
                .push(index),
            Binding::Glob => globs[import.module].push(index),
            Binding::Underscore => {}
        }
    }
    (named, globs)
}

/// Indexes the imports with `as` by the name that they give.
fn renames(graph: &Graph) -> FxHashMap<&str, Vec<&str>> {
    let mut renames: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    for import in &graph.imports {
        if let (Binding::Name(name), Some(real)) = (&import.binding, import.path.last())
            && name != real
        {
            renames.entry(name).or_default().push(real);
        }
    }
    renames
}

impl<'g> Resolver<'g> {
    /// Indexes the graph. An explicit name of a module hides each other item with
    /// the name, so a rule can report what the name means.
    pub fn new(graph: &'g Graph) -> Self {
        Self::build(graph, false)
    }

    /// Indexes the graph for a check that needs each item that a name can mean. A
    /// name that is not in scope in all code of its module then hides no item.
    pub fn wide(graph: &'g Graph) -> Self {
        Self::build(graph, true)
    }

    fn build(graph: &'g Graph, wide: bool) -> Self {
        let (declared, members, by_name) = item_indexes(graph);
        let member_owners = members.keys().map(|&(_, name)| name).collect();
        let (named, globs) = import_indexes(graph);
        let visible_code = (0..graph.crates.len())
            .map(|krate| CrateSet::from_ids(visible_crates(graph, krate, false)))
            .collect();
        let visible_doc = (0..graph.crates.len())
            .map(|krate| CrateSet::from_ids(visible_crates(graph, krate, true)))
            .collect();
        let index_externs = |externs: &'g [Extern]| {
            let mut map: FxHashMap<&'g str, Vec<Target>> = FxHashMap::default();
            for entry in externs {
                let target = entry.target.map_or(Target::Outside, |target| {
                    Target::Module(graph.crates[target].root_module)
                });
                map.entry(entry.name.as_str()).or_default().push(target);
            }
            map.into_iter()
                .map(|(name, targets)| (name, Rc::from(targets)))
                .collect::<FxHashMap<_, _>>()
        };
        let extern_code = graph
            .crates
            .iter()
            .map(|krate| index_externs(&krate.externs))
            .collect();
        let extern_doc = graph
            .crates
            .iter()
            .map(|krate| index_externs(&krate.doc_externs))
            .collect();
        let mut crate_alias_names = vec![FxHashSet::default(); graph.crates.len()];
        for import in &graph.imports {
            if import.scope == ImportScope::Crate
                && import.module == graph.crates[import.krate].root_module
                && let Binding::Name(alias) = &import.binding
            {
                crate_alias_names[import.krate].insert(alias.as_str());
            }
        }
        let expansion = expansions(graph);
        let expansion_crates = expansion
            .iter()
            .map(|(&krate, exp)| (krate, CrateSet::from_ids(exp.crates.clone())))
            .collect();
        let exported_macros = exported_macros(graph);
        let caller_crates = exported_macros
            .iter()
            .map(|(&krate, exp)| (krate, CrateSet::from_ids(exp.crates.clone())))
            .collect();
        let resolver = Self {
            graph,
            wide,
            declared,
            members,
            member_owners,
            by_name,
            traits: trait_index(graph),
            named,
            globs,
            visible_code,
            visible_doc,
            extern_code,
            extern_doc,
            crate_alias_names,
            crate_names: graph
                .crates
                .iter()
                .flat_map(|krate| krate.externs.iter().map(|name| name.name.as_str()))
                .collect(),
            renames: renames(graph),
            expansion,
            expansion_crates,
            exported_macros,
            caller_crates,
            empty_crates: CrateSet::default(),
            memo: RefCell::new(FxHashMap::default()),
            glob_memo: RefCell::new(FxHashMap::default()),
            lookup_memo: RefCell::new(vec![FxHashMap::default(); graph.modules.len()]),
            seen_memo: RefCell::new(vec![FxHashMap::default(); graph.modules.len()]),
            active: RefCell::new(FxHashSet::default()),
            import_cut: Cell::new(false),
            expanded: RefCell::new(Vec::new()),
            origin_memo: RefCell::new(FxHashMap::default()),
            origin_active: RefCell::new(FxHashSet::default()),
            origin_cut: Cell::new(false),
        };
        resolver.settle_globs();
        resolver
    }

    /// Resolves the path of each glob import before the first lookup.
    ///
    /// The path of a glob import can start with a name that only a glob walk
    /// finds, for example `use wasm_bindgen::prelude::*` next to `use
    /// super::*`. Each round resolves every glob path once, and a glob walk in
    /// the round reads the sources of the previous round. A walk therefore
    /// never resolves a second glob path inside itself, so the cost of a round
    /// does not grow with the length of a chain of glob imports. The rounds
    /// stop when no sources change.
    fn settle_globs(&self) {
        let globs: Vec<usize> = self.globs.iter().flatten().copied().collect();
        if globs.is_empty() {
            return;
        }
        for _ in 0..MAX_SETTLE_ROUNDS {
            let mut next = FxHashMap::default();
            for &index in &globs {
                let import = &self.graph.imports[index];
                let (sources, _, _) = self.resolve_path(
                    import.krate,
                    import.module,
                    &import.path,
                    import.global,
                    false,
                );
                next.insert(index, Rc::from(sources));
            }
            self.memo.borrow_mut().clear();
            for found in self.lookup_memo.borrow_mut().iter_mut() {
                found.clear();
            }
            let stable = *self.glob_memo.borrow() == next;
            *self.glob_memo.borrow_mut() = next;
            if stable {
                return;
            }
        }
    }

    /// The credits of every import and every reference of the graph.
    pub fn credits(&self) -> Credits {
        let mut credits = Credits::default();
        for index in 0..self.graph.imports.len() {
            self.credit_import(&mut credits, index);
        }
        for index in 0..self.graph.refs.len() {
            self.credit_ref_at(&mut credits, index);
        }
        credits
    }

    /// The credits of the selected imports and references of the graph.
    pub fn credits_for(&self, imports: &[usize], refs: &[usize]) -> Credits {
        let mut credits = Credits::default();
        for &index in imports {
            self.credit_import(&mut credits, index);
        }
        for &index in refs {
            self.credit_ref_at(&mut credits, index);
        }
        credits
    }

    fn credit_import(&self, credits: &mut Credits, index: usize) {
        let import = &self.graph.imports[index];
        let base = Credit {
            item: 0,
            krate: import.krate,
            module: import.module,
            owner: None,
            class: Class::Exact,
            origin: Origin::Body,
            import: true,
            test_only: false,
            under_cfg: false,
            source: Source::Import(index),
            outside: false,
        };
        if import.binding == Binding::Glob {
            let (targets, class, trail) = self.resolve_path(
                import.krate,
                import.module,
                &import.path,
                import.global,
                false,
            );
            self.push_targets(&mut credits.direct, base, class, &targets, &trail);
            if class != Class::Exact || trail.missed {
                self.credit_import_name(credits, base, &import.path);
            }
            return;
        }
        let targets = self.import_targets(index);
        let (_, class, trail) = self.resolve_path(
            import.krate,
            import.module,
            &import.path,
            import.global,
            false,
        );
        self.push_targets(&mut credits.direct, base, class, &targets, &trail);
        let own = import.item.map(Target::Item);
        if targets.iter().all(|target| Some(*target) == own) || trail.missed {
            self.credit_import_name(credits, base, &import.path);
        }
    }

    fn credit_ref_at(&self, credits: &mut Credits, index: usize) {
        let reference = &self.graph.refs[index];
        let base = Credit {
            item: 0,
            krate: reference.krate,
            module: reference.module,
            owner: reference.owner,
            class: Class::Exact,
            origin: reference.origin,
            import: false,
            test_only: reference.test_only,
            under_cfg: reference.under_cfg,
            source: Source::Ref(index),
            outside: false,
        };
        self.credit_ref(credits, base, &reference.kind);
    }

    /// The credit of an import that does not resolve: each item with the last
    /// name of its path can be the one.
    fn credit_import_name(&self, credits: &mut Credits, base: Credit, path: &[String]) {
        if let Some(last) = path.last() {
            self.credit_names(credits, base, last, Class::Fallback, NameFilter::NotMember);
        }
    }

    /// The items and the modules that a named import resolves to, without the
    /// item of the import itself.
    pub fn import_items(&self, index: usize) -> (Vec<ItemId>, Vec<ModuleId>) {
        let own = self.graph.imports[index].item;
        let mut items = Vec::new();
        let mut modules = Vec::new();
        for &target in self.import_targets(index).iter() {
            match target {
                Target::Item(item) if Some(item) != own => {
                    items.push(item);
                    modules.extend(self.graph.items[item].child_module);
                }
                Target::Module(module) => modules.push(module),
                _ => {}
            }
        }
        (items, modules)
    }

    /// The modules and the enums that a glob import reads.
    pub fn glob_sources(&self, index: usize) -> (Vec<ModuleId>, Vec<ItemId>) {
        let import = &self.graph.imports[index];
        let (targets, _, _) = self.resolve_path(
            import.krate,
            import.module,
            &import.path,
            import.global,
            false,
        );
        let mut modules = Vec::new();
        let mut items = Vec::new();
        for target in targets {
            match (self.module_of(target), target) {
                (Some(module), _) => modules.push(module),
                (None, Target::Item(item)) => items.push(item),
                _ => {}
            }
        }
        (modules, items)
    }

    /// Resolves a path from `module`, for the item rules of `boundaries`.
    pub fn resolve(
        &self,
        krate: CrateId,
        module: ModuleId,
        segments: &[String],
        global: bool,
    ) -> PathResolution {
        let guessed = segments
            .first()
            .is_some_and(|first| self.start(krate, module, first, global, false).is_empty());
        let (targets, class, trail) = self.resolve_path(krate, module, segments, global, false);
        let mut found = PathResolution {
            through: trail.items,
            exact: class == Class::Exact,
            guessed,
            ..PathResolution::default()
        };
        for target in targets {
            match target {
                Target::Item(item) => found.items.push(item),
                Target::Module(module) => found.modules.push(module),
                Target::Outside => {}
            }
        }
        found
    }

    /// Resolves the path of the import at `index`, with the path rule of its
    /// edition.
    pub fn resolve_import(&self, index: usize) -> PathResolution {
        let import = &self.graph.imports[index];
        let path = self.edition_path(import.krate, import.global, &import.path);
        self.resolve(import.krate, import.module, &path, import.global)
    }

    /// The type that an `impl` block is for, when its self path resolves to
    /// one item. The resolver keys a member by the last name of the type, so
    /// this check tells two types with one name apart.
    pub fn impl_self(&self, item: ItemId) -> Option<ItemId> {
        let entry = &self.graph.items[item];
        let path = entry.impl_self.as_ref()?;
        let found = self.resolve(entry.krate, entry.module, path, false);
        match (found.exact, found.items.as_slice()) {
            (true, [one]) => Some(*one),
            _ => None,
        }
    }

    fn credit_ref(&self, credits: &mut Credits, base: Credit, kind: &RefKind) {
        match kind {
            RefKind::Path { segments, global } => {
                self.credit_path(credits, base, segments, *global);
                if let [prefix @ .., last] = segments.as_slice()
                    && !prefix.is_empty()
                    && self.traits.contains_key(last.as_str())
                    && !self.names_module(base, prefix, *global)
                {
                    self.credit_traits(credits, base, last);
                }
            }
            RefKind::Method(name) => {
                self.credit_traits(credits, base, name);
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Method);
            }
            RefKind::Field(name) => {
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Field);
            }
            RefKind::RecordField {
                segments,
                global,
                field,
            } => self.credit_record_field(credits, base, segments, *global, field),
            RefKind::Member(name) => {
                self.credit_traits(credits, base, name);
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Member);
            }
            RefKind::Macro(name) => {
                self.credit_names(credits, base, name, Class::Exact, NameFilter::Macro);
            }
            // The import of the attribute gives the credit.
            RefKind::Attribute(_) => {}
        }
    }

    /// True when a path names only modules of the workspace. A name in a module
    /// is no member of a trait.
    fn names_module(&self, base: Credit, segments: &[String], global: bool) -> bool {
        let doc = base.origin == Origin::Doc;
        let (targets, class, _) = self.resolve_path(base.krate, base.module, segments, global, doc);
        class == Class::Exact
            && !targets.is_empty()
            && targets
                .iter()
                .all(|target| self.module_of(*target).is_some())
    }

    /// The credits of the traits that declare the member `name` and are in
    /// scope at the code. A use of a trait member needs the trait in scope, and
    /// a glob import can bring it there without its name. The graph does not
    /// know the scope of a documentation test and of the code of an included
    /// file, so each trait of the crates that this code can use counts.
    fn credit_traits(&self, credits: &mut Credits, base: Credit, name: &str) {
        let Some(traits) = self.traits.get(name) else {
            return;
        };
        let doc = base.origin == Origin::Doc;
        let included = matches!(base.source, Source::Ref(index) if self.graph.refs[index].included);
        let module = (!doc && !included).then_some(base.module);
        let scope = if doc { Scope::Doc } else { Scope::Code };
        let key = (NameFilter::Trait { module }, base.krate, scope);
        let group = credits.group(key, name, || {
            let visible = self.scope_crates(base.krate, scope);
            traits
                .iter()
                .copied()
                .filter(|&item| {
                    let entry = &self.graph.items[item];
                    module.map_or_else(
                        || visible.contains(entry.krate),
                        |module| {
                            self.lookup(module, &entry.name)
                                .contains(&Target::Item(item))
                        },
                    )
                })
                .collect()
        });
        if credits.groups[group].is_empty() {
            return;
        }
        let untyped = Credit {
            class: Class::Untyped,
            ..base
        };
        credits.sites.push(Site {
            group,
            credit: untyped,
        });
        let Some(module) = module else {
            return;
        };
        // A glob import leaves out a trait that its module cannot see, so the
        // trait must be visible in each module between the code and the trait.
        credits.push_trait_through_sites(
            group,
            untyped,
            |found| {
                let mut between: BTreeMap<ModuleId, Vec<ItemId>> = BTreeMap::new();
                for &item in found {
                    for &(seen, through) in self.seen(module, &self.graph.items[item].name).iter() {
                        if seen == item && through != module {
                            between.entry(through).or_default().push(item);
                        }
                    }
                }
                between.into_iter().collect()
            },
            |through| {
                (
                    NameFilter::TraitThrough { module, through },
                    base.krate,
                    scope,
                )
            },
            name,
        );
    }

    /// True when `item` can be matched by a bare identifier pattern: a
    /// constant, a unit struct or a unit variant.
    pub fn is_pattern_item(&self, item: ItemId) -> bool {
        let entry = &self.graph.items[item];
        match entry.kind {
            ItemKind::Const => true,
            ItemKind::Struct | ItemKind::Variant if !entry.flags.record => !self
                .members
                .get(&(entry.krate, entry.name.as_str()))
                .into_iter()
                .flatten()
                .any(|&member| {
                    let candidate = &self.graph.items[member];
                    candidate.kind == ItemKind::Field && candidate.parent == Some(item)
                }),
            _ => false,
        }
    }

    /// The credits of a path in code.
    fn credit_path(&self, credits: &mut Credits, base: Credit, segments: &[String], global: bool) {
        if base.origin == Origin::Pattern {
            self.credit_pattern(credits, base, segments);
            return;
        }
        let untyped_origin = matches!(
            base.origin,
            Origin::Macro | Origin::PublicMacro | Origin::Attr | Origin::Doc
        );
        let doc = base.origin == Origin::Doc;
        if untyped_origin && segments.len() == 1 {
            // A bare name cannot name a field or a method. A `Member`
            // reference covers the names that can.
            self.credit_constructors(
                credits,
                base,
                &segments[0],
                Class::Untyped,
                NameFilter::NotMember,
            );
            return;
        }
        let (targets, class, trail) =
            self.resolve_path(base.krate, base.module, segments, global, doc);
        self.credit_callers(credits, base, segments, global, &targets);
        let class = if untyped_origin && class == Class::Fallback {
            Class::Untyped
        } else {
            class
        };
        self.push_targets(&mut credits.direct, base, class, &targets, &trail);
        if base.origin != Origin::Signature {
            self.credit_tuple_fields(&mut credits.direct, base, class, &targets);
        }
        // A path that did not resolve to its end, for example through a
        // type alias or a failed branch of a wide lookup, can name any item
        // with its last name.
        if (class != Class::Exact || trail.missed)
            && let Some(last) = segments.last()
        {
            // A path names no field. A one-name path names no method.
            let single = segments.len() == 1;
            let fallback = if untyped_origin {
                Class::Untyped
            } else {
                Class::Fallback
            };
            self.credit_constructors(
                credits,
                base,
                last,
                fallback,
                NameFilter::PathEnd { single },
            );
        }
    }

    /// Credits each item called `name`, or with a name behind the alias `name`.
    /// The name can be a constructor, so the tuple fields of each item get credit
    /// too.
    fn credit_constructors(
        &self,
        credits: &mut Credits,
        base: Credit,
        name: &str,
        class: Class,
        filter: NameFilter,
    ) {
        for real in self.real_names(name) {
            self.credit_names(credits, base, real, class, filter);
            if base.origin != Origin::Signature {
                self.credit_names(credits, base, real, class, NameFilter::TupleField);
            }
        }
    }

    /// The credits of a bare identifier in a pattern. When the name is in
    /// scope as a constant, a unit struct or a unit variant, it credits that
    /// item. Otherwise it is a local binding and gives no credit.
    fn credit_pattern(&self, credits: &mut Credits, base: Credit, segments: &[String]) {
        let [name] = segments else {
            return;
        };
        let targets = self.lookup(base.module, name);
        if targets.is_empty() {
            let included =
                matches!(base.source, Source::Ref(index) if self.graph.refs[index].included);
            if included {
                self.credit_names(credits, base, name, Class::Fallback, NameFilter::Pattern);
            }
            return;
        }
        let has_pattern = targets
            .iter()
            .any(|target| matches!(target, Target::Item(item) if self.is_pattern_item(*item)));
        let has_outside = targets.contains(&Target::Outside);
        let has_other_known = targets.iter().any(|target| match target {
            Target::Item(item) => {
                self.graph.items[*item].kind != ItemKind::Use && !self.is_pattern_item(*item)
            }
            Target::Module(_) => true,
            Target::Outside => false,
        });
        let keep_use = has_pattern || (has_outside && !has_other_known);
        let kept: Vec<ItemId> = targets
            .iter()
            .filter_map(|target| match target {
                Target::Item(item)
                    if self.is_pattern_item(*item)
                        || (keep_use && self.graph.items[*item].kind == ItemKind::Use) =>
                {
                    Some(*item)
                }
                _ => None,
            })
            .collect();
        if kept.is_empty() {
            return;
        }
        let base = Credit {
            outside: has_outside,
            ..base
        };
        for &item in &kept {
            credits.direct.push(Credit {
                item,
                class: Class::Exact,
                ..base
            });
        }
        for &(item, module) in self.seen(base.module, name).iter() {
            if module != base.module && kept.contains(&item) {
                credits.direct.push(Credit {
                    item,
                    module,
                    class: Class::Exact,
                    ..base
                });
            }
        }
    }

    /// The credits of a path in the crates that can call the macro with the path: a
    /// proc-macro whose output has it, or an exported macro whose body has it. For an
    /// exported macro, only a path that its own crate does not know needs them.
    fn credit_callers(
        &self,
        credits: &mut Credits,
        base: Credit,
        segments: &[String],
        global: bool,
        targets: &[Target],
    ) {
        let output = (segments.len() > 1 && self.in_proc_macro_tokens(base))
            .then(|| self.expansion.get(&base.krate))
            .flatten();
        let body = (targets == [Target::Outside])
            .then(|| self.macro_callers(base))
            .flatten();
        for expansion in output.into_iter().chain(body) {
            self.credit_expansion_path(credits, base, expansion, segments, global);
        }
    }

    /// The credits of a path in the output tokens of a proc-macro crate or
    /// of a helper crate, or in the body of an exported macro. The path resolves
    /// in the crate that calls the macro, so the resolver resolves it from the
    /// root module of each caller. When it does not resolve in each caller, for
    /// example because the output is in a module with other imports, each name of
    /// the path can name an item: the type and the function of `a::Thing::new`.
    fn credit_expansion_path(
        &self,
        credits: &mut Credits,
        base: Credit,
        expansion: &Expansion,
        segments: &[String],
        global: bool,
    ) {
        let mut unresolved = expansion.callers.is_empty();
        for &caller in &expansion.callers {
            let root = self.graph.crates[caller].root_module;
            let (targets, class, trail) = self.resolve_path(caller, root, segments, global, false);
            unresolved |= class != Class::Exact || trail.missed;
            if class != Class::Exact {
                continue;
            }
            self.push_targets(&mut credits.direct, base, Class::Untyped, &targets, &trail);
            self.credit_tuple_fields(&mut credits.direct, base, Class::Untyped, &targets);
        }
        if !unresolved {
            return;
        }
        let Some((last, rest)) = segments.split_last() else {
            return;
        };
        for segment in rest {
            self.credit_names(
                credits,
                base,
                segment,
                Class::Untyped,
                NameFilter::NotMember,
            );
        }
        self.credit_constructors(
            credits,
            base,
            last,
            Class::Untyped,
            NameFilter::PathEnd { single: false },
        );
    }

    /// The credits of a field in a struct expression or a struct pattern.
    fn credit_record_field(
        &self,
        credits: &mut Credits,
        base: Credit,
        segments: &[String],
        global: bool,
        field: &str,
    ) {
        if self.in_proc_macro_tokens(base) {
            // The struct path resolves in the crate that calls the macro, so
            // any field with the name in the crates of the output can be the
            // one.
            self.credit_unknown_field(credits, base, segments, field);
            return;
        }
        let doc = base.origin == Origin::Doc;

        let (targets, class, trail) =
            self.resolve_path(base.krate, base.module, segments, global, doc);
        let fields: Vec<ItemId> = targets
            .iter()
            .filter_map(|target| match target {
                Target::Item(item) => Some(*item),
                _ => None,
            })
            .flat_map(|item| self.fields_of(item, field))
            .collect();
        let outside =
            !targets.is_empty() && targets.iter().all(|target| *target == Target::Outside);
        if !fields.is_empty() {
            for item in fields {
                credits.direct.push(Credit {
                    item,
                    class,
                    ..base
                });
            }
            if trail.missed {
                self.credit_unknown_field(credits, base, segments, field);
            }
        } else if !outside || self.macro_callers(base).is_some() {
            // The struct is unknown, so any field with the name can be
            // the one.
            self.credit_unknown_field(credits, base, segments, field);
        }
    }

    /// The credits of a field when the graph does not know the struct: each field with
    /// the name can be the one. A base credits each field of each struct with the last
    /// name of the path, or with a name behind that alias.
    fn credit_unknown_field(
        &self,
        credits: &mut Credits,
        base: Credit,
        segments: &[String],
        field: &str,
    ) {
        if field != ALL_FIELDS {
            self.credit_names(credits, base, field, Class::Untyped, NameFilter::Field);
            return;
        }
        let Some(last) = segments.last() else {
            return;
        };
        for name in self.real_names(last) {
            self.credit_names(credits, base, name, Class::Untyped, NameFilter::SpreadField);
        }
    }

    fn fields_of(&self, item: ItemId, field: &str) -> Vec<ItemId> {
        let graph = self.graph;
        let owner = &graph.items[item];
        let key = (owner.krate, owner.name.as_str());
        self.members
            .get(&key)
            .into_iter()
            .flatten()
            .copied()
            .filter(|id| {
                let candidate = &graph.items[*id];
                candidate.kind == ItemKind::Field
                    && (candidate.name == field || field == ALL_FIELDS)
                    && candidate.parent == Some(item)
            })
            .collect()
    }

    /// The fields of a tuple struct or a tuple variant.
    fn tuple_fields(&self, item: ItemId) -> Vec<ItemId> {
        let kind = self.graph.items[item].kind;
        if !matches!(kind, ItemKind::Struct | ItemKind::Variant) {
            return Vec::new();
        }
        let mut fields = self.fields_of(item, ALL_FIELDS);
        fields.retain(|&field| {
            let name = &self.graph.items[field].name;
            name.bytes().all(|byte| byte.is_ascii_digit())
        });
        fields
    }

    /// A call or a pattern of a tuple struct or a tuple variant, `Wrapper(x)`,
    /// needs each tuple field to be visible here.
    fn credit_tuple_fields(
        &self,
        credits: &mut Vec<Credit>,
        base: Credit,
        class: Class,
        targets: &[Target],
    ) {
        for target in targets {
            let Target::Item(item) = *target else {
                continue;
            };
            for field in self.tuple_fields(item) {
                credits.push(Credit {
                    item: field,
                    class,
                    ..base
                });
            }
        }
    }

    /// Credits each item called `name` in the crate of `base` and in the
    /// crates that it can use. The items form one group for each name, filter
    /// and crate, and the site refers to its group.
    fn credit_names(
        &self,
        credits: &mut Credits,
        base: Credit,
        name: &str,
        class: Class,
        filter: NameFilter,
    ) {
        let Some(items) = self.by_name.get(name) else {
            return;
        };
        let scope = self.scope(base, class);
        let group = credits.group((filter, base.krate, scope), name, || {
            let visible = self.scope_crates(base.krate, scope);
            let items = items
                .iter()
                .copied()
                .filter(|&item| visible.contains(self.graph.items[item].krate));
            match filter {
                NameFilter::TupleField => items.flat_map(|item| self.tuple_fields(item)).collect(),
                NameFilter::SpreadField => items
                    .flat_map(|item| self.fields_of(item, ALL_FIELDS))
                    .collect(),
                NameFilter::Pattern => items.filter(|&item| self.is_pattern_item(item)).collect(),
                _ => items
                    .filter(|&item| filter.keeps(self.graph.items[item].kind))
                    .collect(),
            }
        });
        if credits.groups[group].is_empty() {
            return;
        }
        credits.sites.push(Site {
            group,
            credit: Credit { class, ..base },
        });
    }

    /// The crates visible to `krate` in code or in doc tests.
    fn visible(&self, krate: CrateId, doc: bool) -> &CrateSet {
        if doc {
            &self.visible_doc[krate]
        } else {
            &self.visible_code[krate]
        }
    }

    /// The crates where the items of a name credit from code in `krate` can
    /// be.
    fn scope_crates(&self, krate: CrateId, scope: Scope) -> &CrateSet {
        match scope {
            Scope::Code => &self.visible_code[krate],
            Scope::Doc => &self.visible_doc[krate],
            Scope::Expansion => self
                .expansion_crates
                .get(&krate)
                .unwrap_or(&self.empty_crates),
            Scope::Callers => self.caller_crates.get(&krate).unwrap_or(&self.empty_crates),
        }
    }

    /// The scope of a name credit. Only an untyped credit from the macro
    /// tokens of a proc-macro crate or of a helper crate gets the crates of
    /// the macro output. The body of an exported macro is code of each crate
    /// that can call the macro.
    fn scope(&self, base: Credit, class: Class) -> Scope {
        if base.origin == Origin::Doc {
            Scope::Doc
        } else if class == Class::Untyped && self.in_proc_macro_tokens(base) {
            Scope::Expansion
        } else if self.macro_callers(base).is_some() {
            Scope::Callers
        } else {
            Scope::Code
        }
    }

    /// True for a name in the output tokens of a proc-macro crate or of a
    /// helper crate: the tokens of an output macro such as `quote!`. The
    /// tokens of other macros, for example `vec!`, and a `#name` variable are
    /// code of the crate itself. The tests of the crate do not run the macro
    /// in a caller, so their tokens are also code of the crate.
    fn in_proc_macro_tokens(&self, base: Credit) -> bool {
        let Source::Ref(index) = base.source else {
            return false;
        };
        let reference = &self.graph.refs[index];
        reference.output && !reference.test_only && self.expansion.contains_key(&base.krate)
    }

    /// The crates that can call the exported macro whose body has the code, or
    /// `None` for other code.
    fn macro_callers(&self, base: Credit) -> Option<&Expansion> {
        let in_tokens = matches!(base.origin, Origin::Macro | Origin::PublicMacro);
        let exported = in_tokens && self.graph.items[base.owner?].flags.macro_export;
        exported
            .then(|| self.exported_macros.get(&base.krate))
            .flatten()
    }

    fn externs(&self, krate: CrateId, doc: bool) -> &'g [Extern] {
        let entry = &self.graph.crates[krate];
        if doc {
            &entry.doc_externs
        } else {
            &entry.externs
        }
    }

    /// Resolves a path. Returns the targets, how sure the result is, and the
    /// items that the path goes through: modules, re-exports and types.
    fn resolve_path<'a>(
        &self,
        krate: CrateId,
        module: ModuleId,
        segments: &'a [String],
        global: bool,
        doc: bool,
    ) -> (Vec<Target>, Class, Trail<'a>) {
        let mut trail = Trail::default();
        let Some((first, rest)) = segments.split_first() else {
            return (Vec::new(), Class::Fallback, trail);
        };
        if !global && !doc {
            trail.lookups.push((module, first));
        }
        let start = self.start(krate, module, first, global, doc);
        let (mut current, class, rest) = if start.is_empty() {
            self.guess(krate, first, rest, doc)
        } else {
            (start, Class::Exact, rest)
        };
        for segment in rest {
            if current.iter().all(|target| *target == Target::Outside) {
                self.add_hidden_macro_members(krate, segments, doc, &trail, &mut current);
                return (current, Class::Exact, trail);
            }
            let next = self.step_all(&current, segment, &mut trail);
            if next.is_empty() {
                return (current, Class::Fallback, trail);
            }
            current = next;
        }
        self.add_hidden_macro_members(krate, segments, doc, &trail, &mut current);
        (current, class, trail)
    }

    /// In wide mode, a name that only a macro-token import brings into a module
    /// can also be a type in the tokens of another branch of the macro, whose
    /// `impl` block has members in the graph.
    fn add_hidden_macro_members(
        &self,
        krate: CrateId,
        segments: &[String],
        doc: bool,
        trail: &Trail<'_>,
        current: &mut Vec<Target>,
    ) {
        if !self.wide {
            return;
        }
        let Some((member, prefix)) = segments.split_last() else {
            return;
        };
        let Some(owner) = prefix.last() else {
            return;
        };
        let macro_only = trail
            .lookups
            .iter()
            .any(|&(module, name)| name == owner.as_str() && self.macro_only_name(module, name));
        if !macro_only {
            return;
        }
        let names = self.real_names(owner);
        let extra = self.members_of_hidden_type(krate, &names, member, doc);
        if extra.is_empty() {
            return;
        }
        current.extend(extra);
        current.sort_unstable();
        current.dedup();
    }

    /// True when `name` in `module` has no declared item and no import outside
    /// macro tokens, and at least one import in macro tokens can supply it.
    fn macro_only_name(&self, module: ModuleId, name: &str) -> bool {
        if self.declared[module].contains_key(name) {
            return false;
        }
        let named = self.named.get(&(module, name));
        if named.is_some_and(|list| {
            list.iter()
                .any(|&index| self.graph.imports[index].scope != ImportScope::Macro)
        }) {
            return false;
        }
        named.is_some_and(|list| !list.is_empty())
            || self.globs[module]
                .iter()
                .any(|&index| self.graph.imports[index].scope == ImportScope::Macro)
    }

    /// The targets of a path whose first name is not in scope, how sure they
    /// are, and the segments after them.
    fn guess<'a>(
        &self,
        krate: CrateId,
        first: &str,
        rest: &'a [String],
        doc: bool,
    ) -> (Vec<Target>, Class, &'a [String]) {
        let Some((second, after)) = rest.split_first() else {
            return (Vec::new(), Class::Fallback, rest);
        };
        let names = self.real_names(first);
        let types: Vec<Target> = names
            .iter()
            .flat_map(|name| self.types_named(krate, name, doc))
            .collect();
        if !types.is_empty() {
            return (types, Class::Fallback, rest);
        }
        let members = self.members_of_hidden_type(krate, &names, second, doc);
        if !members.is_empty() {
            return (members, Class::Exact, after);
        }
        // No visible crate has a type or a module with the name, so the path
        // names something outside the workspace, such as `String::new`.
        (vec![Target::Outside], Class::Exact, &[])
    }

    /// The sorted targets of one segment after each current target. Records
    /// the items that the path goes through.
    fn step_all<'a>(
        &self,
        current: &[Target],
        segment: &'a str,
        trail: &mut Trail<'a>,
    ) -> Vec<Target> {
        let mut next = Vec::new();
        for target in current {
            match target {
                // A function or another value can share the name of a module
                // or a type, but no path goes through it.
                Target::Item(item)
                    if Namespace::Type.holds(&self.graph.items[*item]) == Some(false) => {}
                Target::Item(item) => trail.items.push(*item),
                Target::Module(module) => {
                    trail.items.extend(self.graph.modules[*module].item);
                }
                Target::Outside => {}
            }
            if let Some(module) = self.module_of(*target) {
                trail.lookups.push((module, segment));
            }
            let stepped = self.step(*target, segment);
            if self.wide && stepped.is_empty() && self.can_step(*target) {
                trail.missed = true;
            }
            next.extend(stepped);
        }
        next.sort_unstable();
        next.dedup();
        next
    }

    /// True when `target` is a module or a type that a path segment can step
    /// through.
    fn can_step(&self, target: Target) -> bool {
        if self.module_of(target).is_some() {
            return true;
        }
        let Target::Item(item) = target else {
            return false;
        };
        matches!(
            self.graph.items[item].kind,
            ItemKind::Struct
                | ItemKind::Enum
                | ItemKind::Union
                | ItemKind::Trait
                | ItemKind::TypeAlias
        )
    }

    /// `name` and each name that it stands for through an import with `as`.
    fn real_names<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        let mut names = vec![name];
        let mut index = 0;
        while let Some(renames) = names.get(index).map(|name| self.renames.get(name)) {
            for &real in renames.into_iter().flatten() {
                if !names.contains(&real) {
                    names.push(real);
                }
            }
            index += 1;
        }
        names
    }

    /// The members called `member` in the inherent `impl` blocks of a type
    /// called `name` that has no item, for example a type in the tokens of
    /// `bitflags!`. Such a block can only be for a type of its own crate. An
    /// import can give the type another name.
    fn members_of_hidden_type(
        &self,
        krate: CrateId,
        names: &[&str],
        member: &str,
        doc: bool,
    ) -> Vec<Target> {
        if !names.iter().any(|name| self.member_owners.contains(name)) {
            return Vec::new();
        }
        self.visible(krate, doc)
            .iter()
            .copied()
            .flat_map(|visible| names.iter().map(move |&name| (visible, name)))
            .filter_map(|key| self.members.get(&key))
            .flatten()
            .filter(|&&item| {
                let entry = &self.graph.items[item];
                entry.name == member
                    && entry.parent.is_some_and(|parent| {
                        let block = &self.graph.items[parent];
                        block.kind == ItemKind::Impl && !block.impl_trait
                    })
            })
            .map(|&item| Target::Item(item))
            .collect()
    }

    /// The items that `name` gives in `module` through an import, each with
    /// the module of that import: `module` or a module that a chain of glob
    /// imports goes through. The item must be visible in each of them, because
    /// a glob import leaves out an item that it cannot see.
    fn seen_through(&self, module: ModuleId, name: &str) -> Seen {
        let mut seen = Vec::new();
        let mut modules = vec![module];
        let mut index = 0;
        while let Some(&current) = modules.get(index) {
            index += 1;
            let found = self.lookup(current, name);
            seen.extend(found.iter().filter_map(|target| match target {
                Target::Item(item) if self.graph.items[*item].module != current => {
                    Some((*item, current))
                }
                _ => None,
            }));
            let names = self.explicit(current, name);
            for &glob in &self.globs[current] {
                // An explicit name hides a glob import only in its own namespace.
                let hidden = |target: &Target| {
                    names
                        .iter()
                        .any(|(name, targets)| targets.contains(target) && self.hides(*name, glob))
                };
                if found.iter().all(hidden) {
                    continue;
                }
                for &source in self.glob_targets(glob).iter() {
                    modules.extend(
                        self.module_of(source)
                            .filter(|source| !modules.contains(source)),
                    );
                }
            }
        }
        Rc::from(seen)
    }

    /// [`Resolver::seen_through`], which runs one time for each module and name.
    fn seen(&self, module: ModuleId, name: &str) -> Seen {
        if let Some(seen) = self.seen_memo.borrow()[module].get(name) {
            return Rc::clone(seen);
        }
        let seen = self.seen_through(module, name);
        self.seen_memo.borrow_mut()[module].insert(name.to_owned(), Rc::clone(&seen));
        seen
    }

    /// Adds the credits of a path: its targets, the items that it goes through
    /// and the items that it finds through an import.
    fn push_targets(
        &self,
        credits: &mut Vec<Credit>,
        base: Credit,
        class: Class,
        targets: &[Target],
        trail: &Trail<'_>,
    ) {
        let base = Credit {
            outside: targets.contains(&Target::Outside),
            ..base
        };
        let named = targets.iter().filter_map(|target| match target {
            Target::Item(item) => Some(*item),
            Target::Module(module) => self.graph.modules[*module].item,
            Target::Outside => None,
        });
        credits.extend(named.map(|item| Credit {
            item,
            class,
            ..base
        }));
        let through = Credit {
            class: Class::Exact,
            ..base
        };
        credits.extend(trail.items.iter().map(|&item| Credit { item, ..through }));
        for &(module, name) in &trail.lookups {
            for &(item, module) in self.seen(module, name).iter() {
                // The path itself gives the credit from its own module.
                if module != base.module {
                    credits.push(Credit {
                        item,
                        module,
                        ..through
                    });
                }
            }
        }
    }

    /// The types and modules called `name` in the visible crates.
    fn types_named(&self, krate: CrateId, name: &str, doc: bool) -> Vec<Target> {
        let Some(items) = self.by_name.get(name) else {
            return Vec::new();
        };
        let visible = self.visible(krate, doc);
        items
            .iter()
            .filter(|&&item| {
                let entry = &self.graph.items[item];
                entry.parent.is_none()
                    && visible.contains(entry.krate)
                    && matches!(
                        entry.kind,
                        ItemKind::Module
                            | ItemKind::Struct
                            | ItemKind::Enum
                            | ItemKind::Union
                            | ItemKind::Trait
                            | ItemKind::TypeAlias
                    )
            })
            .map(|&item| Target::Item(item))
            .collect()
    }

    fn start(
        &self,
        krate: CrateId,
        module: ModuleId,
        first: &str,
        global: bool,
        doc: bool,
    ) -> Vec<Target> {
        if global {
            return self.extern_targets(krate, first, doc);
        }
        match first {
            "crate" if !doc => return vec![Target::Module(self.graph.crates[krate].root_module)],
            "self" if !doc => return vec![Target::Module(module)],
            "super" if !doc => {
                return self.graph.modules[module]
                    .parent
                    .map(Target::Module)
                    .into_iter()
                    .collect();
            }
            _ => {}
        }
        if !doc {
            let local = self.lookup(module, first);
            if !local.is_empty() {
                if !self.wide {
                    return local.to_vec();
                }
                // Where the local name is not in scope, the name is the crate.
                let has_extern = self.extern_code[krate].contains_key(first)
                    || (!self.crate_alias_names[krate].is_empty()
                        && self.crate_alias_names[krate].contains(first));
                if !has_extern {
                    return local.to_vec();
                }
                let mut combined = local.to_vec();
                let crates = self.extern_targets(krate, first, doc);
                combined.extend(crates.iter().filter(|&&found| found != Target::Outside));
                combined.sort_unstable();
                combined.dedup();
                return combined;
            }
        }
        self.extern_targets(krate, first, doc)
    }

    fn extern_targets(&self, krate: CrateId, name: &str, doc: bool) -> Vec<Target> {
        let indexed = if doc {
            &self.extern_doc[krate]
        } else {
            &self.extern_code[krate]
        };
        if let Some(found) = indexed.get(name) {
            return found.to_vec();
        }
        if !doc
            && !self.crate_alias_names[krate].is_empty()
            && self.crate_alias_names[krate].contains(name)
        {
            let found = self.crate_aliases(krate, name);
            if !found.is_empty() {
                return found;
            }
        }
        if OUTSIDE_ROOTS.contains(&name) {
            return vec![Target::Outside];
        }
        Vec::new()
    }

    /// The targets of an `extern crate name as alias;` item in the root module
    /// of the crate. A documentation test is another crate, so it cannot use
    /// the alias.
    fn crate_aliases(&self, krate: CrateId, alias: &str) -> Vec<Target> {
        let root = self.graph.crates[krate].root_module;
        self.named
            .get(&(root, alias))
            .into_iter()
            .flatten()
            .filter(|&&index| self.graph.imports[index].scope == ImportScope::Crate)
            .flat_map(|&index| self.import_targets(index).to_vec())
            .collect()
    }

    fn module_of(&self, target: Target) -> Option<ModuleId> {
        match target {
            Target::Module(module) => Some(module),
            Target::Item(item) => self.graph.items[item].child_module,
            Target::Outside => None,
        }
    }

    /// The targets of `segment` after `target`.
    fn step(&self, target: Target, segment: &str) -> Vec<Target> {
        if let Some(module) = self.module_of(target) {
            return match segment {
                "super" => self.graph.modules[module]
                    .parent
                    .map(Target::Module)
                    .into_iter()
                    .collect(),
                "self" => vec![Target::Module(module)],
                _ => self.lookup(module, segment).to_vec(),
            };
        }
        let Target::Item(item) = target else {
            return vec![Target::Outside];
        };
        let owner = &self.graph.items[item];
        if !matches!(
            owner.kind,
            ItemKind::Struct
                | ItemKind::Enum
                | ItemKind::Union
                | ItemKind::Trait
                | ItemKind::TypeAlias
        ) {
            return Vec::new();
        }
        self.members
            .get(&(owner.krate, owner.name.as_str()))
            .into_iter()
            .flatten()
            .filter(|id| self.graph.items[**id].name == segment)
            .map(|id| Target::Item(*id))
            .collect()
    }

    /// The targets of `name` in the scope of `module`, in each namespace. The
    /// result of a call with no glob in progress is kept, because a glob cycle
    /// can cut a result short.
    fn lookup(&self, module: ModuleId, name: &str) -> Rc<[Target]> {
        if let Some(found) = self.lookup_memo.borrow()[module].get(name) {
            return Rc::clone(found);
        }
        let mut walks: Vec<Vec<Target>> = Vec::new();
        for space in self.namespaces(name) {
            self.expanded.borrow_mut().push(FxHashMap::default());
            walks.push(self.lookup_in(module, name, space, 0));
            self.expanded.borrow_mut().pop();
        }
        // A re-export or a name outside the workspace counts in each namespace.
        // When a walk finds only such targets and another walk finds an item,
        // the name is the item.
        let known = |walk: &Vec<Target>| walk.iter().any(|target| self.is_known(*target));
        if walks.iter().any(known) {
            walks.retain(known);
        }
        let mut found: Vec<Target> = walks.into_iter().flatten().collect();
        found.sort_unstable();
        found.dedup();
        let found: Rc<[Target]> = Rc::from(found);
        if self.active.borrow().is_empty() {
            self.lookup_memo.borrow_mut()[module].insert(name.to_owned(), Rc::clone(&found));
        }
        found
    }

    /// The namespaces that a name can be in. A name with no item and no alias
    /// has no known namespace, so one walk finds its targets.
    fn namespaces(&self, name: &str) -> Vec<Namespace> {
        if self.renames.contains_key(name) || self.crate_names.contains(name) {
            return Namespace::ALL.to_vec();
        }
        let items = self.by_name.get(name).map_or(&[][..], Vec::as_slice);
        let mut spaces = Namespace::ALL.to_vec();
        spaces.retain(|space| {
            items
                .iter()
                .any(|&item| space.holds(&self.graph.items[item]) == Some(true))
        });
        if spaces.is_empty() {
            spaces.push(Namespace::Type);
        }
        spaces
    }

    /// True for a target with a known namespace.
    fn is_known(&self, target: Target) -> bool {
        match target {
            Target::Item(item) => self.graph.items[item].kind != ItemKind::Use,
            Target::Module(_) => true,
            Target::Outside => false,
        }
    }

    /// Keeps the targets of one name that can be in the namespace. The targets
    /// with no known namespace, for example the item of a `pub use`, follow
    /// the other targets.
    fn keep_namespace(&self, targets: &mut Vec<Target>, space: Namespace) {
        let outside = targets.contains(&Target::Outside);
        let known = targets.iter().any(|target| self.is_known(*target));
        let holds = |target: &Target| match target {
            Target::Item(item) => space.holds(&self.graph.items[*item]),
            Target::Module(_) => Some(space == Namespace::Type),
            Target::Outside => None,
        };
        let held = targets.iter().any(|target| holds(target) == Some(true));
        targets.retain(|target| holds(target).unwrap_or(held || outside || !known));
    }

    /// [`Resolver::lookup`] in one namespace, below `depth` glob imports.
    fn lookup_below(
        &self,
        module: ModuleId,
        name: &str,
        space: Namespace,
        depth: usize,
    ) -> Vec<Target> {
        if let Some(found) = self.lookup_memo.borrow()[module].get(name) {
            let mut found = found.to_vec();
            self.keep_namespace(&mut found, space);
            return found;
        }
        // The walk of this query already expanded the module at this depth or
        // less deep, so its targets are in the result already. Without this stop
        // a graph of glob layers is walked once for each path.
        {
            let mut expanded = self.expanded.borrow_mut();
            if let Some(seen) = expanded.last_mut() {
                match seen.get(&module) {
                    Some(&first) if first <= depth => return Vec::new(),
                    _ => {
                        seen.insert(module, depth);
                    }
                }
            }
        }
        self.lookup_in(module, name, space, depth)
    }

    /// The explicit names `name` of `module`, each with its targets.
    fn explicit(&self, module: ModuleId, name: &str) -> Vec<(Explicit, Vec<Target>)> {
        let items = self.declared[module].get(name).into_iter().flatten();
        let imports = self.named.get(&(module, name)).into_iter().flatten();
        items
            .map(|&item| (Explicit::Item(item), vec![Target::Item(item)]))
            .chain(
                imports
                    .map(|&index| (Explicit::Import(index), self.import_targets(index).to_vec())),
            )
            .collect()
    }

    /// True when an explicit name hides the names of the glob import `glob` of its
    /// module. In a wide lookup, the name must be in scope in each build and in each
    /// block that has the glob import.
    fn hides(&self, explicit: Explicit, glob: usize) -> bool {
        let in_block = |index: usize| self.graph.imports[index].scope == ImportScope::Block;
        let block =
            in_block(glob) || matches!(explicit, Explicit::Import(index) if in_block(index));
        !self.wide || (!block && self.in_each_build(explicit, glob))
    }

    /// True when each build with the glob import `glob` has the explicit name too:
    /// both are in one file, and each condition of the name is also on the import.
    /// A module with two files has one of them in each build.
    fn in_each_build(&self, explicit: Explicit, glob: usize) -> bool {
        let Graph {
            items,
            imports,
            paths,
            ..
        } = self.graph;
        let glob = &imports[glob];
        let (file, cfg) = match explicit {
            Explicit::Item(item) => (&items[item].file, &items[item].cfg),
            Explicit::Import(index) => {
                let import = &imports[index];
                (&paths[import.file as usize], &import.cfg)
            }
        };
        *file == paths[glob.file as usize]
            && cfg
                .iter()
                .all(|condition| condition != UNKNOWN_CFG && glob.cfg.contains(condition))
    }

    /// The explicit names of `module`, and the names of each glob import that they
    /// do not hide. An explicit name hides a glob import only in its own namespace.
    fn lookup_in(
        &self,
        module: ModuleId,
        name: &str,
        space: Namespace,
        depth: usize,
    ) -> Vec<Target> {
        let mut names = self.explicit(module, name);
        names.retain_mut(|(_, targets)| {
            self.keep_namespace(targets, space);
            !targets.is_empty()
        });
        let mut found = Vec::new();
        if depth < MAX_GLOB_DEPTH {
            for &index in &self.globs[module] {
                let hidden = names.iter().any(|(name, _)| self.hides(*name, index));
                if hidden || self.active.borrow().contains(&index) {
                    continue;
                }
                self.active.borrow_mut().insert(index);
                for &source in self.glob_targets(index).iter() {
                    found.extend(self.glob_step(source, name, space, depth + 1));
                }
                self.active.borrow_mut().remove(&index);
            }
        }
        found.extend(names.into_iter().flat_map(|(_, targets)| targets));
        // Two glob paths can reach one item. Without the dedup, each memo
        // that a walk reads adds its copies again, so the result of a cycle of
        // glob imports doubles with each module.
        found.sort_unstable();
        found.dedup();
        found
    }

    /// The sources of a glob import. [`Resolver::settle_globs`] resolves
    /// them. In the first round of it, a glob has no sources yet.
    fn glob_targets(&self, index: usize) -> Rc<[Target]> {
        self.glob_memo
            .borrow()
            .get(&index)
            .map_or_else(|| Rc::from([]), Rc::clone)
    }

    fn glob_step(&self, source: Target, name: &str, space: Namespace, depth: usize) -> Vec<Target> {
        match self.module_of(source) {
            Some(module) => self.lookup_below(module, name, space, depth),
            None => match source {
                Target::Item(_) => {
                    let mut found = self.step(source, name);
                    self.keep_namespace(&mut found, space);
                    found
                }
                _ => Vec::new(),
            },
        }
    }

    /// The targets of a named import. A named `pub` re-export also gives its
    /// own item, so a path through the re-export credits it.
    fn import_targets(&self, index: usize) -> Rc<[Target]> {
        if let Some(found) = self.memo.borrow().get(&index) {
            return Rc::clone(found);
        }
        if !self.active.borrow_mut().insert(index) {
            self.import_cut.set(true);
            return Rc::from([]);
        }
        let outer_cut = self.import_cut.replace(false);
        let import = &self.graph.imports[index];
        let path = self.edition_path(import.krate, import.global, &import.path);
        let (mut targets, class, _) =
            self.resolve_path(import.krate, import.module, &path, import.global, false);
        if class != Class::Exact {
            targets.clear();
        }
        if let Some(item) = import.item {
            targets.push(Target::Item(item));
        }
        self.active.borrow_mut().remove(&index);
        let cut = self.import_cut.get();
        self.import_cut.set(outer_cut || cut);
        let targets: Rc<[Target]> = Rc::from(targets);
        if !cut || self.active.borrow().is_empty() {
            self.memo.borrow_mut().insert(index, Rc::clone(&targets));
        }
        targets
    }

    /// In edition 2015 an import path starts at the crate root.
    fn edition_path(&self, krate: CrateId, global: bool, path: &[String]) -> Vec<String> {
        let entry = &self.graph.crates[krate];
        let relative = path
            .first()
            .is_some_and(|first| !matches!(first.as_str(), "crate" | "self" | "super"));
        if entry.edition == Edition::Edition2015 && !global && relative {
            let root = &self.graph.modules[entry.root_module];
            if root.parent.is_none()
                && path.first().is_some_and(|first| {
                    self.declared[entry.root_module].contains_key(first.as_str())
                        || self
                            .named
                            .contains_key(&(entry.root_module, first.as_str()))
                })
            {
                let mut full = vec!["crate".to_owned()];
                full.extend(path.iter().cloned());
                return full;
            }
        }
        path.to_vec()
    }
}
