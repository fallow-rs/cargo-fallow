//! Compact lookup indexes built once per [`super::Resolver`].

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::Target;
use crate::graph::extract::Binding;
use crate::graph::{CrateId, Extern, Graph, ImportScope};

/// Compact bitset of workspace crate IDs for O(1) visibility checks.
#[derive(Default)]
pub(super) struct CrateSet {
    ids: Vec<CrateId>,
    words: Vec<u64>,
}

impl CrateSet {
    pub(super) fn from_ids(ids: Vec<CrateId>) -> Self {
        let Some(&max_id) = ids.iter().max() else {
            return Self::default();
        };
        let mut words = vec![0_u64; (max_id / 64) + 1];
        for &id in &ids {
            words[id / 64] |= 1_u64 << (id % 64);
        }
        Self { ids, words }
    }

    pub(super) fn contains(&self, id: CrateId) -> bool {
        self.words
            .get(id / 64)
            .is_some_and(|word| (word & (1_u64 << (id % 64))) != 0)
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, CrateId> {
        self.ids.iter()
    }
}

/// Indexes the extern entries of one crate by name.
pub(super) fn index_externs<'g>(
    graph: &'g Graph,
    externs: &'g [Extern],
) -> FxHashMap<&'g str, Rc<[Target]>> {
    let mut map: FxHashMap<&'g str, Vec<Target>> = FxHashMap::default();
    for entry in externs {
        let target = entry.target.map_or(Target::Outside, |target| {
            Target::Module(graph.crates[target].root_module)
        });
        map.entry(entry.name.as_str()).or_default().push(target);
    }
    map.into_iter()
        .map(|(name, targets)| (name, Rc::from(targets)))
        .collect()
}

/// Collects the alias names of root `extern crate ... as alias;` items per crate.
pub(super) fn crate_alias_names(graph: &Graph) -> Vec<FxHashSet<&str>> {
    let mut names = vec![FxHashSet::default(); graph.crates.len()];
    for import in &graph.imports {
        if import.scope == ImportScope::Crate
            && import.module == graph.crates[import.krate].root_module
            && let Binding::Name(alias) = &import.binding
        {
            names[import.krate].insert(alias.as_str());
        }
    }
    names
}
