//! What the path of one import names.

use super::{Resolver, Target, Trail};
use crate::graph::{ItemId, ModuleId};

impl Resolver<'_> {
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

    /// The items that the import at `index` can name, and the items that its path goes
    /// through.
    pub fn import_trail(&self, index: usize) -> (Vec<ItemId>, Vec<ItemId>) {
        let (targets, trail) = self.import_path(index);
        let items = targets.into_iter().filter_map(|target| match target {
            Target::Item(item) => Some(item),
            _ => None,
        });
        (items.collect(), trail.items)
    }

    fn import_path(&self, index: usize) -> (Vec<Target>, Trail<'_>) {
        let import = &self.graph.imports[index];
        let path = self.edition_path(import.krate, import.global, &import.path);
        let (targets, _, trail) =
            self.resolve_path(import.krate, import.module, &path, import.global, false);
        (targets, trail)
    }
}
