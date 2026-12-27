//! An immutable list of names that many facts share.
//!
//! Each reference, item and import of a file has the names of the inline
//! modules around it and the `cfg` conditions on it. Most of them have the
//! same lists as their neighbour, so they share one allocation.

use std::ops::Deref;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use super::symbols::compact;

/// A list of names with a cheap clone. The empty list has no allocation and no
/// shared counter, so the parse threads do not write to the same memory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct SharedList(
    /// `None` for the empty list, and never an empty slice.
    Option<Arc<[String]>>,
);

impl SharedList {
    /// The list with the names of `tail` at the end. It shares the memory of
    /// this list when `tail` is empty.
    pub fn extended(&self, tail: &[String]) -> Self {
        if tail.is_empty() {
            return self.clone();
        }
        Self(Some(self.iter().chain(tail).cloned().collect()))
    }

    /// This list with `tail` at the end. It shares the memory of one list when
    /// the other list is empty.
    pub fn joined(&self, tail: &Self) -> Self {
        if self.is_empty() {
            return tail.clone();
        }
        self.extended(tail)
    }
}

impl Deref for SharedList {
    type Target = [String];

    fn deref(&self) -> &[String] {
        self.0.as_deref().unwrap_or_default()
    }
}

impl From<Vec<String>> for SharedList {
    fn from(names: Vec<String>) -> Self {
        Self((!names.is_empty()).then(|| names.into()))
    }
}

/// The number of one list in a [`ListPool`].
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ListId(u32);

/// Different lists, each one stored once. A small number then stands for a
/// list.
#[derive(Debug, Clone, Default)]
pub(super) struct ListPool {
    lists: Vec<SharedList>,
    /// The number of each list. It is empty after [`Self::finish`].
    known: FxHashMap<SharedList, ListId>,
    /// The list of the last call of [`Self::add`]. Most references have the
    /// same list as the one before them.
    last: ListId,
}

impl ListPool {
    /// The number of `list`.
    pub(super) fn add(&mut self, list: &SharedList) -> ListId {
        if self.lists.get(self.last.0 as usize) == Some(list) {
            return self.last;
        }
        let next = ListId(compact(self.lists.len()));
        self.last = *self.known.entry(list.clone()).or_insert(next);
        if self.last.0 == next.0 {
            self.lists.push(list.clone());
        }
        self.last
    }

    /// Frees the memory that only [`Self::add`] needs. Call it after the last
    /// list.
    pub(super) fn finish(&mut self) {
        self.known = FxHashMap::default();
    }

    /// The names of a list.
    pub(super) fn get(&self, id: ListId) -> &[String] {
        &self.lists[id.0 as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::extract::extract;
    use crate::parse::Edition;

    fn list(names: &[&str]) -> SharedList {
        names
            .iter()
            .map(|&name| name.to_owned())
            .collect::<Vec<_>>()
            .into()
    }

    fn same_memory(left: &SharedList, right: &SharedList) -> bool {
        match (&left.0, &right.0) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }

    #[test]
    fn an_empty_list_has_no_allocation() {
        let empty = SharedList::default();
        for list in [list(&[]), empty.extended(&[]), empty.joined(&empty)] {
            assert!(list.0.is_none());
            assert_eq!(list, empty);
        }
        assert_eq!(size_of::<SharedList>(), 2 * size_of::<usize>());
    }

    #[test]
    fn a_list_allocates_only_for_new_names() {
        let outer = list(&["a"]);
        let inner = outer.extended(&["b".to_owned()]);
        assert_eq!(*inner, ["a", "b"]);
        assert_eq!(*outer, ["a"]);
        assert_eq!(inner, list(&["a", "b"]));
        assert_ne!(inner, outer);
        assert!(!same_memory(&inner, &list(&["a", "b"])));

        let empty = SharedList::default();
        for same in [
            outer.clone(),
            outer.extended(&[]),
            outer.joined(&empty),
            empty.joined(&outer),
        ] {
            assert!(same_memory(&same, &outer));
        }
        assert_eq!(*outer.joined(&inner), ["a", "a", "b"]);
    }

    #[test]
    fn the_walk_shares_the_lists_and_restores_them_after_a_node() {
        let source = "#[cfg(unix)]\nmod m {\n    fn a() { x::one(); x::two(); }\n    \
                      #[cfg(test)]\n    mod n { fn b() { x::three(); } }\n    \
                      #[cfg(miri)]\n    fn g() { x::guarded(); }\n    \
                      fn c() { x::four(); }\n}\nfn d() { x::five(); }\n";
        let facts = extract(source, Edition::Edition2021).unwrap_or_default();
        let [one, two, three, guarded, four, five] = facts.refs.as_slice() else {
            panic!("six references, not {:?}", facts.refs);
        };
        assert_eq!(
            (&*one.inline, &*one.cfg),
            (&*list(&["m"]), &*list(&["unix"]))
        );
        for other in [two, four] {
            assert!(same_memory(&other.inline, &one.inline));
            assert!(same_memory(&other.cfg, &one.cfg));
        }
        assert_eq!(*three.inline, ["m", "n"]);
        assert_eq!(*three.cfg, ["unix", "test"]);
        assert!(same_memory(&guarded.inline, &one.inline));
        assert_eq!(*guarded.cfg, ["unix", "miri"]);
        assert_eq!(five.inline, SharedList::default());
        assert_eq!(five.cfg, SharedList::default());
    }
}
