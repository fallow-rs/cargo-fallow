//! Graph-based reachability for test-integrity analysis.
//!
//! Uses [`crate::graph::Graph`] and [`crate::graph::resolve::Resolver`] to
//! decide whether each test function statically reaches production code of the
//! workspace, and to propagate assertions and binary invocations across
//! cross-file test helpers.

use std::collections::VecDeque;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::graph::credits::Credits;
use crate::graph::extract::{ItemKind, RefKind};
use crate::graph::resolve::{Resolver, Source};
use crate::graph::{CrateKind, Graph, ItemId};
use crate::test_integrity::analyze::{FileTests, FnFact};

/// Cross-file reachability facts computed for one test function.
#[derive(Debug, Clone, Copy, Default)]
pub struct TestReach {
    /// True when the test statically reaches at least one production item in
    /// the workspace, or invokes a workspace binary target.
    pub reaches_production: bool,
    /// True when the test or a transitively called helper performs an assertion.
    pub reaches_assertion: bool,
}

/// Precomputed graph adjacency and item metadata for BFS reachability walks.
struct ReachIndex<'a> {
    has_bin_target: bool,
    is_prod: Vec<bool>,
    binary_items: FxHashSet<ItemId>,
    group_has_prod_item: Vec<bool>,
    groups: Vec<Vec<ItemId>>,
    direct_out: FxHashMap<ItemId, Vec<ItemId>>,
    site_out: FxHashMap<ItemId, Vec<(usize, bool)>>,
    fact_by_item: FxHashMap<ItemId, &'a FnFact>,
}

/// Computes reachability for every test function in `graph` that appears in
/// `file_tests`.
pub fn compute(
    graph: &Graph,
    file_tests: &FxHashMap<String, &FileTests>,
) -> FxHashMap<(String, u32), TestReach> {
    let index = build_index(graph, file_tests);
    let mut results: FxHashMap<(String, u32), TestReach> = FxHashMap::default();
    for (item_id, item) in graph.items.iter().enumerate() {
        let Some(&fact) = index.fact_by_item.get(&item_id) else {
            continue;
        };
        if !fact.is_test {
            continue;
        }
        let reach = index.walk_test(item_id, fact);
        let entry = results.entry((item.file.clone(), item.line)).or_default();
        entry.reaches_production |= reach.reaches_production;
        entry.reaches_assertion |= reach.reaches_assertion;
    }
    results
}

fn build_index<'a>(graph: &Graph, file_tests: &FxHashMap<String, &'a FileTests>) -> ReachIndex<'a> {
    let has_bin_target = graph
        .crates
        .iter()
        .any(|krate| !krate.consumer && krate.kind == CrateKind::Bin);
    let is_prod = prod_item_flags(graph);
    let (fact_by_item, binary_items) = index_items(graph, file_tests, has_bin_target);
    let credits = Resolver::new(graph).credits();
    let group_has_prod_item = prod_group_flags(graph, &credits, &is_prod);
    let (direct_out, site_out) = build_adjacency(graph, &credits);

    ReachIndex {
        has_bin_target,
        is_prod,
        binary_items,
        group_has_prod_item,
        groups: credits.groups,
        direct_out,
        site_out,
        fact_by_item,
    }
}

fn prod_item_flags(graph: &Graph) -> Vec<bool> {
    graph
        .items
        .iter()
        .map(|item| {
            let krate = &graph.crates[item.krate];
            !krate.consumer
                && !item.test_only
                && matches!(
                    krate.kind,
                    CrateKind::Lib | CrateKind::ProcMacro | CrateKind::Bin
                )
        })
        .collect()
}

fn index_items<'a>(
    graph: &Graph,
    file_tests: &FxHashMap<String, &'a FileTests>,
    has_bin_target: bool,
) -> (FxHashMap<ItemId, &'a FnFact>, FxHashSet<ItemId>) {
    let mut fact_index: FxHashMap<(&str, u32), &'a FnFact> = FxHashMap::default();
    let mut binary_const_index: FxHashSet<(&str, u32)> = FxHashSet::default();
    for (path, tests) in file_tests {
        for func in &tests.functions {
            fact_index.insert((path.as_str(), func.line), func);
        }
        for &line in &tests.binary_const_lines {
            binary_const_index.insert((path.as_str(), line));
        }
    }

    let mut fact_by_item = FxHashMap::default();
    let mut binary_items = FxHashSet::default();
    for (item_id, item) in graph.items.iter().enumerate() {
        if let Some(&fact) = fact_index.get(&(item.file.as_str(), item.line)) {
            fact_by_item.insert(item_id, fact);
        }
        if has_bin_target && binary_const_index.contains(&(item.file.as_str(), item.line)) {
            binary_items.insert(item_id);
        }
    }
    (fact_by_item, binary_items)
}

/// Precomputes which name-credit groups contain a non-member production item.
/// Untyped method/field sites (such as `.len()` or `.new()`) match common std
/// names across the workspace and are excluded from establishing production reach.
fn prod_group_flags(graph: &Graph, credits: &Credits, is_prod: &[bool]) -> Vec<bool> {
    credits
        .groups
        .iter()
        .map(|group| {
            group.iter().any(|&item| {
                is_prod[item]
                    && !matches!(graph.items[item].kind, ItemKind::Method | ItemKind::Field)
            })
        })
        .collect()
}

type Adjacency = (
    FxHashMap<ItemId, Vec<ItemId>>,
    FxHashMap<ItemId, Vec<(usize, bool)>>,
);

fn build_adjacency(graph: &Graph, credits: &Credits) -> Adjacency {
    let mut direct_out: FxHashMap<ItemId, Vec<ItemId>> = FxHashMap::default();
    for credit in &credits.direct {
        if let Some(owner) = credit.owner {
            direct_out.entry(owner).or_default().push(credit.item);
        }
    }
    let mut site_out: FxHashMap<ItemId, Vec<(usize, bool)>> = FxHashMap::default();
    for site in &credits.sites {
        if let Some(owner) = site.credit.owner {
            let can_reach_prod = match site.credit.source {
                Source::Ref(ref_idx) => !matches!(
                    graph.refs[ref_idx].kind,
                    RefKind::Method(_) | RefKind::Field(_)
                ),
                Source::Import(_) => true,
            };
            site_out
                .entry(owner)
                .or_default()
                .push((site.group, can_reach_prod));
        }
    }
    (direct_out, site_out)
}

impl ReachIndex<'_> {
    fn walk_test(&self, start: ItemId, start_fact: &FnFact) -> TestReach {
        let mut reach = TestReach {
            reaches_production: self.has_bin_target && start_fact.same_file_invokes_binary,
            reaches_assertion: start_fact.same_file_assertion,
        };
        if reach.reaches_production && reach.reaches_assertion {
            return reach;
        }

        let mut visited: FxHashSet<ItemId> = FxHashSet::default();
        let mut queue: VecDeque<ItemId> = VecDeque::new();
        visited.insert(start);
        queue.push_back(start);

        while let Some(current) = queue.pop_front() {
            if reach.reaches_production && reach.reaches_assertion {
                break;
            }
            self.expand_direct(current, &mut reach, &mut visited, &mut queue);
            self.expand_sites(current, &mut reach, &mut visited, &mut queue);
        }
        reach
    }

    fn expand_direct(
        &self,
        current: ItemId,
        reach: &mut TestReach,
        visited: &mut FxHashSet<ItemId>,
        queue: &mut VecDeque<ItemId>,
    ) {
        if let Some(targets) = self.direct_out.get(&current) {
            for &target in targets {
                self.visit_target(target, reach, visited, queue);
            }
        }
    }

    fn expand_sites(
        &self,
        current: ItemId,
        reach: &mut TestReach,
        visited: &mut FxHashSet<ItemId>,
        queue: &mut VecDeque<ItemId>,
    ) {
        let Some(site_groups) = self.site_out.get(&current) else {
            return;
        };
        for &(group_idx, can_reach_prod) in site_groups {
            if can_reach_prod && self.group_has_prod_item[group_idx] {
                reach.reaches_production = true;
            }
            for &target in &self.groups[group_idx] {
                if !self.is_prod[target] {
                    self.visit_target(target, reach, visited, queue);
                }
            }
        }
    }

    fn visit_target(
        &self,
        target: ItemId,
        reach: &mut TestReach,
        visited: &mut FxHashSet<ItemId>,
        queue: &mut VecDeque<ItemId>,
    ) {
        if self.is_prod[target] || self.binary_items.contains(&target) {
            reach.reaches_production = true;
            return;
        }
        if !visited.insert(target) {
            return;
        }
        if let Some(fact) = self.fact_by_item.get(&target) {
            if fact.same_file_assertion {
                reach.reaches_assertion = true;
            }
            if self.has_bin_target && fact.same_file_invokes_binary {
                reach.reaches_production = true;
            }
        }
        queue.push_back(target);
    }
}
