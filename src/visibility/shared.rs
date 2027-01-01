//! One finding for an item in a file that more than one crate holds.
//!
//! Each target is its own crate in the graph, with its own copy of the item. The
//! rules judge each copy, because a change of the keyword must be correct in each
//! crate. The file has one keyword, so the report has one finding.

use std::collections::hash_map::Entry;

use rustc_hash::{FxHashMap, FxHashSet};

use super::{Finding, FindingKind};
use crate::graph::{Graph, ItemId};

/// What the findings on the copies of one item have in common: the file, the
/// line, the column, the name and the kind. An `automod::dir!` call gives each of
/// its modules the same place, so the place alone is not sufficient.
pub(super) type Key<'a> = (&'a str, u32, u32, &'a str, FindingKind);

pub(super) fn key<'a>(graph: &'a Graph, finding: &Finding) -> Key<'a> {
    let item = &graph.items[finding.item];
    (
        graph.item_file(item),
        item.line,
        item.column,
        &item.name,
        finding.kind,
    )
}

/// The number of each item among the items with the same package, crate name, file,
/// path and kind, for example two functions with opposite `cfg` conditions. The number
/// is part of the finding id. It counts the items of the graph and not the findings,
/// so a suppression comment or a baseline does not change it.
///
/// The graph has the files in the order of their names, so a new file can come before
/// an old one. An item of a trait `impl` has no visibility and gets no finding, so it
/// does not change the number of another item.
pub(super) struct Twins(FxHashMap<ItemId, usize>);

impl Twins {
    /// The numbers of the items of `findings` and of the items with the same names.
    pub(super) fn new<'a>(graph: &Graph, findings: impl Iterator<Item = &'a Finding>) -> Self {
        let names = |id: ItemId| {
            let item = &graph.items[id];
            let krate = &graph.crates[item.krate];
            let names = (krate.package.as_str(), krate.name.as_str());
            let of_trait = item
                .parent
                .is_some_and(|id| graph.items[id].impl_trait.is_some());
            let place = (graph.item_file(item), of_trait);
            (names, place, item.kind, item.name.as_str())
        };
        // The path needs an allocation, so only an item with the name of a finding gets one.
        let wanted: FxHashSet<_> = findings.map(|finding| names(finding.item)).collect();
        let mut counts: FxHashMap<_, usize> = FxHashMap::default();
        let mut numbers = FxHashMap::default();
        for id in 0..graph.items.len() {
            let key = names(id);
            if wanted.contains(&key) {
                let count = counts.entry((key, graph.item_path(id))).or_default();
                numbers.insert(id, *count);
                *count += 1;
            }
        }
        Self(numbers)
    }

    /// The number of an item of a finding.
    pub(super) fn number(&self, item: ItemId) -> usize {
        self.0[&item]
    }
}

/// The findings of one kind on the copies of one item.
pub(super) struct Group {
    /// The finding of the report, on the copy whose item path is first in
    /// alphabetical order.
    pub finding: Finding,
    /// The other copies.
    pub copies: Vec<ItemId>,
}

impl From<Finding> for Group {
    fn from(finding: Finding) -> Self {
        Self {
            finding,
            copies: Vec::new(),
        }
    }
}

/// Joins the findings on the copies of each item, in the order of `findings`.
/// The step `#[cfg(test)]` stays only when it is correct for each copy.
pub(super) fn groups(graph: &Graph, findings: &[Finding]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut known: FxHashMap<Key<'_>, usize> = FxHashMap::default();
    for finding in findings {
        match known.entry(key(graph, finding)) {
            Entry::Vacant(entry) => {
                entry.insert(groups.len());
                groups.push(Group::from(*finding));
            }
            Entry::Occupied(entry) => {
                let Group {
                    finding: first,
                    copies,
                } = &mut groups[*entry.get()];
                first.test_only &= finding.test_only;
                first.named_outside_tests |= finding.named_outside_tests;
                first.needed_outside_tests |= finding.needed_outside_tests;
                copies.push(finding.item);
            }
        }
    }
    for Group { finding, copies } in &mut groups {
        finding.named_outside_tests &= finding.test_only;
        finding.needed_outside_tests &= finding.test_only;
        if !copies.is_empty() {
            // The paths differ when a target also has the shared file as its root,
            // as Cargo does for `benches/data.rs`. The rows have the same order.
            copies.insert(0, finding.item);
            copies.sort_by_cached_key(|&item| graph.item_path(item));
            finding.item = copies.remove(0);
        }
    }
    groups
}
