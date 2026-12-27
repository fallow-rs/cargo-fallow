//! The names of the references, each one stored once.
//!
//! A workspace has millions of references and only some thousands of
//! different names. A reference holds a [`Symbol`] for a name and a
//! [`Segments`] range for a path, so it has no allocation of its own.
//!
//! The graph assembly runs on one thread and adds the names in the order of
//! the targets, so each run gives the same symbols. The order of the symbols is
//! the order of the first use and not the order of the names. Sort by the
//! text of a name, never by its symbol.

use rustc_hash::FxHashMap;

/// The number of one name in [`Symbols`]. It has no order on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Symbol(u32);

/// The place of the segments of one path in [`Symbols`].
#[derive(Debug, Clone, Copy)]
pub(super) struct Segments {
    start: u32,
    len: u32,
}

/// The names and the paths of a graph.
#[derive(Debug, Clone, Default)]
pub(super) struct Symbols {
    /// The text of each name, one after the other.
    text: String,
    /// The end of each name in `text`. A name starts at the end of the name
    /// before it.
    ends: Vec<usize>,
    /// The segments of each path, one path after the other.
    segments: Vec<Symbol>,
    /// The symbol of each name. It is empty after [`Self::finish`].
    known: FxHashMap<Box<str>, Symbol>,
}

/// A number as a compact index. A graph with more entries does not fit in the
/// memory of a normal computer. A smaller number would name another entry and
/// make the report wrong, so the run stops instead.
pub(super) fn compact(index: usize) -> u32 {
    let index = u32::try_from(index);
    assert!(index.is_ok(), "the module graph has too many entries");
    index.unwrap_or_default()
}

impl Symbols {
    /// The symbol of `name`.
    pub(super) fn add(&mut self, name: &str) -> Symbol {
        if let Some(&symbol) = self.known.get(name) {
            return symbol;
        }
        let symbol = Symbol(compact(self.ends.len()));
        self.text.push_str(name);
        self.ends.push(self.text.len());
        self.known.insert(name.into(), symbol);
        symbol
    }

    /// Adds the path with the segments `names`.
    pub(super) fn add_path(&mut self, names: &mut dyn Iterator<Item = &str>) -> Segments {
        let start = self.segments.len();
        for name in names {
            let symbol = self.add(name);
            self.segments.push(symbol);
        }
        Segments {
            start: compact(start),
            len: compact(self.segments.len() - start),
        }
    }

    /// Frees the memory that only [`Self::add`] needs. Call it after the last
    /// name.
    pub(super) fn finish(&mut self) {
        self.known = FxHashMap::default();
    }

    /// The text of a name.
    pub(super) fn name(&self, symbol: Symbol) -> &str {
        let index = symbol.0 as usize;
        let start = index.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.text[start..self.ends[index]]
    }

    /// The symbols of a path.
    pub(super) fn path(&self, path: Segments) -> &[Symbol] {
        let start = path.start as usize;
        &self.segments[start..start + path.len as usize]
    }

    /// The names of a path.
    pub(super) fn names(&self, path: Segments) -> impl Iterator<Item = &str> {
        self.path(path).iter().map(|&symbol| self.name(symbol))
    }
}
