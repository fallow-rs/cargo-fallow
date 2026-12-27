//! The source tree of the merge base, in a temporary folder.
//!
//! `git archive` writes the `.rs` files and the `Cargo.toml` files of the
//! merge base as a tar stream. This module reads the stream while git writes
//! it, and parallel threads write the files to a temporary folder. git only
//! reads: the command changes no index, no ref and no work tree.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::{fs, thread};

use rustc_hash::FxHashSet;
use tempfile::TempDir;
use xxhash_rust::xxh3::xxh3_64;

use crate::diff::{git, stream_git};
use crate::error::{CliError, ErrorCode};
use crate::source_set::MAX_WORKERS;

/// The size of one tar block.
const BLOCK: usize = 512;
/// The files that can wait for one writer thread. The reader waits when a queue
/// is full, so the full archive is not in memory.
const QUEUED_FILES: usize = 32;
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
    let mut args = vec!["archive", "--format=tar", commit, "--"];
    args.extend(PATHSPECS);
    let dir = tempfile::Builder::new()
        .prefix("cargo-fallow-api-")
        .tempdir()
        .map_err(|err| fail(&format!("cannot make a temporary folder: {err}")))?;
    let mut refused = None;
    stream_git(&top, &args, |stream| {
        untar(stream, dir.path()).map_err(|err| match err {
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
    let root = dir.path().join(prefix);
    Ok(BaseTree { _dir: dir, root })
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
/// normal form. The last entry in the stream must win. The writer threads keep
/// that order for ASCII paths. From the first other path, one thread writes the
/// rest in the order of the stream.
fn untar(stream: &mut impl Read, dest: &Path) -> Result<(), UntarError> {
    let mut entries = Entries {
        stream,
        dest,
        count: 0,
        created_dirs: FxHashSet::default(),
    };
    let mut next = write_parallel(&mut entries)?;
    while let Some(file) = next {
        file.write().map_err(UntarError::Entry)?;
        next = entries.next_file()?;
    }
    // git fails when the pipe closes before it wrote the last padding.
    io::copy(entries.stream, &mut io::sink())?;
    Ok(())
}

/// Writes the files up to the first path that is not ASCII, and returns that
/// file after the last write.
fn write_parallel(entries: &mut Entries<'_, impl Read>) -> Result<Option<FileEntry>, UntarError> {
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, MAX_WORKERS);
    thread::scope(|scope| {
        let (senders, writers): (Vec<_>, Vec<_>) = std::iter::repeat_with(|| {
            let (sender, files) = sync_channel(QUEUED_FILES);
            (sender, scope.spawn(move || write_files(&files)))
        })
        .take(workers)
        .unzip();
        let read = send_files(entries, &senders);
        // A writer stops when its sender goes away.
        drop(senders);
        let failed = writers
            .into_iter()
            .filter_map(|writer| {
                writer
                    .join()
                    .unwrap_or_else(|_| Err((usize::MAX, "a writer thread stopped".to_owned())))
                    .err()
            })
            .min();
        // Each failed file comes before the entry that stopped the reader.
        match failed {
            Some((_, detail)) => Err(UntarError::Entry(detail)),
            None => read,
        }
    })
}

/// Writes each file of the queue, up to the first error. The error has the
/// position of its file.
fn write_files(files: &Receiver<FileEntry>) -> Result<(), (usize, String)> {
    for file in files {
        file.write().map_err(|detail| (file.index, detail))?;
    }
    Ok(())
}

/// Gives each file to a writer, up to the first path that is not ASCII.
fn send_files(
    entries: &mut Entries<'_, impl Read>,
    writers: &[SyncSender<FileEntry>],
) -> Result<Option<FileEntry>, UntarError> {
    while let Some(file) = entries.next_file()? {
        if !file.name.is_ascii() {
            return Ok(Some(file));
        }
        // One writer gets all paths that differ only in case.
        let hash = xxh3_64(file.name.to_ascii_lowercase().as_bytes());
        let index = usize::try_from(hash % writers.len() as u64).unwrap_or(0);
        if writers[index].send(file).is_err() {
            return Err(UntarError::Entry("a writer thread stopped".to_owned()));
        }
    }
    Ok(None)
}

/// The entries of a tar stream.
struct Entries<'a, R> {
    stream: &'a mut R,
    dest: &'a Path,
    /// The number of files that the reader returned.
    count: usize,
    created_dirs: FxHashSet<PathBuf>,
}

impl<R: Read> Entries<'_, R> {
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
fn next_header(stream: &mut impl Read, header: &mut [u8; BLOCK]) -> Result<bool, UntarError> {
    let read = io::copy(&mut stream.take(BLOCK as u64), &mut header.as_mut_slice())?;
    match usize::try_from(read) {
        Ok(0) => Ok(false),
        Ok(BLOCK) => Ok(header.iter().any(|byte| *byte != 0)),
        _ => Err(truncated()),
    }
}

/// Reads the data of an entry and the padding after it.
fn read_data(stream: &mut impl Read, size: usize) -> Result<Vec<u8>, UntarError> {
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
        untar(&mut tar.as_slice(), dir.path()).map_err(|err| format!("{err:?}"))?;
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
            untar(&mut tar.as_slice(), dir.path()),
            Err(UntarError::Entry(detail)) if detail.contains("../evil.rs")
        ));
        Ok(())
    }

    /// The reader must not wait for a writer that stopped, and the error names
    /// the file that the writer could not write.
    #[test]
    fn untar_stops_at_a_write_error_with_a_full_queue() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let mut tar = entry("taken/lib.rs", b"x", b'0');
        // The path is a folder, so each write to it fails.
        for _ in 0..QUEUED_FILES * 2 {
            tar.extend(entry("taken", b"x", b'0'));
        }
        assert!(matches!(
            untar(&mut tar.as_slice(), dir.path()),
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
        for (first, last) in [("S.rs", "\u{17f}.rs"), ("e\u{301}.rs", "\u{e9}.rs")] {
            tar.extend(entry(first, &vec![b'/'; 1 << 20], b'0'));
            tar.extend(entry(last, b"last", b'0'));
        }
        untar(&mut tar.as_slice(), dir.path()).map_err(|err| format!("{err:?}"))?;
        for last in ["\u{17f}.rs", "\u{e9}.rs"] {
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
            untar(&mut tar.as_slice(), dir.path()),
            Err(UntarError::Stream(_))
        ));
        Ok(())
    }
}
