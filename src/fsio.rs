//! The one way to replace a file: a temporary file in the same folder, then
//! a rename.
//!
//! A stop of the process between the two steps leaves the old file. The
//! module does not call `fsync`, so it gives no promise for a loss of power.
//! A stop can leave a `.cargo-fallow-*.tmp` file next to the target.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

/// Replaces a file of the user with `bytes`: a manifest, a baseline, a
/// snapshot. The folder of `path` must exist.
///
/// The old file keeps its mode. A new file gets the mode of a plain create.
/// A symbolic link stays: the bytes go through the link. A file that is not
/// regular, such as `/dev/stdout`, also gets a plain write, because a rename
/// would put a regular file in its place.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let old = fs::symlink_metadata(path).ok();
    if in_place(old.as_ref()) {
        return fs::write(path, bytes);
    }
    let mut file = temporary(path, old.is_none())?;
    file.write_all(bytes)?;
    if let Some(old) = old {
        file.as_file().set_permissions(old.permissions())?;
    }
    file.persist(path).map(drop).map_err(|err| err.error)
}

/// True when the write must go to the file in place. Only a regular file or
/// a missing path gets the rename.
fn in_place(old: Option<&fs::Metadata>) -> bool {
    old.is_some_and(|old| !old.is_file())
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
    builder.tempfile_in(folder)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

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
    }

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

        assert!(in_place(Some(&dev_null)));
        assert!(in_place(Some(&link_meta)));
        assert!(!in_place(Some(&regular_meta)));
        assert!(!in_place(None));
    }
}
