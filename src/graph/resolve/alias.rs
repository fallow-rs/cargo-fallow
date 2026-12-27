//! Field uses in struct updates through type aliases.

use rustc_hash::{FxHashMap, FxHashSet};

use super::{Class, Credit, Resolver, Target};
use crate::graph::credits::{Credits, NameFilter};
use crate::graph::extract::{ALL_FIELDS, ItemKind, Origin};
use crate::graph::refs::RefNames;
use crate::graph::{Graph, ItemId};

pub(super) fn alias_refs(graph: &Graph) -> FxHashMap<ItemId, Vec<usize>> {
    let mut refs: FxHashMap<ItemId, Vec<usize>> = FxHashMap::default();
    for (index, reference) in graph.refs.iter().enumerate() {
        if let Some(owner) = reference.owner
            && graph.items[owner].kind == ItemKind::TypeAlias
            && matches!(reference.names, RefNames::Path { .. })
            && !matches!(reference.origin, Origin::Doc | Origin::DocLink)
        {
            refs.entry(owner).or_default().push(index);
        }
    }
    refs
}

impl Resolver<'_> {
    /// An unknown struct can have any field with the given name. A base needs
    /// each field of each struct that the last name of the path can mean.
    pub(super) fn credit_unknown_field(
        &self,
        credits: &mut Credits,
        base: Credit,
        segments: &[&str],
        field: &str,
    ) {
        if field != ALL_FIELDS {
            self.credit_names(credits, base, field, Class::Untyped, NameFilter::Field);
            return;
        }
        let Some(last) = segments.last() else {
            return;
        };
        for name in self.real_names(last) {
            self.credit_names(
                credits,
                base,
                name,
                Class::Untyped,
                NameFilter::SpreadField { alias: None },
            );
        }
    }

    /// An exact path can name a different alias in each build. An alias with
    /// the same name in another module gets no credit.
    pub(super) fn credit_aliases(
        &self,
        credits: &mut Credits,
        base: Credit,
        targets: &[Target],
    ) -> bool {
        let mut found = false;
        for &target in targets {
            if let Target::Item(item) = target
                && self.alias_refs.contains_key(&item)
            {
                let filter = NameFilter::SpreadField { alias: Some(item) };
                self.credit_names(
                    credits,
                    base,
                    &self.graph.items[item].name,
                    Class::Untyped,
                    filter,
                );
                found = true;
            }
        }
        found
    }

    /// An alias can refer to other aliases. Visit each item once, even in a cycle.
    pub(super) fn base_fields(&self, item: ItemId) -> Vec<ItemId> {
        if self.graph.items[item].kind != ItemKind::TypeAlias {
            return self.fields_of(item, ALL_FIELDS);
        }
        let mut fields = Vec::new();
        let mut pending = vec![item];
        let mut visited = FxHashSet::default();
        let mut memo = self.alias_memo.borrow_mut();
        let mut linear = true;
        while let Some(item) = pending.pop() {
            let item = memo.get(&item).copied().unwrap_or(item);
            if let Some(refs) = self.alias_refs.get(&item) {
                if !visited.insert(item) {
                    continue;
                }
                pending.extend(refs.iter().flat_map(|&index| self.alias_targets(index)));
                linear &= pending.len() == 1;
            } else if self.graph.items[item].kind == ItemKind::Struct {
                if linear {
                    memo.extend(visited.into_iter().map(|alias| (alias, item)));
                    return self.fields_of(item, ALL_FIELDS);
                }
                if visited.insert(item) {
                    fields.extend(self.fields_of(item, ALL_FIELDS));
                }
            }
        }
        fields
    }

    /// Each path in the alias can name the struct, also in a type argument.
    fn alias_targets(&self, index: usize) -> Vec<ItemId> {
        let reference = &self.graph.refs[index];
        let RefNames::Path { segments, global } = reference.names else {
            return Vec::new();
        };
        let segments: Vec<&str> = self.graph.symbols.names(segments).collect();
        let (mut targets, class, trail) =
            self.resolve_path(reference.krate, reference.module, &segments, global, false);
        if (class != Class::Exact || trail.missed)
            && let Some(last) = segments.last()
        {
            for name in self.real_names(last) {
                targets.extend(self.types_named(reference.krate, name, false));
            }
        }
        targets
            .into_iter()
            .filter_map(|target| match target {
                Target::Item(item) => Some(item),
                _ => None,
            })
            .collect()
    }
}
