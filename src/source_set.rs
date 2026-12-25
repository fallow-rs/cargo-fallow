//! The shared source file cache for one run.
//!
//! Each `(path, edition)` pair is read from disk and loaded one time, even when
//! several threads ask for the same file at once.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

use crate::modules::{ModuleDecl, TargetRoot, Visit, children};
use crate::parse::{Edition, ParseOutcome};
use crate::work::{self, Work};

/// The most threads of one parse pool.
pub const MAX_WORKERS: usize = 8;

/// Why the set has no data for a file.
#[derive(Debug, Clone)]
pub enum Failure {
    /// The read failed. The text is the message of the `io::Error`.
    Read(String),
    /// The bounded parse gave no tree.
    Parse(ParseOutcome),
}

/// Makes the data of one file from its path, its edition and its text.
pub type Loader<T> = Box<dyn Fn(&str, Edition, &str) -> Result<T, ParseOutcome> + Send + Sync>;

type Slot<T> = Arc<OnceLock<Arc<Result<T, Failure>>>>;

/// The files of one run: one read and one load for each path and edition.
pub struct SourceSet<T> {
    root: PathBuf,
    loader: Loader<T>,
    entries: Mutex<BTreeMap<(String, Edition), Slot<T>>>,
}

impl<T> SourceSet<T> {
    /// Creates an empty source set rooted at `root`.
    pub fn new(root: &Path, loader: Loader<T>) -> Self {
        Self {
            root: root.to_path_buf(),
            loader,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// The data of one file. The first call for a key reads and loads the
    /// file. A call on another thread for the same key waits for that load.
    pub fn get(&self, path: &str, edition: Edition) -> Arc<Result<T, Failure>> {
        let slot = {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                entries
                    .entry((path.to_owned(), edition))
                    .or_insert_with(|| Arc::new(OnceLock::new())),
            )
        };
        Arc::clone(slot.get_or_init(|| Arc::new(self.load(path, edition))))
    }

    /// Returns the loaded data of `path` in any edition when the set already
    /// loaded it with no failure. Starts no read or parse.
    pub fn loaded(&self, path: &str) -> Option<Arc<Result<T, Failure>>> {
        let slots: Vec<Slot<T>> = {
            let entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries
                .range((path.to_owned(), Edition::Edition2015)..)
                .take_while(|((entry_path, _), _)| entry_path == path)
                .map(|(_, slot)| Arc::clone(slot))
                .collect()
        };
        for slot in slots {
            if let Some(entry) = slot.get()
                && entry.is_ok()
            {
                return Some(Arc::clone(entry));
            }
        }
        None
    }

    /// Calls `visit` on every loaded `Ok` entry in the set.
    pub fn for_each_loaded(&self, visit: impl Fn(&T)) {
        let slots: Vec<Slot<T>> = {
            let entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries.values().map(Arc::clone).collect()
        };
        for slot in slots {
            if let Some(entry) = slot.get()
                && let Ok(data) = entry.as_ref()
            {
                visit(data);
            }
        }
    }

    fn load(&self, path: &str, edition: Edition) -> Result<T, Failure> {
        work::count(Work::FilesRead);
        let source = fs::read_to_string(self.root.join(path))
            .map_err(|err| Failure::Read(err.to_string()))?;
        (self.loader)(path, edition, &source).map_err(Failure::Parse)
    }
}

struct WarmState {
    queue: Vec<Visit>,
    seen: BTreeSet<(String, Edition, bool)>,
    active: usize,
}

impl<T: Send + Sync> SourceSet<T> {
    /// Loads the module trees reachable from `roots` on parallel threads.
    pub fn warm(
        &self,
        roots: &[TargetRoot],
        modules: impl Fn(&Visit, &T) -> Vec<ModuleDecl> + Sync,
    ) {
        if roots.is_empty() {
            return;
        }
        let workers = thread::available_parallelism()
            .map_or(1, usize::from)
            .clamp(1, MAX_WORKERS);
        let queue: Vec<Visit> = roots
            .iter()
            .map(|root| Visit {
                path: root.path.clone(),
                edition: root.edition,
                is_root: true,
                is_mod_rs: true,
                under_cfg: false,
                cfg_off: false,
                module_path: Vec::new(),
                test_only: root.test_only,
            })
            .collect();
        let state = Mutex::new(WarmState {
            queue,
            seen: BTreeSet::new(),
            active: 0,
        });
        let ready = Condvar::new();
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| self.warm_worker(&state, &ready, &modules));
            }
        });
    }

    fn warm_worker(
        &self,
        state: &Mutex<WarmState>,
        ready: &Condvar,
        modules: &(impl Fn(&Visit, &T) -> Vec<ModuleDecl> + Sync),
    ) {
        while let Some(visit) = next_visit(state, ready) {
            let mut active = ActiveGuard {
                state,
                ready,
                pending: Vec::new(),
            };
            let entry = self.get(&visit.path, visit.edition);
            if let Ok(data) = entry.as_ref() {
                let decls = modules(&visit, data);
                active.pending = children(&self.root, &visit, &decls);
            }
        }
    }
}

struct ActiveGuard<'a> {
    state: &'a Mutex<WarmState>,
    ready: &'a Condvar,
    pending: Vec<Visit>,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.queue.append(&mut self.pending);
        guard.active -= 1;
        drop(guard);
        self.ready.notify_all();
    }
}

fn next_visit(state: &Mutex<WarmState>, ready: &Condvar) -> Option<Visit> {
    let mut guard = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        while let Some(visit) = guard.queue.pop() {
            let key = (visit.path.clone(), visit.edition, visit.is_mod_rs);
            if guard.seen.insert(key) {
                guard.active += 1;
                return Some(visit);
            }
        }
        if guard.active == 0 {
            return None;
        }
        guard = ready
            .wait(guard)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    use super::*;

    #[test]
    fn two_gets_load_the_file_one_time() {
        let dir = tempfile::tempdir().expect("create tempdir");
        fs::write(dir.path().join("lib.rs"), "pub fn f() {}\n").expect("write file");
        let loads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&loads);
        let set = SourceSet::new(
            dir.path(),
            Box::new(move |_, _, text| {
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(text.len())
            }),
        );

        let first = set.get("lib.rs", Edition::Edition2024);
        let second = set.get("lib.rs", Edition::Edition2024);

        assert_eq!(loads.load(Ordering::Relaxed), 1);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(*first.as_ref().as_ref().expect("load succeeded"), 14);
    }

    #[test]
    fn eight_threads_asking_for_one_key_load_it_one_time() {
        let dir = tempfile::tempdir().expect("create tempdir");
        fs::write(dir.path().join("lib.rs"), "pub fn f() {}\n").expect("write file");
        let loads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&loads);
        let set = SourceSet::new(
            dir.path(),
            Box::new(move |_, _, text| {
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(text.to_owned())
            }),
        );
        let barrier = Barrier::new(8);

        let results: Vec<_> = thread::scope(|scope| {
            let handles: Vec<_> = std::iter::repeat_with(|| {
                scope.spawn(|| {
                    barrier.wait();
                    set.get("lib.rs", Edition::Edition2024)
                })
            })
            .take(8)
            .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("thread finished"))
                .collect()
        });

        assert_eq!(loads.load(Ordering::Relaxed), 1);
        for result in &results[1..] {
            assert!(Arc::ptr_eq(&results[0], result));
        }
    }
}
