//! The git reads of the size check: the changed files and their old versions.
//!
//! The git runner is in [`crate::diff`]. Each command runs `git` in the
//! workspace root and only reads.

use std::path::{Path, PathBuf};

use crate::diff::{
    BatchBlob, WorkIndex, cat_file_blobs, git, git_line, git_on_index, is_shallow, run_git_on_index,
};
use crate::error::{CliError, ErrorCode};
use crate::fsio;

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The path now, relative to the workspace root.
    pub path: String,
    /// The path in the old version. It differs for a rename.
    pub old_path: String,
    /// The blob of the new version, for `git cat-file`.
    pub new_spec: String,
    /// The blobs of the old versions. The largest one is the base.
    pub old_specs: Vec<String>,
}

/// The place of the new version of each changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewVersion {
    /// The commit in HEAD.
    Head,
    /// The index file at this path, or the default index with `None`.
    Index(Option<PathBuf>),
    /// The files of the working tree.
    WorkTree,
}

impl NewVersion {
    /// The index file of the `new_spec` blobs, or `None` for the default index.
    pub fn index_file(&self) -> Option<&Path> {
        match self {
            Self::Head | Self::WorkTree => None,
            Self::Index(file) => file.as_deref(),
        }
    }
}

/// The changes to compare and the name of the old version.
#[derive(Debug, Clone)]
pub struct Changes {
    /// The name of the old version for the messages.
    pub label: String,
    /// The changed files.
    pub files: Vec<Change>,
    /// The changed paths that are not UTF-8 text, with the bytes that are not
    /// valid replaced. The growth rule cannot check them.
    pub skipped: Vec<String>,
    /// The place of the `new_spec` blobs.
    pub new_version: NewVersion,
    /// Optional git workspace root for reading `old_specs` when the audited
    /// workspace is materialized in a temporary directory.
    pub git_root: Option<PathBuf>,
}

/// The arguments of the diff: added, changed and renamed files, with renames.
const DIFF_ARGS: [&str; 6] = [
    "diff",
    "--name-status",
    "-z",
    "-M",
    "--diff-filter=AMR",
    "--no-ext-diff",
];

/// The filter for the working tree. It also has a link that becomes a file.
const WORK_TREE_FILTER: &str = "--diff-filter=AMRT";

/// The merge base of HEAD and `base`, as a full commit id. A shallow clone
/// gets a help text that names the fetch depth.
pub fn merge_base(root: &Path, base: &str) -> Result<String, CliError> {
    let commit = verify_base(root, base)?;
    let merge_base = git(root, &["merge-base", "HEAD", commit.as_str()])
        .map_err(|detail| {
            // `git merge-base` exits with 1 and no message when it finds no
            // common commit.
            let detail = if detail.trim().is_empty() {
                "git found no common commit"
            } else {
                detail.as_str()
            };
            let error = cannot_read(&format!("the merge base with `{base}`"), detail);
            if is_shallow(root) {
                error.with_help(
                    "The clone is shallow, so the merge base can be missing. Fetch more history (for example `git fetch --unshallow`). In GitHub Actions, set `fetch-depth: 0` in actions/checkout.",
                )
            } else {
                error
            }
        })
        .and_then(|output| text(output, "the merge base"))?;
    Ok(merge_base.trim().to_owned())
}

/// The files that HEAD changes since the merge base of HEAD and `base`. With
/// `work_tree`, the files that the working tree changes, also the untracked
/// ones.
pub fn since_base(root: &Path, base: &str, work_tree: bool) -> Result<Changes, CliError> {
    let merge_base = merge_base(root, base)?;
    let mut args = DIFF_ARGS.to_vec();
    args.extend(["--relative", merge_base.as_str()]);
    let index = if work_tree {
        args.push(WORK_TREE_FILTER);
        WorkIndex::new(root).map_err(|detail| cannot_read("the untracked files", &detail))?
    } else {
        args.push("HEAD");
        None
    };
    args.push("--");
    let listed = git_on_index(root, index.as_ref().map(WorkIndex::path), &args)
        .map_err(|detail| cannot_read(&format!("the diff with `{base}`"), &detail))?;
    let short: String = merge_base.chars().take(12).collect();
    let (listed, skipped) = parse_name_status(&listed);
    Ok(Changes {
        label: format!("merge base {short}"),
        skipped,
        new_version: if work_tree {
            NewVersion::WorkTree
        } else {
            NewVersion::Head
        },
        git_root: None,
        files: listed
            .into_iter()
            .map(|(path, old_path)| Change {
                new_spec: format!("HEAD:./{path}"),
                old_specs: vec![format!("{merge_base}:./{old_path}")],
                path,
                old_path,
            })
            .collect(),
    })
}

/// The staged files, compared with HEAD. During a merge, the old versions are
/// also in MERGE_HEAD. In a hook, the index is the one that the commit writes.
pub fn staged(root: &Path) -> Result<Changes, CliError> {
    let index = commit_index(root)?;
    let has_head = has_commit(root, "HEAD");
    let (listed, skipped) = if has_head {
        let mut args = DIFF_ARGS.to_vec();
        args.extend(["--relative", "--cached", "HEAD"]);
        let output = git_on_index(root, index.as_deref(), &args)
            .map_err(|detail| cannot_read("the staged changes", &detail))?;
        parse_name_status(&output)
    } else {
        let output = git_on_index(root, index.as_deref(), &["ls-files", "-z", "--cached"])
            .map_err(|detail| cannot_read("the staged changes", &detail))?;
        let mut listed = Vec::new();
        let mut skipped = Vec::new();
        for field in output
            .split(|&byte| byte == 0)
            .filter(|field| !field.is_empty())
        {
            match std::str::from_utf8(field) {
                Ok(path) => listed.push((path.to_owned(), path.to_owned())),
                Err(_) => skipped.push(String::from_utf8_lossy(field).into_owned()),
            }
        }
        (listed, skipped)
    };
    let merging = has_head && has_commit(root, "MERGE_HEAD");
    Ok(Changes {
        skipped,
        new_version: NewVersion::Index(index),
        git_root: None,
        label: if merging {
            "HEAD or MERGE_HEAD"
        } else {
            "HEAD"
        }
        .to_owned(),
        files: listed
            .into_iter()
            .map(|(path, old_path)| {
                let mut old_specs = Vec::new();
                if has_head {
                    old_specs.push(format!("HEAD:./{old_path}"));
                }
                if merging {
                    old_specs.push(format!("MERGE_HEAD:./{old_path}"));
                    old_specs.push(format!("MERGE_HEAD:./{path}"));
                }
                Change {
                    new_spec: format!(":./{path}"),
                    old_specs,
                    path,
                    old_path,
                }
            })
            .collect(),
    })
}

/// The files that `tree_oid` changes since `base_sha`, with head files read
/// from the materialized workspace and old blobs read from `git_root`.
pub fn tree_diff(git_root: &Path, base_sha: &str, tree_oid: &str) -> Result<Changes, CliError> {
    let mut args = DIFF_ARGS.to_vec();
    args.extend(["--relative", base_sha, tree_oid, "--"]);
    let listed =
        git(git_root, &args).map_err(|detail| cannot_read("the staged tree diff", &detail))?;
    let short: String = base_sha.chars().take(12).collect();
    let (listed, skipped) = parse_name_status(&listed);
    Ok(Changes {
        label: format!("base {short}"),
        skipped,
        new_version: NewVersion::WorkTree,
        git_root: Some(git_root.to_path_buf()),
        files: listed
            .into_iter()
            .map(|(path, old_path)| Change {
                new_spec: format!("{tree_oid}:./{path}"),
                old_specs: vec![format!("{base_sha}:./{old_path}")],
                path,
                old_path,
            })
            .collect(),
    })
}

/// The index file of `GIT_INDEX_FILE`, or `None` to read the default index of
/// the repository of `root`. `git commit -a` and `git commit <path>` give a hook
/// such a temporary index.
///
/// The index of another repository does not count: a hook of a superproject can
/// check a submodule. An index file that does not exist is an error, because
/// git reads it as an empty index, and the growth gate then passes.
pub fn commit_index(root: &Path) -> Result<Option<PathBuf>, CliError> {
    let Some(value) = std::env::var_os("GIT_INDEX_FILE").filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let value = PathBuf::from(value);
    let git_dir = canonical(&rev_parse_path(root, "--absolute-git-dir")?)?;
    // Git gives the default index of the repository of the hook in this form.
    let index = if value == Path::new(".git/index") {
        git_dir.join("index")
    } else if value.is_absolute() {
        value
    } else {
        // Git resolves a relative value from the top of the work tree.
        rev_parse_path(root, "--show-toplevel")?.join(value)
    };
    let folder = index
        .parent()
        .and_then(|parent| fsio::canonical(parent).ok());
    if let Some(folder) = folder
        && is_in_another_repository(root, &folder, &git_dir)?
    {
        return Ok(None);
    }
    if !index.is_file() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "cannot read the staged changes: `GIT_INDEX_FILE` names `{}`, which is not a file",
                index.display()
            ),
        )
        .with_help("Remove `GIT_INDEX_FILE` from the environment to read the default index."));
    }
    Ok(Some(index))
}

/// True when the nearest git folder at or above `folder` belongs to another
/// repository than `git_dir`. The worktrees of one repository share the common
/// folder, so they count as one repository.
fn is_in_another_repository(root: &Path, folder: &Path, git_dir: &Path) -> Result<bool, CliError> {
    for candidate in folder.ancestors() {
        // A folder with a `HEAD` file is not always a git folder, so git decides.
        if candidate.join("HEAD").is_file()
            && let Some(path) = candidate.to_str()
            && git(root, &["rev-parse", "--resolve-git-dir", path]).is_ok()
        {
            return Ok(common_dir(candidate)? != common_dir(git_dir)?);
        }
    }
    Ok(false)
}

/// The folder that the worktrees of a repository share. The git folder of a
/// linked worktree names it in the file `commondir`.
fn common_dir(git_dir: &Path) -> Result<PathBuf, CliError> {
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(path) => canonical(&git_dir.join(path.trim_end_matches(['\r', '\n']))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => canonical(git_dir),
        Err(err) => Err(cannot_read("the git folder", &err.to_string())),
    }
}

fn canonical(path: &Path) -> Result<PathBuf, CliError> {
    fsio::canonical(path)
        .map_err(|err| cannot_read(&format!("`{}`", path.display()), &err.to_string()))
}

/// The path that `git rev-parse <flag>` prints.
fn rev_parse_path(root: &Path, flag: &str) -> Result<PathBuf, CliError> {
    git_line(root, &["rev-parse", flag])
        .map(PathBuf::from)
        .map_err(|detail| cannot_read("the staged changes", &detail))
}

/// Reads the text of each blob in `specs` using one `git cat-file --batch`
/// process. A spec that contains a line break falls back to [`blob`]. A spec
/// reported as missing is verified through [`blob`] so a corrupt or missing
/// object fails instead of looking absent. Non-blob objects return `None`.
/// Invalid UTF-8 bytes become replacement characters. A `:<path>` spec reads
/// the index file `index`, or the default index.
pub fn blobs(
    root: &Path,
    index: Option<&Path>,
    specs: &[&str],
) -> Result<Vec<Option<String>>, CliError> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let mut batch_indices = Vec::with_capacity(specs.len());
    let mut batch_specs = Vec::with_capacity(specs.len());
    let mut results: Vec<Option<String>> = vec![None; specs.len()];
    for (position, &spec) in specs.iter().enumerate() {
        if spec.bytes().any(|byte| matches!(byte, b'\n' | b'\r')) {
            results[position] = blob(root, index, spec)?;
        } else {
            batch_indices.push(position);
            batch_specs.push(spec);
        }
    }
    let batch = cat_file_blobs(root, index, &batch_specs)
        .map_err(|detail| cannot_read("the changed blobs", &detail))?;
    for ((position, spec), entry) in batch_indices.into_iter().zip(batch_specs).zip(batch) {
        results[position] = match entry {
            BatchBlob::Blob(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
            BatchBlob::NonBlob => None,
            BatchBlob::Missing => blob(root, index, spec)?,
        };
    }
    Ok(results)
}

/// The text of a blob, or `None` when the blob does not exist: the file is
/// new, or the old version did not have it. A byte that is not valid UTF-8
/// becomes a replacement character, so the line count stays the same. A git
/// failure is an error, and so is an index entry that git listed and cannot find.
fn blob(root: &Path, index: Option<&Path>, spec: &str) -> Result<Option<String>, CliError> {
    let Some(object) = object_id(root, index, spec)? else {
        if spec.starts_with(':') {
            return Err(cannot_read(
                &format!("`{spec}`"),
                "the index changed during the run",
            ));
        }
        return Ok(None);
    };
    let bytes = git(root, &["cat-file", "blob", object.as_str()])
        .map_err(|detail| cannot_read(&format!("`{spec}`"), &detail))?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// The object id of `spec`, or `None` when git reports no such object.
fn object_id(root: &Path, index: Option<&Path>, spec: &str) -> Result<Option<String>, CliError> {
    let output = run_git_on_index(
        root,
        index,
        &["rev-parse", "--verify", "--quiet", "--end-of-options", spec],
    )
    .map_err(|detail| cannot_read(&format!("`{spec}`"), &detail))?;
    if output.status.success() {
        let id = text(output.stdout, "an object id")?;
        return Ok(Some(id.trim().to_owned()));
    }
    // `--verify --quiet` exits with 1 and no message for a missing object.
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        return Ok(None);
    }
    Err(cannot_read(
        &format!("`{spec}`"),
        &String::from_utf8_lossy(&output.stderr),
    ))
}

/// The commit of `base`. A value that starts with `-` is an error, because git
/// would read it as an option.
fn verify_base(root: &Path, base: &str) -> Result<String, CliError> {
    if base.starts_with('-') || base.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`--base` must name a git ref, not `{base}`"),
        )
        .with_help("Give a branch, a tag or a commit, for example `--base origin/main`."));
    }
    let spec = format!("{base}^{{commit}}");
    match object_id(root, None, &spec)? {
        Some(commit) => Ok(commit),
        None => Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{base}` is not a commit that git knows"),
        )
        .with_help("Give a ref that git knows. Run `git fetch` when the ref is on a remote.")),
    }
}

/// The output as text, or an error that names `subject`.
fn text(output: Vec<u8>, subject: &str) -> Result<String, CliError> {
    String::from_utf8(output).map_err(|_| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read {subject}: the git output is not UTF-8 text"),
        )
    })
}

fn has_commit(root: &Path, name: &str) -> bool {
    git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ],
    )
    .is_ok()
}

/// Reads `git diff --name-status -z` output as `(path, old path)` pairs. The
/// second list holds each entry with a path that is not UTF-8 text.
pub fn parse_name_status(output: &[u8]) -> (Vec<(String, String)>, Vec<String>) {
    let fields: Vec<&[u8]> = output.split(|&byte| byte == 0).collect();
    let mut found = Vec::new();
    let mut skipped = Vec::new();
    let mut index = 0;
    let mut add =
        |new: &[u8], old: &[u8]| match (std::str::from_utf8(new), std::str::from_utf8(old)) {
            (Ok(new), Ok(old)) => found.push((new.to_owned(), old.to_owned())),
            _ => skipped.push(String::from_utf8_lossy(new).into_owned()),
        };
    while let Some(status) = fields.get(index).filter(|field| !field.is_empty()) {
        if status.starts_with(b"R") || status.starts_with(b"C") {
            let (Some(old), Some(new)) = (fields.get(index + 1), fields.get(index + 2)) else {
                break;
            };
            add(new, old);
            index += 3;
        } else {
            let Some(path) = fields.get(index + 1) else {
                break;
            };
            add(path, path);
            index += 2;
        }
    }
    (found, skipped)
}

fn cannot_read(subject: &str, detail: &str) -> CliError {
    CliError::new(
        ErrorCode::InvalidArgument,
        format!("cannot read {subject}: {}", detail.trim()),
    )
    .with_help("Run the command in a git work tree, and give a ref that git knows.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_status_reads_plain_and_renamed_entries() {
        let output = b"M\0a.rs\0R087\0old.rs\0new.rs\0A\0b.rs\0";
        assert_eq!(
            parse_name_status(output).0,
            vec![
                ("a.rs".to_owned(), "a.rs".to_owned()),
                ("new.rs".to_owned(), "old.rs".to_owned()),
                ("b.rs".to_owned(), "b.rs".to_owned()),
            ]
        );
        assert!(parse_name_status(b"").0.is_empty());
    }

    #[test]
    fn name_status_skips_an_entry_with_a_path_that_is_not_utf8() {
        let output = b"M\0a.rs\0A\0bad\xff.rs\0R100\0old\xfe.rs\0new.rs\0A\0b.rs\0";
        let (found, skipped) = parse_name_status(output);
        assert_eq!(
            found,
            vec![
                ("a.rs".to_owned(), "a.rs".to_owned()),
                ("b.rs".to_owned(), "b.rs".to_owned()),
            ]
        );
        assert_eq!(
            skipped,
            vec!["bad\u{fffd}.rs".to_owned(), "new.rs".to_owned()]
        );
    }
}
