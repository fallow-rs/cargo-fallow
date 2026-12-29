//! The files of a workspace that can change the result of an analysis, and
//! the difference between two reads of them.
//!
//! The list has each file that git does not ignore, not the Rust files only:
//! a manifest, a baseline, a build script input and a script that names a
//! Cargo feature also change the findings.

use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cargo_metadata::camino::Utf8PathBuf;
use serde::Deserialize;
use xxhash_rust::xxh3::Xxh3;

use super::glob::Glob;
use crate::error::{CliError, ErrorCode};
use crate::fsio;
use crate::structure::config;
use crate::workspace::{self, Workspace};
use platform::{OwnOutput, change_time, last_change};

/// The name of a manifest.
const MANIFEST: &str = "Cargo.toml";

/// The name of the lock file.
const LOCK_FILE: &str = "Cargo.lock";

/// The key of the configuration table.
const KEY: &str = "watch";

/// A file that changed less than this time before the read gets a new hash in
/// the next read. A second write in the same tick of the file clock can keep
/// the time and the length.
const SETTLED: Duration = Duration::from_secs(2);

/// The clock of a file system can be this much behind the system clock.
const CLOCK_TICK: Duration = Duration::from_millis(20);

/// The most loads of a workspace whose manifest changes again and again.
const MOST_LOADS: u32 = 5;

/// Folders that a walk without git leaves out, next to the target folder and
/// each folder with a dot in front.
const SKIPPED_FOLDER: &str = "node_modules";

/// The one folder with a dot in front that holds an input.
const CARGO_FOLDER: &str = ".cargo";

/// The `[workspace.metadata.fallow.watch]` table.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Table {
    ignore: Vec<String>,
}

/// Reads the ignore patterns of the workspace.
pub fn ignore_patterns(workspace: &Workspace) -> Result<Vec<Glob>, CliError> {
    config::section::<Table>(workspace, KEY)?
        .ignore
        .iter()
        .map(|pattern| Glob::new(pattern))
        .collect::<Result<_, _>>()
        .map_err(|message| {
            CliError::new(
                ErrorCode::InvalidConfig,
                format!("`ignore` in `[workspace.metadata.fallow.{KEY}]` is not valid: {message}"),
            )
            .with_help("Correct the table in the root Cargo.toml.")
        })
}

/// The state of one file.
#[derive(Debug, Clone, Copy)]
struct Stamp {
    modified: Option<SystemTime>,
    /// The time of the last change of the file entry, in seconds and
    /// nanoseconds. A program can set `modified` back, for example `cp -p`.
    /// The standard library does not have this time on Windows, so such a
    /// change with an equal length does not show there.
    changed: (i64, i64),
    length: u64,
    /// The hash of the text. A touch keeps it, and so does `cargo metadata`
    /// when it writes `Cargo.lock` and the run puts the old bytes back.
    hash: u128,
    /// True when an equal time and length prove that the text is the same.
    settled: bool,
}

/// The state of each input at one moment, keyed by path.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    files: BTreeMap<String, Stamp>,
}

impl Snapshot {
    /// The paths whose text differs, in order, also new and removed files.
    pub fn changes(&self, after: &Self) -> Vec<String> {
        differences(&self.files, &after.files, |stamp| stamp.hash)
    }

    /// The paths of the files.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// True when the file has a text with this hash. `None` when the file is
    /// not in the list.
    pub fn has_text(&self, path: &str, hash: u128) -> Option<bool> {
        self.files.get(path).map(|stamp| stamp.hash == hash)
    }

    /// The time of the last write of a file that Cargo reads.
    fn last_setting_change(&self) -> Option<SystemTime> {
        self.files
            .iter()
            .filter(|(path, _)| is_cargo_setting(path))
            .filter_map(|(_, stamp)| last_change(stamp.modified, stamp.changed))
            .max()
    }
}

/// The keys whose value differs in `part`, in order.
fn differences<V, T: PartialEq>(
    before: &BTreeMap<String, V>,
    after: &BTreeMap<String, V>,
    part: impl Fn(&V) -> T,
) -> Vec<String> {
    let mut paths: Vec<String> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path).map(&part) != after.get(*path).map(&part))
        .cloned()
        .collect();
    paths.sort_unstable();
    paths.dedup();
    paths
}

/// True for a file that Cargo can read to find the workspace: a manifest, or a
/// configuration file, which can include other TOML files. After a change of
/// it, the workspace needs a new load.
pub fn is_cargo_setting(path: &str) -> bool {
    let path = Path::new(path);
    path.extension()
        .is_some_and(|extension| extension == "toml")
        || path.ends_with(".cargo/config")
}

/// Finds the inputs of one workspace.
#[derive(Debug)]
pub struct Inputs {
    /// The absolute workspace root.
    pub root: PathBuf,
    target_dir: PathBuf,
    ignore: Vec<Glob>,
    /// Files that the options name, relative to the root when they are inside
    /// it. They count also when git ignores them.
    named: Vec<String>,
}

impl Inputs {
    /// Loads the inputs and reads their state. The configuration comes from
    /// Cargo, so a save of its files between the two steps needs a new load. The limit is for a clock that is not that of the file system.
    pub fn open(
        manifest_path: Option<&Path>,
        cargo_flags: &[String],
        named: &[PathBuf],
        before: &Snapshot,
    ) -> Result<(Self, Snapshot), CliError> {
        let mut tries = 1;
        loop {
            let start = SystemTime::now();
            let inputs = Self::load(manifest_path, cargo_flags, named)?;
            let snapshot = inputs.read(before);
            let is_old = snapshot
                .last_setting_change()
                .is_none_or(|time| time + CLOCK_TICK < start);
            if is_old || tries == MOST_LOADS {
                return Ok((inputs, snapshot));
            }
            tries += 1;
        }
    }

    /// Loads the workspace and its ignore patterns.
    fn load(
        manifest_path: Option<&Path>,
        cargo_flags: &[String],
        named: &[PathBuf],
    ) -> Result<Self, CliError> {
        let workspace = workspace::load(manifest_path, cargo_flags)?;
        let root = workspace.root.clone().into_std_path_buf();
        let mut named: Vec<String> = named
            .iter()
            .filter_map(|path| {
                let path = Utf8PathBuf::from_path_buf(std::path::absolute(path).ok()?).ok()?;
                Some(workspace::relative_path(&workspace.root, &path))
            })
            .collect();
        named.extend([MANIFEST.to_owned(), LOCK_FILE.to_owned()]);
        // A new manifest above the root can make this workspace a part of
        // another one.
        let above = workspace.root.ancestors().skip(1);
        named.extend(
            above.map(|folder| workspace::relative_path(&workspace.root, &folder.join(MANIFEST))),
        );
        Ok(Self {
            ignore: ignore_patterns(&workspace)?,
            root,
            target_dir: workspace::target_dir(
                workspace.root.as_std_path(),
                workspace.target_dir.as_std_path(),
            ),
            named,
        })
    }

    /// Reads the state of each input. `before` saves the read of a file whose
    /// time and length are the same.
    pub fn read(&self, before: &Snapshot) -> Snapshot {
        let mut paths = Vec::new();
        self.list("", &mut paths);
        paths.retain(|path| !self.excludes(path));
        paths.extend(self.named.iter().cloned());
        let now = SystemTime::now();
        let own = OwnOutput::new();
        let files = paths
            .into_iter()
            .filter_map(|path| {
                let known = before.files.get(&path);
                let stamp = stamp(&self.root.join(&path), known, now, &own)?;
                Some((path, stamp))
            })
            .collect();
        Snapshot { files }
    }

    /// True when the last run found the same workspace. A configuration outside
    /// the root can also give it other folders.
    pub fn fit_the_run(&self) -> bool {
        workspace::loaded()
            .is_none_or(|loaded| *loaded.root == *self.root && loaded.target_dir == self.target_dir)
    }

    /// The paths that a program wrote during a run, in order. `before` is the
    /// read before the run, and `texts` are the texts that the run read. An
    /// edit and its undo leave no other trace, and the run can have used the
    /// state between them.
    pub fn written_in_run(&self, before: &Snapshot, texts: &[(String, u128)]) -> Vec<String> {
        let after = self.read(before);
        let mut paths = differences(&before.files, &after.files, |stamp| {
            (stamp.hash, stamp.length, stamp.modified, stamp.changed)
        });
        // Cargo itself writes `Cargo.lock` in a run, and the run restores it.
        let real = |path: &str| fsio::canonical(&self.root.join(path)).ok();
        let lock = real(LOCK_FILE);
        paths.retain(|path| path != LOCK_FILE && (lock.is_none() || real(path) != lock));
        for (path, hash) in texts {
            let missed = before
                .has_text(path, *hash)
                .map_or_else(|| !self.root.join(path).exists(), |has_text| !has_text);
            if missed {
                paths.push(path.clone());
            }
        }
        paths.sort_unstable();
        paths.dedup();
        paths
    }

    /// True for a path that never starts a run.
    fn excludes(&self, path: &str) -> bool {
        self.ignore.iter().any(|glob| glob.covers(path))
            // A target folder above the root does not make the sources output.
            || (!self.root.starts_with(&self.target_dir)
                && self.root.join(path).starts_with(&self.target_dir))
    }

    /// Adds the files under `prefix` that git tracks or does not ignore, also
    /// in a submodule and in another repository inside the folder. Without an
    /// answer from git, it adds the files of a walk.
    fn list(&self, prefix: &str, out: &mut Vec<String>) {
        let folder = self.root.join(prefix);
        let listed = crate::diff::git(
            &folder,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        );
        let listed = match listed {
            Ok(listed) if !listed.is_empty() || !is_in_ignored_folder(&folder) => listed,
            _ => return self.walk(&folder, prefix, out),
        };
        for name in listed.split(|byte| *byte == 0) {
            let Some(name) = std::str::from_utf8(name)
                .ok()
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            let path = format!("{prefix}{}", name.trim_end_matches('/'));
            // Git lists another repository as one entry.
            // A link can lead out of the workspace.
            let full = self.root.join(&path);
            if full.join(".git").exists() && !full.is_symlink() {
                if !self.excludes(&path) {
                    self.list(&format!("{path}/"), out);
                }
            } else {
                out.push(path);
            }
        }
    }

    /// Adds the files under `folder`. `prefix` is its relative path with a `/`
    /// at the end.
    fn walk(&self, folder: &Path, prefix: &str, out: &mut Vec<String>) {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let (Ok(kind), Some(name)) = (
                entry.file_type(),
                entry.file_name().to_str().map(str::to_owned),
            ) else {
                continue;
            };
            let path = format!("{prefix}{name}");
            if !kind.is_dir() {
                out.push(path);
            } else if (!name.starts_with('.') || name == CARGO_FOLDER)
                && name != SKIPPED_FOLDER
                && entry.path() != self.target_dir
            {
                self.walk(&entry.path(), &format!("{path}/"), out);
            }
        }
    }
}

/// True when the repository around `root` ignores it. Git then lists no file,
/// the same as for a workspace whose own rules ignore each file.
fn is_in_ignored_folder(root: &Path) -> bool {
    let (Some(parent), Some(name)) = (
        root.parent(),
        root.file_name().and_then(|name| name.to_str()),
    ) else {
        return false;
    };
    !root.join(".git").exists()
        && crate::diff::git(parent, &["check-ignore", "-q", "--", name]).is_ok()
}

#[cfg(unix)]
mod platform {
    use std::fs::{File, Metadata};
    use std::io;
    use std::os::fd::AsFd as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    /// The files that stdout and stderr of this process write to, as the
    /// device and the number of each file. A report in the workspace would
    /// otherwise start the next run.
    pub(super) struct OwnOutput(Vec<(u64, u64)>);

    impl OwnOutput {
        pub(super) fn new() -> Self {
            let handles = [
                io::stdout().as_fd().try_clone_to_owned(),
                io::stderr().as_fd().try_clone_to_owned(),
            ];
            Self(
                handles
                    .into_iter()
                    .filter_map(|handle| File::from(handle.ok()?).metadata().ok())
                    .map(|meta| (meta.dev(), meta.ino()))
                    .collect(),
            )
        }

        pub(super) fn has(&self, meta: &Metadata) -> bool {
            self.0.contains(&(meta.dev(), meta.ino()))
        }
    }

    /// The time in seconds and nanoseconds.
    pub(super) fn change_time(meta: &Metadata) -> (i64, i64) {
        (meta.ctime(), meta.ctime_nsec())
    }

    /// The time of the last change, also when a program set `modified` back.
    pub(super) fn last_change(
        _: Option<SystemTime>,
        (seconds, nanos): (i64, i64),
    ) -> Option<SystemTime> {
        let seconds = u64::try_from(seconds).ok()?;
        let nanos = u32::try_from(nanos).ok()?;
        UNIX_EPOCH.checked_add(Duration::new(seconds, nanos))
    }
}

/// The standard library has neither value here.
#[cfg(not(unix))]
mod platform {
    use std::fs::Metadata;
    use std::time::SystemTime;

    pub(super) struct OwnOutput;

    impl OwnOutput {
        pub(super) const fn new() -> Self {
            Self
        }

        #[expect(clippy::unused_self, reason = "the other platform has a list")]
        pub(super) const fn has(&self, _: &Metadata) -> bool {
            false
        }
    }

    pub(super) const fn change_time(_: &Metadata) -> (i64, i64) {
        (0, 0)
    }

    pub(super) const fn last_change(
        modified: Option<SystemTime>,
        _: (i64, i64),
    ) -> Option<SystemTime> {
        modified
    }
}

/// The state of one file. A missing file, a folder and a file of `own` have
/// none.
fn stamp(path: &Path, before: Option<&Stamp>, now: SystemTime, own: &OwnOutput) -> Option<Stamp> {
    let meta = fs::metadata(path).ok().filter(Metadata::is_file)?;
    if own.has(&meta) {
        return None;
    }
    let changed = change_time(&meta);
    let modified = meta.modified().ok();
    let length = meta.len();
    let known = before
        .filter(|old| {
            old.settled && (old.length, old.modified, old.changed) == (length, modified, changed)
        })
        .map(|old| old.hash);
    let settled = modified
        .and_then(|time| now.duration_since(time).ok())
        .is_some_and(|age| age >= SETTLED);
    Some(Stamp {
        modified,
        changed,
        length,
        hash: match known {
            Some(hash) => hash,
            None => hash(path).ok()?,
        },
        settled,
    })
}

fn hash(path: &Path) -> io::Result<u128> {
    let mut file = File::open(path)?;
    let mut hasher = Xxh3::new();
    let mut buffer = vec![0; 64 << 10];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hasher.digest128());
        }
        hasher.update(&buffer[..read]);
    }
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup fails"
)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
        fs::write(full, text).expect("write a file");
    }

    #[test]
    fn a_walk_without_git_skips_the_target_folder_and_hidden_folders() {
        let dir = tempfile::tempdir().expect("a folder");
        let root = dir.path();
        for path in [
            "Cargo.toml",
            "src/lib.rs",
            "skip/a.rs",
            "out/debug/b.rs",
            ".hidden/c.rs",
            ".cargo/config.toml",
            "node_modules/d.rs",
        ] {
            write(root, path, "one");
        }
        let inputs = Inputs {
            root: root.to_path_buf(),
            target_dir: root.join("out"),
            ignore: vec![Glob::new("skip/**").expect("a pattern")],
            named: vec!["out/baseline.json".to_owned()],
        };
        let before = inputs.read(&Snapshot::default());
        assert_eq!(
            before.files.keys().collect::<Vec<_>>(),
            [".cargo/config.toml", "Cargo.toml", "src/lib.rs"]
        );
        // A run that read another text needs a new run, also after an undo.
        let hash = xxhash_rust::xxh3::xxh3_128;
        let read = |text: &[u8]| [("src/lib.rs".to_owned(), hash(text))];
        assert!(inputs.written_in_run(&before, &read(b"one")).is_empty());
        assert_eq!(
            inputs.written_in_run(&before, &read(b"two")),
            ["src/lib.rs"]
        );
        // The same text is no change, and the same length is no proof.
        write(root, "Cargo.toml", "one");
        write(root, "src/lib.rs", "two");
        write(root, "skip/a.rs", "two");
        write(root, "out/baseline.json", "new");
        let after = inputs.read(&before);
        assert_eq!(before.changes(&after), ["out/baseline.json", "src/lib.rs"]);
        assert!(after.changes(&after).is_empty());
    }
}
