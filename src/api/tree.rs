//! The source tree of the merge base, in a temporary folder.
//!
//! `git archive` writes the `.rs` files and the `Cargo.toml` files of the
//! merge base as a tar stream. This module reads the stream while git writes
//! it, and parallel threads write the files to a temporary folder. git only
//! reads: the command changes no index, no ref and no work tree.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::{fs, thread};

use rustc_hash::FxHashSet;
use tempfile::TempDir;

use crate::diff::{git, stream_git};
use crate::error::{CliError, ErrorCode};
use crate::source_set::MAX_WORKERS;

/// The size of one tar block.
const BLOCK: usize = 512;
/// The pathspecs of the files that `cargo metadata` and the module graph read.
const PATHSPECS: [&str; 2] = [":(glob)**/*.rs", ":(glob)**/Cargo.toml"];

/// The tree of the merge base.
pub struct BaseTree {
    /// The folder. It goes away when the value drops.
    _dir: TempDir,
    /// The workspace root in the folder.
    pub root: PathBuf,
}

/// Writes the tree of `commit` to a temporary folder. `workspace` is the
/// workspace root in the working tree.
pub fn checkout(workspace: &Path, commit: &str) -> Result<BaseTree, CliError> {
    let paths = text(
        git(
            workspace,
            &["rev-parse", "--show-toplevel", "--show-prefix"],
        ),
        "the repository root",
    )?;
    let (top, rest) = paths.split_once('\n').unwrap_or((paths.as_str(), ""));
    let top = PathBuf::from(top.trim_end_matches('\r'));
    let prefix = rest.trim_end_matches(['\r', '\n']);
    let dir = tempfile::Builder::new()
        .prefix("cargo-fallow-api-")
        .tempdir()
        .map_err(|err| fail(&format!("cannot make a temporary folder: {err}")))?;
    let mut with_includes = archive_pathspecs(&top, commit, dir.path(), &PATHSPECS)?;
    checkout_extra_includes(&top, commit, dir.path(), &mut with_includes)?;
    let root = dir.path().join(prefix);
    Ok(BaseTree { _dir: dir, root })
}

/// Streams `git archive` for `pathspecs` into `dest`, returning the relative
/// names of extracted files whose contents mention `include!`.
fn archive_pathspecs(
    top: &Path,
    commit: &str,
    dest: &Path,
    pathspecs: &[&str],
) -> Result<Vec<String>, CliError> {
    let mut args = vec!["archive", "--format=tar", commit, "--"];
    args.extend_from_slice(pathspecs);
    let mut refused = None;
    let mut with_includes = Vec::new();
    stream_git(top, &args, |stream| {
        untar(stream, dest, &mut with_includes).map_err(|err| match err {
            UntarError::Stream(err) => err,
            UntarError::Entry(detail) => {
                refused = Some(detail);
                io::Error::other("an entry of the tar stream has an error")
            }
        })
    })
    .map_err(|detail| match &refused {
        Some(entry) => fail(entry),
        None => fail(&format!("git archive {commit}: {detail}")),
    })?;
    Ok(with_includes)
}

/// Extracts non-`.rs` files (such as `.in` or `.inc`) reached by literal
/// `include!` calls from files already extracted in `dest`.
fn checkout_extra_includes(
    top: &Path,
    commit: &str,
    dest: &Path,
    frontier: &mut Vec<String>,
) -> Result<(), CliError> {
    const MAX_ROUNDS: usize = 8;
    let mut seen: FxHashSet<String> = FxHashSet::default();
    for _ in 0..MAX_ROUNDS {
        let candidates = collect_non_rs_includes(dest, frontier, &mut seen);
        if candidates.is_empty() {
            break;
        }
        let existing = existing_in_commit(top, commit, &candidates);
        if existing.is_empty() {
            break;
        }
        let specs: Vec<&str> = existing.iter().map(String::as_str).collect();
        *frontier = archive_pathspecs(top, commit, dest, &specs)?;
    }
    Ok(())
}

/// Collects unseen non-`.rs` paths referenced by literal `include!` calls in
/// `frontier`.
fn collect_non_rs_includes(
    dest: &Path,
    frontier: &mut Vec<String>,
    seen: &mut FxHashSet<String>,
) -> Vec<String> {
    let mut candidates = Vec::new();
    for name in frontier.drain(..) {
        let Ok(source) = fs::read_to_string(dest.join(&name)) else {
            continue;
        };
        let Ok(facts) = crate::graph::extract::extract(&source, crate::parse::Edition::Edition2024)
        else {
            continue;
        };
        let folder = Path::new(&name).parent().unwrap_or_else(|| Path::new(""));
        for include in facts.code_includes {
            if let Some(target) = non_rs_target(folder, &include.path)
                && seen.insert(target.clone())
            {
                candidates.push(target);
            }
        }
    }
    candidates
}

fn non_rs_target(folder: &Path, include_path: &str) -> Option<String> {
    let target = crate::modules::normalize(&folder.join(include_path))?;
    let is_rs = Path::new(&target)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"));
    (!is_rs).then_some(target)
}

/// Returns the subset of `candidates` that exist in `commit`.
fn existing_in_commit(top: &Path, commit: &str, candidates: &[String]) -> Vec<String> {
    let mut ls_args = vec!["ls-tree", "-z", "--name-only", commit, "--"];
    ls_args.extend(candidates.iter().map(String::as_str));
    let Ok(output) = git(top, &ls_args) else {
        return Vec::new();
    };
    output
        .split(|&byte| byte == 0)
        .filter(|slice| !slice.is_empty())
        .filter_map(|slice| String::from_utf8(slice.to_vec()).ok())
        .collect()
}

fn text(output: Result<Vec<u8>, String>, subject: &str) -> Result<String, CliError> {
    let bytes = output.map_err(|detail| fail(&format!("cannot read {subject}: {detail}")))?;
    String::from_utf8(bytes).map_err(|_| fail(&format!("{subject} is not UTF-8 text")))
}

fn fail(detail: &str) -> CliError {
    CliError::new(
        ErrorCode::InvalidArgument,
        format!("cannot read the tree of the merge base: {detail}"),
    )
}

/// Why [`untar`] stopped.
#[derive(Debug)]
enum UntarError {
    /// The stream is not readable or ends too early. The error text of git can
    /// give the cause.
    Stream(io::Error),
    /// An entry is not valid, or the system cannot write its file.
    Entry(String),
}

impl From<io::Error> for UntarError {
    fn from(err: io::Error) -> Self {
        Self::Stream(err)
    }
}

/// One regular file of the stream.
struct FileEntry {
    /// The position in the stream.
    index: usize,
    path: PathBuf,
    name: String,
    data: Vec<u8>,
}

impl FileEntry {
    fn write(&self) -> Result<(), String> {
        fs::write(&self.path, &self.data)
            .map_err(|err| format!("cannot write `{}`: {err}", self.name))
    }
}

/// Writes the regular files of a tar stream below `dest`. A path that leaves
/// `dest` is an error. Links and other entries do not count.
///
/// Two paths can be one file on a file system that ignores case or the Unicode
/// normal form. The last entry in the stream must win. From the first path that
/// can be the file of an earlier path, one thread writes the rest in the order
/// of the stream.
fn untar(
    stream: &mut (dyn Read + Send),
    dest: &Path,
    with_includes: &mut Vec<String>,
) -> Result<(), UntarError> {
    let mut entries = Entries {
        stream,
        dest,
        count: 0,
        created_dirs: FxHashSet::default(),
    };
    let mut next = write_parallel(&mut entries, with_includes)?;
    while let Some(file) = next {
        if mentions_include(&file.data) {
            with_includes.push(file.name.clone());
        }
        file.write().map_err(UntarError::Entry)?;
        next = entries.next_file()?;
    }
    // git fails when the pipe closes before it wrote the last padding.
    io::copy(entries.stream, &mut io::sink())?;
    Ok(())
}

fn mentions_include(data: &[u8]) -> bool {
    data.windows(8).any(|window| window == b"include!")
}

/// The state that the writer threads share.
struct Shared<'e, 'a> {
    entries: &'e mut Entries<'a>,
    /// The lowercase paths of the files up to now.
    seen: FxHashSet<String>,
    /// Files whose contents mention `include!`.
    with_includes: Vec<String>,
    /// True when no thread reads a next file.
    stopped: bool,
    /// The file that must wait for each earlier write.
    rest: Option<FileEntry>,
    /// The error of the first entry that failed, with its position.
    failed: Option<(usize, UntarError)>,
}

impl Shared<'_, '_> {
    /// The next file that a thread can write in parallel.
    fn next_file(&mut self) -> Option<FileEntry> {
        if self.stopped {
            return None;
        }
        match self.entries.next_file() {
            Ok(Some(file))
                if file.name.is_ascii() && self.seen.insert(file.name.to_ascii_lowercase()) =>
            {
                if mentions_include(&file.data) {
                    self.with_includes.push(file.name.clone());
                }
                return Some(file);
            }
            Ok(rest) => self.rest = rest,
            Err(err) => self.fail(self.entries.count + 1, err),
        }
        self.stopped = true;
        None
    }

    fn fail(&mut self, index: usize, err: UntarError) {
        self.stopped = true;
        if self.failed.as_ref().is_none_or(|(first, _)| index < *first) {
            self.failed = Some((index, err));
        }
    }
}

/// Writes files on parallel threads. Returns the first file that must wait for
/// the earlier writes, after the last write.
fn write_parallel(
    entries: &mut Entries<'_>,
    with_includes: &mut Vec<String>,
) -> Result<Option<FileEntry>, UntarError> {
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, MAX_WORKERS);
    let shared = Mutex::new(Shared {
        entries,
        seen: FxHashSet::default(),
        with_includes: Vec::new(),
        stopped: false,
        rest: None,
        failed: None,
    });
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let next = lock(&shared).next_file();
                    let Some(file) = next else {
                        break;
                    };
                    if let Err(detail) = file.write() {
                        lock(&shared).fail(file.index, UntarError::Entry(detail));
                    }
                }
            });
        }
    });
    let shared = shared.into_inner().unwrap_or_else(PoisonError::into_inner);
    with_includes.extend(shared.with_includes);
    shared.failed.map_or(Ok(shared.rest), |(_, err)| Err(err))
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The entries of a tar stream.
struct Entries<'a> {
    stream: &'a mut (dyn Read + Send),
    dest: &'a Path,
    /// The number of files that the reader returned.
    count: usize,
    created_dirs: FxHashSet<PathBuf>,
}

impl Entries<'_> {
    /// Reads up to the next regular file, and makes its folder.
    fn next_file(&mut self) -> Result<Option<FileEntry>, UntarError> {
        let mut long_name: Option<String> = None;
        let mut header = [0; BLOCK];
        while next_header(self.stream, &mut header)? {
            let size = octal(&header[124..136]).ok_or_else(|| {
                UntarError::Entry("the tar stream has a bad size field".to_owned())
            })?;
            let name = long_name.take().unwrap_or_else(|| {
                let prefix = field(&header[345..500]);
                let name = field(&header[..100]);
                if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                }
            });
            let data = read_data(self.stream, size)?;
            match header[156] {
                b'x' => long_name = pax_path(&data),
                b'0' | 0 => {
                    let path = file_path(self.dest, &name, &mut self.created_dirs)
                        .map_err(UntarError::Entry)?;
                    self.count += 1;
                    return Ok(Some(FileEntry {
                        index: self.count,
                        path,
                        name,
                        data,
                    }));
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

/// Reads the next header. Returns false at the end of the stream or at the
/// empty block that ends the archive.
fn next_header(stream: &mut dyn Read, header: &mut [u8; BLOCK]) -> Result<bool, UntarError> {
    let read = io::copy(&mut stream.take(BLOCK as u64), &mut header.as_mut_slice())?;
    match usize::try_from(read) {
        Ok(0) => Ok(false),
        Ok(BLOCK) => Ok(header.iter().any(|byte| *byte != 0)),
        _ => Err(truncated()),
    }
}

/// Reads the data of an entry and the padding after it.
fn read_data(stream: &mut dyn Read, size: usize) -> Result<Vec<u8>, UntarError> {
    let mut data = Vec::new();
    stream.take(size as u64).read_to_end(&mut data)?;
    if data.len() < size {
        return Err(truncated());
    }
    let padding = size.next_multiple_of(BLOCK) - size;
    io::copy(&mut stream.take(padding as u64), &mut io::sink())?;
    Ok(data)
}

fn truncated() -> UntarError {
    UntarError::Stream(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the tar stream ends inside an entry",
    ))
}

/// The path of the entry `name` below `dest`. Makes its folder on the first
/// use.
fn file_path(
    dest: &Path,
    name: &str,
    created_dirs: &mut FxHashSet<PathBuf>,
) -> Result<PathBuf, String> {
    let relative = crate::modules::normalize(Path::new(name))
        .filter(|path| !path.is_empty() && !Path::new(name).is_absolute())
        .ok_or_else(|| format!("the tar stream has the path `{name}` outside the tree"))?;
    let path = dest.join(relative);
    if let Some(parent) = path.parent()
        && created_dirs.insert(parent.to_path_buf())
    {
        fs::create_dir_all(parent).map_err(|err| format!("cannot write `{name}`: {err}"))?;
    }
    Ok(path)
}

/// The text of a tar field, up to the first zero byte.
fn field(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn octal(bytes: &[u8]) -> Option<usize> {
    let text = field(bytes);
    let text = text.trim_matches(|c: char| c == ' ' || c == '\0');
    if text.is_empty() {
        return Some(0);
    }
    usize::from_str_radix(text, 8).ok()
}

/// The `path` record of a pax header: lines of `<length> <key>=<value>`.
fn pax_path(data: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(data);
    text.lines().find_map(|line| {
        let (_, record) = line.split_once(' ')?;
        record.strip_prefix("path=").map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &str, size: usize, kind: u8) -> Vec<u8> {
        let mut block = vec![0_u8; BLOCK];
        block[..name.len()].copy_from_slice(name.as_bytes());
        let size = format!("{size:011o}\0");
        block[124..136].copy_from_slice(size.as_bytes());
        block[156] = kind;
        block
    }

    fn entry(name: &str, data: &[u8], kind: u8) -> Vec<u8> {
        let mut bytes = header(name, data.len(), kind);
        bytes.extend_from_slice(data);
        bytes.resize(bytes.len().div_ceil(BLOCK) * BLOCK, 0);
        bytes
    }

    #[test]
    fn untar_writes_files_and_reads_a_long_pax_name() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let long = format!("{}/lib.rs", "deep".repeat(30));
        let mut tar = entry("pax_global_header", b"52 comment=abc\n", b'g');
        tar.extend(entry("src/", b"", b'5'));
        tar.extend(entry("src/main.rs", b"fn main() {}\n", b'0'));
        let record = format!("{} path={long}\n", long.len() + 12);
        tar.extend(entry("PaxHeader", record.as_bytes(), b'x'));
        tar.extend(entry("ignored-name", b"pub fn f() {}\n", b'0'));
        tar.extend(vec![0; BLOCK * 2]);
        untar(&mut tar.as_slice(), dir.path(), &mut Vec::new())
            .map_err(|err| format!("{err:?}"))?;
        let main =
            fs::read_to_string(dir.path().join("src/main.rs")).map_err(|err| err.to_string())?;
        assert_eq!(main, "fn main() {}\n");
        assert!(dir.path().join(long).is_file());
        Ok(())
    }

    #[test]
    fn untar_refuses_a_path_outside_the_tree() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let mut tar = entry("../evil.rs", b"x", b'0');
        tar.extend(vec![0; BLOCK * 2]);
        assert!(matches!(
            untar(&mut tar.as_slice(), dir.path(), &mut Vec::new()),
            Err(UntarError::Entry(detail)) if detail.contains("../evil.rs")
        ));
        Ok(())
    }

    /// A write error on a thread stops the run, and the error names the first
    /// file of the stream that failed.
    #[test]
    fn untar_gives_the_first_write_error_of_the_stream() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        // Each of these paths is a folder, so a write to it fails.
        for index in 0..32 {
            fs::create_dir(dir.path().join(format!("taken{index}")))
                .map_err(|err| err.to_string())?;
        }
        fs::create_dir(dir.path().join("taken")).map_err(|err| err.to_string())?;
        let mut tar = entry("taken", &vec![b'/'; 1 << 20], b'0');
        for index in 0..32 {
            tar.extend(entry(&format!("taken{index}"), b"x", b'0'));
        }
        assert!(matches!(
            untar(&mut tar.as_slice(), dir.path(), &mut Vec::new()),
            Err(UntarError::Entry(detail)) if detail.contains("cannot write `taken`")
        ));
        Ok(())
    }

    /// On a file system where the two names are one file, the last entry wins.
    /// On each other file system, both files exist.
    #[test]
    fn untar_keeps_the_stream_order_of_names_that_can_be_one_file() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let mut tar = Vec::new();
        let pairs = [
            ("A.rs", "a.rs"),
            ("S.rs", "\u{17f}.rs"),
            ("e\u{301}.rs", "\u{e9}.rs"),
        ];
        for (first, last) in pairs {
            tar.extend(entry(first, &vec![b'/'; 1 << 20], b'0'));
            tar.extend(entry(last, b"last", b'0'));
        }
        untar(&mut tar.as_slice(), dir.path(), &mut Vec::new())
            .map_err(|err| format!("{err:?}"))?;
        for (_, last) in pairs {
            let text = fs::read(dir.path().join(last)).map_err(|err| err.to_string())?;
            assert_eq!(text, b"last", "{last}");
        }
        Ok(())
    }

    #[test]
    fn untar_refuses_a_stream_that_ends_inside_an_entry() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let mut tar = header("src/lib.rs", 100, b'0');
        tar.extend_from_slice(b"pub fn");
        assert!(matches!(
            untar(&mut tar.as_slice(), dir.path(), &mut Vec::new()),
            Err(UntarError::Stream(_))
        ));
        Ok(())
    }
}
