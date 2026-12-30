//! The proc macros of the workspace that can declare each file of a folder.
//!
//! Such a macro lists a folder at compile time and writes one `mod name;` for
//! each file. The call shows no file, so the walk of a crate misses the files,
//! and a dependency that only they use looks unused. The graph reads these
//! files only for their references, like the module file of a macro call. They
//! have no items, so no check reports a finding in them.
//!
//! The match is coarse. It does not resolve a name, so it can only give too
//! much credit:
//!
//! - A crate has folder macros when its code names `read_dir` and quotes
//!   `mod #name`. Then each proc macro of the crate is one.
//! - A name that an import or a `macro_rules!` macro gives to a folder macro is
//!   one too, in the full workspace.
//! - A call counts when an attribute, or a macro call at the level of the
//!   items, names a folder macro. The name can also be in the input. Each file
//!   below the module folder can then be a module.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::graph::extract::{Binding, FileFacts, ItemKind, Origin, RawRef, RefKind, UNKNOWN_CFG};
use crate::graph::refs::plain;
use crate::graph::{CodeFile, CrateFiles};
use crate::modules::{ModuleDecl, child_dir, is_rust_file, normalize};

/// A module file below a module folder: its path, and its module path from
/// the module of the folder.
type Listed = (String, Vec<String>);

/// The folder macros of a workspace.
#[derive(Default)]
pub struct FolderMacros {
    names: FxHashSet<String>,
    /// The root file of each target. A macro cannot declare one of them.
    roots: FxHashSet<String>,
    /// The files below each folder that a call needed.
    listed: RefCell<FxHashMap<PathBuf, Vec<Listed>>>,
}

impl FolderMacros {
    /// Finds the names. Each entry of `crates` has the root file of a target,
    /// true for a proc-macro crate, and the files.
    pub fn find<'a>(crates: impl Iterator<Item = (&'a str, bool, &'a CrateFiles)> + Clone) -> Self {
        let mut names: FxHashSet<String> = crates
            .clone()
            .filter(|(_, proc_macro, _)| *proc_macro)
            .flat_map(|(_, _, krate)| macros_of(krate))
            .collect();
        let mut found = names.len();
        while found > 0 {
            for file in crates.clone().flat_map(|(_, _, krate)| &krate.files) {
                add_aliases(&file.facts, &mut names);
            }
            if names.len() == found {
                break;
            }
            found = names.len();
        }
        Self {
            names,
            roots: crates.map(|(root, _, _)| root.to_owned()).collect(),
            listed: RefCell::default(),
        }
    }

    /// The files that the folder macros can declare in the file at `path`.
    pub fn files(
        &self,
        root: &Path,
        path: &str,
        is_mod_rs: bool,
        facts: &FileFacts,
    ) -> Vec<CodeFile> {
        if self.names.is_empty() {
            return Vec::new();
        }
        let mut places: Vec<&RawRef> = facts
            .refs
            .iter()
            .filter(|place| can_declare(place))
            .filter(|place| named(&place.kind).is_some_and(|name| self.names.contains(name)))
            .collect();
        // The first place of a folder decides if its references are test code.
        places.sort_by_key(|place| place.test_only);
        if places.is_empty() {
            return Vec::new();
        }
        let walked: BTreeSet<_> = facts.modules.iter().map(ModuleDecl::module_path).collect();
        let mut seen = BTreeSet::new();
        let mut files = Vec::new();
        for place in places {
            if !seen.insert(place.inline.to_vec()) {
                continue;
            }
            let mut folder = child_dir(path, is_mod_rs);
            folder.extend(place.inline.iter());
            let mut listed = self.listed.borrow_mut();
            let below = listed.entry(folder).or_insert_with_key(|folder| {
                let mut below = Vec::new();
                list(root, folder, &[], &mut below);
                below
            });
            files.extend(
                below
                    .iter()
                    .filter(|(file, module)| {
                        let module = [place.inline.to_vec(), module.clone()].concat();
                        !self.roots.contains(file) && !walked.contains(&module)
                    })
                    .map(|(file, module)| CodeFile {
                        path: Some(file.clone()),
                        site: RawRef {
                            inline: place.inline.extended(module),
                            cfg: place.cfg.extended(&[UNKNOWN_CFG.to_owned()]),
                            ..(*place).clone()
                        },
                        is_mod_rs: file.ends_with("/mod.rs"),
                        required: false,
                        include_items: false,
                        listed: true,
                    }),
            );
        }
        files
    }
}

/// The proc macros of a crate that can declare the files of a folder.
fn macros_of(krate: &CrateFiles) -> Vec<String> {
    let any = |test: fn(&FileFacts) -> bool| krate.files.iter().any(|file| test(&file.facts));
    let reads_folder = |facts: &FileFacts| {
        let mut kinds = facts.refs.iter().map(|place| &place.kind);
        kinds.any(|kind| named(kind) == Some("read_dir"))
    };
    if !any(|facts| facts.quotes_module) || !any(reads_folder) {
        return Vec::new();
    }
    let items = krate.files.iter().flat_map(|file| &file.facts.items);
    items
        .filter(|item| item.flags.proc_macro)
        .map(|item| item.name.clone())
        .collect()
}

/// Adds each name that an import or a `macro_rules!` macro of the file gives to
/// a name in `names`.
fn add_aliases(facts: &FileFacts, names: &mut FxHashSet<String>) {
    for import in &facts.uses {
        if let Binding::Name(name) = &import.binding
            && import
                .path
                .last()
                .is_some_and(|last| names.contains(plain(last)))
        {
            names.insert(plain(name).to_owned());
        }
    }
    for place in &facts.refs {
        if let Some(owner) = place.owner.map(|owner| &facts.items[owner])
            && owner.kind == ItemKind::Macro
            && named(&place.kind).is_some_and(|name| names.contains(name))
        {
            names.insert(owner.name.clone());
        }
    }
}

/// True in an attribute, and in a macro call at the level of the items.
const fn can_declare(place: &RawRef) -> bool {
    match place.origin {
        Origin::Attr => true,
        Origin::Macro | Origin::PublicMacro => place.owner.is_none(),
        _ => false,
    }
}

/// The last name of a path, a macro or a method.
fn named(kind: &RefKind) -> Option<&str> {
    match kind {
        RefKind::Path { segments, .. } => segments.last().map(|name| plain(name)),
        RefKind::Macro(name) | RefKind::Method(name) => Some(plain(name)),
        _ => None,
    }
}

/// Lists the module files below `folder`. The module file of a subfolder
/// declares the files in it. A subfolder with no module file can be an inline
/// module of the macro.
fn list(root: &Path, folder: &Path, module: &[String], below: &mut Vec<Listed>) {
    let Ok(entries) = fs::read_dir(root.join(folder)) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = folder.join(&name);
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let stem = name.strip_suffix(".rs").unwrap_or(&name);
        let inner = [module, &[stem.replace('-', "_")]].concat();
        let file = if !is_folder && is_rust_file(&name) && name != "mod.rs" {
            path
        } else if is_folder && !root.join(path.with_extension("rs")).is_file() {
            let file = path.join("mod.rs");
            if !root.join(&file).is_file() {
                list(root, &path, &inner, below);
                continue;
            }
            file
        } else {
            continue;
        };
        below.extend(normalize(&file).map(|file| (file, inner)));
    }
}
