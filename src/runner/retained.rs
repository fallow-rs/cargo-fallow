//! The parse results that a long session keeps from one run to the next.
//!
//! The parse is the largest part of a run that an edit of one file does not
//! change. A normal command never keeps a result: [`run`] turns the store on.
//! The key has the hash of the text, so a kept result is never old.

use std::sync::{Arc, Mutex, PoisonError};

use rustc_hash::{FxHashMap, FxHashSet};
use xxhash_rust::xxh3::xxh3_128;

use super::{FileData, SourceNeeds};
use crate::parse::Edition;

/// One file, as one kind of run reads it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    path: String,
    edition: Edition,
    needs: SourceNeeds,
}

struct Entry {
    hash: u128,
    /// Behind a pointer, so the copy for a run is made outside the lock.
    data: Arc<FileData>,
    /// True when the current run used the entry.
    used: bool,
}

/// Maximum cached file entries kept across heterogeneous session calls before
/// pruning unused entries.
const MAX_SESSION_ENTRIES: usize = 8192;

/// Cache hit and miss counts for the most recent session run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Files reused from the retained parse store.
    pub hits: usize,
    /// Files parsed and inserted into the retained parse store.
    pub misses: usize,
}

#[derive(Default)]
struct Store {
    entries: FxHashMap<Key, Entry>,
    /// The path and the hash of each text that the current run read.
    texts: FxHashSet<(String, u128)>,
    hits: usize,
    misses: usize,
}

/// The store. It is `None` outside of a session.
static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn with_store<T>(action: impl FnOnce(&mut Store) -> T) -> Option<T> {
    STORE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
        .map(action)
}

fn begin_run() {
    let _ = STORE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default();
    with_store(|store| {
        store.texts.clear();
        store.hits = 0;
        store.misses = 0;
        for entry in store.entries.values_mut() {
            entry.used = false;
        }
    });
}

/// Runs one analysis of a session. The next call reuses the parse of each
/// file that did not change. A file that `action` did not read leaves the
/// store.
pub fn run<T>(action: impl FnOnce() -> T) -> T {
    begin_run();
    let result = action();
    with_store(|store| store.entries.retain(|_, entry| entry.used));
    result
}

/// Runs one call of a multi-tool session such as `mcp`.
///
/// Unchanged files reuse their parsed syntax trees across consecutive calls,
/// even when an intermediate call reads no Rust files or uses different
/// [`SourceNeeds`]. Entries are pruned when the store grows past
/// [`MAX_SESSION_ENTRIES`].
pub fn run_session<T>(action: impl FnOnce() -> T) -> T {
    begin_run();
    let result = action();
    with_store(|store| {
        if store.entries.len() > MAX_SESSION_ENTRIES {
            store.entries.retain(|_, entry| entry.used);
        }
    });
    result
}

/// Hit and miss counts of the most recent [`run`] or [`run_session`] call.
pub fn stats() -> Stats {
    with_store(|store| Stats {
        hits: store.hits,
        misses: store.misses,
    })
    .unwrap_or_default()
}

/// The path and the hash of each Rust text that the last run read. A file that
/// changed between two reads has two entries.
pub fn texts() -> Vec<(String, u128)> {
    with_store(|store| store.texts.iter().cloned().collect()).unwrap_or_default()
}

/// Records a text that the run read again without a parse of the store.
pub(super) fn note(path: &str, text: &str) {
    with_store(|store| {
        store
            .texts
            .insert((path.to_owned(), xxh3_128(text.as_bytes())))
    });
}

/// The kept result for the same file, needs and text, or the result of
/// `load`. The load runs outside the lock.
pub(super) fn get_or_load<E>(
    path: &str,
    edition: Edition,
    needs: SourceNeeds,
    text: &str,
    load: impl FnOnce() -> Result<FileData, E>,
) -> Result<FileData, E> {
    let request = with_store(|_| {
        let key = Key {
            path: path.to_owned(),
            edition,
            needs,
        };
        (key, xxh3_128(text.as_bytes()))
    });
    let Some((key, hash)) = request else {
        return load();
    };
    let kept = with_store(|store| {
        store.texts.insert((path.to_owned(), hash));
        let entry = store
            .entries
            .get_mut(&key)
            .filter(|entry| entry.hash == hash)?;
        entry.used = true;
        store.hits += 1;
        Some(Arc::clone(&entry.data))
    });
    if let Some(data) = kept.flatten() {
        return Ok(data.copy());
    }
    let data = load()?;
    let entry = Entry {
        hash,
        data: Arc::new(data.copy()),
        used: true,
    };
    with_store(|store| {
        store.misses += 1;
        store.entries.insert(key, entry);
    });
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::ParseOutcome;

    #[test]
    fn a_session_parses_a_file_again_only_after_a_change() {
        let needs = SourceNeeds {
            graph: true,
            ..SourceNeeds::default()
        };
        // True when the call did a parse.
        let parses = |path: &str, text: &str| {
            let mut loaded = false;
            let data = get_or_load(path, Edition::Edition2024, needs, text, || {
                loaded = true;
                super::super::load_file_data(path, Edition::Edition2024, text, needs)
            });
            assert!(
                data.is_ok_and(|data| data.outcome == ParseOutcome::Parsed
                    && super::super::lock(&data.facts).take().is_some()),
                "{path}"
            );
            loaded
        };
        assert!(run(
            || parses("a.rs", "fn a() {}") && parses("b.rs", "fn b() {}")
        ));
        assert!(!run(|| parses("a.rs", "fn a() {}")));
        // A kept result counts as a read of its text.
        assert_eq!(texts(), [("a.rs".to_owned(), xxh3_128(b"fn a() {}"))]);
        assert!(run(|| parses("a.rs", "fn c() {}")));
        // The runs that did not read the file dropped its result.
        assert!(run(|| parses("b.rs", "fn b() {}")));
    }
}
