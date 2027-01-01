//! What the path of one import names.

use std::rc::Rc;

use super::{Class, PathResolution, Resolver, Target, Trail, names};
use crate::graph::{Import, ItemId, ModuleId};
use crate::parse::Edition;

impl Resolver<'_> {
    /// Keep a re-export as a separate step, even when the path continues
    /// into a type or module. Item order does not give the import order.
    pub(super) fn import_of(&self, module: ModuleId, name: &str) -> Option<usize> {
        if self.declared[module].contains_key(name) || matches!(name, "crate" | "self" | "super") {
            return None;
        }
        if let Some(imports) = self.named.get(&(module, name)) {
            return imports.first().copied();
        }
        self.globs[module].iter().copied().find(|&index| {
            self.glob_targets(index).iter().any(|target| {
                self.module_of(*target)
                    .is_some_and(|source| !self.lookup(source, name).is_empty())
            })
        })
    }

    /// Resolves the path of the import at `index`, with the path rule of its
    /// edition.
    pub fn resolve_import(&self, index: usize) -> PathResolution {
        let import = &self.graph.imports[index];
        let (path, global, _) = self.edition_path(import);
        self.resolve_names(import.krate, import.module, &path, global)
    }

    /// Resolves the path of a named import once.
    pub(super) fn resolve_named(&self, index: usize) -> Rc<[Target]> {
        let import = &self.graph.imports[index];
        let (path, global, root_limited) = self.edition_path(import);
        let (mut targets, class, _) =
            self.resolve_path(import.krate, import.module, &path, global, false);
        if root_limited {
            self.glob_limit_hit.set(true);
        }
        if class != Class::Exact {
            targets.clear();
        }
        if let Some(item) = import.item {
            targets.push(Target::Item(item));
        }
        // In a cycle, the path of the import can lead to its own item.
        targets.sort_unstable();
        targets.dedup();
        Rc::from(targets)
    }

    /// The modules and the enums that a glob import reads.
    pub fn glob_sources(&self, index: usize) -> (Vec<ModuleId>, Vec<ItemId>) {
        let mut modules = Vec::new();
        let mut items = Vec::new();
        for target in self.import_path(index).0 {
            match (self.module_of(target), target) {
                (Some(module), _) => modules.push(module),
                (None, Target::Item(item)) => items.push(item),
                _ => {}
            }
        }
        (modules, items)
    }

    /// The items that the import at `index` can name, the items that its path goes
    /// through, and whether a glob lookup hit the depth limit.
    pub fn import_trail(&self, index: usize) -> (Vec<ItemId>, Vec<ItemId>, bool) {
        let (targets, trail) = self.import_path(index);
        let mut items: Vec<ItemId> = targets
            .into_iter()
            .filter_map(|target| match target {
                Target::Item(item) => Some(item),
                _ => None,
            })
            .collect();
        let mut through = trail.items;
        if trail.glob_limited {
            let import = &self.graph.imports[index];
            let visible = self.visible(import.krate, false);
            if let Some((last, prefix)) = import.path.split_last() {
                self.extend_visible_by_name(visible, last, &mut items);
                for segment in prefix {
                    self.extend_visible_by_name(visible, segment, &mut through);
                }
            }
            items.sort_unstable();
            items.dedup();
            through.sort_unstable();
            through.dedup();
        }
        (items, through, trail.glob_limited)
    }

    fn extend_visible_by_name(&self, visible: &super::CrateSet, name: &str, out: &mut Vec<ItemId>) {
        for real in self.real_names(name) {
            for &id in self.by_name.get(real).into_iter().flatten() {
                if visible.contains(self.graph.items[id].krate) {
                    out.push(id);
                }
            }
        }
    }

    /// In edition 2015 an import path starts at the crate root. Returns the
    /// path segments, whether the path remains global, and whether a root glob
    /// probe hit the glob depth limit.
    pub(super) fn edition_path<'a>(&self, import: &'a Import) -> (Vec<&'a str>, bool, bool) {
        let entry = &self.graph.crates[import.krate];
        let root = entry.root_module;
        let mut full = names(&import.path);
        if import.extern_crate {
            return (full, import.global, false);
        }
        let mut root_limited = false;
        if let Some(&first) = full.first()
            && entry.edition == Edition::Edition2015
            && !matches!(first, "crate" | "self" | "super")
            && self.graph.modules[root].parent.is_none()
        {
            let in_root = if self.declared[root].contains_key(first)
                || self.named.contains_key(&(root, first))
            {
                true
            } else if !self.globs[root].is_empty() {
                let outer = self.glob_limit_hit.replace(false);
                let found = !self.lookup(root, first).is_empty();
                root_limited = self.glob_limit_hit.replace(outer);
                if root_limited {
                    self.glob_limit_hit.set(true);
                }
                found
            } else {
                false
            };
            if in_root {
                full.insert(0, "crate");
                return (full, false, root_limited);
            }
        }
        (full, import.global, root_limited)
    }

    fn import_path(&self, index: usize) -> (Vec<Target>, Trail<'_>) {
        let import = &self.graph.imports[index];
        let (path, global, root_limited) = self.edition_path(import);
        let (mut targets, class, mut trail) =
            self.resolve_path(import.krate, import.module, &path, global, false);
        trail.glob_limited |= root_limited;
        if class != Class::Exact
            && !global
            && path.first().is_some_and(|&first| {
                is_std_prelude_name(first)
                    && self
                        .start(import.krate, import.module, first, false, false)
                        .is_empty()
            })
        {
            targets.clear();
            trail.items.clear();
        }
        (targets, trail)
    }
}

/// True for a type, enum, or trait name in the Rust standard prelude.
fn is_std_prelude_name(name: &str) -> bool {
    matches!(
        name,
        "Option"
            | "Result"
            | "Box"
            | "String"
            | "Vec"
            | "Copy"
            | "Send"
            | "Sized"
            | "Sync"
            | "Unpin"
            | "Drop"
            | "Fn"
            | "FnMut"
            | "FnOnce"
            | "AsRef"
            | "AsMut"
            | "Into"
            | "From"
            | "TryFrom"
            | "TryInto"
            | "FromIterator"
            | "Default"
            | "Iterator"
            | "Extend"
            | "IntoIterator"
            | "DoubleEndedIterator"
            | "ExactSizeIterator"
            | "Clone"
            | "PartialEq"
            | "PartialOrd"
            | "Eq"
            | "Ord"
            | "ToOwned"
            | "ToString"
            | "Future"
            | "IntoFuture"
            | "AsyncFn"
            | "AsyncFnMut"
            | "AsyncFnOnce"
    )
}
