//! The public API of each published library of a workspace.
//!
//! The key of an item is each path that another crate can write: the path
//! through `pub` modules, each `pub use` path and each path through a
//! `pub use <module>::*`. The members of a public type (the `pub` fields, the
//! variants and the `pub` items of an inherent `impl` block) and the members
//! of a public trait have a key below the key of their owner. An `impl` block
//! counts for a type only when its self path resolves to that type. A
//! `#[doc(hidden)]` item and the items below it are not API.
//!
//! One key can hold more than one item, for example one item for each `cfg`
//! variant.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use rustc_hash::{FxHashMap, FxHashSet};
use xxhash_rust::xxh3::xxh3_128;

use crate::api::headers::{self, Fact, Facts};
use crate::graph::extract::{Binding, ItemKind, Vis, extract_and};
use crate::graph::gaps::GapKind;
use crate::graph::resolve::Resolver;
use crate::graph::{self, CrateId, CrateKind, Graph, GraphFile, ImportScope, ItemId, ModuleId};
use crate::macro_modules::folder_files;
use crate::modules::TargetRoot;
use crate::parse::{Edition, ParseOutcome};
use crate::source_set::{SourceSet, has_generated_marker, is_generated};
use crate::workspace::{LinkKind, Member, Target, Workspace, parse_edition};

/// The deepest module chain of a walk. A deeper chain is a cycle of
/// re-exports.
const MAX_DEPTH: usize = 32;

/// One item at one key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Entry {
    /// The kind, as `item_kind` in the report.
    pub kind: &'static str,
    /// The normalized header.
    pub header: String,
    /// The file of the item, relative to the workspace root.
    pub file: String,
    /// The line of the name.
    pub line: u32,
}

/// The API of one published library.
#[derive(Debug, Clone, Default)]
pub struct CrateApi {
    /// The `Cargo.toml` of the package, relative to the workspace root.
    pub manifest: String,
    /// The root file of the library.
    pub root_file: String,
    /// The features of the package.
    pub features: BTreeSet<String>,
    /// The items at each key.
    pub entries: BTreeMap<String, Vec<Entry>>,
    /// Sorted multiset of unresolvable `include!` call keys reachable from this
    /// library, independent of line number.
    pub opaque_includes: Vec<String>,
}

/// The packages of the workspace, by name: the version, and the API when the
/// package is a published library.
#[derive(Debug, Clone, Default)]
pub struct Surface {
    /// The API of each published library, by package name.
    pub crates: BTreeMap<String, CrateApi>,
    /// The version of each package, also an unpublished one.
    pub versions: BTreeMap<String, String>,
    /// The published libraries whose `entries` can miss items, by package
    /// name, with the reason: a file of the library or of a library that it
    /// uses cannot be read or parsed.
    pub unread: BTreeMap<String, String>,
}

/// The libraries that `api` reads.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    /// The `exclude-crates` list of the `visibility` table.
    pub exclude: Vec<String>,
    /// The `public-crates` patterns of the `visibility` table, or `None`.
    pub public: Option<Vec<String>>,
}

impl Selection {
    /// The libraries that a registry can publish, with no table.
    pub const fn published() -> Self {
        Self {
            exclude: Vec::new(),
            public: None,
        }
    }

    /// Adds the names of the table of the base tree. A base table that is not
    /// valid adds nothing. Without `public-crates` at HEAD, the base list
    /// adds nothing either.
    pub fn add_base(&mut self, base: &Workspace) {
        let Ok((exclude, public)) = crate::visibility::config::external_api(base) else {
            return;
        };
        for name in exclude {
            if !self.exclude.contains(&name) {
                self.exclude.push(name);
            }
        }
        if let (Some(list), Some(names)) = (&mut self.public, public) {
            for name in names {
                if !list.contains(&name) {
                    list.push(name);
                }
            }
        }
    }

    /// True when `api` reads the library of the member: a library that
    /// `visibility` treats as an external API. Without `public-crates`, these
    /// are the libraries that a registry can publish and the excluded libraries.
    fn reads(&self, member: &Member) -> bool {
        library(member).is_some_and(|target| {
            crate::visibility::is_api_library(
                &graph::crate_name(&target.name),
                &member.name,
                member.published,
                &self.exclude,
                self.public.as_deref(),
            )
        })
    }
}

/// The library or proc-macro target of a member.
fn library(member: &Member) -> Option<&Target> {
    member
        .targets
        .iter()
        .find(|target| CrateKind::of(target).is_library())
}

/// The names of the packages that `selection` reads in one of `trees`, and of
/// each member that their libraries depend on, also through other members. A
/// build-dependency does not count, because no path of a library can name it.
///
/// Both trees need the same packages. A library that only one graph has can
/// change the resolution of a path, and that is no API change.
pub fn library_closure<'w>(trees: [&'w Workspace; 2], selection: &Selection) -> FxHashSet<&'w str> {
    let mut members: FxHashMap<&str, Vec<&Member>> = FxHashMap::default();
    for member in trees.iter().flat_map(|tree| &tree.members) {
        members.entry(&member.name).or_default().push(member);
    }
    let mut stack: Vec<&str> = members
        .values()
        .flatten()
        .filter(|member| selection.reads(member))
        .map(|member| member.name.as_str())
        .collect();
    let mut closure: FxHashSet<&str> = FxHashSet::default();
    while let Some(name) = stack.pop() {
        if let Some(versions) = members.get(name)
            && closure.insert(name)
        {
            let links = versions.iter().flat_map(|member| &member.links);
            stack.extend(
                links
                    .filter(|link| link.workspace && link.kind != LinkKind::Build)
                    .map(|link| link.package.as_str()),
            );
        }
    }
    closure
}

/// A content-addressed key for one parsed file: edition, byte length and
/// 128-bit content hash.
type ContentKey = (Edition, usize, u128);

fn content_key(edition: Edition, text: &str) -> ContentKey {
    (edition, text.len(), xxh3_128(text.as_bytes()))
}

/// The facts of one file for the graph and for the headers, from one parse.
#[derive(Clone)]
struct LoadedFile {
    graph: GraphFile,
    headers: Arc<Facts>,
}

/// The parsed files of the base and head trees, so an unchanged file parses
/// one time.
#[derive(Default)]
pub struct Cache {
    files: Arc<Mutex<FxHashMap<ContentKey, LoadedFile>>>,
}

fn load_file(edition: Edition, source: &str) -> Result<LoadedFile, ParseOutcome> {
    let (facts, headers) = extract_and(source, edition, headers::facts_of)?;
    Ok(LoadedFile {
        graph: GraphFile {
            facts: Arc::new(facts),
            generated: is_generated(source) || has_generated_marker(source),
        },
        headers: Arc::new(headers),
    })
}

/// Reads the API of each library of `workspace` that `selection` reads.
/// `closure` is the [`library_closure`] of both trees.
pub fn surface(
    workspace: &Workspace,
    selection: &Selection,
    closure: &FxHashSet<&str>,
    cache: &Cache,
) -> Surface {
    let root = workspace.root.as_std_path();
    let selected: FxHashSet<&str> = workspace
        .members
        .iter()
        .filter(|member| selection.reads(member))
        .map(|member| member.name.as_str())
        .collect();
    let files = Arc::clone(&cache.files);
    let source_set: SourceSet<LoadedFile> = SourceSet::new(
        root,
        Box::new(move |_path, edition, source| {
            let key = content_key(edition, source);
            let cached = files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&key)
                .cloned();
            if let Some(cached) = cached {
                return Ok(cached);
            }
            let loaded = load_file(edition, source)?;
            files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key, loaded.clone());
            Ok(loaded)
        }),
    );
    let library_roots: Vec<TargetRoot> = workspace
        .members
        .iter()
        .filter(|member| closure.contains(member.name.as_str()))
        .flat_map(|member| member.targets.iter())
        .filter(|target| CrateKind::of(target).is_library())
        .map(|target| TargetRoot {
            path: target.src_path.clone(),
            edition: parse_edition(&target.edition),
            test_only: false,
        })
        .collect();
    source_set.warm(&library_roots, |visit, loaded| {
        let mut modules = loaded.graph.facts.modules.clone();
        for (_, folder) in &loaded.graph.facts.module_folders {
            modules.extend(folder_files(root, visit, folder, &mut Vec::new()));
        }
        modules
    });
    let module_graph = graph::build_libraries_from(
        workspace,
        &|member| closure.contains(member.name.as_str()),
        &|path, edition| match source_set.get(path, edition).as_ref() {
            Ok(loaded) => Ok(loaded.graph.clone()),
            Err(failure) => Err(failure.clone()),
        },
    );
    let resolver = Resolver::new(&module_graph);
    let walker = Walker::new(&module_graph, &resolver, &source_set);
    let mut found = Surface::default();
    for member in &workspace.members {
        found
            .versions
            .insert(member.name.clone(), member.version.clone());
    }
    for (id, krate) in module_graph.crates.iter().enumerate() {
        if !selected.contains(krate.package.as_str()) {
            continue;
        }
        let Some(member) = workspace
            .members
            .iter()
            .find(|member| member.name == krate.package)
        else {
            continue;
        };
        let mut api = manifest_api(member);
        walker.crate_api(id, &mut api.entries);
        api.opaque_includes = opaque_includes(&module_graph, id, &source_set);
        if let Some(reason) = unread_reason(&module_graph, id) {
            found.unread.insert(krate.package.clone(), reason);
        }
        found.crates.insert(krate.package.clone(), api);
    }
    found
}

/// The API of a library with the facts of its manifest and no items.
fn manifest_api(member: &Member) -> CrateApi {
    let root_file = member
        .targets
        .iter()
        .find(|target| {
            target
                .kind
                .iter()
                .any(|kind| kind == "lib" || kind == "proc-macro")
        })
        .map_or_default(|target| target.src_path.clone());
    CrateApi {
        manifest: member.manifest_path.clone(),
        root_file,
        features: member.features.iter().cloned().collect(),
        entries: BTreeMap::new(),
        opaque_includes: Vec::new(),
    }
}

/// Sorted multiset of unresolvable `include!` call keys in `krate` and its
/// non-dev workspace dependencies that can contribute public API items.
fn opaque_includes(
    graph: &Graph,
    krate: CrateId,
    source_set: &SourceSet<LoadedFile>,
) -> Vec<String> {
    let has_opaque = graph.gaps.iter().any(|gap| {
        gap.api_relevant && matches!(gap.kind, GapKind::OpaqueInclude | GapKind::MacroInclude)
    });
    if !has_opaque {
        return Vec::new();
    }
    let macros = crate::graph::includes::include_macros(graph);
    let reachable = normal_closure(graph, krate);
    let mut keys: Vec<String> = Vec::new();
    for gap in &graph.gaps {
        if !gap.api_relevant
            || !matches!(gap.kind, GapKind::OpaqueInclude | GapKind::MacroInclude)
            || !reachable.contains(&gap.krate)
        {
            continue;
        }
        let edition = graph.crates[gap.krate].edition;
        let krate_name = &graph.crates[gap.krate].name;
        let module = gap
            .module
            .map_or_else(String::new, |module| graph.modules[module].path.join("::"));
        let before = keys.len();
        if let Some(line) = gap.line {
            let loaded = source_set.get(&gap.path, edition);
            if let Ok(file) = loaded.as_ref() {
                push_gap_calls(
                    &file.headers.macro_calls,
                    line,
                    gap.kind,
                    &macros,
                    &format!("{krate_name}\0{module}\0{}\0", gap.path),
                    &mut keys,
                );
            }
        }
        if keys.len() == before {
            keys.push(format!(
                "{krate_name}\0{module}\0{}\0{}",
                gap.path, gap.reason
            ));
        }
    }
    keys.sort();
    keys
}

fn push_gap_calls(
    macro_calls: &[(u32, String)],
    line: u32,
    kind: GapKind,
    macros: &FxHashSet<&str>,
    prefix: &str,
    keys: &mut Vec<String>,
) {
    for (call_line, entry) in macro_calls {
        if *call_line == line
            && let Some((name, text)) = entry.split_once('\0')
            && matches_gap_kind(kind, name, macros)
        {
            keys.push(format!("{prefix}{text}"));
        }
    }
}

fn matches_gap_kind(kind: GapKind, name: &str, macros: &FxHashSet<&str>) -> bool {
    match kind {
        GapKind::OpaqueInclude => name == "include",
        GapKind::MacroInclude => name != "include" && macros.contains(name),
        GapKind::UnreadFile => false,
    }
}

/// The first file that the graph cannot read or parse, with the reason. The
/// files of `krate` go before the files of the libraries that it uses. A
/// dev-dependency adds nothing to the public API, so its files do not count.
fn unread_reason(graph: &Graph, krate: CrateId) -> Option<String> {
    let mut files = graph.unread_files().peekable();
    files.peek()?;
    let reachable = normal_closure(graph, krate);
    files
        .filter(|file| reachable.contains(&file.krate))
        .min_by_key(|file| file.krate != krate)
        .map(|file| format!("`{}` is not in the graph: {}", file.path, file.reason))
}

/// The crate `start` and each workspace library that it depends on, also
/// through other libraries. A dev-dependency does not count.
fn normal_closure(graph: &Graph, start: CrateId) -> FxHashSet<CrateId> {
    let mut visited = FxHashSet::from_iter([start]);
    let mut stack = vec![start];
    while let Some(id) = stack.pop() {
        for ext in &graph.crates[id].externs {
            if let Some(target) = ext.target
                && !ext.dev
                && visited.insert(target)
            {
                stack.push(target);
            }
        }
    }
    visited
}

struct Walker<'g> {
    graph: &'g Graph,
    resolver: &'g Resolver<'g>,
    /// The items that each module declares at module level.
    declared: FxHashMap<ModuleId, Vec<ItemId>>,
    /// The imports of each module.
    imports: FxHashMap<ModuleId, Vec<usize>>,
    /// The children of each item.
    children: FxHashMap<ItemId, Vec<ItemId>>,
    /// The inherent `impl` blocks of each type.
    impls: FxHashMap<ItemId, Vec<ItemId>>,
    /// The `#[macro_export]` items of each crate.
    macro_exports: FxHashMap<CrateId, Vec<ItemId>>,
    /// The facts of each file.
    facts: FxHashMap<String, Arc<Facts>>,
}

impl<'g> Walker<'g> {
    fn new(
        graph: &'g Graph,
        resolver: &'g Resolver<'g>,
        source_set: &SourceSet<LoadedFile>,
    ) -> Self {
        let mut declared: FxHashMap<ModuleId, Vec<ItemId>> = FxHashMap::default();
        let mut children: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
        let mut impls: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
        let mut macro_exports: FxHashMap<CrateId, Vec<ItemId>> = FxHashMap::default();
        for (id, item) in graph.items.iter().enumerate() {
            match item.parent {
                Some(parent) => children.entry(parent).or_default().push(id),
                None => declared.entry(item.module).or_default().push(id),
            }
            if item.kind == ItemKind::Impl
                && item.impl_trait.is_none()
                && let Some(owner) = resolver.impl_self(id)
            {
                impls.entry(owner).or_default().push(id);
            }
            if item.flags.macro_export {
                macro_exports.entry(item.krate).or_default().push(id);
            }
        }
        let mut imports: FxHashMap<ModuleId, Vec<usize>> = FxHashMap::default();
        for (index, import) in graph.imports.iter().enumerate() {
            imports.entry(import.module).or_default().push(index);
        }
        Self {
            graph,
            resolver,
            declared,
            imports,
            children,
            impls,
            macro_exports,
            facts: header_facts(graph, source_set),
        }
    }

    fn crate_api(&self, krate: usize, entries: &mut BTreeMap<String, Vec<Entry>>) {
        let root = self.graph.crates[krate].root_module;
        let name = self.graph.crates[krate].name.clone();
        let mut seen: FxHashSet<(String, ItemId)> = FxHashSet::default();
        let mut walk = Walk {
            entries,
            seen: &mut seen,
            modules: FxHashSet::default(),
            stack: Vec::new(),
        };
        self.module(root, &name, 0, &mut walk);
        // A `#[macro_export]` macro is at the crate root.
        for &id in self.macro_exports.get(&krate).into_iter().flatten() {
            if !self.is_hidden(id) {
                let item = &self.graph.items[id];
                self.add(&format!("{name}::{}", item.name), id, &mut walk);
            }
        }
    }

    /// Adds the public items of `module` below `prefix`. A module that is
    /// already on the walk stack, for example through `pub use super::*`,
    /// adds nothing: its paths only repeat paths that the walk has.
    fn module(&self, module: ModuleId, prefix: &str, depth: usize, walk: &mut Walk<'_>) {
        if depth > MAX_DEPTH
            || walk.stack.contains(&module)
            || !walk.modules.insert((module, prefix.to_owned()))
        {
            return;
        }
        walk.stack.push(module);
        for &item in self.declared.get(&module).into_iter().flatten() {
            let entry = &self.graph.items[item];
            let skipped = matches!(entry.kind, ItemKind::Use | ItemKind::Impl | ItemKind::Macro);
            if entry.vis == Vis::Public && !skipped {
                self.item(&format!("{prefix}::{}", entry.name), item, depth, walk);
            }
        }
        for &index in self.imports.get(&module).into_iter().flatten() {
            self.import(index, prefix, depth, walk);
        }
        walk.stack.pop();
    }

    /// Adds the paths of one `pub use` below `prefix`.
    fn import(&self, index: usize, prefix: &str, depth: usize, walk: &mut Walk<'_>) {
        let import = &self.graph.imports[index];
        let file = &self.graph.paths[import.file as usize];
        // The graph has no `#[doc(hidden)]` of an import in macro tokens, and
        // a block-local `use` is never a public path of the enclosing module.
        let skipped_scope = matches!(import.scope, ImportScope::Macro | ImportScope::Block);
        if import.vis != Vis::Public || skipped_scope || self.hidden_line(file, import.line) {
            return;
        }
        match &import.binding {
            Binding::Name(name) => {
                let key = format!("{prefix}::{name}");
                let (items, modules) = self.resolver.import_items(index);
                for item in items {
                    self.item(&key, item, depth, walk);
                }
                // A module with a `mod` item is in `items` too. A crate root
                // has none: `pub use other_crate as name`.
                for module in modules {
                    if self.graph.modules[module].item.is_none() {
                        self.module(module, &key, depth + 1, walk);
                    }
                }
            }
            Binding::Glob => {
                let (modules, enums) = self.resolver.glob_sources(index);
                for source in modules {
                    self.module(source, prefix, depth + 1, walk);
                }
                for item in enums {
                    self.members(prefix, item, walk);
                }
            }
            Binding::Underscore => {}
        }
    }

    /// True when a `#[doc(hidden)]` `use` item or `impl` block covers the line.
    fn hidden_line(&self, file: &str, line: u32) -> bool {
        self.facts
            .get(file)
            .is_some_and(|facts| facts.hidden_lines.contains(&line))
    }

    /// Adds `item` at `key`, with its members, and walks it when it is a
    /// module.
    fn item(&self, key: &str, item: ItemId, depth: usize, walk: &mut Walk<'_>) {
        if self.is_hidden(item) {
            return;
        }
        let entry = &self.graph.items[item];
        if entry.kind == ItemKind::Use {
            return;
        }
        self.add(key, item, walk);
        if let Some(child) = entry.child_module {
            self.module(child, key, depth + 1, walk);
        }
        self.members(key, item, walk);
    }

    /// Adds the members of a public type or trait below `key`.
    fn members(&self, key: &str, item: ItemId, walk: &mut Walk<'_>) {
        let entry = &self.graph.items[item];
        let trait_like = entry.kind == ItemKind::Trait;
        let mut members: Vec<ItemId> = self.children.get(&item).cloned().unwrap_or_default();
        for &block in self.impls.get(&item).into_iter().flatten() {
            let entry = &self.graph.items[block];
            if !self.hidden_line(self.graph.item_file(entry), entry.line) {
                members.extend(self.children.get(&block).into_iter().flatten().copied());
            }
        }
        for member in members {
            let child = &self.graph.items[member];
            let public = trait_like || child.kind == ItemKind::Variant || child.vis == Vis::Public;
            if public && !self.is_hidden(member) && child.kind != ItemKind::Impl {
                self.add(&format!("{key}::{}", child.name), member, walk);
            }
        }
    }

    fn add(&self, key: &str, item: ItemId, walk: &mut Walk<'_>) {
        if !walk.seen.insert((key.to_owned(), item)) {
            return;
        }
        let entry = &self.graph.items[item];
        walk.entries.entry(key.to_owned()).or_default().push(Entry {
            kind: entry.kind.label(),
            header: self.fact(item).map_or_default(|fact| fact.header.clone()),
            file: self.graph.item_file(entry).to_owned(),
            line: entry.line,
        });
    }

    fn is_hidden(&self, item: ItemId) -> bool {
        self.fact(item).is_some_and(|fact| fact.hidden)
    }

    fn fact(&self, item: ItemId) -> Option<&Fact> {
        let entry = &self.graph.items[item];
        self.facts
            .get(self.graph.item_file(entry))
            .and_then(|facts| facts.items.get(&(entry.line, entry.name.clone())))
    }
}

/// The state of the walk of one crate.
struct Walk<'a> {
    entries: &'a mut BTreeMap<String, Vec<Entry>>,
    seen: &'a mut FxHashSet<(String, ItemId)>,
    modules: FxHashSet<(ModuleId, String)>,
    /// The modules that the walk is in now.
    stack: Vec<ModuleId>,
}

/// The header facts of each file with a public item, by path.
fn header_facts(
    graph: &Graph,
    source_set: &SourceSet<LoadedFile>,
) -> FxHashMap<String, Arc<Facts>> {
    let mut files: BTreeMap<&str, Edition> = BTreeMap::new();
    for item in &graph.items {
        if item.vis == Vis::Public {
            files
                .entry(graph.item_file(item))
                .or_insert(graph.crates[item.krate].edition);
        }
    }
    for import in &graph.imports {
        if import.vis == Vis::Public {
            files
                .entry(&graph.paths[import.file as usize])
                .or_insert(graph.crates[import.krate].edition);
        }
    }
    files
        .into_iter()
        .filter_map(|(file, edition)| {
            let loaded = source_set.get(file, edition);
            let headers = &loaded.as_ref().as_ref().ok()?.headers;
            Some((file.to_owned(), Arc::clone(headers)))
        })
        .collect()
}
