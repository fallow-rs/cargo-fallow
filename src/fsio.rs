//! Bounded reads and atomic writes. The writer creates a temporary file in
//! the same folder as the target and renames it.
//!
//! A stop of the process between the two steps leaves the old file. The
//! module does not call `fsync`, so it gives no promise for a loss of power.
//! A stop can leave a `.cargo-fallow-*.tmp` file next to the target.

use std::fs;
use std::io::{self, Read, Write as _};
use std::path::{Component, Path, PathBuf};

/// The canonical form of `path`, in a form that other programs read.
///
/// On Windows, [`Path::canonicalize`] gives a path that starts with `\\?\`. Git
/// refuses that form, and the LLVM tools do not match it with the paths in the
/// coverage data. So the result has no such prefix when the plain path names the
/// same file. A long path and a reserved name need the prefix and keep it.
pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    let full = path.canonicalize()?;
    #[cfg(windows)]
    if let Some(plain) = full.to_str().and_then(|text| text.strip_prefix(r"\\?\"))
        && Path::new(plain)
            .canonicalize()
            .is_ok_and(|same| same == full)
    {
        return Ok(PathBuf::from(plain));
    }
    Ok(full)
}

/// The absolute form of `path` without `.`, `..` and links, also when the last
/// parts of the path do not exist. A link with no target has an unknown place,
/// so the result is `None`.
pub fn resolve(path: &Path) -> Option<PathBuf> {
    if let Ok(real) = canonical(path) {
        return Some(real);
    }
    let mut resolved = PathBuf::new();
    for part in std::path::absolute(path).ok()?.components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            _ => resolved.push(part),
        }
        if let Ok(real) = canonical(&resolved) {
            resolved = real;
        } else if resolved.is_symlink() {
            return None;
        }
    }
    Some(resolved)
}

/// Reads a regular UTF-8 file of at most `limit` bytes.
pub fn read_bounded(path: &Path, limit: u64) -> io::Result<String> {
    let mut options = fs::File::options();
    options.read(true);
    // A FIFO can wait for a writer before we can check the file type.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|err| open_error(path, err))?;
    let meta = file.metadata()?;
    check_regular_file(&meta)?;
    let too_large = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the file is larger than {limit} bytes. Use a smaller file."),
        )
    };
    if meta.len() > limit {
        return Err(too_large());
    }
    // A file can grow after the metadata check.
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    String::from_utf8(bytes).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the file is not valid UTF-8: {}", err.utf8_error()),
        )
    })
}

/// Checks the file type for the reader and the configuration check in `doctor`.
pub fn check_regular_file(meta: &fs::Metadata) -> io::Result<()> {
    if meta.is_file() {
        Ok(())
    } else if meta.is_dir() {
        Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            "path is a directory",
        ))
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file. Save the input to a file first.",
        ))
    }
}

fn open_error(path: &Path, err: io::Error) -> io::Error {
    // Unix can refuse to open a socket, and Windows can refuse a directory.
    // Only a failed open uses the path to explain the error. No read follows.
    path.metadata()
        .ok()
        .and_then(|meta| check_regular_file(&meta).err())
        .unwrap_or(err)
}

/// The mode of a file of the tool after the write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The mode of the old file. A new file gets the mode of a plain create.
    Keep,
    /// An executable script: `0o755` on Unix.
    Executable,
}

/// What the write does with a symbolic link at the path.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    /// The bytes go through the link, so the link stays.
    Follow,
    /// The rename goes over the link, so the link goes and its target does
    /// not change.
    Replace,
}

/// Replaces a file of the user with `bytes`: a manifest, a baseline, a
/// snapshot. The folder of `path` must exist.
///
/// The old file keeps its mode. A new file gets the mode of a plain create.
/// A symbolic link stays: the bytes go through the link. A file that is not
/// regular, such as `/dev/stdout`, also gets a plain write, because a rename
/// would put a regular file in its place.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace(path, bytes, Link::Follow, Mode::Keep)
}

/// Replaces a file that the tool owns with `bytes`: a generated script, a
/// hook configuration, the gate report. The folder of `path` must exist.
///
/// A symbolic link at the path goes, and its target does not change.
pub fn write_owned(path: &Path, bytes: &[u8], mode: Mode) -> io::Result<()> {
    replace(path, bytes, Link::Replace, mode)
}

fn replace(path: &Path, bytes: &[u8], link: Link, mode: Mode) -> io::Result<()> {
    let old = fs::symlink_metadata(path).ok();
    if in_place(old.as_ref(), link) {
        return fs::write(path, bytes);
    }
    // The mode of a link is not the mode of a file.
    let old = old.filter(fs::Metadata::is_file);
    let mut file = temporary(path, mode == Mode::Keep && old.is_none())?;
    file.write_all(bytes)?;
    match (mode, old) {
        (Mode::Executable, _) => set_executable(file.as_file())?,
        (Mode::Keep, Some(old)) => file.as_file().set_permissions(old.permissions())?,
        (Mode::Keep, None) => {}
    }
    file.persist(path).map(drop).map_err(|err| err.error)
}

/// True when the write must go to the file in place. Only a regular file or
/// a missing path gets the rename.
fn in_place(old: Option<&fs::Metadata>, link: Link) -> bool {
    link == Link::Follow && old.is_some_and(|old| !old.is_file())
}

/// A new temporary file in the folder of `path`. Only the owner can read it,
/// so the bytes of a private file stay private during the write. With
/// `plain_mode` it gets the mode of a plain create, for a path with no old file.
fn temporary(path: &Path, plain_mode: bool) -> io::Result<tempfile::NamedTempFile> {
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".cargo-fallow-").suffix(".tmp");
    #[cfg(unix)]
    if plain_mode {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    #[cfg(not(unix))]
    let _ = plain_mode;
    builder.tempfile_in(folder).map_err(strip_temp_path)
}

/// Drops the temporary path that `tempfile` attaches to an error, so caller
/// messages stay deterministic and never print a random absolute path.
fn strip_temp_path(err: io::Error) -> io::Error {
    let text = err.to_string();
    match text.split_once(" at path ") {
        Some((message, _)) => io::Error::new(err.kind(), message.to_owned()),
        None => err,
    }
}

#[cfg(unix)]
fn set_executable(file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    file.set_permissions(fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the Unix form of the function can fail"
)]
const fn set_executable(_file: &fs::File) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

    #[test]
    fn read_bounded_refuses_a_directory() {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        let dir_err = read_bounded(dir.path(), 64).expect_err("directory is refused");
        assert_eq!(dir_err.kind(), io::ErrorKind::IsADirectory);
        assert_eq!(dir_err.to_string(), "path is a directory");
    }

    #[test]
    fn read_bounded_accepts_the_limit_and_refuses_one_byte_more() {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        let large = dir.path().join("large.json");
        fs::write(&large, [b' '; 64]).expect("write at the limit");
        assert_eq!(
            read_bounded(&large, 64).expect("read at the limit"),
            " ".repeat(64)
        );
        fs::write(&large, [b' '; 65]).expect("write large file");
        let size_err = read_bounded(&large, 64).expect_err("oversized file is refused");
        assert_eq!(size_err.kind(), io::ErrorKind::InvalidData);
        assert!(
            size_err.to_string().contains("larger than 64 bytes"),
            "{size_err}"
        );
    }

    #[test]
    fn read_bounded_refuses_invalid_utf8_and_missing_files() {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        let bad_utf8 = dir.path().join("bad.json");
        fs::write(&bad_utf8, [0xff, 0xfe]).expect("write invalid utf8");
        let utf8_err = read_bounded(&bad_utf8, 64).expect_err("invalid utf8 is refused");
        assert_eq!(utf8_err.kind(), io::ErrorKind::InvalidData);
        assert!(utf8_err.to_string().contains("UTF-8"), "{utf8_err}");

        let missing = dir.path().join("missing.json");
        let err = read_bounded(&missing, 64).expect_err("missing file");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    /// Unix only: Windows has no `/dev/zero`.
    #[test]
    #[cfg(unix)]
    fn a_device_is_refused() {
        let err = read_bounded(Path::new("/dev/zero"), 64).expect_err("refuse a device");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("not a regular file"), "{err}");
    }

    #[test]
    fn open_error_identifies_directories_and_preserves_other_errors() {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        let denied = io::ErrorKind::PermissionDenied;
        assert_eq!(
            open_error(dir.path(), denied.into()).kind(),
            io::ErrorKind::IsADirectory
        );

        let file = dir.path().join("report.json");
        fs::write(&file, "{}").expect("write report file");
        assert_eq!(open_error(&file, denied.into()).kind(), denied);

        let missing = dir.path().join("missing.json");
        let not_found = io::ErrorKind::NotFound;
        assert_eq!(open_error(&missing, not_found.into()).kind(), not_found);
    }

    #[test]
    fn a_new_file_and_an_old_file_get_the_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("target.txt");

        write_atomic(&path, b"first").expect("write missing");
        assert_eq!(fs::read(&path).expect("read first"), b"first");

        write_atomic(&path, b"second").expect("write existing");
        assert_eq!(fs::read(&path).expect("read second"), b"second");

        let count = fs::read_dir(dir.path()).expect("read dir").count();
        assert_eq!(count, 1);

        let missing = dir.path().join("no-such-dir").join("target.txt");
        let err = write_atomic(&missing, b"x").expect_err("missing folder");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!err.to_string().contains(".cargo-fallow-"), "{err}");
    }

    /// Unix only: Windows has no file mode.
    #[cfg(unix)]
    #[test]
    fn the_old_mode_stays_and_a_new_file_gets_the_plain_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let existing = dir.path().join("existing.txt");
        fs::write(&existing, b"old").expect("seed");
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o640)).expect("chmod");

        write_atomic(&existing, b"new").expect("replace");
        let mode = fs::metadata(&existing).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);

        let plain_ref = dir.path().join("plain.txt");
        fs::write(&plain_ref, b"ref").expect("plain write");
        let plain_mode = fs::metadata(&plain_ref).expect("meta").permissions().mode() & 0o777;

        let created = dir.path().join("created.txt");
        write_atomic(&created, b"fresh").expect("create");
        let created_mode = fs::metadata(&created).expect("meta").permissions().mode() & 0o777;
        assert_eq!(created_mode, plain_mode);

        let temp = temporary(&existing, false).expect("temp file");
        let temp_mode = temp
            .as_file()
            .metadata()
            .expect("temp meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(temp_mode, 0o600);
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn a_link_stays_and_its_target_gets_the_bytes() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        fs::write(&target, b"before").expect("seed");
        symlink(&target, &link).expect("symlink");

        write_atomic(&link, b"after").expect("write through link");
        let link_meta = fs::symlink_metadata(&link).expect("link meta");
        assert!(link_meta.file_type().is_symlink());
        assert_eq!(fs::read(&target).expect("read target"), b"after");
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn only_a_regular_file_gets_the_rename() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let regular = dir.path().join("regular.txt");
        let link = dir.path().join("link.txt");
        fs::write(&regular, b"x").expect("seed");
        symlink(&regular, &link).expect("symlink");

        let dev_null = fs::symlink_metadata("/dev/null").expect("dev null meta");
        let link_meta = fs::symlink_metadata(&link).expect("link meta");
        let regular_meta = fs::symlink_metadata(&regular).expect("regular meta");

        assert!(in_place(Some(&dev_null), Link::Follow));
        assert!(in_place(Some(&link_meta), Link::Follow));
        assert!(!in_place(Some(&regular_meta), Link::Follow));
        assert!(!in_place(None, Link::Follow));
        assert!(!in_place(Some(&link_meta), Link::Replace));
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn an_owned_file_takes_the_place_of_a_link() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        fs::write(&target, b"keep").expect("seed");
        symlink(&target, &link).expect("symlink");

        write_owned(&link, b"owned", Mode::Keep).expect("replace link");
        let link_meta = fs::symlink_metadata(&link).expect("link meta");
        assert!(link_meta.is_file());
        assert_eq!(fs::read(&link).expect("read owned"), b"owned");
        assert_eq!(fs::read(&target).expect("read target"), b"keep");
    }

    /// Unix only: Windows has no file mode.
    #[cfg(unix)]
    #[test]
    fn an_owned_script_gets_the_mode_755() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("gate.sh");

        write_owned(&script, b"#!/bin/sh\n", Mode::Executable).expect("write script");
        let mode = fs::metadata(&script).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }
}
