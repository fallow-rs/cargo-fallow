//! The credits of the module graph, with the name credits in groups.
//!
//! A name credit gives credit to each item with one name, for example each
//! field `a` for a field access `.a`. A generated file can have thousands of
//! fields with one name and thousands of accesses, so one credit for each pair
//! needs memory that grows with their product. A group holds the items of one
//! name once, and each site of the name refers to its group. The memory then
//! grows with the sites and the items.

use rustc_hash::FxHashMap;

use crate::graph::extract::ItemKind;
use crate::graph::resolve::Credit;
use crate::graph::{CrateId, ItemId, ModuleId};

/// The item kinds that a name credit can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NameFilter {
    /// Each kind except a field and a method: a bare name in tokens.
    NotMember,
    /// The last name of a path that did not resolve: no field, and no method
    /// when the path has one name.
    PathEnd {
        /// True when the path has one name.
        single: bool,
    },
    /// A method: a method call.
    Method,
    /// A field: a field access, or a field of an unknown struct.
    Field,
    /// The tuple fields of a struct or a variant with the name: a constructor.
    TupleField,
    /// Each field that a struct update with `..base` needs.
    SpreadField {
        /// The resolved type alias, or `None` for a lookup by name.
        alias: Option<ItemId>,
    },
    /// A field or a method: a member name in tokens.
    Member,
    /// A `macro_rules!` macro: a macro call.
    Macro,
    /// A constant, a unit struct or a unit variant: a bare pattern in an
    /// `include!` file.
    Pattern,
    /// A trait that declares a member with the name.
    Trait {
        /// The module with the trait in scope, or `None` for a trait of each
        /// module.
        module: Option<ModuleId>,
    },
    /// A trait that declares a member with the name, for code in `module` that
    /// finds the trait through a glob import in `through`.
    TraitThrough {
        /// The module of the code.
        module: ModuleId,
        /// The module of the glob import.
        through: ModuleId,
    },
}

impl NameFilter {
    /// True when the filter keeps an item of this kind.
    pub fn keeps(self, kind: ItemKind) -> bool {
        match self {
            Self::NotMember => !matches!(kind, ItemKind::Field | ItemKind::Method),
            Self::PathEnd { single } => {
                kind != ItemKind::Field && !(single && kind == ItemKind::Method)
            }
            Self::Method => kind == ItemKind::Method,
            Self::Field | Self::TupleField | Self::SpreadField { .. } => kind == ItemKind::Field,
            Self::Member => matches!(kind, ItemKind::Field | ItemKind::Method),
            Self::Macro => kind == ItemKind::Macro,
            Self::Pattern => {
                matches!(kind, ItemKind::Const | ItemKind::Struct | ItemKind::Variant)
            }
            Self::Trait { .. } | Self::TraitThrough { .. } => kind == ItemKind::Trait,
        }
    }
}

/// One site of a name credit: the code, and the group of the items that it
/// can name. The `item` field of the credit is not used.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    /// The index into [`Credits::groups`].
    pub group: usize,
    /// The credit without its item.
    pub credit: Credit,
}

/// The crates where the items of a name credit can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The crate of the code and the crates that it can use.
    Code,
    /// The crates that a documentation test of the crate can use.
    Doc,
    /// The crates where the output of a proc-macro can be: the proc-macro
    /// crate, each crate that can call the macro, and the crates that they
    /// can use.
    Expansion,
    /// For the body of an exported macro: each crate that can call the macro, and
    /// the crates that it can use.
    Callers,
}

/// The key of a group: the filter, the crate of the code and the scope. The
/// name is the inner key.
type GroupKey = (NameFilter, CrateId, Scope);

/// The credits of imports and references in the module graph.
#[derive(Debug, Default)]
pub struct Credits {
    /// The credits of one item each.
    pub direct: Vec<Credit>,
    /// The items of each group, in ascending order.
    pub groups: Vec<Vec<ItemId>>,
    /// The sites of the name credits.
    pub sites: Vec<Site>,
    index: FxHashMap<GroupKey, FxHashMap<String, usize>>,
    trait_through: FxHashMap<usize, Vec<(ModuleId, usize)>>,
}

impl Credits {
    /// The group of a name for code in `krate`, made with `targets` on the
    /// first use.
    pub fn group(
        &mut self,
        key: GroupKey,
        name: &str,
        targets: impl FnOnce() -> Vec<ItemId>,
    ) -> usize {
        if let Some(&group) = self.index.get(&key).and_then(|names| names.get(name)) {
            return group;
        }
        let mut items = targets();
        items.sort_unstable();
        items.dedup();
        let group = self.groups.len();
        self.groups.push(items);
        self.index
            .entry(key)
            .or_default()
            .insert(name.to_owned(), group);
        group
    }

    /// Pushes the intermediate-module sites for a trait group and caches the
    /// `(through_module, through_group)` pairs per trait group.
    pub fn push_trait_through_sites(
        &mut self,
        group: usize,
        base: Credit,
        build: impl FnOnce(&[ItemId]) -> Vec<(ModuleId, Vec<ItemId>)>,
        key: impl Fn(ModuleId) -> GroupKey,
        name: &str,
    ) {
        if !self.trait_through.contains_key(&group) {
            let entries = build(&self.groups[group]);
            let mut pairs = Vec::with_capacity(entries.len());
            for (through, items) in entries {
                let through_group = self.group(key(through), name, || items);
                pairs.push((through, through_group));
            }
            self.trait_through.insert(group, pairs);
        }
        if let Some(pairs) = self.trait_through.get(&group) {
            for &(through, through_group) in pairs {
                self.sites.push(Site {
                    group: through_group,
                    credit: Credit {
                        module: through,
                        ..base
                    },
                });
            }
        }
    }

    /// The items of the group of a site.
    pub fn targets(&self, site: &Site) -> &[ItemId] {
        &self.groups[site.group]
    }

    /// Each credit of one item, with the sites of its groups as credits.
    pub fn for_item(&self, item: ItemId) -> Vec<Credit> {
        let mut credits: Vec<Credit> = self
            .direct
            .iter()
            .filter(|credit| credit.item == item)
            .copied()
            .collect();
        credits.extend(
            self.sites
                .iter()
                .filter(|site| self.groups[site.group].binary_search(&item).is_ok())
                .map(|site| Credit {
                    item,
                    ..site.credit
                }),
        );
        credits
    }
}
