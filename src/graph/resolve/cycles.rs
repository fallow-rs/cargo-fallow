//! The state of the import cycles that [`Resolver`](super::Resolver) follows.
//!
//! The imports in progress form a stack. The place of an import in the stack
//! names the cycle that it starts. A result that reads an import in progress is
//! valid only for the current round of that cycle, so it waits here until the
//! cycle settles. An import inside a cycle can start a smaller cycle. The results
//! of the smaller cycle then wait for the larger one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustc_hash::FxHashMap;

use super::Target;
use crate::graph::ModuleId;

pub(super) type CachedTargets = (Rc<[Target]>, bool);
/// A module and a name in it.
type LookupKey = (ModuleId, String);
/// A result, and the lowest place in the stack that it read.
type Kept = (CachedTargets, usize);

/// The results of one round, by import and by lookup.
type Round = (Vec<(usize, CachedTargets)>, Vec<(LookupKey, CachedTargets)>);

#[derive(Debug, Default)]
pub struct Cycles {
    /// The place in the stack of each import in progress.
    active: RefCell<FxHashMap<usize, usize>>,
    /// The targets of each import of a running cycle in its last round.
    values: RefCell<FxHashMap<usize, CachedTargets>>,
    /// The results of the current round.
    imports: RefCell<FxHashMap<usize, Kept>>,
    lookups: RefCell<FxHashMap<LookupKey, Kept>>,
    /// The lowest place in the stack that the current walk read.
    read: Cell<Option<usize>>,
    /// The number of times that a round gave an import other targets.
    changes: Cell<usize>,
}

impl Cycles {
    /// Starts a walk with no reads. Returns the reads of the outer walk, for
    /// [`Self::leave`].
    pub fn enter(&self) -> Option<usize> {
        self.read.replace(None)
    }

    /// Ends a walk that started with `start` imports on the stack. Returns the
    /// lowest place that it read. The outer walk read that place too, unless the
    /// place belongs to an import that the walk itself put on the stack.
    pub fn leave(&self, outer: Option<usize>, start: usize) -> Option<usize> {
        let read = self.read.replace(outer);
        if let Some(place) = read.filter(|&place| place < start) {
            self.add_read(place);
        }
        read
    }

    /// The number of imports on the stack.
    pub fn depth(&self) -> usize {
        self.active.borrow().len()
    }

    fn add_read(&self, place: usize) {
        let lowest = self.read.get().map_or(place, |read| read.min(place));
        self.read.set(Some(lowest));
    }

    /// The result of an import in this round, or its last value when the import is
    /// in progress.
    pub fn import(&self, index: usize) -> Option<CachedTargets> {
        if let Some(((found, limited), place)) = self.imports.borrow().get(&index) {
            self.add_read(*place);
            return Some((Rc::clone(found), *limited));
        }
        let place = *self.active.borrow().get(&index)?;
        self.add_read(place);
        Some(self.value(index))
    }

    /// The result of a lookup in this round.
    pub fn lookup(&self, module: ModuleId, name: &str) -> Option<CachedTargets> {
        let lookups = self.lookups.borrow();
        if lookups.is_empty() {
            return None;
        }
        let ((found, limited), place) = lookups.get(&(module, name.to_owned()))?;
        self.add_read(*place);
        Some((Rc::clone(found), *limited))
    }

    /// Puts an import on the stack and returns its place.
    pub fn start(&self, index: usize) -> usize {
        let mut active = self.active.borrow_mut();
        let place = active.len();
        active.insert(index, place);
        place
    }

    /// Takes the last import from the stack. A value of a cycle that ended must
    /// not be the start of another cycle, so the last import removes them.
    pub fn finish(&self, index: usize) {
        let mut active = self.active.borrow_mut();
        active.remove(&index);
        if active.is_empty() {
            self.values.borrow_mut().clear();
        }
    }

    /// Keeps the result of the import at `place` for the round of the cycle at
    /// `head`. A result that read the import depends on that cycle too.
    pub fn keep_import(&self, index: usize, found: &CachedTargets, place: usize, head: usize) {
        self.set_value(index, found);
        let mut imports = self.imports.borrow_mut();
        let mut lookups = self.lookups.borrow_mut();
        let reads = imports
            .values_mut()
            .chain(lookups.values_mut())
            .map(|(_, read)| read);
        for read in reads.filter(|read| **read >= place) {
            *read = head;
        }
        imports.insert(index, ((Rc::clone(&found.0), found.1), head));
    }

    /// Keeps the result of a lookup for the round of the cycle at `place`.
    pub fn keep_lookup(&self, module: ModuleId, name: &str, found: &CachedTargets, place: usize) {
        self.lookups.borrow_mut().insert(
            (module, name.to_owned()),
            ((Rc::clone(&found.0), found.1), place),
        );
    }

    /// The targets of an import in its last round. The first round has none.
    pub fn value(&self, index: usize) -> CachedTargets {
        self.values.borrow().get(&index).map_or_else(
            || (Rc::from([]), false),
            |(found, lim)| (Rc::clone(found), *lim),
        )
    }

    fn set_value(&self, index: usize, found: &CachedTargets) {
        if self.value(index) != *found {
            self.changes.set(self.changes.get() + 1);
        }
        self.values
            .borrow_mut()
            .insert(index, (Rc::clone(&found.0), found.1));
    }

    /// The count of changes, for [`Self::settled`].
    pub fn changes(&self) -> usize {
        self.changes.get()
    }

    /// Ends a round of the cycle that `index` starts at `place`. Returns true when
    /// no import has other targets than in the last round. If one has, the results
    /// of the round are dropped. `before` is the count of changes at the start of
    /// the round.
    pub fn settled(
        &self,
        index: usize,
        found: &CachedTargets,
        place: usize,
        before: usize,
    ) -> bool {
        self.set_value(index, found);
        if self.changes.get() == before {
            return true;
        }
        let _ = self.take(place);
        false
    }

    /// Takes the results of the round of the cycle at `place`.
    pub fn take(&self, place: usize) -> Round {
        let mut imports = self.imports.borrow_mut();
        let mut lookups = self.lookups.borrow_mut();
        (
            imports
                .extract_if(|_, (_, read)| *read >= place)
                .map(|(index, (found, _))| (index, found))
                .collect(),
            lookups
                .extract_if(|_, (_, read)| *read >= place)
                .map(|(key, (found, _))| (key, found))
                .collect(),
        )
    }
}
