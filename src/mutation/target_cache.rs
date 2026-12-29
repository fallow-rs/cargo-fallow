//! Shared Cargo target cache for mutation runs.
//!
//! One run builds up to three variants of the selected package: clean,
//! instrumented for coverage, and schema-mutated. All three share one target
//! folder so external dependencies compile once. With `--target-cache`, runs
//! of different packages in a workspace share the same target folder.
//!
//! Safety rules:
//!
//! - An exclusive OS file lock prevents concurrent runs from sharing one cache.
//! - A state file records the workspace root, the source tree hash, and any
//!   packages that were instrumented or mutated.
//! - Before a variant switch, `cargo clean -p` removes only the affected
//!   workspace packages and leaves external dependencies intact.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::fsio::{self, Mode};
use crate::mutation::cache::tree_hash;
use crate::mutation::errors::stop_on_kill;
use crate::mutation::guard::{Guard, Scope};
use crate::mutation::process::{Exit, cargo, offline, run_to_files, stay_offline};
use crate::mutation::workdir::WorkDirs;
use crate::report::TOOL_VERSION;

/// The lock file inside a shared target cache.
pub const LOCK_FILE: &str = ".cargo-fallow-lock";
/// The state file inside a shared target cache.
const STATE_FILE: &str = ".cargo-fallow-state.json";
/// The schema version of [`CacheState`].
const STATE_VERSION: u32 = 1;
/// The time limit of one `cargo clean -p` call.
const CLEAN_LIMIT: Duration = Duration::from_mins(5);
/// The mode of a new target cache folder: only the owner can read, write, or enter it.
#[cfg(unix)]
const OWNER_ONLY: u32 = 0o700;

/// An exclusively locked target cache folder.
///
/// The drop of this value releases the lock. When the process ends without a
/// drop, the OS releases the lock at the close of the last copy of the descriptor.
pub struct TargetCache {
    /// The canonical path of the target cache folder.
    pub path: PathBuf,
    lock: File,
}

impl TargetCache {
    /// Opens or creates `path` and acquires an exclusive non-blocking lock.
    ///
    /// Rejects symlinks and non-directory paths. Returns `WouldBlock` when
    /// another run holds the lock.
    pub fn open(path: &Path) -> io::Result<Self> {
        ensure_folder(path)?;
        let canonical = fsio::canonical(path)?;
        let lock_path = canonical.join(LOCK_FILE);
        let lock = open_lock(&lock_path)?;
        match lock.try_lock() {
            Ok(()) => Ok(Self {
                path: canonical,
                lock,
            }),
            Err(TryLockError::WouldBlock) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "the target cache `{}` is in use by another run",
                    canonical.display()
                ),
            )),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }
}

fn open_lock(path: &Path) -> io::Result<File> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the lock path `{}` in the target cache is not a regular file",
                path.display()
            ),
        )
    };
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_file()) {
        return Err(invalid());
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let lock = options.open(path)?;
    if !lock.metadata()?.is_file() {
        return Err(invalid());
    }
    Ok(lock)
}

impl Drop for TargetCache {
    /// Releases the lock explicitly. A child process that another thread starts
    /// holds a copy of the descriptor until its `exec`. A close of only this
    /// descriptor keeps the lock until then, and the next open fails.
    fn drop(&mut self) {
        // After a failed unlock, the close of the last copy releases the lock.
        let _ = self.lock.unlock();
    }
}

/// Ensures `path` is a real directory owned by the current user and not
/// writable by group or others, creating it with owner-only permissions when
/// it does not exist.
fn ensure_folder(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the target cache `{}` is a symlink: give a real folder",
                path.display()
            ),
        )),
        Ok(meta) if meta.is_dir() => verify_owner_and_mode(path, &meta),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("the target cache `{}` is not a folder", path.display()),
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                fs::create_dir_all(parent)?;
            }
            #[cfg(unix)]
            let builder = {
                let mut builder = fs::DirBuilder::new();
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, OWNER_ONLY);
                builder
            };
            #[cfg(not(unix))]
            let builder = fs::DirBuilder::new();
            builder.create(path)
        }
        Err(err) => Err(err),
    }
}

/// Rejects an existing target cache folder on Unix when another user owns it
/// or when group or other write bits (`0o022`) are set.
#[cfg(unix)]
fn verify_owner_and_mode(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let current_uid = tempfile::tempfile()?.metadata()?.uid();
    if meta.uid() != current_uid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the target cache `{}` is not owned by the current user",
                path.display()
            ),
        ));
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the target cache `{}` has mode {mode:04o} and is writable by group or others: \
                 set mode 0700 or give a private folder",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "Unix checks ownership and mode, and both platforms share one signature"
)]
fn verify_owner_and_mode(_path: &Path, _meta: &fs::Metadata) -> io::Result<()> {
    Ok(())
}

/// Which variant of the selected package currently occupies the target folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildKind {
    /// No build of the selected package has run yet.
    Empty,
    /// Unmodified source built without instrumentation.
    Clean,
    /// Unmodified source built with `-C instrument-coverage`.
    Coverage,
    /// Schema-mutated source.
    Schema,
    /// Rebuild probe or single-mutant rebuild.
    Rebuild,
}

/// Persistent state stored in a shared target cache.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct CacheState {
    version: u32,
    #[serde(default)]
    tool_version: String,
    workspace_root: String,
    tree_hash: u64,
    dirty: BTreeSet<String>,
}

fn read_state(target: &Path) -> Option<CacheState> {
    let text = fs::read_to_string(target.join(STATE_FILE)).ok()?;
    let state: CacheState = serde_json::from_str(&text).ok()?;
    (state.version == STATE_VERSION).then_some(state)
}

fn write_state(target: &Path, state: &CacheState) -> io::Result<()> {
    let path = target.join(STATE_FILE);
    fsio::write_owned(&path, &serde_json::to_vec(state)?, Mode::Keep)
}

/// Selects which workspace packages must be cleaned before a run starts in a
/// shared target cache.
fn packages_to_clean_on_start(
    state: Option<&CacheState>,
    workspace_root: &str,
    tree_hash: u64,
    members: &[String],
    package: &str,
) -> Vec<String> {
    let same_tree = state.is_some_and(|s| {
        s.tool_version == TOOL_VERSION
            && s.workspace_root == workspace_root
            && s.tree_hash == tree_hash
    });
    if !same_tree {
        return members.to_vec();
    }
    let member_set: BTreeSet<&str> = members.iter().map(String::as_str).collect();
    let mut clean: BTreeSet<String> = state
        .into_iter()
        .flat_map(|s| s.dirty.iter())
        .filter(|name| member_set.contains(name.as_str()))
        .cloned()
        .collect();
    clean.insert(package.to_owned());
    clean.into_iter().collect()
}

/// Context for cleaning packages in a target folder.
pub struct CleanContext<'a> {
    /// The workspace copy directory where `cargo clean` runs.
    pub dir: &'a Path,
    /// The Cargo target directory.
    pub target: &'a Path,
    /// Extra cargo flags such as `--offline` or `--locked`.
    pub cargo_flags: &'a [String],
    /// The memory guard.
    pub guard: &'a Guard,
    /// The log directory for command output.
    pub logs: &'a Path,
}

/// Cleans stale or dirty workspace packages before the first build of a run in
/// a shared target cache, then records the current workspace state.
pub fn prepare_shared_target(
    ctx: &CleanContext<'_>,
    workspace_root: &Path,
    tree_hash: u64,
    members: &[String],
    package: &str,
) -> io::Result<()> {
    let canonical_root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let root_text = canonical_root.to_string_lossy();
    let state = read_state(ctx.target);
    let to_clean =
        packages_to_clean_on_start(state.as_ref(), &root_text, tree_hash, members, package);
    clean_packages(ctx, &to_clean, "clean-cache-start")?;
    write_state(
        ctx.target,
        &CacheState {
            version: STATE_VERSION,
            tool_version: TOOL_VERSION.to_owned(),
            workspace_root: root_text.into_owned(),
            tree_hash,
            dirty: BTreeSet::new(),
        },
    )
}

/// Records `packages` as dirty in the shared target cache before a non-clean
/// build starts. If the process terminates unexpectedly, the next run cleans
/// these packages before building.
pub fn mark_dirty(target: &Path, packages: &[String]) -> io::Result<()> {
    let mut state = read_state(target).unwrap_or_else(|| CacheState {
        version: STATE_VERSION,
        ..CacheState::default()
    });
    for package in packages {
        state.dirty.insert(package.clone());
    }
    write_state(target, &state)
}

/// Cleans all dirty packages recorded in the shared target cache at the end of
/// a run and clears the dirty set.
pub fn clean_dirty_on_finish(ctx: &CleanContext<'_>, members: &[String]) {
    let Some(mut state) = read_state(ctx.target) else {
        return;
    };
    if state.dirty.is_empty() {
        return;
    }
    let member_set: BTreeSet<&str> = members.iter().map(String::as_str).collect();
    let to_clean: Vec<String> = state
        .dirty
        .iter()
        .filter(|name| member_set.contains(name.as_str()))
        .cloned()
        .collect();
    if clean_packages(ctx, &to_clean, "clean-cache-finish").is_ok() {
        state.dirty.clear();
        let _ = write_state(ctx.target, &state);
    }
}

/// Workspace metadata used to manage a shared target cache.
pub struct WorkspaceTarget {
    /// Canonical root of the workspace.
    pub root: PathBuf,
    /// Names of all member packages in the workspace.
    pub members: Vec<String>,
    /// Names of workspace members that depend on `package`.
    pub dependents: Vec<String>,
    /// Name of the selected package.
    pub package: String,
}

/// Tracks which variant of the selected package currently occupies the shared
/// target folder and coordinates `cargo clean -p` transitions.
pub struct TargetState<'a> {
    dirs: &'a WorkDirs,
    cargo_flags: &'a [String],
    guard: &'a Guard,
    workspace: WorkspaceTarget,
    kind: Mutex<BuildKind>,
}

impl<'a> TargetState<'a> {
    /// Creates a new state tracker for one run.
    pub const fn new(
        dirs: &'a WorkDirs,
        cargo_flags: &'a [String],
        guard: &'a Guard,
        workspace: WorkspaceTarget,
    ) -> Self {
        Self {
            dirs,
            cargo_flags,
            guard,
            workspace,
            kind: Mutex::new(BuildKind::Empty),
        }
    }

    /// Records the current build variant without cleaning.
    pub fn set_kind(&self, kind: BuildKind) {
        *self.kind.lock().unwrap_or_else(PoisonError::into_inner) = kind;
    }

    fn current_kind(&self) -> BuildKind {
        *self.kind.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ctx(&self) -> CleanContext<'_> {
        CleanContext {
            dir: &self.dirs.scratch,
            target: &self.dirs.target,
            cargo_flags: self.cargo_flags,
            guard: self.guard,
            logs: &self.dirs.logs,
        }
    }

    /// Returns the selected package and its workspace dependents.
    pub fn package_and_dependents(&self) -> Vec<String> {
        let mut pkgs = vec![self.workspace.package.clone()];
        pkgs.extend(self.workspace.dependents.iter().cloned());
        pkgs
    }

    /// Prepares a shared target cache before the first build of a run.
    pub fn prepare(&self) -> io::Result<()> {
        if self.dirs.shared_target().is_none() {
            return Ok(());
        }
        let hash = tree_hash(&self.dirs.scratch)?;
        prepare_shared_target(
            &self.ctx(),
            &self.workspace.root,
            hash,
            &self.workspace.members,
            &self.workspace.package,
        )
    }

    /// Switches the target folder for the selected package only.
    pub fn switch_package(&self, kind: BuildKind, label: &str) -> io::Result<()> {
        self.switch(kind, std::slice::from_ref(&self.workspace.package), label)
    }

    /// Switches the target folder to `kind`, cleaning `packages` first and
    /// marking them dirty when `kind` is not clean.
    pub fn switch(&self, kind: BuildKind, packages: &[String], label: &str) -> io::Result<()> {
        if self.dirs.shared_target().is_some() && kind != BuildKind::Clean {
            mark_dirty(&self.dirs.target, packages)?;
        }
        clean_packages(&self.ctx(), packages, label)?;
        self.set_kind(kind);
        Ok(())
    }

    /// Prepares the target folder for a rebuild stage or rebuild jobs.
    ///
    /// Returns `true` when the target folder was cleaned because a non-clean
    /// variant occupied it previously.
    pub fn enter_rebuild(&self, workspace: bool, label: &str) -> io::Result<bool> {
        let packages = if workspace {
            self.package_and_dependents()
        } else {
            vec![self.workspace.package.clone()]
        };
        if self.current_kind() != BuildKind::Clean {
            self.switch(BuildKind::Rebuild, &packages, label)?;
            return Ok(true);
        }
        if self.dirs.shared_target().is_some() {
            mark_dirty(&self.dirs.target, &packages)?;
        }
        self.set_kind(BuildKind::Rebuild);
        Ok(false)
    }

    /// Cleans all dirty packages recorded in a shared target cache at the end
    /// of a run.
    pub fn finish(&self) {
        if self.dirs.shared_target().is_some() {
            clean_dirty_on_finish(&self.ctx(), &self.workspace.members);
        }
    }
}

/// Runs `cargo clean -p <pkg>` for each package in `packages`.
///
/// External dependencies in the target folder remain intact.
pub fn clean_packages(ctx: &CleanContext<'_>, packages: &[String], label: &str) -> io::Result<()> {
    let unique: BTreeSet<&str> = packages.iter().map(String::as_str).collect();
    if unique.is_empty() {
        return Ok(());
    }
    let mut command = cargo(ctx.dir, ctx.target, 1);
    command.arg("clean");
    for package in &unique {
        command.args(["-p", package]);
    }
    command.args(ctx.cargo_flags);
    if offline(ctx.cargo_flags) {
        stay_offline(&mut command);
    }
    let out = ctx.logs.join(format!("{label}.out"));
    let err = ctx.logs.join(format!("{label}.err"));
    let exit = run_to_files(command, &out, &err, CLEAN_LIMIT, ctx.guard, Scope::Build)?;
    stop_on_kill(&exit)?;
    if exit != Exit::Code(Some(0)) {
        let stderr = String::from_utf8_lossy(&fs::read(&err)?).into_owned();
        return Err(io::Error::other(format!(
            "`cargo clean` failed ({exit:?}): {}",
            stderr.trim()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary() -> tempfile::TempDir {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        dir
    }

    #[test]
    fn target_cache_creates_missing_folder_and_blocks_concurrent_open() {
        let base = temporary();
        let path = base.path().join("nested").join("cache");
        let Ok(first) = TargetCache::open(&path) else {
            panic!("first open succeeds");
        };
        assert!(first.path.is_dir());

        let Err(err) = TargetCache::open(&path) else {
            panic!("second concurrent open must fail");
        };
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(err.to_string().contains("in use"));

        // A child process between `fork` and `exec` holds such a copy of the
        // descriptor. The release must not wait for the close of the copy.
        let Ok(copy) = first.lock.try_clone() else {
            panic!("copy the lock descriptor");
        };
        drop(first);
        let Ok(reopened) = TargetCache::open(&path) else {
            panic!("open after release succeeds");
        };
        assert!(reopened.path.is_dir());
        drop(copy);
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn a_planted_link_at_the_state_temp_name_is_not_followed() -> io::Result<()> {
        let dir = temporary();
        let victim = dir.path().join("victim");
        fs::write(&victim, "keep")?;
        std::os::unix::fs::symlink(&victim, dir.path().join(".cargo-fallow-state.tmp"))?;
        for tree_hash in [1, 2] {
            let state = CacheState {
                version: STATE_VERSION,
                tree_hash,
                ..CacheState::default()
            };
            write_state(dir.path(), &state)?;
            assert_eq!(fs::read(&victim)?, b"keep");
            assert_eq!(read_state(dir.path()), Some(state));
        }
        Ok(())
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn the_cache_refuses_a_link_at_the_lock_path() -> io::Result<()> {
        let dir = temporary();
        let victim = dir.path().join("victim");
        std::os::unix::fs::symlink(&victim, dir.path().join(LOCK_FILE))?;
        let Err(err) = TargetCache::open(dir.path()) else {
            panic!("the lock must be a regular file");
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!victim.exists());
        Ok(())
    }

    /// Unix only: the test needs a symlink and a file mode.
    #[cfg(unix)]
    #[test]
    fn target_cache_refuses_a_symlink_and_sets_owner_only_mode() {
        use std::os::unix::fs::PermissionsExt;

        let base = temporary();
        let real = base.path().join("real");
        let link = base.path().join("link");
        let Ok(()) = fs::create_dir(&real) else {
            panic!("create real dir");
        };
        let Ok(()) = std::os::unix::fs::symlink(&real, &link) else {
            panic!("create symlink");
        };
        let Err(err) = TargetCache::open(&link) else {
            panic!("symlink must be refused");
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("symlink"));

        let fresh = base.path().join("fresh");
        let Ok(cache) = TargetCache::open(&fresh) else {
            panic!("fresh folder succeeds");
        };
        let Ok(meta) = fs::metadata(&cache.path) else {
            panic!("read metadata");
        };
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);

        let shared = base.path().join("world-writable");
        let Ok(()) = fs::create_dir(&shared) else {
            panic!("create dir");
        };
        let Ok(()) = fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)) else {
            panic!("set 0777 mode");
        };
        let Err(err) = TargetCache::open(&shared) else {
            panic!("world-writable folder must be refused");
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("writable by group or others"));
    }

    #[test]
    fn target_cache_refuses_a_regular_file() {
        let base = temporary();
        let file = base.path().join("not-a-dir");
        let Ok(()) = fs::write(&file, "x") else {
            panic!("write file");
        };
        let Err(err) = TargetCache::open(&file) else {
            panic!("regular file must be refused");
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("not a folder"));
    }

    #[test]
    fn packages_to_clean_selects_dirty_on_same_tree_and_all_on_change() {
        let members = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        // No previous state: clean all workspace members.
        assert_eq!(
            packages_to_clean_on_start(None, "/ws", 10, &members, "b"),
            members
        );
        // Same workspace and tree hash: clean dirty members plus selected package.
        let state = CacheState {
            version: STATE_VERSION,
            tool_version: TOOL_VERSION.to_owned(),
            workspace_root: "/ws".to_owned(),
            tree_hash: 10,
            dirty: BTreeSet::from(["a".to_owned(), "deleted".to_owned()]),
        };
        assert_eq!(
            packages_to_clean_on_start(Some(&state), "/ws", 10, &members, "b"),
            vec!["a".to_owned(), "b".to_owned()]
        );
        // Changed tool version: clean all workspace members.
        let old_tool = CacheState {
            tool_version: "0.0.0".to_owned(),
            ..state.clone()
        };
        assert_eq!(
            packages_to_clean_on_start(Some(&old_tool), "/ws", 10, &members, "b"),
            members
        );
        // Changed tree hash: clean all workspace members.
        assert_eq!(
            packages_to_clean_on_start(Some(&state), "/ws", 11, &members, "b"),
            members
        );
        // Changed workspace root: clean all workspace members.
        assert_eq!(
            packages_to_clean_on_start(Some(&state), "/other", 10, &members, "b"),
            members
        );
    }
}
