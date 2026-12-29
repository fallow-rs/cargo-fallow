//! The work folder of one run.
//!
//! The run copies the workspace, so no mutant touches the live checkout. The
//! scratch copy holds the clean source and each rebuild mutant, and the schema
//! copy holds the schema build. All builds share one target folder so external
//! dependencies compile once.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::fsio;
use crate::mutation::files::copy_tree;
use crate::mutation::guard::{Guard, Scope};
use crate::mutation::process::{cargo, offline, run_to_files, stay_offline};
use crate::mutation::target_cache::TargetCache;

/// The time limit of the lock file generation.
const LOCK_LIMIT: Duration = Duration::from_mins(10);

/// The folders of one run.
pub struct WorkDirs {
    /// The work folder.
    pub root: PathBuf,
    /// The clean copy, also the copy for coverage and each rebuild.
    pub scratch: PathBuf,
    /// The copy of the schema build.
    pub schema: PathBuf,
    /// The Cargo target folder shared across builds of this run.
    pub target: PathBuf,
    /// The folder for the output files.
    pub logs: PathBuf,
    /// The files of `.cargo/config.toml` above the workspace, joined in a text.
    pub parent_configs: String,
    /// The config files of the Cargo home, joined in a text. cargo also reads these files
    /// for the copies. The text can hold a registry token, so use it only for a hash.
    pub home_config: String,
    /// The lock on an external `--target-cache` folder, when one is in use.
    target_cache: Option<TargetCache>,
    /// True when the end of this value removes the work folder.
    remove: bool,
}

impl WorkDirs {
    /// Creates the work folder that only this user can read. The run builds and runs
    /// code from this folder, so `work` must be a new path: an existing folder or a
    /// symlink is an error. With no `work`, the run gets a new temporary folder with a
    /// random name, and it stays when `keep` is true.
    ///
    /// When `target_cache` is given, the run locks that folder exclusively and uses
    /// it as the Cargo target folder instead of a subfolder under `root`.
    pub fn create(
        work: Option<&Path>,
        target_cache: Option<&Path>,
        keep: bool,
        workspace: &Path,
    ) -> io::Result<Self> {
        // Check an explicit work folder before touching `--target-cache` so a
        // refused `--work-dir` never leaves an empty cache folder behind.
        if let Some(work) = work
            && fs::symlink_metadata(work).is_ok()
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "the work folder `{}` exists: give a path that does not exist",
                    work.display()
                ),
            ));
        }
        let locked_cache = target_cache.map(TargetCache::open).transpose()?;
        let remove = work.is_none() && !keep;
        let work = match work {
            Some(work) => {
                create_new_folder(work)?;
                work.to_path_buf()
            }
            None => temporary_folder()?,
        };
        let root = fsio::canonical(&work)?;
        if let Some(cache) = &locked_cache
            && cache.path == root
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the target cache and the work folder cannot be the same path",
            ));
        }
        let target = locked_cache
            .as_ref()
            .map_or_else(|| root.join("target"), |cache| cache.path.clone());
        let configs = cargo_configs_above(workspace);
        let parent = copy_parent_configs(&root, &configs)?;
        let parent_configs = joined_text(&configs);
        let home_config =
            joined_text(&[cargo_home().map_or_else(Vec::new, |home| config_level(&home))]);
        let dirs = Self {
            scratch: parent.join("scratch"),
            schema: parent.join("schema"),
            target,
            logs: root.join("logs"),
            parent_configs,
            home_config,
            target_cache: locked_cache,
            root,
            remove,
        };
        fs::create_dir_all(&dirs.logs)?;
        Ok(dirs)
    }

    /// True when the end of the run removes the work folder.
    pub const fn removes_folder(&self) -> bool {
        self.remove
    }

    /// The external shared target cache path, when `--target-cache` is active.
    pub fn shared_target(&self) -> Option<&Path> {
        self.target_cache.as_ref().map(|cache| cache.path.as_path())
    }
}

impl Drop for WorkDirs {
    /// Removes a temporary folder, also after an error or a panic. A failed removal
    /// only leaves files in the temporary directory of the system.
    fn drop(&mut self) {
        if self.remove {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

/// The mode of a work folder: only the owner can read, write, or enter it.
#[cfg(unix)]
const OWNER_ONLY: u32 = 0o700;

/// Creates `work` and each missing parent. The last step fails when `work` exists,
/// also as a symlink, so no other user can prepare the folder.
fn create_new_folder(work: &Path) -> io::Result<()> {
    if let Some(parent) = work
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
    builder.create(work).map_err(|err| {
        if err.kind() == io::ErrorKind::AlreadyExists {
            io::Error::new(
                err.kind(),
                format!(
                    "the work folder `{}` exists: give a path that does not exist",
                    work.display()
                ),
            )
        } else {
            err
        }
    })
}

/// Creates a new temporary folder with a random name.
fn temporary_folder() -> io::Result<PathBuf> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("cargo-fallow-mutation-");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(OWNER_ONLY));
    Ok(builder.tempdir()?.keep())
}

/// The names of a Cargo config file in a `.cargo` folder.
const CONFIG_NAMES: [&str; 2] = ["config.toml", "config"];

/// The config files of one folder, as the file name and the text.
type ConfigLevel = Vec<(&'static str, String)>;

/// Reads each Cargo config file above the workspace root, outermost first. cargo reads
/// these files, and the copy of the workspace lies elsewhere. The config of the Cargo
/// home stays out, because cargo also reads that file for the copy.
fn cargo_configs_above(workspace: &Path) -> Vec<ConfigLevel> {
    let home = cargo_home();
    let mut levels: Vec<ConfigLevel> = workspace
        .ancestors()
        .skip(1)
        .map(|folder| folder.join(".cargo"))
        .filter(|folder| home.as_ref() != folder.canonicalize().ok().as_ref())
        .map(|folder| config_level(&folder))
        .filter(|level: &ConfigLevel| !level.is_empty())
        .collect();
    levels.reverse();
    levels
}

fn config_level(folder: &Path) -> ConfigLevel {
    CONFIG_NAMES
        .iter()
        .filter_map(|name| Some((*name, fs::read_to_string(folder.join(name)).ok()?)))
        .collect()
}

fn joined_text(levels: &[ConfigLevel]) -> String {
    levels
        .iter()
        .flat_map(|level| level.iter().map(|(_, text)| text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn cargo_home() -> Option<PathBuf> {
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))?;
    home.canonicalize().ok()
}

/// Writes each config level into its own folder above the copies, in the same order,
/// so that cargo joins them in the same way. Returns the folder of the copies. A
/// relative path in such a file now starts at the new folder.
fn copy_parent_configs(root: &Path, levels: &[ConfigLevel]) -> io::Result<PathBuf> {
    let mut folder = root.to_path_buf();
    for (depth, level) in levels.iter().enumerate() {
        folder = folder.join(format!("up{depth}"));
        let cargo = folder.join(".cargo");
        fs::create_dir_all(&cargo)?;
        for (name, text) in level {
            fs::write(cargo.join(name), text)?;
        }
    }
    Ok(folder)
}

/// Writes the scratch copy with a lock file, then the schema copy from it, so
/// both builds use the same dependency versions.
///
/// Of the flags in `cargo_flags`, only the offline part reaches the new lock
/// file. `--locked` refuses each new lock file, and the copy has none yet.
pub fn prepare_copies(
    root: &Path,
    target_dir: &Path,
    dirs: &WorkDirs,
    guard: &Guard,
    cargo_flags: &[String],
) -> io::Result<()> {
    let canonical_root = fsio::canonical(root).unwrap_or_else(|_| root.to_path_buf());
    let canonical_target = fsio::canonical(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
    let mut skip = vec![canonical_target.as_path()];
    if let Some(cache) = dirs.shared_target() {
        skip.push(cache);
    }
    copy_tree(&canonical_root, &dirs.scratch, &skip)?;
    if !dirs.scratch.join("Cargo.lock").exists() {
        let mut command = cargo(&dirs.scratch, &dirs.target, 1);
        command.arg("generate-lockfile");
        if offline(cargo_flags) {
            command.arg("--offline");
            stay_offline(&mut command);
        }
        let out = dirs.logs.join("lockfile.out");
        let err = dirs.logs.join("lockfile.err");
        run_to_files(command, &out, &err, LOCK_LIMIT, guard, Scope::Build)?;
    }
    copy_tree(&dirs.scratch, &dirs.schema, &[])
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

    fn refusal(work: &Path) -> String {
        let workspace = temporary();
        match WorkDirs::create(Some(work), None, true, workspace.path()) {
            Ok(_) => panic!("`{}` must be refused", work.display()),
            Err(err) => err.to_string(),
        }
    }

    #[test]
    fn an_existing_empty_work_folder_is_refused() {
        let base = temporary();
        let work = base.path().join("run");
        let Ok(()) = fs::create_dir(&work) else {
            panic!("create the folder");
        };
        assert!(refusal(&work).contains("exists"));
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn a_symlink_as_work_folder_is_refused() {
        let base = temporary();
        let target = base.path().join("target");
        let work = base.path().join("run");
        let Ok(()) = fs::create_dir(&target) else {
            panic!("create the folder");
        };
        let Ok(()) = std::os::unix::fs::symlink(&target, &work) else {
            panic!("create the symlink");
        };
        assert!(refusal(&work).contains("exists"));
        assert!(fs::read_dir(&target).is_ok_and(|mut entries| entries.next().is_none()));
    }

    /// Unix only: Windows has no file mode.
    #[cfg(unix)]
    #[test]
    fn a_new_work_folder_is_for_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let base = temporary();
        let workspace = temporary();
        let work = base.path().join("parent").join("run");
        let Ok(dirs) = WorkDirs::create(Some(&work), None, true, workspace.path()) else {
            panic!("create the work folder");
        };
        let Ok(meta) = fs::metadata(&dirs.root) else {
            panic!("read the work folder");
        };
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
    }

    /// Unix only: Windows has no file mode.
    #[cfg(unix)]
    #[test]
    fn a_temporary_work_folder_is_for_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let workspace = temporary();
        let Ok(dirs) = WorkDirs::create(None, None, false, workspace.path()) else {
            panic!("create the work folder");
        };
        let Ok(meta) = fs::metadata(&dirs.root) else {
            panic!("read the work folder");
        };
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn dropping_work_dirs_keeps_the_shared_target_cache() {
        let base = temporary();
        let workspace = temporary();
        let cache = base.path().join("cache");
        let root = {
            let Ok(dirs) = WorkDirs::create(None, Some(&cache), false, workspace.path()) else {
                panic!("create work dirs with target cache");
            };
            assert!(dirs.shared_target().is_some());
            assert_eq!(
                dirs.target,
                fsio::canonical(&cache).unwrap_or_else(|_| cache.clone())
            );
            dirs.root.clone()
        };
        assert!(!root.exists(), "temporary work folder is removed on drop");
        assert!(cache.is_dir(), "shared target cache stays after drop");
    }
}
