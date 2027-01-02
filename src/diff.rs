//! The git layer: one way to run `git`, and the files that a branch changed.
//!
//! Each command runs `git` in the workspace root and only reads. The
//! environment loses each variable that can move git to another repository.
//! Each failure stops the run, because a run with the wrong scope looks like a
//! clean result.

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde::Serialize;

use crate::error::{CliError, ErrorCode};
use crate::workspace::Workspace;

/// The variables that move git to another repository, index or object store.
/// A hook or a parent process can set them, so each command removes them. Only
/// the reads of `size --staged` get an index back, through [`run_git_on_index`]
/// and [`cat_file_blobs`].
pub const SCRUBBED_VARIABLES: [&str; 13] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// The name of the manifest file of a package.
const MANIFEST: &str = "Cargo.toml";

/// [`git_command`] on the index file `index`, or on the default index.
fn git_command_on_index(root: &Path, index: Option<&Path>) -> Command {
    let mut command = git_command(root);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    command
}

/// Builds a `git` command in `root` with a clean environment: no variable of
/// [`SCRUBBED_VARIABLES`], and no optional locks, so a read does not write
/// the index.
fn git_command(root: &Path) -> Command {
    crate::work::count(crate::work::Work::GitSpawns);
    #[expect(
        clippy::disallowed_methods,
        reason = "the git layer reads the changed files and the old blobs"
    )]
    let mut command = Command::new("git");
    for name in SCRUBBED_VARIABLES {
        command.env_remove(name);
    }
    command.env("GIT_OPTIONAL_LOCKS", "0").arg("-C").arg(root);
    command
}

/// Runs git in `root` with a clean environment: no variable of
/// [`SCRUBBED_VARIABLES`], and no optional locks, so a read does not write
/// the index. The error is the spawn error.
pub fn run_git(root: &Path, args: &[&str]) -> Result<Output, String> {
    run_git_on_index(root, None, args)
}

/// [`run_git`] on the index file `index`, or on the default index.
pub fn run_git_on_index(
    root: &Path,
    index: Option<&Path>,
    args: &[&str],
) -> Result<Output, String> {
    git_command_on_index(root, index)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("git does not run: {err}"))
}

/// Outcome of one object lookup in [`cat_file_blobs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchBlob {
    /// The spec resolved to a blob with these bytes.
    Blob(Vec<u8>),
    /// Git reported the spec as `missing`, `ambiguous`, or `excluded`.
    Missing,
    /// The spec resolved to a non-blob object such as a tree, commit, or tag.
    NonBlob,
}

/// Reads blobs for `specs` in one `git cat-file --batch` process.
///
/// Each spec must be a single line without `\n` or `\r`. Returns one
/// [`BatchBlob`] per spec in the same order. A `:<path>` spec reads the index
/// file `index`, or the default index.
pub fn cat_file_blobs(
    root: &Path,
    index: Option<&Path>,
    specs: &[&str],
) -> Result<Vec<BatchBlob>, String> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    if specs
        .iter()
        .any(|spec| spec.bytes().any(|byte| matches!(byte, b'\n' | b'\r')))
    {
        return Err("git cat-file spec contains a line break".to_owned());
    }
    let mut child = git_command_on_index(root, index)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("git does not run: {err}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "git cat-file has no stdin pipe".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git cat-file has no stdout pipe".to_owned())?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "git cat-file has no stderr pipe".to_owned())?;

    let (read_result, write_result, stderr_bytes) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || write_batch_specs(stdin, specs));
        let err_reader = scope.spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            bytes
        });
        let mut reader = BufReader::new(stdout);
        let read_result = read_batch_blobs(&mut reader, specs);
        drop(reader);
        if read_result.is_err() {
            let _ = child.kill();
        }
        let write_result = writer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("git cat-file writer panicked")));
        let stderr_bytes = err_reader.join().unwrap_or_default();
        (read_result, write_result, stderr_bytes)
    });

    let status = child
        .wait()
        .map_err(|err| format!("git cat-file wait failed: {err}"))?;
    let stderr_text = String::from_utf8_lossy(&stderr_bytes);

    match read_result {
        Err(detail) => {
            if stderr_text.trim().is_empty() {
                Err(detail)
            } else {
                Err(stderr_text.into_owned())
            }
        }
        Ok(_) if !status.success() => {
            if stderr_text.trim().is_empty() {
                Err(format!("git cat-file exited with {status}"))
            } else {
                Err(stderr_text.into_owned())
            }
        }
        Ok(blobs) => {
            write_result.map_err(|err| format!("cannot write to git cat-file: {err}"))?;
            Ok(blobs)
        }
    }
}

fn write_batch_specs(stdin: std::process::ChildStdin, specs: &[&str]) -> io::Result<()> {
    let mut writer = BufWriter::new(stdin);
    for spec in specs {
        writer.write_all(spec.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    writer.flush()
}

fn read_batch_blobs(reader: &mut impl BufRead, specs: &[&str]) -> Result<Vec<BatchBlob>, String> {
    let mut results = Vec::with_capacity(specs.len());
    let mut header = Vec::new();
    for &spec in specs {
        header.clear();
        let read = reader
            .read_until(b'\n', &mut header)
            .map_err(|err| format!("`{spec}`: cannot read git cat-file header: {err}"))?;
        if read == 0 {
            return Err(format!("`{spec}`: unexpected end of git cat-file output"));
        }
        let line = header.strip_suffix(b"\n").unwrap_or(&header);
        if is_missing_batch_line(line, spec) {
            results.push(BatchBlob::Missing);
            continue;
        }
        let (is_blob, size) = parse_batch_header(line).map_err(|err| format!("`{spec}`: {err}"))?;
        if is_blob {
            let mut content = Vec::new();
            let copied = reader
                .by_ref()
                .take(size as u64)
                .read_to_end(&mut content)
                .map_err(|err| format!("`{spec}`: cannot read git cat-file blob: {err}"))?;
            if copied != size {
                return Err(format!("`{spec}`: truncated git cat-file blob"));
            }
            read_trailing_lf(reader).map_err(|err| format!("`{spec}`: {err}"))?;
            results.push(BatchBlob::Blob(content));
        } else {
            let copied = io::copy(&mut reader.by_ref().take(size as u64), &mut io::sink())
                .map_err(|err| format!("`{spec}`: cannot skip git cat-file object: {err}"))?;
            if copied != size as u64 {
                return Err(format!("`{spec}`: truncated git cat-file object"));
            }
            read_trailing_lf(reader).map_err(|err| format!("`{spec}`: {err}"))?;
            results.push(BatchBlob::NonBlob);
        }
    }
    Ok(results)
}

fn is_missing_batch_line(line: &[u8], spec: &str) -> bool {
    line.strip_prefix(spec.as_bytes())
        .is_some_and(|rest| matches!(rest, b" missing" | b" ambiguous" | b" excluded"))
}

fn parse_batch_header(line: &[u8]) -> Result<(bool, usize), String> {
    let mut parts = line.split(|&byte| byte == b' ');
    let (Some(oid), Some(kind), Some(size_bytes), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!(
            "unexpected git cat-file header: {}",
            String::from_utf8_lossy(line)
        ));
    };
    if oid.is_empty() || !oid.iter().all(u8::is_ascii_hexdigit) || kind.is_empty() {
        return Err(format!(
            "unexpected git cat-file header: {}",
            String::from_utf8_lossy(line)
        ));
    }
    let size = std::str::from_utf8(size_bytes)
        .ok()
        .and_then(|text| text.parse::<usize>().ok())
        .ok_or_else(|| {
            format!(
                "invalid git cat-file size: {}",
                String::from_utf8_lossy(line)
            )
        })?;
    Ok((kind == b"blob", size))
}

fn read_trailing_lf(reader: &mut impl BufRead) -> Result<(), String> {
    let mut lf = [0u8; 1];
    reader
        .read_exact(&mut lf)
        .map_err(|err| format!("missing git cat-file record separator: {err}"))?;
    if lf != *b"\n" {
        return Err("unexpected git cat-file record separator".to_owned());
    }
    Ok(())
}

/// Runs git in `root`. The error is the stderr text or the spawn error.
pub fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git_on_index(root, None, args)
}

/// [`git`] on the index file `index`, or on the default index.
pub fn git_on_index(root: &Path, index: Option<&Path>, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = run_git_on_index(root, index, args)?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(output.stdout)
}

/// The text that git prints for one value, without the line end. A path can
/// start or end with a space, so nothing else goes.
pub fn git_line(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = git(root, args)?;
    let text = String::from_utf8_lossy(&output);
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

/// A copy of the index that also lists the untracked files, in a temporary
/// folder. A diff on it sees an untracked file as a new file, so the result is
/// the same before and after `git add`. The repository does not change.
#[derive(Debug)]
pub struct WorkIndex {
    path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl WorkIndex {
    /// Makes the copy, or gives `None` when each file is tracked.
    pub fn new(root: &Path) -> Result<Option<Self>, String> {
        let untracked = git(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        if untracked.is_empty() {
            return Ok(None);
        }
        let prefix = git_line(root, &["rev-parse", "--show-prefix"])?;
        let index = root.join(git_line(root, &["rev-parse", "--git-path", "index"])?);
        let format = git_line(root, &["rev-parse", "--show-object-format"])?;
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let path = dir.path().join("index");
        if index.is_file() {
            std::fs::copy(&index, &path).map_err(|err| err.to_string())?;
        }
        // A diff reads the file and not this object id, because the entry has
        // no file times.
        let object = "1".repeat(if format == "sha256" { 64 } else { 40 });
        let mut entries = Vec::new();
        for name in untracked.split(|&byte| byte == 0) {
            // A nested repository ends with a slash. It is no file.
            if name.is_empty() || name.ends_with(b"/") {
                continue;
            }
            entries.extend_from_slice(format!("100644 {object}\t{prefix}").as_bytes());
            entries.extend_from_slice(name);
            entries.push(0);
        }
        let mut child = git_command_on_index(root, Some(&path))
            // A split index writes a second file to the folder of the repository.
            .args(["-c", "core.splitIndex=false", "update-index"])
            .args(["-z", "--replace", "--index-info"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("git does not run: {err}"))?;
        // The write closes the pipe at its end, so git sees the last entry.
        let written = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(&entries).is_ok());
        let status = child.wait().map_err(|err| err.to_string())?;
        if written && status.success() {
            Ok(Some(Self { path, _dir: dir }))
        } else {
            Err("git cannot list the untracked files in a copy of the index".to_owned())
        }
    }

    /// The index file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Runs git in `root` and streams its stdout to `read`.
///
/// Drains stderr on a scoped thread so a full stderr pipe cannot block git.
/// The error is the stderr text, a spawn error, or a read error.
pub fn stream_git<T>(
    root: &Path,
    args: &[&str],
    read: impl FnOnce(&mut BufReader<std::process::ChildStdout>) -> io::Result<T>,
) -> Result<T, String> {
    let mut child = git_command(root)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("git does not run: {err}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git has no stdout pipe".to_owned())?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "git has no stderr pipe".to_owned())?;

    let (read_result, stderr_bytes) = std::thread::scope(|scope| {
        let err_reader = scope.spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            bytes
        });
        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let read_result = read(&mut reader);
        drop(reader);
        if read_result.is_err() {
            let _ = child.kill();
        }
        let stderr_bytes = err_reader.join().unwrap_or_default();
        (read_result, stderr_bytes)
    });

    let status = child
        .wait()
        .map_err(|err| format!("git wait failed: {err}"))?;
    let stderr_text = String::from_utf8_lossy(&stderr_bytes);
    match read_result {
        Err(err) => {
            if stderr_text.trim().is_empty() {
                Err(format!("cannot read git output: {err}"))
            } else {
                Err(stderr_text.into_owned())
            }
        }
        Ok(_) if !status.success() => Err(stderr_text.into_owned()),
        Ok(value) => Ok(value),
    }
}

/// Reads each blob in `oids` from git in one `git cat-file --batch` process.
///
/// Each entry in the returned list matches the corresponding object id in
/// `oids`. A missing object or a non-blob object becomes `None`.
pub fn cat_blobs(root: &Path, oids: &[&str]) -> Result<Vec<Option<Vec<u8>>>, String> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let mut child = git_command(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("git does not run: {err}"))?;

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.wait();
        return Err("git cat-file stdin is not piped".to_owned());
    };
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        let _ = child.wait();
        return Err("git cat-file stdout is not piped".to_owned());
    };

    let read_result = std::thread::scope(|scope| {
        scope.spawn(move || {
            use std::io::Write as _;
            for oid in oids {
                if writeln!(stdin, "{oid}").is_err() {
                    break;
                }
            }
        });
        parse_batch_blobs(std::io::BufReader::new(stdout), oids.len())
    });

    let status = child
        .wait()
        .map_err(|err| format!("git cat-file did not exit cleanly: {err}"))?;
    if !status.success() {
        return Err(format!("git cat-file exited with status {status}"));
    }
    read_result
}

/// Parses `count` responses from `git cat-file --batch`.
fn parse_batch_blobs<R: std::io::BufRead>(
    mut reader: R,
    count: usize,
) -> Result<Vec<Option<Vec<u8>>>, String> {
    let mut results = Vec::with_capacity(count);
    let mut header = String::new();
    for _ in 0..count {
        header.clear();
        let read = reader
            .read_line(&mut header)
            .map_err(|err| format!("cannot read git cat-file header: {err}"))?;
        if read == 0 {
            results.push(None);
            continue;
        }
        let line = header.trim_end_matches(['\r', '\n']);
        let parts: Vec<&str> = line.split(' ').collect();
        if let [_, kind, size_text] = parts.as_slice()
            && let Ok(size) = size_text.parse::<usize>()
        {
            let mut body = vec![0_u8; size];
            reader
                .read_exact(&mut body)
                .map_err(|err| format!("cannot read git cat-file body: {err}"))?;
            // git writes one trailing LF after the object bytes.
            let mut trailer = [0_u8; 1];
            reader
                .read_exact(&mut trailer)
                .map_err(|err| format!("cannot read git cat-file trailer: {err}"))?;
            results.push((*kind == "blob").then_some(body));
        } else {
            results.push(None);
        }
    }
    Ok(results)
}

/// True when the repository is a shallow clone.
pub fn is_shallow(root: &Path) -> bool {
    git(root, &["rev-parse", "--is-shallow-repository"])
        .is_ok_and(|output| output.trim_ascii() == b"true")
}

/// The files that `HEAD` changed since the fork point of a ref: NUL-separated
/// paths, relative to the workspace root.
#[derive(Debug, Default)]
pub struct CommittedFiles(Vec<u8>);

impl CommittedFiles {
    /// True when `HEAD` changed the file at `path`. The comparison uses bytes,
    /// so a path that is not UTF-8 text is not equal to another path.
    pub fn contains(&self, path: &str) -> bool {
        self.0
            .split(|&byte| byte == 0)
            .any(|name| name == path.as_bytes())
    }
}

/// The files that the working tree changed since the fork point of a ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ChangedFiles {
    /// The ref of the flag.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The fork point of the ref and `HEAD`: the commit that the diff starts
    /// from.
    pub base: String,
    /// The changed files, relative to the workspace root, sorted.
    #[serde(rename = "changed_files")]
    pub files: BTreeSet<String>,
    /// The manifests of the packages that own a changed file.
    #[serde(skip)]
    manifests: BTreeSet<String>,
}

impl ChangedFiles {
    /// Asks git for the files that changed since the fork point of
    /// `reference`. A committed, a staged, an unstaged and an untracked change
    /// count. `flag` names the flag in the messages.
    pub fn load(workspace: &Workspace, flag: &str, reference: &str) -> Result<Self, CliError> {
        let root = workspace.root.as_std_path();
        let base = fork_point(root, flag, reference)?;
        let tracked = diff_names(root, flag, &[base.as_str()])?;
        let untracked = git(root, &["ls-files", "--others", "--exclude-standard", "-z"])
            .map_err(|detail| cannot_read(flag, "the untracked files", &detail))?;
        let changed_files: BTreeSet<String> = paths(&tracked).chain(paths(&untracked)).collect();
        Ok(Self::new(workspace, reference, base, changed_files))
    }

    /// The files that differ between the fork point and `HEAD`. The working
    /// tree does not count. `flag` names the flag in the messages.
    pub fn committed(&self, root: &Path, flag: &str) -> Result<CommittedFiles, CliError> {
        diff_names(root, flag, &[self.base.as_str(), "HEAD"]).map(CommittedFiles)
    }

    /// The changed files with the manifests that own them.
    pub fn new(
        workspace: &Workspace,
        reference: &str,
        base: String,
        changed_files: BTreeSet<String>,
    ) -> Self {
        let dirs = member_dirs(workspace);
        let manifests = changed_files
            .iter()
            .map(|path| owner(&dirs, path))
            .collect();
        Self {
            reference: reference.to_owned(),
            base,
            files: changed_files,
            manifests,
        }
    }

    /// True when the scope keeps a finding at `path`. A finding in a
    /// `Cargo.toml` counts when a file of its package changed: the manifest, or
    /// a file under the package folder that no nested member owns.
    pub fn keeps(&self, path: &str) -> bool {
        self.files.contains(path) || (is_manifest(path) && self.manifests.contains(path))
    }
}

/// The folder and the manifest of each member, relative to the workspace root.
/// The folder ends with `/`, or is empty for a package in the root.
pub fn member_dirs(workspace: &Workspace) -> Vec<(&str, &str)> {
    workspace
        .members
        .iter()
        .map(|member| {
            let dir = member
                .manifest_path
                .strip_suffix(MANIFEST)
                .unwrap_or_default();
            (dir, member.manifest_path.as_str())
        })
        .collect()
}

/// True for the path of a `Cargo.toml`.
fn is_manifest(path: &str) -> bool {
    path == MANIFEST || path.ends_with("/Cargo.toml")
}

/// The manifest of the member with the deepest folder that holds `path`, or the
/// root `Cargo.toml` when no member folder holds it.
pub fn owner(dirs: &[(&str, &str)], path: &str) -> String {
    dirs.iter()
        .filter(|(dir, _)| path.starts_with(dir))
        .max_by_key(|(dir, _)| dir.len())
        .map_or_else(
            || MANIFEST.to_owned(),
            |(_, manifest)| (*manifest).to_owned(),
        )
}

/// The NUL-separated names of the tracked files that `git diff` lists for
/// `revisions`: one commit against the working tree, or two commits.
fn diff_names(root: &Path, flag: &str, revisions: &[&str]) -> Result<Vec<u8>, CliError> {
    let mut args = vec![
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--relative",
    ];
    args.extend(revisions);
    args.push("--");
    git(root, &args).map_err(|detail| cannot_read(flag, "the changed files", &detail))
}

/// The paths of NUL-separated git output. A path that is not UTF-8 text gets a
/// replacement character, so it matches no finding.
fn paths(output: &[u8]) -> impl Iterator<Item = String> + '_ {
    output
        .split(|&byte| byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8_lossy(field).into_owned())
}

/// The fork point of `reference` and `HEAD`. A ref that starts with `-` is an
/// error, because git would read it as an option.
pub fn fork_point(root: &Path, flag: &str, reference: &str) -> Result<String, CliError> {
    if reference.is_empty() || reference.starts_with('-') {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{flag}` must name a git ref, not `{reference}`"),
        )
        .with_help("Give a branch, a tag or a commit, for example `origin/main`."));
    }
    let spec = format!("{reference}^{{commit}}");
    let output = run_git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
    )
    .map_err(|detail| cannot_read(flag, "the ref", &detail))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let error = if detail.trim().is_empty() {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("`{flag} {reference}`: git does not know this ref"),
            )
            .with_help("Give a ref that git knows. Run `git fetch` when the ref is on a remote.")
        } else {
            cannot_read(flag, "the ref", &detail)
        };
        return Err(error);
    }
    let commit = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let base = git(root, &["merge-base", commit.as_str(), "HEAD"]).map_err(|detail| {
        // `git merge-base` exits with 1 and no message when it finds no
        // common commit.
        let detail = if detail.trim().is_empty() {
            "git found no common commit with `HEAD`"
        } else {
            detail.as_str()
        };
        let error = cannot_read(flag, &format!("the fork point of `{reference}`"), detail);
        if is_shallow(root) {
            error.with_help(
                "The clone is shallow, so the fork point can be missing. Fetch more history (for example `git fetch --unshallow`).",
            )
        } else {
            error
        }
    })?;
    Ok(String::from_utf8_lossy(&base).trim().to_owned())
}

fn cannot_read(flag: &str, subject: &str, detail: &str) -> CliError {
    CliError::new(
        ErrorCode::InvalidArgument,
        format!("`{flag}`: cannot read {subject}: {}", detail.trim()),
    )
    .with_help("Run the command in a git work tree, and give a ref that git knows.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(files: &[&str]) -> ChangedFiles {
        let dirs = [
            ("", "Cargo.toml"),
            ("crates/a/", "crates/a/Cargo.toml"),
            ("crates/a/nested/", "crates/a/nested/Cargo.toml"),
        ];
        let changed_files: BTreeSet<String> = files.iter().map(|&path| path.to_owned()).collect();
        ChangedFiles {
            reference: "main".to_owned(),
            base: "c".to_owned(),
            manifests: changed_files
                .iter()
                .map(|path| owner(&dirs, path))
                .collect(),
            files: changed_files,
        }
    }

    #[test]
    fn a_manifest_finding_counts_when_a_file_of_its_package_changed() {
        let scope = changed(&["crates/a/src/lib.rs"]);
        assert!(scope.keeps("crates/a/src/lib.rs"));
        assert!(!scope.keeps("crates/a/src/other.rs"));
        assert!(scope.keeps("crates/a/Cargo.toml"));
        assert!(!scope.keeps("crates/a/nested/Cargo.toml"));
        assert!(!scope.keeps("Cargo.toml"));
    }

    #[test]
    fn a_nested_member_owns_its_own_files() {
        let scope = changed(&["crates/a/nested/src/lib.rs"]);
        assert!(scope.keeps("crates/a/nested/Cargo.toml"));
        assert!(!scope.keeps("crates/a/Cargo.toml"));
        let root = changed(&["build.rs"]);
        assert!(root.keeps("Cargo.toml"));
        assert!(!root.keeps("crates/a/Cargo.toml"));
    }

    #[test]
    fn nul_separated_output_gives_each_path() {
        let found: Vec<String> = paths(b"a.rs\0b c.rs\0\0bad\xff.rs\0").collect();
        assert_eq!(found, ["a.rs", "b c.rs", "bad\u{fffd}.rs"]);
    }

    #[test]
    fn batch_blob_parser_reads_blobs_and_skips_missing_and_non_blobs() {
        let stream = b"aaaa blob 5\nhello\nbbbb missing\ncccc commit 3\nabc\ndddd blob 0\n\n";
        let blobs = parse_batch_blobs(&stream[..], 4);
        assert_eq!(
            blobs,
            Ok(vec![Some(b"hello".to_vec()), None, None, Some(Vec::new()),])
        );
    }

    #[test]
    fn batch_reader_parses_blobs_missing_and_non_blobs() {
        let mut stream = Vec::new();
        stream
            .extend_from_slice(b"0123456789abcdef0123456789abcdef01234567 blob 6\na\nb\xff\n\n\n");
        stream.extend_from_slice(b"HEAD:./path with space.rs missing\n");
        stream.extend_from_slice(b"HEAD:./ambig.rs ambiguous\n");
        stream.extend_from_slice(b"HEAD:./excl.rs excluded\n");
        stream.extend_from_slice(b"fedcba9876543210fedcba9876543210fedcba98 tree 5\n12345\n");
        stream.extend_from_slice(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa blob 0\n\n");

        let specs = [
            "HEAD:./a.rs",
            "HEAD:./path with space.rs",
            "HEAD:./ambig.rs",
            "HEAD:./excl.rs",
            "HEAD:./src",
            "HEAD:./empty.rs",
        ];
        let mut cursor = io::Cursor::new(stream);
        let parsed = read_batch_blobs(&mut cursor, &specs);
        assert_eq!(
            parsed,
            Ok(vec![
                BatchBlob::Blob(b"a\nb\xff\n\n".to_vec()),
                BatchBlob::Missing,
                BatchBlob::Missing,
                BatchBlob::Missing,
                BatchBlob::NonBlob,
                BatchBlob::Blob(Vec::new()),
            ])
        );
    }

    #[test]
    fn batch_reader_rejects_truncated_and_invalid_streams() {
        let mut truncated =
            io::Cursor::new(b"0123456789abcdef0123456789abcdef01234567 blob 5\nabc");
        assert!(read_batch_blobs(&mut truncated, &["HEAD:./a.rs"]).is_err());

        let mut bad_header = io::Cursor::new(b"not-a-valid-header\n");
        assert!(read_batch_blobs(&mut bad_header, &["HEAD:./a.rs"]).is_err());

        let mut bad_sep = io::Cursor::new(b"0123456789abcdef0123456789abcdef01234567 blob 1\naX");
        assert!(read_batch_blobs(&mut bad_sep, &["HEAD:./a.rs"]).is_err());

        assert!(cat_file_blobs(Path::new("."), None, &["HEAD:./a\nb.rs"]).is_err());
        assert!(cat_file_blobs(Path::new("."), None, &["HEAD:./a\rb.rs"]).is_err());
        assert_eq!(cat_file_blobs(Path::new("."), None, &[]), Ok(Vec::new()));
    }
}
