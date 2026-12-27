//! The credits and the resolution of the references.

use super::{Class, Credit, PathResolution, Resolver, Source};
use crate::graph::credits::{Credits, NameFilter};
use crate::graph::extract::Origin;
use crate::graph::refs::{RefNames, RefPath};
use crate::graph::{CrateId, ModuleId};

impl<'g> Resolver<'g> {
    /// Resolves the path of a reference in `module`, for the item rules of
    /// `boundaries`.
    pub fn resolve_ref_path(
        &self,
        krate: CrateId,
        module: ModuleId,
        path: RefPath<'_>,
    ) -> PathResolution {
        let segments: Vec<&str> = path.names().collect();
        self.resolve_names(krate, module, &segments, path.is_global())
    }

    /// The credits of the reference at `index`. `path` is a buffer for the
    /// segments, so the references of a run share one allocation.
    pub(super) fn credit_ref_at(
        &self,
        credits: &mut Credits,
        path: &mut Vec<&'g str>,
        index: usize,
    ) {
        let reference = self.graph.reference(index);
        let base = Credit {
            item: 0,
            krate: reference.krate,
            module: reference.module,
            owner: reference.owner,
            class: Class::Exact,
            origin: reference.origin,
            import: false,
            test_only: reference.test_only,
            under_cfg: reference.under_cfg,
            source: Source::Ref(index),
            outside: false,
        };
        self.credit_ref(credits, path, base, reference.names);
    }

    fn credit_ref(
        &self,
        credits: &mut Credits,
        path: &mut Vec<&'g str>,
        base: Credit,
        names: RefNames,
    ) {
        let symbols = &self.graph.symbols;
        match names {
            RefNames::Path { segments, global } => {
                path.clear();
                path.extend(symbols.names(segments));
                self.credit_path(credits, base, path, global);
                if let [prefix @ .., last] = path.as_slice()
                    && !prefix.is_empty()
                    && self.traits.contains_key(last)
                    && !self.names_module(base, prefix, global)
                {
                    self.credit_traits(credits, base, last);
                }
            }
            RefNames::Method(name) => {
                let name = symbols.name(name);
                self.credit_traits(credits, base, name);
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Method);
            }
            RefNames::Field(name) => {
                let name = symbols.name(name);
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Field);
            }
            RefNames::RecordField {
                segments,
                global,
                field,
            } => {
                path.clear();
                path.extend(symbols.names(segments));
                self.credit_record_field(credits, base, path, global, symbols.name(field));
            }
            RefNames::Member(name) => {
                let name = symbols.name(name);
                self.credit_traits(credits, base, name);
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Member);
            }
            RefNames::Macro(name) => {
                let name = symbols.name(name);
                self.credit_names(credits, base, name, Class::Exact, NameFilter::Macro);
            }
            // The import of the attribute gives the credit.
            RefNames::Attribute(_) => {}
        }
    }

    /// True when a path names only modules of the workspace. A name in a module
    /// is no member of a trait.
    fn names_module(&self, base: Credit, segments: &[&str], global: bool) -> bool {
        let doc = base.origin == Origin::Doc;
        let (targets, class, _) = self.resolve_path(base.krate, base.module, segments, global, doc);
        class == Class::Exact
            && !targets.is_empty()
            && targets
                .iter()
                .all(|target| self.module_of(*target).is_some())
    }
}
