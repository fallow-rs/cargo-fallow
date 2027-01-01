//! The workspace module graph.
//!
//! The graph holds one crate for each target of each workspace member: the
//! library, the binaries, the tests, the benches, the examples and the build
//! script. Each crate has its module tree from `mod` declarations, its items,
//! its imports and its references. [`resolve`] connects the references to the
//! items.
//!
//! The graph is syntactic. It reads every `cfg` branch, and it does not expand
//! macros. A name in macro tokens counts as a reference to each item with that
//! name, so a gap in the graph hides a finding and does not make one.

pub mod build_names;
pub mod credits;
pub mod doc_links;
pub mod expansion;
pub mod extern_names;
pub mod extract;
mod folder_macros;
pub mod gaps;
pub mod includes;
mod item_attrs;
pub mod refs;
pub mod resolve;
pub mod shared_list;
mod symbols;
pub mod test_code;
pub mod tokens;
pub mod use_tree;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use rustc_hash::{FxHashMap, FxHashSet};

pub use crate::graph::item_attrs::is_builtin_attribute;

use crate::graph::extern_names::ExternName;
use crate::graph::extract::{
    Binding, CodeInclude, DocInclude, DocPath, FileFacts, ItemFlags, ItemKind, Origin, RawItem,
    RawMacroCall, RawRef, RefKind, UNKNOWN_CFG, Vis, doc_refs_of_markdown,
};
use crate::graph::folder_macros::FolderMacros;
use crate::graph::gaps::{Gap, GapKind, add_include_gaps};
use crate::graph::refs::{Place, Ref, plain};
use crate::graph::shared_list::{ListPool, SharedList};
use crate::graph::symbols::Symbols;
use crate::macro_modules::{DefinedModules, folder_files};
use crate::modules::{
    FolderLists, ModuleDecl, SkippedFile, TargetRoot, Visit, child_dir, missing, normalize,
    resolve_module, walk,
};
use crate::parse::Edition;
use crate::source_set::Failure;
pub use crate::workspace::crate_name;
use crate::workspace::parse_edition;
use crate::workspace::{Link, LinkKind, Member, Target, Workspace};

/// An index into [`Graph::crates`].
pub type CrateId = usize;
/// An index into [`Graph::modules`].
pub type ModuleId = usize;
/// An index into [`Graph::items`].
pub type ItemId = usize;
/// An index into [`Graph::paths`].
pub type FileId = u32;

/// The kind of a crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CrateKind {
    /// A library.
    Lib,
    /// A proc-macro library.
    ProcMacro,
    /// A binary.
    Bin,
    /// An integration test.
    Test,
    /// A bench.
    Bench,
    /// An example.
    Example,
    /// A build script.
    Build,
}

impl CrateKind {
    /// The name in the report.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lib => "lib",
            Self::ProcMacro => "proc-macro",
            Self::Bin => "bin",
            Self::Test => "test",
            Self::Bench => "bench",
            Self::Example => "example",
            Self::Build => "build-script",
        }
    }

    /// The crate kind of a Cargo target.
    pub fn of(target: &Target) -> Self {
        let has = |kind: &str| target.kind.iter().any(|value| value == kind);
        if has("proc-macro") {
            Self::ProcMacro
        } else if has("bin") {
            Self::Bin
        } else if has("test") {
            Self::Test
        } else if has("bench") {
            Self::Bench
        } else if has("example") {
            Self::Example
        } else if has("custom-build") {
            Self::Build
        } else {
            Self::Lib
        }
    }

    /// True for a crate that other crates of the workspace can depend on.
    pub const fn is_library(self) -> bool {
        matches!(self, Self::Lib | Self::ProcMacro)
    }
}

/// The selection of the production roots.
#[derive(Debug, Clone, Default)]
pub struct Production {
    /// The binaries, as `(package, bin)`. Empty means every binary.
    pub bins: Vec<(String, String)>,
}

/// One crate of the workspace.
#[derive(Debug, Clone)]
pub struct Crate {
    /// The package name.
    pub package: String,
    /// The crate name: the target name with `_` for `-`.
    pub name: String,
    /// The kind.
    pub kind: CrateKind,
    /// True for a production binary.
    pub production: bool,
    /// The edition.
    pub edition: Edition,
    /// The root module.
    pub root_module: ModuleId,
    /// The names of other crates that the code can use, with the workspace
    /// crate when the name is a workspace library.
    pub externs: Vec<Extern>,
    /// The features of the package. All of them can be on for the target.
    pub features: Vec<String>,
    /// True when a registry can publish the package.
    pub published: bool,
    /// True for a crate of a consumer workspace: its code counts as a use,
    /// and it gets no finding.
    pub consumer: bool,
    /// The features that the target needs.
    pub required_features: Vec<String>,
    /// The names that the code blocks of the documentation can use. rustdoc
    /// compiles them as a crate that depends on the library and on its
    /// dev-dependencies.
    pub doc_externs: Vec<Extern>,
}

/// A crate name that the code can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extern {
    /// The name in code.
    pub name: String,
    /// The workspace library, or `None` for a crate outside the workspace.
    pub target: Option<CrateId>,
    /// The `cfg` or target triple of a platform-specific dependency.
    pub platform: Option<String>,
    /// True for an optional dependency, which a feature enables.
    pub optional: bool,
    /// True for a dev-dependency that is not also a normal dependency.
    pub dev: bool,
}

/// One module.
#[derive(Debug, Clone)]
pub struct Module {
    /// The parent module.
    pub parent: Option<ModuleId>,
    /// The module path from the crate root.
    pub path: Vec<String>,
    /// The `mod` item that declares the module. The root has none.
    pub item: Option<ItemId>,
    /// True when an inner attribute of the module file allows the `dead_code`
    /// lint.
    pub allow_dead: bool,
}

/// One item.
#[derive(Debug, Clone)]
pub struct Item {
    /// The crate.
    pub krate: CrateId,
    /// The module that holds the item.
    pub module: ModuleId,
    /// The name.
    pub name: String,
    /// The kind.
    pub kind: ItemKind,
    /// The written visibility.
    pub vis: Vis,
    /// The file. [`Graph::item_file`] gives its path.
    pub file: FileId,
    /// The one-based line of the name.
    pub line: u32,
    /// The one-based column of the name.
    pub column: u32,
    /// The one-based last line.
    pub end_line: u32,
    /// The one-based column after the last character of the item.
    pub end_column: u32,
    /// The written visibility keyword, when the item has one.
    pub vis_span: Option<crate::graph::extract::Span>,
    /// True for a name in a `use` with a `{...}` group. The visibility keyword
    /// applies to each name of the group.
    pub in_use_group: bool,
    /// The enclosing item.
    pub parent: Option<ItemId>,
    /// The self type path of an `impl` block.
    pub impl_self: Option<Vec<String>>,
    /// The trait path of an `impl Trait for Type` block.
    pub impl_trait: Option<Vec<String>>,
    /// The right-hand type path of a `type` alias.
    pub alias_target: Option<Vec<String>>,
    /// Every type path inside the right-hand type of a `type` alias.
    pub alias_rhs: Vec<Vec<String>>,
    /// The module of a `mod` item.
    pub child_module: Option<ModuleId>,
    /// True when the item exists only in test builds.
    pub test_only: bool,
    /// True when a `cfg` attribute is on the item or on its file.
    pub under_cfg: bool,
    /// The `cfg` conditions on the item and on each enclosing node of its
    /// file. The conditions of the module declarations are on the `mod` items.
    pub cfg: SharedList,
    /// The root facts.
    pub flags: ItemFlags,
}

/// Where the name of an import is in scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportScope {
    /// A `use` item of a module: in that module.
    Module,
    /// An `extern crate` item of a module: in that module. In the root module,
    /// the name is in scope in each module of the crate.
    Crate,
    /// An item of a block: only in that block. The graph keeps it in the module
    /// around the block.
    Block,
    /// A `use` item in the tokens of a macro call: in the module of the call.
    /// The macro can leave it out, so `cfg` has the unknown condition.
    Macro,
}

/// One import.
#[derive(Debug, Clone)]
pub struct Import {
    /// The crate.
    pub krate: CrateId,
    /// The module that holds the import.
    pub module: ModuleId,
    /// The visibility of the `use` item.
    pub vis: Vis,
    /// The path.
    pub path: Vec<String>,
    /// True when the path starts with `::`.
    pub global: bool,
    /// The binding.
    pub binding: Binding,
    /// The item of a named `pub` re-export.
    pub item: Option<ItemId>,
    /// The file of the `use` item.
    pub file: FileId,
    /// The one-based line of the first attribute or keyword of the `use` item.
    /// In macro tokens, it is the line where the call starts.
    pub line: u32,
    /// The `cfg` conditions on the `use` item and on each enclosing node of
    /// its file.
    pub cfg: SharedList,
    /// True for `#[macro_use] extern crate`.
    pub macro_use: bool,
    /// True for an `extern crate` declaration.
    pub extern_crate: bool,
    /// True when the import exists only in test builds.
    pub test_only: bool,
    /// Where the name is in scope.
    pub scope: ImportScope,
}

/// The workspace module graph.
#[derive(Debug, Clone, Default)]
pub struct Graph {
    /// The crates, in the order of the members and their targets.
    pub crates: Vec<Crate>,
    /// The modules.
    pub modules: Vec<Module>,
    /// The items.
    pub items: Vec<Item>,
    /// The imports.
    pub imports: Vec<Import>,
    /// The references. Code outside the graph reads them through
    /// [`Graph::refs`] and [`Graph::reference`].
    refs: Vec<Ref>,
    /// The names of the references.
    symbols: Symbols,
    /// The `cfg` conditions of the references.
    cfgs: ListPool,
    /// The files of the items, the imports and the references, relative to the
    /// workspace root. A file in more than one crate has one entry for each
    /// crate, so compare the paths and not the ids.
    pub paths: Vec<String>,
    /// The crate and base module of each source file, including empty modules.
    pub file_modules: Vec<(FileId, CrateId, ModuleId)>,
    /// The number of parsed files, counted once for each crate.
    pub files: u32,
    /// The code that the graph does not have.
    pub gaps: Vec<Gap>,
    /// The `.rs` files under the root folders that no declaration reached.
    pub unreached: u32,
    /// The parsed files with a generator header or an `@generated` comment in
    /// the first lines. A generator writes their code, so no check reports it.
    pub generated_files: BTreeSet<String>,
    /// The modules with a macro call or an `include!` call at the level of
    /// the items. Such a module can have items that the graph does not see.
    pub macro_modules: BTreeSet<ModuleId>,
    /// The names that the `extern` blocks of each module declare. They are no
    /// items of the graph.
    pub extern_names: Vec<(ModuleId, ExternName)>,
    /// The crates with an extra file read through `include!` or a macro- or
    /// block-declared module.
    pub including_crates: BTreeSet<CrateId>,
    /// Item-position macro calls with their resolved module and reference range
    /// in `refs`.
    pub item_macro_calls: Vec<ItemMacroCall>,
}

/// One item-position macro call in the workspace graph.
#[derive(Debug, Clone)]
pub struct ItemMacroCall {
    /// Crate containing the call.
    pub krate: CrateId,
    /// Module containing the call.
    pub module: ModuleId,
    /// Normalized path segments of the macro invocation.
    pub path: Vec<String>,
    /// True when the path starts with `::`.
    pub global: bool,
    /// Range of token-tree reference indices in [`Graph::refs`].
    pub refs: std::ops::Range<usize>,
}

fn find_folder_macros(targets: &[(&Member, &Target)], parsed: &[CrateFiles]) -> FolderMacros {
    FolderMacros::find(targets.iter().zip(parsed).map(|((_, target), files)| {
        let proc_macro = CrateKind::of(target) == CrateKind::ProcMacro;
        (target.src_path.as_str(), proc_macro, files)
    }))
}

/// The parsed files of one crate.
struct CrateFiles {
    files: Vec<ParsedFile>,
    skipped: Vec<SkippedFile>,
    unreached: u32,
}

struct ParsedFile {
    path: String,
    module_path: Vec<String>,
    /// See [`crate::modules::Visit::is_mod_rs`].
    is_mod_rs: bool,
    under_cfg: bool,
    cfg_off: bool,
    /// True when only a test build loads the file.
    test_only: bool,
    generated: bool,
    facts: Arc<FileFacts>,
    extra: ExtraCode,
}

/// One literal `include!` file at module item level whose items, imports and
/// references join the enclosing module of the call.
struct IncludedFile {
    path: String,
    site: RawRef,
    generated: bool,
    facts: FileFacts,
}

/// The code of the extra files of one parsed file, see [`CodeFile`].
#[derive(Default)]
struct ExtraCode {
    /// Literal `include!` files at module item level.
    included: Vec<IncludedFile>,
    /// References from non-item-level `include!` files, macro/block-declared
    /// module files, and unresolvable `include!` call sites.
    refs: Vec<RawRef>,
    /// The module files that the graph cannot read or parse.
    unread: Vec<SkippedFile>,
    /// True when the graph tried to read a file.
    reads: bool,
}

/// The parsed facts and generated flag of one file for [`build_from`].
#[derive(Debug, Clone)]
pub struct GraphFile {
    /// The extracted module graph facts of the file. The graph shares them
    /// with the cache of the caller.
    pub facts: Arc<FileFacts>,
    /// True when the file has a generator header or an `@generated` marker.
    pub generated: bool,
}

/// Supplies parsed facts for one `(path, edition)` key during a graph build.
pub type Files<'a> = dyn Fn(&str, Edition) -> Result<GraphFile, Failure> + Sync + 'a;

/// Builds the graph of a workspace by reading and parsing files directly.
pub fn build(workspace: &Workspace, production: &Production) -> Graph {
    use crate::graph::extract::extract;
    use crate::source_set::{has_generated_marker, is_generated};

    let root = workspace.root.as_std_path();
    build_from(
        workspace,
        production,
        &|path, edition| {
            let source = fs::read_to_string(root.join(path))?;
            let generated = is_generated(&source) || has_generated_marker(&source);
            let facts = extract(&source, edition).map_err(Failure::Parse)?;
            Ok(GraphFile {
                facts: Arc::new(facts),
                generated,
            })
        },
        &|| {},
    )
}

/// Builds the graph of a workspace using `files` to load each source file.
/// Calls `parsed` after the last call of `files` and before the graph is
/// assembled. A caller that drops its cached facts in `parsed` lets the graph
/// take the facts of each file without a copy.
pub fn build_from(
    workspace: &Workspace,
    production: &Production,
    files: &Files<'_>,
    parsed: &dyn Fn(),
) -> Graph {
    build_inner(workspace, production, files, parsed, None)
}

/// Builds the graph of only the library and proc-macro targets of the members
/// that `keep` accepts, using `files` to load each source file. `keep` must
/// accept each member that a library of an accepted member depends on: a
/// dependency that is not in the graph resolves as an external crate.
pub fn build_libraries_from(
    workspace: &Workspace,
    keep: &dyn Fn(&Member) -> bool,
    files: &Files<'_>,
) -> Graph {
    build_inner(workspace, &Production::default(), files, &|| {}, Some(keep))
}

fn build_inner(
    workspace: &Workspace,
    production: &Production,
    files: &Files<'_>,
    on_parsed: &dyn Fn(),
    libraries_of: Option<&dyn Fn(&Member) -> bool>,
) -> Graph {
    crate::work::count(crate::work::Work::GraphBuilds);
    let root = workspace.root.as_std_path();
    let targets: Vec<(&Member, &Target)> = workspace
        .members
        .iter()
        .flat_map(|member| member.targets.iter().map(move |target| (member, target)))
        .filter(|(member, target)| {
            libraries_of.is_none_or(|keep| CrateKind::of(target).is_library() && keep(member))
        })
        .collect();
    let mut parsed = parse_all(root, &targets, files);
    let defined = collect_defined(&parsed);
    let dir_cache = DirCache::default();
    // `api` compares only the items, and the files of a folder macro have none.
    let folder_macros = if libraries_of.is_some() {
        FolderMacros::default()
    } else {
        find_folder_macros(&targets, &parsed)
    };
    let contexts: Vec<CrateContext<'_>> = targets
        .iter()
        .enumerate()
        .map(|(krate, (member, target))| CrateContext {
            root,
            package: Path::new(&member.manifest_path)
                .parent()
                .unwrap_or_else(|| Path::new("")),
            krate,
            edition: parse_edition(&target.edition),
            doctest: CrateKind::of(target).is_library() && target.doctest,
            defined: &defined,
            files,
            dir_cache: &dir_cache,
            folder_macros: &folder_macros,
        })
        .collect();
    for (context, crate_files) in contexts.iter().zip(&mut parsed) {
        for file in &mut crate_files.files {
            file.extra = extra_code(context, file);
        }
    }
    on_parsed();
    let mut graph = Graph::default();
    let libs = libraries(&targets, true);
    let own_libs = libraries(&targets, false);
    for (id, ((member, target), crate_files)) in targets.iter().zip(parsed).enumerate() {
        let libs = if member.consumer { &libs } else { &own_libs };
        let kind = CrateKind::of(target);
        let edition = parse_edition(&target.edition);
        let production = is_production(production, member, target, kind);
        let lib = libs
            .get(member.name.as_str())
            .copied()
            .filter(|lib| *lib != id);
        let externs = externs_of(member, kind, lib, libs, workspace);
        let doc_externs = if kind.is_library() && target.doctest {
            let mut names = externs_of(member, CrateKind::Test, Some(id), libs, workspace);
            names.retain(|name| name.target != Some(id) || name.name == crate_name(&target.name));
            names
        } else {
            Vec::new()
        };
        let root_module = graph.modules.len();
        graph.modules.push(Module {
            parent: None,
            path: Vec::new(),
            item: None,
            allow_dead: false,
        });
        graph.crates.push(Crate {
            package: member.name.clone(),
            name: crate_name(&target.name),
            kind,
            production,
            edition,
            root_module,
            externs,
            features: member.features.clone(),
            published: member.published,
            consumer: member.consumer,
            required_features: target.required_features.clone(),
            doc_externs,
        });
        let generated = crate_files.files.iter().filter(|file| file.generated);
        graph
            .generated_files
            .extend(generated.map(|file| file.path.clone()));
        add_files(&mut graph, &contexts[id], crate_files);
    }
    graph.symbols.finish();
    graph.cfgs.finish();
    add_include_gaps(&mut graph);
    graph.gaps.sort_by(|a, b| {
        (a.krate, &a.path, a.line, a.api_relevant).cmp(&(b.krate, &b.path, b.line, b.api_relevant))
    });
    graph.gaps.dedup();
    crate::work::add(crate::work::Work::Refs, graph.refs.len());
    crate::work::add(crate::work::Work::Items, graph.items.len());
    crate::work::add(crate::work::Work::Imports, graph.imports.len());
    graph
}

/// The module declarations of every macro definition in the workspace.
fn collect_defined(parsed: &[CrateFiles]) -> DefinedModules {
    let mut defined = DefinedModules::default();
    for files in parsed {
        for file in &files.files {
            defined.merge(&file.facts.defined);
        }
    }
    defined
}

/// The library of each package, by package name. A workspace crate links
/// only to workspace libraries, so `consumers` is false for it. A consumer
/// crate links to both.
fn libraries<'w>(targets: &[(&'w Member, &Target)], consumers: bool) -> BTreeMap<&'w str, CrateId> {
    targets
        .iter()
        .enumerate()
        .filter(|(_, (member, target))| {
            CrateKind::of(target).is_library() && (consumers || !member.consumer)
        })
        .map(|(id, (member, _))| (member.name.as_str(), id))
        .collect()
}

/// True for a production binary. A consumer binary, for example a fuzz
/// target, is a real user, so it is one too.
fn is_production(
    production: &Production,
    member: &Member,
    target: &Target,
    kind: CrateKind,
) -> bool {
    kind == CrateKind::Bin
        && (production.bins.is_empty()
            || member.consumer
            || production
                .bins
                .iter()
                .any(|(package, bin)| *package == member.name && *bin == target.name))
}

/// Parses the files of each target. The targets run on parallel threads.
fn parse_all(root: &Path, targets: &[(&Member, &Target)], files: &Files<'_>) -> Vec<CrateFiles> {
    let lists = FolderLists::new(root);
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, crate::source_set::MAX_WORKERS);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<Option<CrateFiles>>> = std::sync::Mutex::new(
        std::iter::repeat_with(|| None)
            .take(targets.len())
            .collect(),
    );
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((_, target)) = targets.get(index) else {
                        break;
                    };
                    let parsed = parse_target(root, target, files, &lists);
                    if let Ok(mut slots) = results.lock() {
                        slots[index] = Some(parsed);
                    }
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_default()
        .into_iter()
        .map(|files| {
            files.unwrap_or(CrateFiles {
                files: Vec::new(),
                skipped: Vec::new(),
                unreached: 0,
            })
        })
        .collect()
}

fn format_failure(failure: Failure) -> String {
    match failure {
        Failure::Read(err) => format!("cannot read the file: {err}"),
        Failure::Parse(outcome) => format!("the parse failed: {outcome:?}"),
    }
}

fn parse_target(
    root: &Path,
    target: &Target,
    files: &Files<'_>,
    lists: &FolderLists,
) -> CrateFiles {
    let edition = parse_edition(&target.edition);
    let roots = [TargetRoot {
        path: target.src_path.clone(),
        edition,
        test_only: false,
    }];
    let walked = walk(root, &roots, |visit, skipped| {
        let GraphFile {
            mut facts,
            generated,
        } = files(&visit.path, visit.edition).map_err(format_failure)?;
        declare_folders(root, visit, &mut facts, skipped);
        let modules = facts.modules.clone();
        Ok((
            ParsedFile {
                path: visit.path.clone(),
                module_path: visit.module_path.clone(),
                is_mod_rs: visit.is_mod_rs,
                under_cfg: visit.under_cfg,
                cfg_off: visit.cfg_off,
                test_only: visit.test_only,
                generated,
                facts,
                extra: ExtraCode::default(),
            },
            modules,
        ))
    });
    let unreached = walked.unreached(lists);
    CrateFiles {
        files: walked.files,
        skipped: walked.skipped,
        unreached,
    }
}

/// Adds a module for each file that an `automod::dir!` call of the file
/// declares.
fn declare_folders(
    root: &Path,
    visit: &Visit,
    facts: &mut Arc<FileFacts>,
    skipped: &mut Vec<SkippedFile>,
) {
    if facts.module_folders.is_empty() {
        return;
    }
    let facts = Arc::make_mut(facts);
    for (template, folder) in std::mem::take(&mut facts.module_folders) {
        for decl in folder_files(root, visit, &folder, skipped) {
            facts.items.push(RawItem {
                name: decl.name.clone(),
                ..template.clone()
            });
            facts.modules.push(decl);
        }
    }
}

/// True when `member` also has `link` as a normal dependency, with the same
/// name, platform and feature condition.
fn normal_link(member: &Member, link: &Link) -> bool {
    member.links.iter().any(|other| {
        other.kind == LinkKind::Normal
            && other.workspace == link.workspace
            && other.package == link.package
            && other.rename == link.rename
            && other.platform == link.platform
            && other.optional == link.optional
    })
}

fn externs_of(
    member: &Member,
    kind: CrateKind,
    own_lib: Option<CrateId>,
    libs: &BTreeMap<&str, CrateId>,
    workspace: &Workspace,
) -> Vec<Extern> {
    let mut names = Vec::new();
    if let (Some(lib), true) = (
        own_lib,
        kind != CrateKind::Lib && kind != CrateKind::ProcMacro,
    ) {
        let lib_name = member
            .targets
            .iter()
            .find(|target| CrateKind::of(target).is_library())
            .map_or_else(
                || crate_name(&member.name),
                |target| crate_name(&target.name),
            );
        names.push(Extern {
            name: lib_name,
            target: Some(lib),
            platform: None,
            optional: false,
            dev: false,
        });
    }
    let wanted = |link_kind: LinkKind| match kind {
        CrateKind::Build => link_kind == LinkKind::Build,
        // The unit tests of a library or a binary can use the dev-dependencies.
        _ => link_kind != LinkKind::Build,
    };
    for link in member.links.iter().filter(|link| wanted(link.kind)) {
        let target = libs
            .get(link.package.as_str())
            .copied()
            .filter(|_| link.workspace);
        let lib_name = target
            .and_then(|_| {
                workspace
                    .members
                    .iter()
                    .find(|other| other.name == link.package)
            })
            .and_then(|other| {
                other
                    .targets
                    .iter()
                    .find(|target| CrateKind::of(target).is_library())
            })
            .map_or_else(
                || crate_name(&link.package),
                |target| crate_name(&target.name),
            );
        let name = link.rename.as_deref().map_or(lib_name, crate_name);
        names.push(Extern {
            name,
            target,
            platform: link.platform.clone(),
            optional: link.optional,
            dev: link.kind == LinkKind::Dev && !normal_link(member, link),
        });
    }
    names.sort_by(|a, b| a.name.cmp(&b.name).then(a.target.cmp(&b.target)));
    names.dedup();
    names
}

/// Caches lowercase ASCII entry names per workspace folder to skip repeated
/// `stat` calls when macro-declared module files do not exist.
#[derive(Default)]
struct DirCache {
    entries: RefCell<FxHashMap<PathBuf, Option<FxHashSet<String>>>>,
}

impl DirCache {
    /// Returns false when `folder` has a cached listing (or does not exist)
    /// and holds neither `<name>.rs` nor `<name>`.
    fn may_contain_module(&self, root: &Path, folder: &Path, name: &str) -> bool {
        if !name.is_ascii() {
            return true;
        }
        let mut cache = self.entries.borrow_mut();
        let entry = cache.entry(folder.to_path_buf()).or_insert_with(|| {
            match fs::read_dir(root.join(folder)) {
                Ok(dir) => {
                    let mut names = FxHashSet::default();
                    for item in dir {
                        let Ok(item) = item else {
                            return None;
                        };
                        if let Some(entry_name) = item.file_name().to_str()
                            && entry_name.is_ascii()
                        {
                            names.insert(entry_name.to_ascii_lowercase());
                        }
                    }
                    Some(names)
                }
                Err(error) if missing(&error) => Some(FxHashSet::default()),
                Err(_) => None,
            }
        });
        let Some(names) = entry.as_ref() else {
            return true;
        };
        let lower = name.to_ascii_lowercase();
        names.contains(&lower) || names.contains(&format!("{lower}.rs"))
    }
}

/// The crate that [`add_files`] adds the files of.
struct CrateContext<'a> {
    root: &'a Path,
    package: &'a Path,
    krate: CrateId,
    edition: Edition,
    doctest: bool,
    defined: &'a DefinedModules,
    files: &'a Files<'a>,
    dir_cache: &'a DirCache,
    folder_macros: &'a FolderMacros,
}

fn add_files(graph: &mut Graph, context: &CrateContext<'_>, files: CrateFiles) {
    graph.gaps.extend(
        files
            .skipped
            .into_iter()
            .map(|file| Gap::unread(context.krate, file)),
    );
    graph.unreached += files.unreached;
    let mut by_path: BTreeMap<Vec<String>, ModuleId> = BTreeMap::new();
    by_path.insert(Vec::new(), graph.crates[context.krate].root_module);
    for file in files.files {
        add_file(graph, &mut by_path, context, file);
    }
}

/// Adds the items, the imports and the references of one file to the graph.
fn add_file(
    graph: &mut Graph,
    by_path: &mut BTreeMap<Vec<String>, ModuleId>,
    context: &CrateContext<'_>,
    file: ParsedFile,
) {
    graph.files += 1;
    let file_id = FileId::try_from(graph.paths.len()).unwrap_or(FileId::MAX);
    graph.paths.push(file.path.clone());
    let mut modules = FileModules {
        by_path,
        base: file.module_path.clone(),
        last: None,
    };
    let module = module_id(graph, modules.by_path, &modules.base);
    graph.file_modules.push((file_id, context.krate, module));
    if file.facts.allow_dead {
        graph.modules[module].allow_dead = true;
    }
    let ids = add_items(graph, &mut modules, context.krate, &file, file_id);
    add_extern_names(graph, &mut modules, &file.facts, &SharedList::default());
    for path in item_macro_paths(&modules.base, &file.facts) {
        let module = module_id(graph, modules.by_path, &path);
        graph.macro_modules.insert(module);
    }
    let ParsedFile {
        path,
        under_cfg,
        cfg_off,
        test_only,
        facts,
        extra,
        ..
    } = file;
    // Another target or the cache of the caller can still hold the facts.
    let mut facts = Arc::unwrap_or_clone(facts);
    let site_cfg = SharedList::default();
    let base_flags = FileFlags {
        under_cfg,
        cfg_off,
        test_only,
    };
    add_uses(
        graph,
        &mut modules,
        context.krate,
        std::mem::take(&mut facts.uses),
        &ids,
        file_id,
        base_flags.test_only,
        &site_cfg,
    );
    if extra.reads {
        graph.including_crates.insert(context.krate);
    }
    graph.gaps.extend(
        extra
            .unread
            .into_iter()
            .map(|file| Gap::unread(context.krate, file)),
    );
    for included in extra.included {
        add_included_file(graph, &mut modules, context, included, base_flags);
    }
    let macro_calls = std::mem::take(&mut facts.item_macro_calls);
    add_refs(
        graph,
        &mut modules,
        context,
        file_refs(context, &path, facts, extra.refs),
        &macro_calls,
        &ids,
        file_id,
        base_flags,
        &site_cfg,
    );
}

/// Module-level flags inherited by files included from a parsed file.
#[derive(Clone, Copy)]
struct FileFlags {
    under_cfg: bool,
    cfg_off: bool,
    test_only: bool,
}

/// Adds the items, imports and references of a module-level literal `include!`
/// file to the enclosing module of its call site.
fn add_included_file(
    graph: &mut Graph,
    modules: &mut FileModules<'_>,
    context: &CrateContext<'_>,
    mut included: IncludedFile,
    flags: FileFlags,
) {
    if included.generated {
        graph.generated_files.insert(included.path.clone());
    }
    let file_id = FileId::try_from(graph.paths.len()).unwrap_or(FileId::MAX);
    graph.paths.push(included.path.clone());
    let mut inc_base = modules.base.clone();
    inc_base.extend(included.site.inline.iter().cloned());
    let mut inc_modules = FileModules {
        by_path: modules.by_path,
        base: inc_base,
        last: None,
    };
    if included.facts.allow_dead {
        let module = module_id(graph, inc_modules.by_path, &inc_modules.base);
        graph.modules[module].allow_dead = true;
    }
    let inc_flags = FileFlags {
        under_cfg: flags.under_cfg || included.site.under_cfg,
        cfg_off: flags.cfg_off || included.site.under_cfg,
        test_only: flags.test_only || included.site.test_only,
    };
    let ids = add_raw_items(
        graph,
        &mut inc_modules,
        &included.facts.items,
        ItemScope {
            krate: context.krate,
            file_id,
            under_cfg: inc_flags.under_cfg,
            test_only: inc_flags.test_only,
            cfg: &included.site.cfg,
        },
    );
    add_extern_names(graph, &mut inc_modules, &included.facts, &included.site.cfg);
    for path in item_macro_paths(&inc_modules.base, &included.facts) {
        let module = module_id(graph, inc_modules.by_path, &path);
        graph.macro_modules.insert(module);
    }
    add_uses(
        graph,
        &mut inc_modules,
        context.krate,
        std::mem::take(&mut included.facts.uses),
        &ids,
        file_id,
        inc_flags.test_only,
        &included.site.cfg,
    );
    let mut inc_facts = included.facts;
    let macro_calls = std::mem::take(&mut inc_facts.item_macro_calls);
    add_refs(
        graph,
        &mut inc_modules,
        context,
        file_refs(context, &included.path, inc_facts, Vec::new()),
        &macro_calls,
        &ids,
        file_id,
        inc_flags,
        &included.site.cfg,
    );
}

#[allow(clippy::too_many_arguments, reason = "graph assembly helper")]
fn add_uses(
    graph: &mut Graph,
    modules: &mut FileModules<'_>,
    krate: CrateId,
    uses: Vec<crate::graph::extract::RawUse>,
    ids: &[ItemId],
    file_id: FileId,
    test_only: bool,
    site_cfg: &SharedList,
) {
    for mut raw in uses {
        if !site_cfg.is_empty() {
            raw.cfg = site_cfg.joined(&raw.cfg);
        }
        raw.test_only |= test_only;
        let module = modules.inline(graph, &raw.inline);
        graph
            .imports
            .push(import_of(raw, krate, module, ids, file_id));
    }
}

#[allow(clippy::too_many_arguments, reason = "graph assembly helper")]
fn add_refs(
    graph: &mut Graph,
    modules: &mut FileModules<'_>,
    context: &CrateContext<'_>,
    refs: Vec<RawRef>,
    macro_calls: &[RawMacroCall],
    ids: &[ItemId],
    file_id: FileId,
    flags: FileFlags,
    site_cfg: &SharedList,
) {
    let mut index_map = if macro_calls.is_empty() {
        Vec::new()
    } else {
        vec![usize::MAX; refs.len()]
    };
    for (raw_idx, mut raw) in refs.into_iter().enumerate() {
        if raw.origin == Origin::Doc && !context.doctest {
            continue;
        }
        let module = modules.inline(graph, &raw.inline);
        raw.test_only |= flags.test_only;
        raw.under_cfg |= flags.cfg_off;
        if !site_cfg.is_empty() {
            raw.cfg = site_cfg.joined(&raw.cfg);
        }
        let place = Place {
            krate: context.krate,
            module,
            owner: raw.owner.map(|index| ids[index]),
            file: file_id,
        };
        if !index_map.is_empty() {
            index_map[raw_idx] = graph.refs.len();
        }
        graph.add_ref(&place, &raw);
    }
    for call in macro_calls {
        let start = index_map[call.refs.start];
        let end = index_map[call.refs.end - 1].saturating_add(1);
        if start < end && start != usize::MAX {
            let module = modules.inline(graph, &call.inline);
            graph.item_macro_calls.push(ItemMacroCall {
                krate: context.krate,
                module,
                path: call.path.clone(),
                global: call.global,
                refs: start..end,
            });
        }
    }
}

/// Scope inherited by every item of a file or an included file.
#[derive(Clone, Copy)]
struct ItemScope<'a> {
    krate: CrateId,
    file_id: FileId,
    under_cfg: bool,
    test_only: bool,
    cfg: &'a SharedList,
}

/// Adds the items of one file to the graph, and returns their ids in the
/// order of the file facts.
fn add_items(
    graph: &mut Graph,
    modules: &mut FileModules<'_>,
    krate: CrateId,
    file: &ParsedFile,
    file_id: FileId,
) -> Vec<ItemId> {
    add_raw_items(
        graph,
        modules,
        &file.facts.items,
        ItemScope {
            krate,
            file_id,
            under_cfg: file.under_cfg,
            test_only: file.test_only,
            cfg: &SharedList::default(),
        },
    )
}

fn add_raw_items(
    graph: &mut Graph,
    modules: &mut FileModules<'_>,
    items: &[RawItem],
    scope: ItemScope<'_>,
) -> Vec<ItemId> {
    let mut ids = Vec::with_capacity(items.len());
    for raw in items {
        let module = modules.inline(graph, &raw.inline);
        let id = graph.items.len();
        ids.push(id);
        let test_only = raw.test_only || scope.test_only || module_is_test(graph, module);
        let child_module = (raw.kind == ItemKind::Module).then(|| {
            let mut child = modules.base.clone();
            child.extend(raw.inline.iter().cloned());
            match raw.block_module {
                Some(block_id) => child.push(format!("{}#{block_id}", raw.name)),
                None => child.push(raw.name.clone()),
            }
            let child_id = module_id(graph, modules.by_path, &child);
            // A test build can declare the module a second time, with a mock
            // file. The module is then not test code.
            let mock = test_only
                && graph.modules[child_id]
                    .item
                    .is_some_and(|known| !graph.items[known].test_only);
            if !mock {
                graph.modules[child_id].item = Some(id);
            }
            child_id
        });
        graph.items.push(Item {
            krate: scope.krate,
            module,
            name: raw.name.clone(),
            kind: raw.kind,
            vis: raw.vis.clone(),
            file: scope.file_id,
            line: raw.line,
            column: raw.column,
            end_line: raw.end_line,
            end_column: raw.end_column,
            vis_span: raw.vis_span,
            in_use_group: raw.in_use_group,
            parent: None,
            impl_self: raw.impl_self.clone(),
            impl_trait: raw.impl_trait.clone(),
            alias_target: raw.alias_target.clone(),
            alias_rhs: raw.alias_rhs.clone(),
            child_module,
            test_only,
            under_cfg: raw.under_cfg || scope.under_cfg,
            cfg: scope.cfg.joined(&raw.cfg),
            flags: raw.flags,
        });
    }
    for (raw, id) in items.iter().zip(&ids) {
        graph.items[*id].parent = raw.parent.map(|parent| ids[parent]);
    }
    ids
}

/// The module lookup of one file.
struct FileModules<'a> {
    by_path: &'a mut BTreeMap<Vec<String>, ModuleId>,
    /// The module path of the file.
    base: Vec<String>,
    /// The last inline module path and its module. Most items, imports and
    /// references have the same inline modules as the one before them.
    last: Option<(SharedList, ModuleId)>,
}

impl FileModules<'_> {
    /// The module of an inline module path under the module path of the file.
    /// The first use of a path makes the module, so the order of the calls
    /// sets the module ids.
    fn inline(&mut self, graph: &mut Graph, inline: &SharedList) -> ModuleId {
        if let Some((last, module)) = &self.last
            && last == inline
        {
            return *module;
        }
        let mut path = self.base.clone();
        path.extend(inline.iter().cloned());
        let module = module_id(graph, self.by_path, &path);
        self.last = Some((inline.clone(), module));
        module
    }
}

/// Adds the names that the `extern` blocks of one file declare. `site_cfg` holds
/// the conditions of the place that includes the file.
fn add_extern_names(
    graph: &mut Graph,
    modules: &mut FileModules<'_>,
    facts: &FileFacts,
    site_cfg: &SharedList,
) {
    for (inline, declared) in &facts.extern_names {
        let module = modules.inline(graph, inline);
        let mut declared = declared.clone();
        declared.cfg = site_cfg.joined(&declared.cfg);
        graph.extern_names.push((module, declared));
    }
}

/// The module paths of the macro calls and the `include!` calls at the level
/// of the items of one file.
fn item_macro_paths(base: &[String], facts: &FileFacts) -> Vec<Vec<String>> {
    facts
        .refs
        .iter()
        .filter(|raw| raw.owner.is_none() && matches!(raw.kind, RefKind::Macro(_)))
        .chain(
            facts
                .code_includes
                .iter()
                .map(|include| &include.site)
                .filter(|site| site.owner.is_none()),
        )
        .map(|raw| {
            let mut path = base.to_vec();
            path.extend(raw.inline.iter().cloned());
            path
        })
        .collect()
}

/// The code of the files that one file includes as code, and of the module
/// files that macros or blocks declare. It does not read the graph, so the
/// reads are complete before the assembly starts.
fn extra_code(context: &CrateContext<'_>, file: &ParsedFile) -> ExtraCode {
    let declared = declared_files(context, &file.path, file.is_mod_rs, &file.facts);
    let mut reading = Reading {
        budget: MAX_INCLUDED_FILES,
        unread: Vec::new(),
    };
    let files = file
        .facts
        .code_includes
        .iter()
        .map(|include| {
            let include_items = include.site.owner.is_none();
            Ok(include_file(&file.path, include.clone(), include_items))
        })
        .chain(declared)
        .collect();
    let mut extra = ExtraCode::default();
    included_code(
        context,
        &mut vec![file.path.clone()],
        files,
        &mut reading,
        &mut extra,
    );
    extra.unread = reading.unread;
    extra.reads = reading.budget < MAX_INCLUDED_FILES;
    extra
}

/// The references of one file, with `extra`, the references of its extra
/// files, and the references of the documentation files that it includes.
fn file_refs(
    context: &CrateContext<'_>,
    path: &str,
    facts: FileFacts,
    extra: Vec<RawRef>,
) -> Vec<RawRef> {
    let mut refs = facts.refs;
    refs.extend(extra);
    refs.extend(file_docs(
        context,
        path,
        &facts.doc_includes,
        facts.doc_link_includes,
    ));
    refs
}

fn import_of(
    raw: crate::graph::extract::RawUse,
    krate: CrateId,
    module: ModuleId,
    ids: &[ItemId],
    file: FileId,
) -> Import {
    Import {
        krate,
        module,
        vis: raw.vis,
        path: raw.path.into_iter().map(unraw).collect(),
        global: raw.global,
        binding: raw.binding,
        item: raw.item.map(|index| ids[index]),
        file,
        line: raw.line,
        cfg: raw.cfg,
        macro_use: raw.macro_use,
        extern_crate: raw.extern_crate,
        test_only: raw.test_only,
        scope: raw.scope,
    }
}

/// [`plain`] for an owned name. It copies only a name with the prefix.
fn unraw(name: String) -> String {
    match plain(&name) {
        plain if plain.len() == name.len() => name,
        plain => plain.to_owned(),
    }
}

fn module_is_test(graph: &Graph, module: ModuleId) -> bool {
    let mut current = Some(module);
    while let Some(id) = current {
        if graph.modules[id]
            .item
            .is_some_and(|item| graph.items[item].test_only)
        {
            return true;
        }
        current = graph.modules[id].parent;
    }
    false
}

fn module_id(
    graph: &mut Graph,
    by_path: &mut BTreeMap<Vec<String>, ModuleId>,
    path: &[String],
) -> ModuleId {
    if let Some(id) = by_path.get(path) {
        return *id;
    }
    let parent = module_id(graph, by_path, &path[..path.len() - 1]);
    let id = graph.modules.len();
    graph.modules.push(Module {
        parent: Some(parent),
        path: path
            .iter()
            .map(|segment| {
                segment
                    .split_once('#')
                    .map_or_else(|| segment.clone(), |(name, _)| name.to_owned())
            })
            .collect(),
        item: None,
        allow_dead: false,
    });
    by_path.insert(path.to_vec(), id);
    id
}

/// The maximum number of extra files that the graph reads for one file:
/// `include!` files, macro-declared or block-declared module files, and the
/// files that they declare. An `include!` file over this budget keeps the
/// `include` reference at the call.
const MAX_INCLUDED_FILES: u32 = 256;

/// The maximum depth of nested `include!` files and their module files.
const MAX_INCLUDE_DEPTH: usize = 8;

/// A file that the graph reads only for its references: an `include!` file, a
/// module file that an `include!` file declares, or a module file that a macro
/// definition or a block declares.
struct CodeFile {
    /// The path, relative to the workspace root, when the file can exist.
    path: Option<String>,
    /// The call, in the module of the code of the file.
    site: RawRef,
    /// See [`crate::modules::Visit::is_mod_rs`]. rustc also starts the module
    /// files of an `include!` file in the folder of that file.
    is_mod_rs: bool,
    /// True for an `include!` file. A macro can drop a declaration, so its
    /// file is not required.
    required: bool,
    /// True for a module-level literal `include!` file whose items and imports
    /// join the enclosing module of the call.
    include_items: bool,
    /// True for a file in the folder of a folder macro. The folder sets the
    /// number of these files, so they are not part of the budget.
    listed: bool,
}

/// The file of a literal `include!` call in `file`.
fn include_file(file: &str, include: CodeInclude, include_items: bool) -> CodeFile {
    let folder = Path::new(file).parent().unwrap_or_else(|| Path::new(""));
    CodeFile {
        path: normalize(&folder.join(&include.path)),
        site: include.site,
        is_mod_rs: true,
        required: true,
        include_items,
        listed: false,
    }
}

/// The file of a module declaration in `file`, or `None` when no file exists.
/// A macro can drop a declaration in its tokens, so a file that does not exist
/// is no problem.
fn module_file(
    context: &CrateContext<'_>,
    file: &str,
    is_mod_rs: bool,
    decl: &ModuleDecl,
    site: RawRef,
) -> Option<Result<CodeFile, SkippedFile>> {
    let dir = child_dir(file, is_mod_rs);
    if decl.path_attr.is_none() && decl.inline_folder.is_none() {
        let mut folder = dir.clone();
        folder.extend(&decl.inline_path);
        if !context
            .dir_cache
            .may_contain_module(context.root, &folder, &decl.name)
        {
            return None;
        }
    }
    let resolved = resolve_module(context.root, file, &dir, decl)?;
    Some(resolved.map(|(path, is_mod_rs)| CodeFile {
        path: Some(path),
        site,
        is_mod_rs,
        required: false,
        include_items: false,
        listed: false,
    }))
}

/// The module files that the code of one file declares and that the walk of the
/// crate does not follow. The graph reads them only for their references.
fn declared_files(
    context: &CrateContext<'_>,
    path: &str,
    is_mod_rs: bool,
    facts: &FileFacts,
) -> Vec<Result<CodeFile, SkippedFile>> {
    let mut inaccessible = FxHashSet::default();
    let macro_decls = macro_declarations(context.defined, facts)
        .into_iter()
        .map(|(decl, place)| (decl, place, false));
    let block_decls = facts
        .block_modules
        .iter()
        .cloned()
        .map(|(decl, place)| (decl, place, true));
    macro_decls
        .chain(block_decls)
        .filter_map(|(decl, mut place, include_items)| {
            let guessed = matches!(place.kind, RefKind::Path { .. })
                && matches!(place.origin, Origin::Macro | Origin::PublicMacro);
            if guessed && inaccessible.contains(&decl.inline_path) {
                return None;
            }
            if decl.cfg_off && !place.cfg.iter().any(|cond| cond == UNKNOWN_CFG) {
                place.cfg = place.cfg.extended(&[UNKNOWN_CFG.to_owned()]);
            }
            let inline = if include_items {
                place.inline
            } else {
                decl.module_path().into()
            };
            let site = RawRef {
                inline,
                test_only: place.test_only || decl.test_only,
                under_cfg: place.under_cfg || decl.cfg_off,
                ..place
            };
            let mut file = module_file(context, path, is_mod_rs, &decl, site)?;
            if let Ok(code) = &mut file {
                code.include_items = include_items;
            }
            // Each name in the macro input can be a module. Report a folder
            // that blocks all of those probes once, without a guessed name.
            if guessed && let Err(error) = &mut file {
                let mut folder = child_dir(path, is_mod_rs);
                folder.extend(&decl.inline_path);
                if let Err(cause) = fs::metadata(context.root.join(&folder).join("."))
                    && !missing(&cause)
                    && let Some(path) = normalize(&folder)
                {
                    inaccessible.insert(decl.inline_path);
                    error.path = path;
                    error.reason = format!("cannot access the module folder: {cause}");
                }
            }
            Some(file)
        })
        .chain(
            context
                .folder_macros
                .files(context.root, path, is_mod_rs, facts)
                .into_iter()
                .map(Ok),
        )
        .collect()
}

/// The module declarations that the macro definitions of the workspace can make
/// at the macro calls of one file, each with the reference at its place. The
/// graph does not expand a macro, so each definition counts for each call at
/// the level of the items. A module that the file declares stays out, because
/// the walk of the crate follows it.
fn macro_declarations(defined: &DefinedModules, facts: &FileFacts) -> Vec<(ModuleDecl, RawRef)> {
    let walked: BTreeSet<Vec<String>> = facts.modules.iter().map(ModuleDecl::module_path).collect();
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    let all: Vec<(ModuleDecl, &RawRef)> = facts
        .refs
        .iter()
        .filter(|raw| raw.owner.is_none())
        .flat_map(|place| {
            declarations_at(defined, place)
                .into_iter()
                .map(move |decl| (decl, place))
        })
        .collect();
    // The first place of a module decides if its references are test code, so
    // the places and declarations in test code come last.
    for test_only in [false, true] {
        for (decl, place) in &all {
            if (place.test_only || decl.test_only) != test_only {
                continue;
            }
            let module = decl.module_path();
            let folder = decl
                .inline_folder
                .as_ref()
                .map(|folder| (folder.from_file_folder, folder.path.clone()));
            let key = (module.clone(), folder, decl.path_attr.clone());
            if walked.contains(&module) || !seen.insert(key) {
                continue;
            }
            let mut place = (*place).clone();
            place.cfg = place.cfg.extended(&[UNKNOWN_CFG.to_owned()]);
            found.push((decl.clone(), place));
        }
    }
    found
}

/// The module declarations that `defined` can make at `place`.
fn declarations_at(defined: &DefinedModules, place: &RawRef) -> Vec<ModuleDecl> {
    let mut decls = match &place.kind {
        RefKind::Macro(_) => defined.named.clone(),
        RefKind::Path { segments, .. }
            if defined.from_input
                && matches!(place.origin, Origin::Macro | Origin::PublicMacro) =>
        {
            segments
                .iter()
                .map(|segment| ModuleDecl {
                    name: unraw(segment.clone()),
                    inline_path: Vec::new(),
                    inline_folder: None,
                    path_attr: None,
                    under_cfg: true,
                    cfg_off: true,
                    test_only: false,
                })
                .collect()
        }
        _ => Vec::new(),
    };
    if !place.inline.is_empty() {
        for decl in &mut decls {
            let mut path = place.inline.to_vec();
            path.extend(std::mem::take(&mut decl.inline_path));
            decl.inline_path = path;
        }
    }
    decls
}

/// `raw`, a reference in an included file, at the place of the call `site`.
/// The code is part of the module of the call, so the reference gets the
/// inline modules, the owner and the test state of the call.
fn at_site(site: &RawRef, raw: RawRef) -> RawRef {
    RawRef {
        inline: site.inline.joined(&raw.inline),
        owner: site.owner,
        kind: raw.kind,
        origin: raw.origin,
        test_only: raw.test_only || site.test_only,
        under_cfg: site.under_cfg || raw.under_cfg,
        line: site.line,
        cfg: site.cfg.joined(&raw.cfg),
        output: false,
        invocation: false,
        included: true,
    }
}

/// The read of the extra files of one file.
struct Reading {
    /// The number of files that the graph can still read.
    budget: u32,
    /// The module files that the graph cannot read or parse.
    unread: Vec<SkippedFile>,
}

/// Reads the files that `include!("path")` reaches and the module files that
/// they declare. Module-level literal `include!` files contribute their items,
/// imports and references to `extra.included`. Other files contribute only
/// references to `extra.refs`. `chain` holds the file of the call and the files
/// that include it. When an `include!` file cannot be read or parsed, is on the
/// chain, is too deep or is over the budget, the `include` reference at the
/// call stays. A module file that cannot be read or parsed goes into
/// `reading.unread`.
fn included_code(
    context: &CrateContext<'_>,
    chain: &mut Vec<String>,
    files: Vec<Result<CodeFile, SkippedFile>>,
    reading: &mut Reading,
    extra: &mut ExtraCode,
) {
    for file in files {
        let file = match file {
            Ok(file) => file,
            Err(error) => {
                reading.unread.push(error);
                continue;
            }
        };
        let site = file.site;
        // The graph has the code of a file on the chain.
        let Some(path) = file.path.filter(|path| !chain.contains(path)) else {
            if file.required {
                extra.refs.push(site);
            }
            continue;
        };
        let budget = (!file.listed).then_some(&mut reading.budget);
        let (facts, generated) = match read_code(context, &path, chain.len(), budget) {
            Ok(loaded) => loaded,
            Err(_) if file.required => {
                extra.refs.push(site);
                continue;
            }
            Err(reason) => {
                reading.unread.push(SkippedFile { path, reason });
                continue;
            }
        };
        let nested = nested_files(
            context,
            &path,
            file.is_mod_rs,
            &site,
            file.include_items,
            &facts,
        );
        if file.include_items {
            extra.included.push(IncludedFile {
                path: path.clone(),
                site,
                generated,
                facts,
            });
        } else {
            extra.refs.extend(code_refs(context, &path, &site, facts));
        }
        chain.push(path);
        included_code(context, chain, nested, reading, extra);
        chain.pop();
    }
}

/// The facts and generated flag of an extra file, or the reason that the graph
/// does not have them. `depth` is the number of files on the chain to this
/// file. A file with no `budget` does not count.
fn read_code(
    context: &CrateContext<'_>,
    path: &str,
    depth: usize,
    budget: Option<&mut u32>,
) -> Result<(FileFacts, bool), String> {
    if depth > MAX_INCLUDE_DEPTH {
        return Err(format!(
            "more than {MAX_INCLUDE_DEPTH} files include each other"
        ));
    }
    if let Some(budget) = budget {
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| format!("one file includes more than {MAX_INCLUDED_FILES} files"))?;
    }
    (context.files)(path, context.edition)
        .map(|file| (Arc::unwrap_or_clone(file.facts), file.generated))
        .map_err(format_failure)
}

/// The files that the code of an included file reads: its `include!` calls, its
/// module declarations, also in macro calls. `site` is the place of the file.
fn nested_files(
    context: &CrateContext<'_>,
    path: &str,
    is_mod_rs: bool,
    site: &RawRef,
    include_items: bool,
    facts: &FileFacts,
) -> Vec<Result<CodeFile, SkippedFile>> {
    let includes = facts.code_includes.iter().map(|include| {
        let nested_items = include_items && include.site.owner.is_none();
        let include = CodeInclude {
            path: include.path.clone(),
            site: at_site(site, include.site.clone()),
        };
        Ok(include_file(path, include, nested_items))
    });
    let modules = facts.modules.iter().filter_map(|decl| {
        let mut items = facts.items.iter().filter(|item| {
            item.kind == ItemKind::Module
                && item.name == decl.name
                && *item.inline == decl.inline_path
        });
        // Two declarations of one module have different conditions, and the
        // declaration does not show which conditions are its own.
        let cfg = match (items.next(), items.next()) {
            (Some(item), None) => item.cfg.clone(),
            _ => vec![UNKNOWN_CFG.to_owned()].into(),
        };
        let raw = RawRef {
            inline: decl.module_path().into(),
            test_only: decl.test_only,
            cfg,
            ..site.clone()
        };
        module_file(context, path, is_mod_rs, decl, at_site(site, raw)).map(|result| {
            result.map(|file| CodeFile {
                include_items,
                ..file
            })
        })
    });
    let declared = declared_files(context, path, is_mod_rs, facts)
        .into_iter()
        .map(|result| {
            result.map(|file| CodeFile {
                site: at_site(site, file.site),
                ..file
            })
        });
    includes.chain(modules).chain(declared).collect()
}

/// The references of the code and the documentation of one included file at
/// the place `site`.
fn code_refs(
    context: &CrateContext<'_>,
    path: &str,
    site: &RawRef,
    facts: FileFacts,
) -> Vec<RawRef> {
    let mut refs = facts.refs;
    refs.extend(facts.uses.into_iter().map(|import| RawRef {
        inline: import.inline,
        kind: RefKind::Path {
            segments: import.path,
            global: import.global,
        },
        origin: Origin::Body,
        test_only: false,
        cfg: import.cfg,
        ..site.clone()
    }));
    refs.extend(file_docs(
        context,
        path,
        &facts.doc_includes,
        facts.doc_link_includes,
    ));
    refs.into_iter().map(|raw| at_site(site, raw)).collect()
}

/// The references of the documentation files that one file includes.
fn file_docs(
    context: &CrateContext<'_>,
    path: &str,
    blocks: &[DocPath],
    links: Vec<DocInclude>,
) -> Vec<RawRef> {
    let CrateContext {
        root,
        package,
        edition,
        doctest,
        ..
    } = *context;
    let mut refs = Vec::new();
    if doctest {
        refs.extend(included_docs(root, package, path, blocks, edition));
    }
    refs.extend(included_doc_links(root, package, path, links));
    refs
}

/// The path of an included documentation file, relative to the workspace
/// root. `package` is the folder of the package, and `folder` is the folder of
/// the file with the attribute. A path of the package starts with `/`, as in
/// `concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")`.
fn doc_file(package: &Path, folder: &Path, include: &DocPath) -> Option<String> {
    normalize(&if include.from_package {
        package.join(include.path.trim_start_matches(['/', '\\']))
    } else {
        folder.join(&include.path)
    })
}

/// The code blocks of the files that `#[doc = include_str!(..)]` reads.
fn included_docs(
    root: &Path,
    package: &Path,
    file: &str,
    includes: &[DocPath],
    edition: Edition,
) -> Vec<RawRef> {
    let folder = Path::new(file).parent().unwrap_or_else(|| Path::new(""));
    includes
        .iter()
        .filter_map(|include| doc_file(package, folder, include))
        .filter_map(|path| fs::read_to_string(root.join(path)).ok())
        .flat_map(|markdown| doc_refs_of_markdown(&markdown, edition))
        .collect()
}

/// The intra-doc links of the files that `#[doc = include_str!(..)]` reads.
/// Each link gets the module, the owner and the line of the attribute.
fn included_doc_links(
    root: &Path,
    package: &Path,
    file: &str,
    includes: Vec<DocInclude>,
) -> Vec<RawRef> {
    let folder = Path::new(file).parent().unwrap_or_else(|| Path::new(""));
    let mut refs = Vec::new();
    for include in includes {
        let Some(markdown) = doc_file(package, folder, &include.path)
            .and_then(|path| fs::read_to_string(root.join(path)).ok())
        else {
            continue;
        };
        for (_, (segments, global)) in doc_links::link_paths(&markdown) {
            refs.push(RawRef {
                kind: RefKind::Path { segments, global },
                ..include.site.clone()
            });
        }
    }
    refs
}

impl Graph {
    /// The path of the file that holds `item`, relative to the workspace root.
    pub fn item_file(&self, item: &Item) -> &str {
        &self.paths[item.file as usize]
    }

    /// The module path of an item, with the item name, as hawk prints it:
    /// `module::Type::method`.
    pub fn item_path(&self, item: ItemId) -> String {
        let mut parts = self.modules[self.items[item].module].path.clone();
        let mut chain = Vec::new();
        let mut current = Some(item);
        while let Some(id) = current {
            let entry = &self.items[id];
            match entry.kind {
                ItemKind::Impl => {
                    if let Some(self_ty) = entry.impl_self.as_ref().and_then(|path| path.last()) {
                        chain.push(self_ty.clone());
                    }
                }
                ItemKind::Module if id != item => {}
                _ => chain.push(entry.name.clone()),
            }
            current = entry.parent;
        }
        chain.reverse();
        parts.extend(chain);
        parts.join("::")
    }

    /// The item path from the module of its file, without the modules above.
    pub fn path_in_file(&self, item: ItemId) -> String {
        let entry = &self.items[item];
        let mut module = &self.modules[entry.module];
        // An inline module has its `mod` item in the same file.
        while let (Some(declared), Some(parent)) = (module.item, module.parent)
            && self.items[declared].file == entry.file
        {
            module = &self.modules[parent];
        }
        let path = self.item_path(item);
        let parts: Vec<&str> = path.split("::").skip(module.path.len()).collect();
        parts.join("::")
    }

    /// The files that a declaration reached and that the graph cannot read or
    /// parse.
    pub fn unread_files(&self) -> impl Iterator<Item = &Gap> {
        self.gaps
            .iter()
            .filter(|gap| gap.kind == GapKind::UnreadFile)
    }
}

#[cfg(test)]
mod tests;
