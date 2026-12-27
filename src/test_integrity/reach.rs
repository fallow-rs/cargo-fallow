//! Graph-based reachability for test-integrity analysis.
//!
//! Uses [`crate::graph::Graph`] and [`crate::graph::resolve::Resolver`] to
//! decide whether each test function statically reaches production code of the
//! workspace, and to propagate assertions and binary invocations across
//! cross-file test helpers. A test that can use code which the graph does not
//! have gets the result [`Reached::Unknown`].

use std::collections::VecDeque;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::graph::credits::Credits;
use crate::graph::extract::{Binding, ItemKind, Origin};
use crate::graph::includes::include_macros;
use crate::graph::refs::{RefForm, RefPath, RefView};
use crate::graph::resolve::{Resolver, Source};
use crate::graph::{CrateId, CrateKind, Graph, ItemId};
use crate::test_integrity::analyze::{FileTests, FnFact};

/// The macros of the standard library that a call in a test can name. Their
/// expansion adds no code of the workspace. `include!` is not in the list,
/// because it adds the code of a file.
const STD_MACROS: [&str; 38] = [
    "assert",
    "assert_eq",
    "assert_matches",
    "assert_ne",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_matches",
    "debug_assert_ne",
    "env",
    "eprint",
    "eprintln",
    "file",
    "format",
    "format_args",
    "include_bytes",
    "include_str",
    "is_x86_feature_detected",
    "line",
    "matches",
    "module_path",
    "option_env",
    "panic",
    "print",
    "println",
    "stringify",
    "thread_local",
    "todo",
    "try",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

/// The answer to one reachability question. The order of the variants lets
/// `max` merge the answers for one test in more than one crate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reached {
    /// The test does not reach it.
    #[default]
    No,
    /// The graph shows no path, but the test can use code that the graph does
    /// not have.
    Unknown,
    /// The test reaches it.
    Yes,
}

impl Reached {
    fn when(reached: bool) -> Self {
        if reached { Self::Yes } else { Self::No }
    }
}

/// Cross-file reachability facts computed for one test function.
#[derive(Debug, Clone, Copy, Default)]
pub struct TestReach {
    /// If the test statically reaches at least one production item in the
    /// workspace, or invokes a workspace binary target.
    pub production: Reached,
    /// If the test or a transitively called helper performs an assertion.
    pub assertion: Reached,
}

impl TestReach {
    fn is_complete(self) -> bool {
        self.production == Reached::Yes && self.assertion == Reached::Yes
    }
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
    hidden: HiddenCode,
}

/// The code that the graph does not have, and the items that can use it.
struct HiddenCode {
    /// For each crate, true when the crate or a direct dependency has code
    /// that the graph does not have.
    open: Vec<bool>,
    /// The items with a reference that such code can define.
    users: FxHashSet<ItemId>,
}

impl HiddenCode {
    fn new(graph: &Graph) -> Self {
        let incomplete = incomplete_crates(graph);
        if incomplete.is_empty() {
            return Self {
                open: vec![false; graph.crates.len()],
                users: FxHashSet::default(),
            };
        }
        let open = graph
            .crates
            .iter()
            .enumerate()
            .map(|(id, krate)| {
                incomplete.contains(&id)
                    || krate
                        .externs
                        .iter()
                        .filter_map(|dependency| dependency.target)
                        .any(|target| incomplete.contains(&target))
            })
            .collect();
        let shadowed = shadowed_macros(graph);
        let users = graph
            .refs()
            .filter(|reference| can_name_hidden_code(*reference, &shadowed))
            .filter_map(|reference| reference.owner)
            .collect();
        Self { open, users }
    }

    fn can_change(&self, krate: CrateId, visited: &FxHashSet<ItemId>) -> bool {
        self.open[krate] && visited.iter().any(|item| self.users.contains(item))
    }
}

/// The crates with code that the graph does not have. The gaps do not have an
/// `include!` call in the tokens of another macro call, or a call through a
/// renamed import. Thus each such name counts.
fn incomplete_crates(graph: &Graph) -> FxHashSet<CrateId> {
    let includes = include_macros(graph);
    let names_include = |last: Option<&str>| last.is_some_and(|name| includes.contains(name));
    let gaps = graph.gaps.iter().map(|gap| gap.krate);
    let imports = graph
        .imports
        .iter()
        .filter(|import| names_include(import.path.last().map(String::as_str)))
        .map(|import| import.krate);
    let nested = graph
        .refs()
        .filter(|reference| {
            matches!(reference.origin, Origin::Macro | Origin::PublicMacro)
                && names_include(reference.path().and_then(RefPath::last))
                // The definition of a macro adds no code. Each call does.
                && reference
                    .owner
                    .is_none_or(|owner| graph.items[owner].kind != ItemKind::Macro)
        })
        .map(|reference| reference.krate);
    gaps.chain(graph.including_crates.iter().copied())
        .chain(imports)
        .chain(nested)
        .collect()
}

/// The names in [`STD_MACROS`] that an import binds to a path which can lead to
/// code of the workspace, as in `use sample::trace as dbg;`.
fn shadowed_macros(graph: &Graph) -> FxHashSet<&str> {
    graph
        .imports
        .iter()
        .filter_map(|import| match &import.binding {
            Binding::Name(name) if STD_MACROS.contains(&name.as_str()) => {
                let first = import.path.first()?;
                let outside = matches!(first.as_str(), "std" | "core" | "alloc")
                    || graph.crates[import.krate]
                        .externs
                        .iter()
                        .any(|dependency| dependency.name == *first && dependency.target.is_none());
                (!outside).then_some(name.as_str())
            }
            _ => None,
        })
        .collect()
}

/// True when code that the graph does not have can define the target of
/// `reference`. An item with an `include!` file in its body also uses the code
/// of that file. A method call in macro tokens is a [`RefForm::Member`], or a
/// [`RefForm::Method`] in the tokens of an output macro such as `quote!`. A
/// test does not run its documentation.
fn can_name_hidden_code(reference: RefView<'_>, shadowed: &FxHashSet<&str>) -> bool {
    if matches!(reference.origin, Origin::Doc | Origin::DocLink) {
        return false;
    }
    reference.included
        || match reference.form() {
            RefForm::Path => reference
                .path()
                .and_then(RefPath::first)
                .is_none_or(|first| first != "std"),
            RefForm::Method | RefForm::Member => true,
            RefForm::Macro => reference
                .macro_name()
                .is_some_and(|name| !STD_MACROS.contains(&name) || shadowed.contains(name)),
            RefForm::Field | RefForm::RecordField | RefForm::Attribute => false,
        }
}

/// Computes reachability for every test function in `graph` that appears in
/// `file_tests`. The key is the file, the line and the column of the name.
pub fn compute(
    graph: &Graph,
    file_tests: &FxHashMap<String, &FileTests>,
) -> FxHashMap<(String, u32, u32), TestReach> {
    let index = build_index(graph, file_tests);
    let mut results: FxHashMap<(String, u32, u32), TestReach> = FxHashMap::default();
    for (item_id, item) in graph.items.iter().enumerate() {
        let Some(&fact) = index.fact_by_item.get(&item_id) else {
            continue;
        };
        if !fact.is_test {
            continue;
        }
        let reach = index.walk_test(item_id, item.krate, fact);
        let entry = results
            .entry((graph.item_file(item).to_owned(), item.line, item.column))
            .or_default();
        entry.production = entry.production.max(reach.production);
        entry.assertion = entry.assertion.max(reach.assertion);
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
        hidden: HiddenCode::new(graph),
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
    let mut fact_index: FxHashMap<(&str, u32, u32), &'a FnFact> = FxHashMap::default();
    let mut binary_const_index: FxHashSet<(&str, u32)> = FxHashSet::default();
    for (path, tests) in file_tests {
        for func in &tests.functions {
            fact_index.insert((path.as_str(), func.line, func.column), func);
        }
        for &line in &tests.binary_const_lines {
            binary_const_index.insert((path.as_str(), line));
        }
    }

    let mut fact_by_item = FxHashMap::default();
    let mut binary_items = FxHashSet::default();
    for (item_id, item) in graph.items.iter().enumerate() {
        if let Some(&fact) = fact_index.get(&(graph.item_file(item), item.line, item.column)) {
            fact_by_item.insert(item_id, fact);
        }
        if has_bin_target && binary_const_index.contains(&(graph.item_file(item), item.line)) {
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
                    graph.reference(ref_idx).form(),
                    RefForm::Method | RefForm::Field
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
    fn walk_test(&self, start: ItemId, krate: CrateId, start_fact: &FnFact) -> TestReach {
        let mut reach = TestReach {
            production: Reached::when(self.has_bin_target && start_fact.same_file_invokes_binary),
            assertion: Reached::when(start_fact.same_file_assertion),
        };
        if reach.is_complete() {
            return reach;
        }

        let mut visited: FxHashSet<ItemId> = FxHashSet::default();
        let mut queue: VecDeque<ItemId> = VecDeque::new();
        visited.insert(start);
        queue.push_back(start);

        while let Some(current) = queue.pop_front() {
            if reach.is_complete() {
                break;
            }
            self.expand_direct(current, &mut reach, &mut visited, &mut queue);
            self.expand_sites(current, &mut reach, &mut visited, &mut queue);
        }
        if !reach.is_complete() && self.hidden.can_change(krate, &visited) {
            reach.production = reach.production.max(Reached::Unknown);
            reach.assertion = reach.assertion.max(Reached::Unknown);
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
                reach.production = Reached::Yes;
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
            reach.production = Reached::Yes;
            return;
        }
        if !visited.insert(target) {
            return;
        }
        if let Some(fact) = self.fact_by_item.get(&target) {
            if fact.same_file_assertion {
                reach.assertion = Reached::Yes;
            }
            if self.has_bin_target && fact.same_file_invokes_binary {
                reach.production = Reached::Yes;
            }
        }
        queue.push_back(target);
    }
}
