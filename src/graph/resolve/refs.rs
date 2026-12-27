//! The credits and the resolution of the references.

use super::{Class, Credit, PathResolution, Resolver, Source};
use crate::graph::credits::{Credits, NameFilter};
use crate::graph::extract::{Origin, RefKind};
use crate::graph::refs::RefPath;
use crate::graph::{CrateId, ModuleId};

impl Resolver<'_> {
    /// Resolves the path of a reference in `module`, for the item rules of
    /// `boundaries`.
    pub fn resolve_ref_path(
        &self,
        krate: CrateId,
        module: ModuleId,
        path: RefPath<'_>,
    ) -> PathResolution {
        self.resolve(krate, module, path.segments, path.global)
    }

    /// The credits of the reference at `index`.
    pub(super) fn credit_ref_at(&self, credits: &mut Credits, index: usize) {
        let reference = &self.graph.refs[index];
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
        self.credit_ref(credits, base, &reference.kind);
    }

    fn credit_ref(&self, credits: &mut Credits, base: Credit, kind: &RefKind) {
        match kind {
            RefKind::Path { segments, global } => {
                self.credit_path(credits, base, segments, *global);
                if let [prefix @ .., last] = segments.as_slice()
                    && !prefix.is_empty()
                    && self.traits.contains_key(last.as_str())
                    && !self.names_module(base, prefix, *global)
                {
                    self.credit_traits(credits, base, last);
                }
            }
            RefKind::Method(name) => {
                self.credit_traits(credits, base, name);
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Method);
            }
            RefKind::Field(name) => {
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Field);
            }
            RefKind::RecordField {
                segments,
                global,
                field,
            } => self.credit_record_field(credits, base, segments, *global, field),
            RefKind::Member(name) => {
                self.credit_traits(credits, base, name);
                self.credit_names(credits, base, name, Class::Untyped, NameFilter::Member);
            }
            RefKind::Macro(name) => {
                self.credit_names(credits, base, name, Class::Exact, NameFilter::Macro);
            }
            // The import of the attribute gives the credit.
            RefKind::Attribute(_) => {}
        }
    }

    /// True when a path names only modules of the workspace. A name in a module
    /// is no member of a trait.
    fn names_module(&self, base: Credit, segments: &[String], global: bool) -> bool {
        let doc = base.origin == Origin::Doc;
        let (targets, class, _) = self.resolve_path(base.krate, base.module, segments, global, doc);
        class == Class::Exact
            && !targets.is_empty()
            && targets
                .iter()
                .all(|target| self.module_of(*target).is_some())
    }
}
