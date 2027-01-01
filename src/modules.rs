//! The module walk of a target.
//!
//! The walk starts at each target root and follows `mod name;` declarations,
//! with `#[path]` attributes. A declaration with `path` values in `cfg_attr`
//! attributes gives one [`ModuleDecl`] for each file, so the walk reaches each
//! platform file. The caller loads each file and returns the module
//! declarations of that file, so the mutation command and the module graph use
//! one walk. The parser gives the input of a macro call as tokens, so
//! [`super::macro_modules`] reads the declarations in a macro call.
//!
//! A `path` attribute on an inline module sets the folder of the modules in
//! it, like rustc does: `#[path = "imp"] mod outer { mod inner; }` loads
//! `imp/inner.rs`. [`ModuleDecl::for_module`] gives one declaration for each
//! combination of folder and file.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxNode};

use crate::attrs::{ModuleFile, module_files};
use crate::parse::Edition;
use crate::workspace::Workspace;

/// The standard target folders of a package.
const TARGET_FOLDERS: [&str; 4] = ["src", "tests", "benches", "examples"];

/// The folder names that hold test data, not code of a target.
const FIXTURE_FOLDERS: [&str; 14] = [
    "fixture",
    "fixtures",
    "testdata",
    "test-data",
    "test_data",
    "data",
    "snapshots",
    "ui",
    "compile-fail",
    "compile_fail",
    "corpus",
    "samples",
    "inputs",
    "resources",
];

/// The folder of the nested modules of an inline module, when a `path`
/// attribute on an enclosing inline module sets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineFolder {
    /// True when the folder starts at the folder of the declaring file. That
    /// is the case for a `path` attribute on an inline module at the top level
    /// of the file. Else the folder starts at the module folder of the file.
    pub from_file_folder: bool,
    /// The folder below the start folder, as the attributes give it.
    pub path: PathBuf,
}

/// A `mod name;` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDecl {
    /// The module name, without a `r#` prefix.
    pub name: String,
    /// The names of the enclosing inline modules, outermost first.
    pub inline_path: Vec<String>,
    /// The folder of the enclosing inline modules when a `path` attribute
    /// sets it, or `None` for the folder of the names in `inline_path`.
    pub inline_folder: Option<InlineFolder>,
    /// The value of a `#[path]` attribute.
    pub path_attr: Option<String>,
    /// True when a `cfg` attribute other than `cfg(test)` is on the module.
    pub under_cfg: bool,
    /// True when a `cfg` that can be off in a build with all features and
    /// tests is on the module.
    pub cfg_off: bool,
    /// True when the module exists only in a test build, for example with
    /// `#[cfg(test)]`. The graph and the source walk of the structure checks
    /// set it for `#[cfg(test)]`. Each walk sets it for a
    /// `cfg_attr(test, path = "..")` file.
    pub test_only: bool,
}

/// The most candidate folders of nested inline modules that a declaration
/// keeps. Each `cfg_attr` path on an inline module multiplies the
/// candidates, so deep nesting can otherwise make a very large number. Real
/// code has a few candidates.
pub const MAX_INLINE_FOLDERS: usize = 64;

impl ModuleDecl {
    /// The path of the module from the module of the declaring file.
    pub fn module_path(&self) -> Vec<String> {
        let mut path = self.inline_path.clone();
        path.push(self.name.clone());
        path
    }

    /// One declaration for each file that the `mod name;` item `module` can
    /// load. The `path` attributes of the enclosing inline modules and of
    /// `module` give the candidates. The `cfg` and test flags of each
    /// attribute add to the flags of the declaration.
    pub fn for_module(self, module: &ast::Module) -> Vec<Self> {
        self.for_files(&enclosing_modules(module.syntax()), &module_files(module))
    }

    /// [`ModuleDecl::for_module`] for a `mod name;` item in the tokens of a
    /// macro call. `around` holds the inline modules around the call.
    pub fn for_module_in_call(self, around: &[InlineModule], module: &ast::Module) -> Vec<Self> {
        let outer = [around, &enclosing_modules(module.syntax())].concat();
        self.for_files(&outer, &module_files(module))
    }

    /// One declaration for each folder that the inline modules around `place`
    /// can have.
    pub fn in_folders_of(self, place: &SyntaxNode) -> Vec<Self> {
        self.for_files(&enclosing_modules(place), &[ModuleFile::plain()])
    }

    /// One declaration for each combination of a folder of the inline modules
    /// `outer`, outermost first, and a file.
    fn for_files(self, outer: &[InlineModule], files: &[ModuleFile]) -> Vec<Self> {
        let mut folders = vec![(Folder::default(), ModuleFile::plain())];
        for (depth, inline) in outer.iter().enumerate() {
            let name = inline.name.as_str();
            folders = folders
                .iter()
                .flat_map(|(folder, flags)| {
                    inline
                        .files
                        .iter()
                        .map(move |choice| (folder.nested(depth, name, choice), flags.join(choice)))
                })
                .take(MAX_INLINE_FOLDERS)
                .collect();
        }
        let mut decls = Vec::with_capacity(folders.len() * files.len());
        for (folder, flags) in folders {
            let inline_folder = folder.finish();
            for file in files {
                let file = flags.join(file);
                decls.push(Self {
                    path_attr: file.path,
                    inline_folder: inline_folder.clone(),
                    under_cfg: self.under_cfg || file.under_cfg,
                    cfg_off: self.cfg_off || file.cfg_off,
                    test_only: self.test_only || file.test_only,
                    ..self.clone()
                });
            }
        }
        decls
    }
}

/// An inline module around a declaration.
#[derive(Debug, Clone)]
pub struct InlineModule {
    name: String,
    /// The folder choices that its `path` attributes give.
    files: Vec<ModuleFile>,
}

/// The inline modules around `place`, outermost first.
pub fn enclosing_modules(place: &SyntaxNode) -> Vec<InlineModule> {
    let mut outer: Vec<InlineModule> = place
        .ancestors()
        .skip(1)
        .filter_map(ast::Module::cast)
        .map(|module| InlineModule {
            name: module
                .name()
                .map_or_default(|name| crate::attrs::plain_name(&name)),
            files: module_files(&module),
        })
        .collect();
    outer.reverse();
    outer
}

/// The folder of the inline modules so far, relative to the module folder of
/// the file or, after a `path` attribute at the top level, to the folder of
/// the file.
#[derive(Debug, Clone, Default)]
struct Folder {
    /// `None` before the first `path` attribute, else
    /// [`InlineFolder::from_file_folder`].
    moved: Option<bool>,
    path: PathBuf,
}

impl Folder {
    /// The folder of the inline module `name` at `depth` in this folder, with
    /// the `path` value of `choice`. Like rustc, a `path` value replaces the
    /// name, and at the top level it also drops the module folder of the file.
    fn nested(&self, depth: usize, name: &str, choice: &ModuleFile) -> Self {
        match &choice.path {
            None => Self {
                moved: self.moved,
                path: self.path.join(name),
            },
            Some(value) => Self {
                moved: self.moved.or(Some(depth == 0)),
                path: self.path.join(value),
            },
        }
    }

    fn finish(self) -> Option<InlineFolder> {
        self.moved.map(|from_file_folder| InlineFolder {
            from_file_folder,
            path: self.path,
        })
    }
}

/// A target root of a package.
#[derive(Debug, Clone)]
pub struct TargetRoot {
    /// The root file, relative to the workspace root, with `/` separators.
    pub path: String,
    /// The edition of the target.
    pub edition: Edition,
    /// True for a test target, for example a file in `tests/`.
    pub test_only: bool,
}

/// A file that the walk reaches.
#[derive(Debug, Clone)]
pub struct Visit {
    /// The path relative to the workspace root, with `/` separators.
    pub path: String,
    /// The edition of the target.
    pub edition: Edition,
    /// True when the file is a target root.
    pub is_root: bool,
    /// True when the file declares its child modules in its own folder: a root
    /// file, a `mod.rs` file or a file that a `#[path]` attribute names.
    pub is_mod_rs: bool,
    /// True when a `cfg` attribute is on a module declaration on the way to the file.
    pub under_cfg: bool,
    /// True when a `cfg` that can be off in a build with all features and tests
    /// is on a module declaration on the way to the file.
    pub cfg_off: bool,
    /// The module path of the file, from the crate root.
    pub module_path: Vec<String>,
    /// True when the file is part of a test target, or a declaration on the
    /// way to the file sets [`ModuleDecl::test_only`].
    pub test_only: bool,
}

/// A file that the walk reached but cannot use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFile {
    /// The path relative to the workspace root.
    pub path: String,
    /// The reason.
    pub reason: String,
}

/// Caches the sorted `.rs` file paths below each workspace folder.
pub struct FolderLists {
    workspace: PathBuf,
    entries: Mutex<BTreeMap<PathBuf, Arc<[String]>>>,
}

impl FolderLists {
    /// Creates an empty folder cache rooted at `workspace`.
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    fn list(&self, folder: &Path) -> Arc<[String]> {
        let cached = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(folder)
            .map(Arc::clone);
        if let Some(cached) = cached {
            return cached;
        }
        let mut all = BTreeSet::new();
        list_rust_files(&self.workspace, folder, &mut all);
        let paths: Arc<[String]> = all.into_iter().collect();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(entries.entry(folder.to_path_buf()).or_insert(paths))
    }
}

/// The result of a walk.
#[derive(Debug, Clone)]
pub struct Walk<T> {
    /// The loaded files, sorted by path.
    pub files: Vec<T>,
    /// The files that the walk could not inspect, read or parse.
    pub skipped: Vec<SkippedFile>,
    folders: BTreeSet<PathBuf>,
    seen: BTreeSet<String>,
}

impl<T> Walk<T> {
    /// Counts `.rs` files under the target root folders that the walk did not
    /// reach.
    pub fn unreached(&self, lists: &FolderLists) -> u32 {
        let count = if self.folders.len() == 1
            && let Some(folder) = self.folders.iter().next()
        {
            lists
                .list(folder)
                .iter()
                .filter(|path| !self.seen.contains(path.as_str()))
                .count()
        } else {
            let mut all = BTreeSet::new();
            for folder in &self.folders {
                all.extend(lists.list(folder).iter().cloned());
            }
            all.iter().filter(|path| !self.seen.contains(*path)).count()
        };
        u32::try_from(count).unwrap_or(u32::MAX)
    }
}

/// Walks the module tree of each target root.
///
/// `load` reads one file. It returns the loaded value and the module
/// declarations of the file, or the reason why it cannot use the file. A file
/// that two roots reach is loaded once. The loader can also report errors
/// from a module folder without a failure of the file that declares it.
pub fn walk<T>(
    workspace: &Path,
    roots: &[TargetRoot],
    mut load: impl FnMut(&Visit, &mut Vec<SkippedFile>) -> Result<(T, Vec<ModuleDecl>), String>,
) -> Walk<T> {
    let mut files: BTreeMap<String, T> = BTreeMap::new();
    let walked = walk_modules(workspace, roots, &mut |visit, unread| {
        let (file, modules) = load(visit, unread)?;
        files.insert(visit.path.clone(), file);
        Ok(modules)
    });
    Walk {
        files: files.into_values().collect(),
        skipped: walked.skipped,
        folders: walked.folders,
        seen: walked.seen,
    }
}

/// Reads the module declarations of one file for [`walk_modules`].
type Load<'a> = dyn FnMut(&Visit, &mut Vec<SkippedFile>) -> Result<Vec<ModuleDecl>, String> + 'a;

/// Records `next` in `seen` and returns the merged visit when the file must be loaded.
fn record_visit(seen: &mut BTreeMap<String, Visit>, next: Visit) -> Option<Visit> {
    match seen.get_mut(&next.path) {
        None => {
            seen.insert(next.path.clone(), next.clone());
            Some(next)
        }
        Some(existing) if next.edition < existing.edition => {
            existing.edition = next.edition;
            existing.is_root |= next.is_root;
            Some(existing.clone())
        }
        Some(existing) if next.is_root && !existing.is_root => {
            existing.is_root = true;
            Some(existing.clone())
        }
        Some(_) => None,
    }
}

/// Pushes resolved children onto the production or test queue and collects unread files.
fn enqueue_children(
    workspace: &Path,
    visit: &Visit,
    modules: &[ModuleDecl],
    queue: &mut VecDeque<Visit>,
    tests: &mut VecDeque<Visit>,
    unread: &mut Vec<SkippedFile>,
) {
    for child in children(workspace, visit, modules) {
        match child {
            Ok(child_visit) if child_visit.test_only => tests.push_back(child_visit),
            Ok(child_visit) => queue.push_back(child_visit),
            Err(file) => unread.push(file),
        }
    }
}

/// The steps of [`walk`] that do not depend on the type of a loaded file. The
/// loader is a trait object, so the binary has one copy of these steps.
fn walk_modules(workspace: &Path, roots: &[TargetRoot], load: &mut Load<'_>) -> Walk<()> {
    let mut skipped = Vec::new();
    let mut skipped_paths = BTreeSet::new();
    let mut seen: BTreeMap<String, Visit> = BTreeMap::new();
    let mut folders = BTreeSet::new();
    let (mut tests, mut queue): (VecDeque<Visit>, VecDeque<Visit>) = roots
        .iter()
        .map(|root| {
            if let Some(parent) = Path::new(&root.path).parent() {
                folders.insert(parent.to_path_buf());
            }
            Visit {
                path: root.path.clone(),
                edition: root.edition,
                is_root: true,
                is_mod_rs: true,
                under_cfg: false,
                cfg_off: false,
                module_path: Vec::new(),
                test_only: root.test_only,
            }
        })
        .partition(|visit| visit.test_only);
    // The walk visits all non-test roots before their children, and test code
    // only after all other code. A file that targets with different editions
    // share is re-loaded when a later target reaches it with an older edition,
    // keeping its root and non-test flags intact.
    while let Some(next) = queue.pop_front().or_else(|| tests.pop_front()) {
        let Some(visit) = record_visit(&mut seen, next) else {
            continue;
        };
        let mut unread = Vec::new();
        match load(&visit, &mut unread) {
            Ok(modules) => {
                enqueue_children(
                    workspace,
                    &visit,
                    &modules,
                    &mut queue,
                    &mut tests,
                    &mut unread,
                );
            }
            Err(reason) => {
                if skipped_paths.insert(visit.path.clone()) {
                    skipped.push(SkippedFile {
                        path: visit.path,
                        reason,
                    });
                }
            }
        }
        for file in unread {
            if !seen.contains_key(&file.path) && skipped_paths.insert(file.path.clone()) {
                skipped.push(file);
            }
        }
    }
    let seen = seen.into_keys().chain(skipped_paths).collect();
    Walk {
        files: Vec::new(),
        skipped,
        folders,
        seen,
    }
}

/// Resolves each child of `parent` to a visit or a file that the walk cannot inspect.
pub fn children(
    workspace: &Path,
    parent: &Visit,
    modules: &[ModuleDecl],
) -> impl Iterator<Item = Result<Visit, SkippedFile>> {
    let dir = child_dir(&parent.path, parent.is_mod_rs);
    modules.iter().filter_map(move |module| {
        let child = resolve_module(workspace, &parent.path, &dir, module)?;
        Some(child.map(|(path, is_mod_rs)| Visit {
            path,
            edition: parent.edition,
            is_root: false,
            is_mod_rs,
            under_cfg: parent.under_cfg || module.under_cfg,
            cfg_off: parent.cfg_off || module.cfg_off,
            module_path: child_module_path(&parent.module_path, module),
            test_only: parent.test_only || module.test_only,
        }))
    })
}

fn child_module_path(parent: &[String], module: &ModuleDecl) -> Vec<String> {
    let mut path = parent.to_vec();
    path.extend(module.inline_path.iter().cloned());
    path.push(module.name.clone());
    path
}

/// The folder of the modules that a file declares: the folder of the file for
/// a root or a `mod.rs` file, else a subfolder with the file stem.
pub fn child_dir(path: &str, is_mod_rs: bool) -> PathBuf {
    let path = Path::new(path);
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    match (is_mod_rs, path.file_stem()) {
        (false, Some(stem)) => parent.join(stem),
        _ => parent.to_path_buf(),
    }
}

/// The folder of the files of `module`, a declaration in the file of `visit`.
pub fn module_folder(visit: &Visit, module: &ModuleDecl) -> Option<PathBuf> {
    let dir = child_dir(&visit.path, visit.is_mod_rs);
    folder_in(&visit.path, &dir, module, false)
}

/// The folder of the inline modules around `module`: the module folder `dir`
/// of the file plus their names, or the folder that a `path` attribute sets.
/// Each `\` of a `path` value is a `/` when `slashes` is true.
fn folder_in(
    declaring_file: &str,
    dir: &Path,
    module: &ModuleDecl,
    slashes: bool,
) -> Option<PathBuf> {
    let Some(moved) = &module.inline_folder else {
        let mut base = dir.to_path_buf();
        base.extend(&module.inline_path);
        return Some(base);
    };
    let path = path_value(&moved.path, slashes);
    if moved.from_file_folder {
        Some(Path::new(declaring_file).parent()?.join(path))
    } else {
        Some(dir.join(path))
    }
}

/// A `path` value, with each `\` as `/` when `slashes` is true.
fn path_value(path: &Path, slashes: bool) -> PathBuf {
    if slashes {
        PathBuf::from(path.to_string_lossy().replace('\\', "/"))
    } else {
        path.to_path_buf()
    }
}

/// The file of a module declaration, and whether it counts as a `mod.rs` file.
/// Only `None` permits a fallback. An error identifies the path that failed.
///
/// rustc on Windows reads `\` in a `path` value as a folder separator, and
/// rustc on other hosts reads it as part of a name. The walk tries the value as
/// it is, then with `/` for each `\`. A crate for Windows then has the same
/// files on each host.
pub fn resolve_module(
    workspace: &Path,
    declaring_file: &str,
    dir: &Path,
    module: &ModuleDecl,
) -> Option<Result<(String, bool), SkippedFile>> {
    let found = resolve_in(workspace, declaring_file, dir, module, false);
    let has_backslash = module.path_attr.iter().any(|path| path.contains('\\'))
        || module
            .inline_folder
            .as_ref()
            .is_some_and(|folder| folder.path.to_string_lossy().contains('\\'));
    if found.is_some() || !has_backslash {
        return found;
    }
    resolve_in(workspace, declaring_file, dir, module, true)
}

/// [`resolve_module`] with each `\` of the `path` values as `/` when
/// `slashes` is true.
fn resolve_in(
    workspace: &Path,
    declaring_file: &str,
    dir: &Path,
    module: &ModuleDecl,
    slashes: bool,
) -> Option<Result<(String, bool), SkippedFile>> {
    let folder = folder_in(declaring_file, dir, module, slashes)?;
    if let Some(attr) = &module.path_attr {
        // Outside an inline module, the path starts at the folder of the
        // declaring file. Inside one, it starts at the folder of the inline
        // module.
        let base = if module.inline_path.is_empty() {
            Path::new(declaring_file).parent()?.to_path_buf()
        } else {
            folder
        };
        let path = normalize(&base.join(path_value(Path::new(attr), slashes)))?;
        return probe(workspace, path, true);
    }
    let flat = normalize(&folder.join(format!("{}.rs", module.name)))?;
    probe(workspace, flat, false).or_else(|| {
        let nested = normalize(&folder.join(&module.name).join("mod.rs"))?;
        probe(workspace, nested, true)
    })
}

/// Only an absent candidate or a non-file permits another spelling of the module.
fn probe(
    workspace: &Path,
    path: String,
    is_mod_rs: bool,
) -> Option<Result<(String, bool), SkippedFile>> {
    module_file(workspace, path).map(|file| file.map(|path| (path, is_mod_rs)))
}

/// A module candidate is absent, a regular file, or a path that the walk cannot inspect.
pub fn module_file(workspace: &Path, path: String) -> Option<Result<String, SkippedFile>> {
    match fs::metadata(workspace.join(&path)) {
        Ok(meta) => meta.is_file().then_some(Ok(path)),
        Err(error) if missing(&error) => None,
        Err(error) => Some(Err(SkippedFile {
            path,
            reason: format!("cannot inspect the file: {error}"),
        })),
    }
}

/// True when the path does not exist or a parent is not a folder.
pub fn missing(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Removes `.` and `..` from a relative path and joins it with `/`. Returns
/// `None` for a path that leaves the workspace root.
pub fn normalize(path: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

/// Adds each `.rs` file below `folder`, relative to `workspace`.
pub fn list_rust_files(workspace: &Path, folder: &Path, into: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(workspace.join(folder)) else {
        return;
    };
    for entry in entries.flatten() {
        let relative = folder.join(entry.file_name());
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            list_rust_files(workspace, &relative, into);
        } else if relative.extension().is_some_and(|ext| ext == "rs") {
            into.extend(normalize(&relative));
        }
    }
}

/// The folder of each member, to find the package of a path.
pub struct Packages<'a> {
    /// The folder and the name of each member, the deepest folder first.
    folders: Vec<(String, &'a str)>,
}

impl<'a> Packages<'a> {
    /// The folders of the members of `workspace`.
    pub fn new(workspace: &'a Workspace) -> Self {
        let mut folders: Vec<(String, &'a str)> = workspace
            .members
            .iter()
            .map(|member| {
                (
                    parent(&member.manifest_path).to_owned(),
                    member.name.as_str(),
                )
            })
            .collect();
        folders.sort_by_key(|(folder, _)| std::cmp::Reverse(folder.len()));
        Self { folders }
    }

    /// The package whose folder holds `path`.
    pub fn of(&self, path: &str) -> Option<&'a str> {
        self.folders
            .iter()
            .find(|(folder, _)| {
                folder.is_empty() || matches_prefix(path, std::slice::from_ref(folder))
            })
            .map(|(_, name)| *name)
    }
}

/// True when `path` is one of `prefixes` or is in a folder of `prefixes`.
pub fn matches_prefix(path: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|prefix| {
        let prefix = prefix.trim_end_matches('/');
        prefix.is_empty()
            || path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// The `.rs` files in the target folders of each member, with their package.
pub fn target_files(root: &Path, workspace: &Workspace) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for member in &workspace.members {
        let package = parent(&member.manifest_path);
        let mut folders: BTreeSet<String> = TARGET_FOLDERS
            .iter()
            .filter_map(|folder| normalize(&Path::new(package).join(folder)))
            .collect();
        // A target root in the package folder itself, for example `build.rs`,
        // adds no folder: the package folder holds other packages and tools.
        folders.extend(
            member
                .targets
                .iter()
                .map(|target| parent(&target.src_path).to_owned())
                .filter(|folder| {
                    folder != package && matches_prefix(folder, &[package.to_owned()])
                }),
        );
        let mut files = BTreeSet::new();
        for folder in &folders {
            list_target_folder(root, folder, &mut files);
        }
        found.extend(files.into_iter().map(|path| (path, member.name.clone())));
    }
    found
}

/// Lists the `.rs` files under `folder`, without the folders that hold
/// another package, test data, build output or hidden files.
fn list_target_folder(root: &Path, folder: &str, into: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(root.join(folder)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(path) = normalize(&Path::new(folder).join(&name)) else {
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            let skip = name.starts_with('.')
                || name == "target"
                || FIXTURE_FOLDERS.contains(&name.as_str())
                || root.join(&path).join("Cargo.toml").is_file();
            if !skip {
                list_target_folder(root, &path, into);
            }
        } else if !kind.is_symlink() && is_rust_file(&name) {
            into.insert(path);
        }
    }
}

/// True for a `.rs` file name. Cargo and rustc use the lower-case extension
/// only.
pub fn is_rust_file(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|extension| extension == "rs")
}

/// The folder of a path with `/` separators, or `""` at the top.
pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_matches_the_path_and_its_folder_only() {
        let prefixes = vec!["crates/cli/src/".to_owned(), "a.rs".to_owned()];
        assert!(matches_prefix("crates/cli/src/x.rs", &prefixes));
        assert!(matches_prefix("a.rs", &prefixes));
        assert!(!matches_prefix("crates/cli/srcx/x.rs", &prefixes));
        assert!(!matches_prefix("b/a.rs", &prefixes));
    }

    #[test]
    fn normalize_removes_dots_and_refuses_an_escape() {
        assert_eq!(
            normalize(Path::new("a/./b/../c.rs")).as_deref(),
            Some("a/c.rs")
        );
        assert_eq!(normalize(Path::new("../c.rs")), None);
        assert_eq!(normalize(Path::new("/abs/c.rs")), None);
    }

    #[test]
    fn child_folder_follows_the_file_kind() {
        assert_eq!(child_dir("src/lib.rs", true), Path::new("src"));
        assert_eq!(child_dir("src/a.rs", false), Path::new("src/a"));
        assert_eq!(child_dir("src/b/mod.rs", true), Path::new("src/b"));
    }

    fn decl(name: &str, inline: &[&str], path_attr: Option<&str>) -> ModuleDecl {
        ModuleDecl {
            name: name.to_owned(),
            inline_path: inline.iter().map(|part| (*part).to_owned()).collect(),
            inline_folder: None,
            path_attr: path_attr.map(str::to_owned),
            under_cfg: false,
            cfg_off: false,
            test_only: false,
        }
    }

    #[test]
    fn path_in_an_inline_module_of_a_plain_file_starts_at_the_module_folder() {
        let dir = std::path::PathBuf::from("src/a");
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        let full = tmp.path().join("src/a/m/x.rs");
        let Some(parent) = full.parent() else {
            panic!("a parent folder");
        };
        let (Ok(()), Ok(())) = (fs::create_dir_all(parent), fs::write(&full, "")) else {
            panic!("write a fixture file");
        };
        let found = resolve_module(
            tmp.path(),
            "src/a.rs",
            &dir,
            &decl("y", &["m"], Some("x.rs")),
        );
        assert_eq!(found, Some(Ok(("src/a/m/x.rs".to_owned(), true))));
    }

    /// An inline folder as `(from_file_folder, path)`, the `path` value and
    /// `cfg_off` of one declaration.
    type Found = (Option<(bool, String)>, Option<String>, bool);

    /// The declarations of the last `mod name;` item in `text`.
    fn folders_of(text: &str) -> Vec<Found> {
        let file = ast::SourceFile::parse(text, ra_ap_syntax::Edition::Edition2024).tree();
        let Some(module) = file
            .syntax()
            .descendants()
            .filter_map(ast::Module::cast)
            .filter(|module| module.item_list().is_none())
            .last()
        else {
            panic!("a module declaration");
        };
        decl("leaf", &[], None)
            .for_module(&module)
            .into_iter()
            .map(|decl| {
                (
                    decl.inline_folder.map(|folder| {
                        // Join the parts with `/`, so that the test has one
                        // expected value on each host.
                        let parts: Vec<_> = folder
                            .path
                            .iter()
                            .map(|part| part.to_string_lossy())
                            .collect();
                        (folder.from_file_folder, parts.join("/"))
                    }),
                    decl.path_attr,
                    decl.cfg_off,
                )
            })
            .collect()
    }

    #[test]
    fn a_path_on_an_inline_module_sets_the_folder_like_rustc() {
        assert_eq!(folders_of("mod a { mod leaf; }"), [(None, None, false)]);
        assert_eq!(
            folders_of("#[path = \"imp\"] mod a { mod leaf; }"),
            [(Some((true, "imp".to_owned())), None, false)]
        );
        // A deeper `path` starts at the folder of the names before it.
        assert_eq!(
            folders_of("mod m { #[path = \"imp\"] mod a { mod b { mod leaf; } } }"),
            [(Some((false, "m/imp/b".to_owned())), None, false)]
        );
        assert_eq!(
            folders_of("#[path = \"x\"] mod a { #[path = \"y\"] mod b { mod leaf; } }"),
            [(Some((true, "x/y".to_owned())), None, false)]
        );
        // Each `cfg_attr` folder is a candidate, next to the default folder.
        assert_eq!(
            folders_of("#[cfg_attr(unix, path = \"u\")] mod a { #[path = \"p.rs\"] mod leaf; }"),
            [
                (None, Some("p.rs".to_owned()), true),
                (Some((true, "u".to_owned())), Some("p.rs".to_owned()), true),
            ]
        );
        assert_eq!(
            folders_of("#[cfg_attr(any(), path = \"u\")] mod a { mod leaf; }"),
            [(None, None, false)]
        );
    }

    #[test]
    fn deep_cfg_attr_folders_keep_a_bounded_number_of_candidates() {
        // Each level has 4 candidates, so 12 levels make 4^12 combinations.
        let open = "#[cfg_attr(unix, path = \"u\")] #[cfg_attr(windows, path = \"w\")] \
                    #[cfg_attr(target_os = \"linux\", path = \"l\")] mod a { ";
        let text = format!("{}mod leaf;{}", open.repeat(12), " }".repeat(12));
        let found = folders_of(&text);
        assert_eq!(found.len(), MAX_INLINE_FOLDERS);
        assert_eq!(found[0], (None, None, true));
    }

    fn write_files(root: &Path, paths: &[&str]) {
        for path in paths {
            let full = root.join(path);
            let Some(parent) = full.parent() else {
                panic!("a parent folder");
            };
            let (Ok(()), Ok(())) = (fs::create_dir_all(parent), fs::write(&full, "")) else {
                panic!("write a fixture file");
            };
        }
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn a_failed_probe_of_the_flat_file_does_not_select_mod_rs() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        write_files(tmp.path(), &["src/foo/mod.rs", "src/bar"]);
        let resolve = |name| {
            resolve_module(
                tmp.path(),
                "src/lib.rs",
                Path::new("src"),
                &decl(name, &[], None),
            )
        };
        assert_eq!(resolve("bar"), None);
        assert_eq!(
            resolve("foo"),
            Some(Ok(("src/foo/mod.rs".to_owned(), true)))
        );
        // A link to itself makes the probe fail even for a privileged user.
        let Ok(()) = std::os::unix::fs::symlink("foo.rs", tmp.path().join("src/foo.rs")) else {
            panic!("create the link");
        };
        let Some(Err(file)) = resolve("foo") else {
            panic!("the walk must report the failed probe");
        };
        assert_eq!(file.path, "src/foo.rs");
    }

    #[test]
    fn an_inline_folder_starts_at_the_file_folder_or_the_module_folder() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        write_files(
            tmp.path(),
            &["src/imp/x.rs", "src/a/m/imp/y.rs", "src/imp/z.rs"],
        );
        let dir = Path::new("src/a");
        let moved = |from_file_folder: bool, path: &str, name: &str, attr: Option<&str>| {
            let mut module = decl(name, &["o"], attr);
            module.inline_folder = Some(InlineFolder {
                from_file_folder,
                path: PathBuf::from(path),
            });
            resolve_module(tmp.path(), "src/a.rs", dir, &module)
        };
        assert_eq!(
            moved(true, "imp", "x", None),
            Some(Ok(("src/imp/x.rs".to_owned(), false)))
        );
        assert_eq!(
            moved(false, "m/imp", "y", None),
            Some(Ok(("src/a/m/imp/y.rs".to_owned(), false)))
        );
        assert_eq!(
            moved(true, "imp", "other", Some("z.rs")),
            Some(Ok(("src/imp/z.rs".to_owned(), true)))
        );
    }

    #[test]
    fn a_backslash_path_also_resolves_with_slashes() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        write_files(tmp.path(), &["src/plat/win.rs", "src/win/inner.rs"]);
        let dir = Path::new("src");
        let found = resolve_module(
            tmp.path(),
            "src/lib.rs",
            dir,
            &decl("w", &[], Some("plat\\win.rs")),
        );
        assert_eq!(found, Some(Ok(("src/plat/win.rs".to_owned(), true))));
        let mut nested = decl("inner", &["o"], None);
        nested.inline_folder = Some(InlineFolder {
            from_file_folder: true,
            path: PathBuf::from(".\\win"),
        });
        assert_eq!(
            resolve_module(tmp.path(), "src/lib.rs", dir, &nested),
            Some(Ok(("src/win/inner.rs".to_owned(), false)))
        );
    }

    #[test]
    fn walk_gives_each_file_its_module_path() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        for (path, text) in [
            ("src/lib.rs", ""),
            ("src/a.rs", ""),
            ("src/a/b.rs", ""),
            ("src/outer/c.rs", ""),
            ("src/other/place.rs", ""),
            ("src/stray.rs", ""),
        ] {
            let full = dir.path().join(path);
            let Some(parent) = full.parent() else {
                panic!("a parent folder");
            };
            let (Ok(()), Ok(())) = (fs::create_dir_all(parent), fs::write(&full, text)) else {
                panic!("write a fixture file");
            };
        }
        let roots = [TargetRoot {
            path: "src/lib.rs".to_owned(),
            edition: Edition::Edition2021,
            test_only: false,
        }];
        let walked = walk(dir.path(), &roots, |visit, _| {
            let modules = match visit.path.as_str() {
                "src/lib.rs" => vec![
                    decl("a", &[], None),
                    decl("c", &["outer"], None),
                    decl("moved", &[], Some("other/place.rs")),
                ],
                "src/a.rs" => vec![decl("b", &[], None)],
                _ => Vec::new(),
            };
            Ok(((visit.path.clone(), visit.module_path.join("::")), modules))
        });
        assert_eq!(
            walked.files,
            [
                ("src/a.rs".to_owned(), "a".to_owned()),
                ("src/a/b.rs".to_owned(), "a::b".to_owned()),
                ("src/lib.rs".to_owned(), String::new()),
                ("src/other/place.rs".to_owned(), "moved".to_owned()),
                ("src/outer/c.rs".to_owned(), "outer::c".to_owned()),
            ]
        );
        assert_eq!(walked.unreached(&FolderLists::new(dir.path())), 1);
    }

    #[test]
    fn walk_uses_the_oldest_edition_for_a_shared_file() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        write_files(dir.path(), &["src/lib.rs", "src/main.rs", "src/shared.rs"]);
        let root_2024 = TargetRoot {
            path: "src/lib.rs".to_owned(),
            edition: Edition::Edition2024,
            test_only: false,
        };
        let root_2021 = TargetRoot {
            path: "src/main.rs".to_owned(),
            edition: Edition::Edition2021,
            test_only: false,
        };
        for roots in [
            [root_2024.clone(), root_2021.clone()],
            [root_2021, root_2024],
        ] {
            let walked = walk(dir.path(), &roots, |visit, _| {
                let modules = if visit.is_root {
                    vec![decl("shared", &[], None)]
                } else {
                    Vec::new()
                };
                Ok(((visit.path.clone(), visit.edition), modules))
            });
            let shared = walked
                .files
                .iter()
                .find(|(path, _)| path == "src/shared.rs")
                .map(|(_, edition)| *edition);
            assert_eq!(shared, Some(Edition::Edition2021));
        }
    }

    #[test]
    fn walk_keeps_root_and_non_test_flags_when_an_older_target_shares_the_file() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        write_files(
            dir.path(),
            &["src/lib.rs", "src/main.rs", "src/shared.rs", "tests/it.rs"],
        );
        let lib_2024 = TargetRoot {
            path: "src/lib.rs".to_owned(),
            edition: Edition::Edition2024,
            test_only: false,
        };
        let bin_2021 = TargetRoot {
            path: "src/main.rs".to_owned(),
            edition: Edition::Edition2021,
            test_only: false,
        };
        let test_2021 = TargetRoot {
            path: "tests/it.rs".to_owned(),
            edition: Edition::Edition2021,
            test_only: true,
        };
        for roots in [
            [bin_2021.clone(), lib_2024.clone(), test_2021.clone()],
            [lib_2024, bin_2021, test_2021],
        ] {
            let walked = walk(dir.path(), &roots, |visit, _| {
                let modules = match visit.path.as_str() {
                    "src/main.rs" => vec![decl("lib_mod", &[], Some("lib.rs"))],
                    "src/lib.rs" => vec![decl("shared", &[], None)],
                    "tests/it.rs" => vec![decl("shared", &[], Some("../src/shared.rs"))],
                    _ => Vec::new(),
                };
                Ok((
                    (
                        visit.path.clone(),
                        visit.edition,
                        visit.is_root,
                        visit.test_only,
                    ),
                    modules,
                ))
            });
            let lib = walked
                .files
                .iter()
                .find(|(path, ..)| path == "src/lib.rs")
                .map(|(_, edition, is_root, test_only)| (*edition, *is_root, *test_only));
            assert_eq!(lib, Some((Edition::Edition2021, true, false)));
            let shared = walked
                .files
                .iter()
                .find(|(path, ..)| path == "src/shared.rs")
                .map(|(_, edition, is_root, test_only)| (*edition, *is_root, *test_only));
            assert_eq!(shared, Some((Edition::Edition2021, false, false)));
        }
    }
}
