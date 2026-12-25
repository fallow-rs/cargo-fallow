//! The shared source file cache for one run.
//!
//! Each `(path, edition)` pair is read from disk and loaded one time, even when
//! several threads ask for the same file at once.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::parse::{Edition, ParseOutcome};
use crate::work::{self, Work};

/// The most threads of one parse pool.
pub const MAX_WORKERS: usize = 8;

/// Why the set has no data for a file.
#[derive(Debug, Clone)]
#[expect(dead_code, reason = "the checks read failure variants and fields")]
pub enum Failure {
    /// The read failed. The text is the message of the `io::Error`.
    Read(String),
    /// The bounded parse gave no tree.
    Parse(ParseOutcome),
}

/// Makes the data of one file from its path, its edition and its text.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the runner builds a loader for each run")
)]
pub type Loader<T> = Box<dyn Fn(&str, Edition, &str) -> Result<T, ParseOutcome> + Send + Sync>;

type Slot<T> = Arc<OnceLock<Arc<Result<T, Failure>>>>;

/// The files of one run: one read and one load for each path and edition.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the runner owns the source set of a run")
)]
pub struct SourceSet<T> {
    root: PathBuf,
    loader: Loader<T>,
    entries: Mutex<BTreeMap<(String, Edition), Slot<T>>>,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the runner constructs and reads the source set"
    )
)]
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

    fn load(&self, path: &str, edition: Edition) -> Result<T, Failure> {
        work::count(Work::FilesRead);
        let source = fs::read_to_string(self.root.join(path))
            .map_err(|err| Failure::Read(err.to_string()))?;
        (self.loader)(path, edition, &source).map_err(Failure::Parse)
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
