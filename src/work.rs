//! Process-wide work counters for diagnostics and performance checks.
//!
//! When `CARGO_FALLOW_WORK_COUNTERS=1` is set, the policy layer writes the
//! counter values into `_meta.work` of the JSON report.

use std::sync::atomic::{AtomicU64, Ordering};

/// One unit of work that a run counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    /// One source file read into the source set.
    #[expect(dead_code, reason = "the source set adds the file read counter")]
    FilesRead,
    /// One module graph build.
    GraphBuilds,
    /// One `cargo` child process start.
    CargoSpawns,
    /// One `git` child process start.
    GitSpawns,
}

/// The work counter values at one point in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    /// Source files read into the source set.
    pub files_read: u64,
    /// Module graph builds.
    pub graph_builds: u64,
    /// `cargo` child processes started.
    pub cargo_spawns: u64,
    /// `git` child processes started.
    pub git_spawns: u64,
}

static FILES_READ: AtomicU64 = AtomicU64::new(0);
static GRAPH_BUILDS: AtomicU64 = AtomicU64::new(0);
static CARGO_SPAWNS: AtomicU64 = AtomicU64::new(0);
static GIT_SPAWNS: AtomicU64 = AtomicU64::new(0);

/// Adds one to the counter for `work`.
pub fn count(work: Work) {
    let counter = match work {
        Work::FilesRead => &FILES_READ,
        Work::GraphBuilds => &GRAPH_BUILDS,
        Work::CargoSpawns => &CARGO_SPAWNS,
        Work::GitSpawns => &GIT_SPAWNS,
    };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Reads the current value of each counter.
pub fn snapshot() -> Snapshot {
    Snapshot {
        files_read: FILES_READ.load(Ordering::Relaxed),
        graph_builds: GRAPH_BUILDS.load(Ordering::Relaxed),
        cargo_spawns: CARGO_SPAWNS.load(Ordering::Relaxed),
        git_spawns: GIT_SPAWNS.load(Ordering::Relaxed),
    }
}

/// True when `CARGO_FALLOW_WORK_COUNTERS` is `1`.
pub fn enabled() -> bool {
    std::env::var_os("CARGO_FALLOW_WORK_COUNTERS").is_some_and(|value| value == "1")
}
