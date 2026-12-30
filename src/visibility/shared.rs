//! One finding for an item in a file that more than one crate holds.
//!
//! Each target is its own crate in the graph, with its own copy of the item. The
//! rules judge each copy, because a change of the keyword must be correct in each
//! crate. The file has one keyword, so the report has one finding.

use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;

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
