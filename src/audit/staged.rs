//! Staged index isolation for `audit --staged`.
//!
//! Locates the git workspace root without running `cargo metadata` on a dirty
//! working tree, captures `GIT_INDEX_FILE` before `diff.rs` scrubs git
//! environment variables, writes a tree object with `git write-tree`, rejects
//! symlinks that escape the repository root, and exports the tree into a
//! temporary directory that cleans up on drop.

use std::path::{Component, Path, PathBuf};

use crate::diff::{BatchBlob, cat_file_blobs, git, git_line, git_on_index};
use crate::error::{CliError, ErrorCode};
use crate::hooks::base::{Export, export};
use crate::structure::git::commit_index;

/// Materialized staged git index in a temporary directory.
#[derive(Debug)]
pub(super) struct StagedTree {
    tree_oid: String,
    export: Export,
}

impl StagedTree {
    /// Resolves `(git_root, cache_target_dir)` from `manifest_path` or the
    /// current working directory without running `cargo metadata` on the
    /// working tree.
    pub fn locate_git_workspace(
        manifest_path: Option<&Path>,
    ) -> Result<(PathBuf, PathBuf), CliError> {
        let start = match manifest_path {
            Some(path) => {
                let abs = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    std::env::current_dir()
                        .map_err(|err| CliError::output(&err))?
                        .join(path)
                };
                abs.parent().unwrap_or(&abs).to_path_buf()
            }
            None => std::env::current_dir().map_err(|err| CliError::output(&err))?,
        };
        let top = git_line(&start, &["rev-parse", "--show-toplevel"]).map_err(|detail| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "`--staged`: cannot locate git repository: {}",
                    detail.trim()
                ),
            )
            .with_help("Run `cargo fallow audit --staged` inside a git work tree.")
        })?;
        let prefix = git_line(&start, &["rev-parse", "--show-prefix"]).map_err(|detail| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "`--staged`: cannot locate workspace prefix: {}",
                    detail.trim()
                ),
            )
        })?;
        let top_path = PathBuf::from(top);
        let git_root = if prefix.is_empty() {
            top_path
        } else {
            top_path.join(prefix)
        };
        let cache_target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .filter(|v| !v.is_empty())
            .map_or_else(|| git_root.join("target"), PathBuf::from);
        Ok((git_root, cache_target_dir))
    }

    /// Materializes the staged git index of the repository at `git_root`.
    pub fn materialize(git_root: &Path) -> Result<Self, CliError> {
        let index = commit_index(git_root)?;
        let raw_tree = git_on_index(git_root, index.as_deref(), &["write-tree"]).map_err(
            |detail| {
                CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("`--staged`: cannot write staged tree: {}", detail.trim()),
                )
                .with_help(
                    "Stage files with `git add` in a git work tree before running `audit --staged`.",
                )
            },
        )?;
        let tree_oid = String::from_utf8_lossy(&raw_tree).trim().to_owned();
        if tree_oid.is_empty() {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                "`--staged`: git write-tree returned an empty tree id",
            ));
        }
        verify_no_escaping_symlinks(git_root, &tree_oid)?;
        let exported = export(git_root, &tree_oid).map_err(|detail| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("`--staged`: cannot export staged tree: {detail}"),
            )
        })?;
        // Copy `Cargo.lock` when missing from the staged tree so `--offline`
        // metadata resolution stays deterministic.
        let lock = git_root.join("Cargo.lock");
        let staged_lock = exported.workspace().join("Cargo.lock");
        if lock.is_file() && !staged_lock.exists() {
            let _ = std::fs::copy(&lock, &staged_lock);
        }
        Ok(Self {
            tree_oid,
            export: exported,
        })
    }

    /// The git tree object id of the staged index.
    pub fn tree_oid(&self) -> &str {
        &self.tree_oid
    }

    /// The workspace root inside the materialized temporary directory.
    pub fn workspace(&self) -> &Path {
        self.export.workspace()
    }

    /// The workspace `Cargo.toml` inside the materialized temporary directory.
    pub fn manifest(&self) -> PathBuf {
        self.workspace().join("Cargo.toml")
    }
}

/// Rejects any symlink in `tree_oid` that is absolute or escapes above the
/// repository root. Uses `--full-tree` so paths are always relative to the
/// repository root even when the workspace is in a subfolder.
fn verify_no_escaping_symlinks(git_root: &Path, tree_oid: &str) -> Result<(), CliError> {
    let listing =
        git(git_root, &["ls-tree", "-r", "--full-tree", "-z", tree_oid]).map_err(|detail| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("`--staged`: cannot inspect staged tree: {}", detail.trim()),
            )
        })?;
    let mut symlink_paths = Vec::new();
    for entry in listing
        .split(|&byte| byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let Some(tab) = entry.iter().position(|&byte| byte == b'\t') else {
            continue;
        };
        let meta = &entry[..tab];
        let path_bytes = &entry[tab + 1..];
        if meta.starts_with(b"120000 ")
            && let Ok(path) = std::str::from_utf8(path_bytes)
        {
            symlink_paths.push(path.to_owned());
        }
    }
    if symlink_paths.is_empty() {
        return Ok(());
    }
    let specs: Vec<String> = symlink_paths
        .iter()
        .map(|path| format!("{tree_oid}:{path}"))
        .collect();
    let spec_refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    let blobs = cat_file_blobs(git_root, None, &spec_refs).map_err(|detail| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("`--staged`: cannot read symlink target: {}", detail.trim()),
        )
    })?;
    for (path, blob) in symlink_paths.iter().zip(blobs) {
        let BatchBlob::Blob(target_bytes) = blob else {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("`--staged`: cannot read symlink target for `{path}`"),
            ));
        };
        let target = String::from_utf8_lossy(&target_bytes);
        if symlink_escapes_root(path, &target) {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("`--staged`: symlink `{path}` points outside the repository (`{target}`)"),
            )
            .with_help("Remove or fix the escaping symlink before running `audit --staged`."));
        }
    }
    Ok(())
}

fn symlink_escapes_root(link_path: &str, target: &str) -> bool {
    let target_path = Path::new(target);
    if target_path.is_absolute() {
        return true;
    }
    let mut depth: isize = Path::new(link_path).parent().map_or(0, |parent| {
        isize::try_from(
            parent
                .components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count(),
        )
        .unwrap_or(0)
    });
    for component in target_path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => return true,
            Component::CurDir => {}
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            Component::Normal(_) => depth += 1,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::symlink_escapes_root;

    #[test]
    fn detects_escaping_and_absolute_symlinks() {
        assert!(!symlink_escapes_root("crates/a/link.rs", "../b/lib.rs"));
        assert!(!symlink_escapes_root("src/link.rs", "other.rs"));
        assert!(symlink_escapes_root("src/link.rs", "../../etc/passwd"));
        assert!(symlink_escapes_root("link.rs", "../outside"));
        assert!(symlink_escapes_root("src/link.rs", "/etc/passwd"));
    }
}
