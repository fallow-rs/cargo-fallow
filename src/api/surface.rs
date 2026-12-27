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
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use rustc_hash::{FxHashMap, FxHashSet};
use xxhash_rust::xxh3::xxh3_128;

use crate::api::headers::{self, Fact, Facts};
use crate::graph::extract::{Binding, ItemKind, Vis, extract};
use crate::graph::resolve::Resolver;
use crate::graph::{self, CrateId, CrateKind, Graph, GraphFile, ImportScope, ItemId, ModuleId};
use crate::macro_modules::folder_files;
use crate::modules::TargetRoot;
use crate::parse::Edition;
use crate::source_set::{MAX_WORKERS, SourceSet, has_generated_marker, is_generated};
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

/// The names of the packages in `selected` and of each member that their
/// libraries depend on, also through other members. A build-dependency does
/// not count, because no path of a library can name it.
fn library_closure<'w>(
    workspace: &'w Workspace,
    selected: &FxHashSet<&'w str>,
) -> FxHashSet<&'w str> {
    let members: FxHashMap<&str, &Member> = workspace
        .members
        .iter()
        .map(|member| (member.name.as_str(), member))
        .collect();
    let mut closure = selected.clone();
    let mut stack: Vec<&str> = selected.iter().copied().collect();
    while let Some(member) = stack.pop().and_then(|name| members.get(name)) {
        for link in &member.links {
            if link.kind != LinkKind::Build
                && let Some(found) = members.get(link.package.as_str())
                && closure.insert(&found.name)
            {
                stack.push(&found.name);
            }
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

/// Shared parse caches across the base and head trees so unchanged files parse
/// at most once.
#[derive(Default)]
pub struct Cache {
    graph_files: Arc<Mutex<FxHashMap<ContentKey, GraphFile>>>,
    header_facts: Mutex<FxHashMap<ContentKey, Arc<Facts>>>,
}

struct LoadedFile {
    key: ContentKey,
    file: GraphFile,
}

/// Reads the API of each published library of `workspace`.
pub fn surface(workspace: &Workspace, selection: &Selection, cache: &Cache) -> Surface {
    let root = workspace.root.as_std_path();
    let selected: FxHashSet<&str> = workspace
        .members
        .iter()
        .filter(|member| selection.reads(member))
        .map(|member| member.name.as_str())
        .collect();
    let closure = library_closure(workspace, &selected);
    let graph_cache = Arc::clone(&cache.graph_files);
    let source_set: SourceSet<LoadedFile> = SourceSet::new(
        root,
        Box::new(move |_path, edition, source| {
            let key = content_key(edition, source);
            let cached = graph_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&key)
                .cloned();
            if let Some(cached) = cached {
                return Ok(LoadedFile { key, file: cached });
            }
            let generated = is_generated(source) || has_generated_marker(source);
            let facts = extract(source, edition)?;
            let file = GraphFile {
                facts: Arc::new(facts),
                generated,
            };
            graph_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key, file.clone());
            Ok(LoadedFile { key, file })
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
        let mut modules = loaded.file.facts.modules.clone();
        for (_, folder) in &loaded.file.facts.module_folders {
            modules.extend(folder_files(root, visit, folder));
        }
        modules
    });
    let module_graph = graph::build_libraries_from(
        workspace,
        &|member| closure.contains(member.name.as_str()),
        &|path, edition| match source_set.get(path, edition).as_ref() {
            Ok(loaded) => Ok(loaded.file.clone()),
            Err(failure) => Err(failure.clone()),
        },
    );
    let resolver = Resolver::new(&module_graph);
    let walker = Walker::new(workspace, &module_graph, &resolver, &source_set, cache);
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
        workspace: &Workspace,
        graph: &'g Graph,
        resolver: &'g Resolver<'g>,
        source_set: &SourceSet<LoadedFile>,
        cache: &Cache,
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
                && !item.impl_trait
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
            facts: read_facts(workspace, graph, source_set, cache),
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

/// Parses each file with a public item, reusing
/// cached header facts for unchanged files across base and head.
fn read_facts(
    workspace: &Workspace,
    graph: &Graph,
    source_set: &SourceSet<LoadedFile>,
    cache: &Cache,
) -> FxHashMap<String, Arc<Facts>> {
    let mut files: BTreeMap<&str, Edition> = BTreeMap::new();
    for item in &graph.items {
        if item.vis == Vis::Public {
            files
                .entry(graph.item_file(item))
                .or_insert(graph.crates[item.krate].edition);
        }
    }
    let mut found: FxHashMap<String, Arc<Facts>> = FxHashMap::default();
    let mut missing: Vec<(&str, Edition)> = Vec::new();
    {
        let header_cache = cache
            .header_facts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (file, edition) in files {
            let key = source_set
                .get(file, edition)
                .as_ref()
                .as_ref()
                .ok()
                .map(|loaded| loaded.key);
            if let Some(cached) = key.and_then(|k| header_cache.get(&k)) {
                found.insert(file.to_owned(), Arc::clone(cached));
            } else {
                missing.push((file, edition));
            }
        }
    }
    if missing.is_empty() {
        return found;
    }
    let root = workspace.root.as_std_path();
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, MAX_WORKERS)
        .min(missing.len());
    let next = AtomicUsize::new(0);
    let parsed: Mutex<Vec<(String, ContentKey, Arc<Facts>)>> =
        Mutex::new(Vec::with_capacity(missing.len()));
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(file, edition)) = missing.get(index) else {
                        break;
                    };
                    let Ok(text) = fs::read_to_string(root.join(file)) else {
                        continue;
                    };
                    let key = content_key(edition, &text);
                    let facts = Arc::new(headers::facts(&text, edition));
                    local.push((file.to_owned(), key, facts));
                }
                if !local.is_empty() {
                    parsed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend(local);
                }
            });
        }
    });
    let parsed = parsed
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    {
        let mut header_cache = cache
            .header_facts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, key, facts) in &parsed {
            header_cache
                .entry(*key)
                .or_insert_with(|| Arc::clone(facts));
        }
    }
    for (file, _, facts) in parsed {
        found.insert(file, facts);
    }
    found
}
