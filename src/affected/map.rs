//! The test map: the functions of each source file and the tests that run each
//! function.
//!
//! `cargo fallow tests map` writes the map. `cargo fallow tests select` reads it
//! and compares the source of the map commit with the working tree.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fsio::{self, Mode};

const MAX_MAP_BYTES: u64 = 256 * 1024 * 1024;

/// The version of the map layout. A change of the layout changes this value.
pub const MAP_FORMAT: u32 = 1;

/// A closed range of lines, from 1.
pub type LineRange = (u32, u32);

/// One test, as nextest names it.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
pub struct TestId {
    /// The nextest binary id, for example `my-crate` or `my-crate::integration`.
    pub binary_id: String,
    /// The test name inside the binary, for example `parse::tests::empty`.
    pub name: String,
}

/// The functions of one source file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFunctions {
    /// The line range of each instrumented function, sorted.
    pub functions: Vec<LineRange>,
    /// The tests that run each function, as indexes into [`TestMap::tests`]. The
    /// list has one entry for each entry of `functions`.
    pub tests: Vec<Vec<u32>>,
}

/// The map of one commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestMap {
    /// The layout version.
    pub format: u32,
    /// The commit of the source that the map describes.
    pub commit: String,
    /// The output of `rustc -vV` for the build of the map.
    pub rustc: String,
    /// The feature flags of the build, as cargo arguments. The list is empty for
    /// the default features and for a map of an older version.
    #[serde(default)]
    pub feature_flags: Vec<String>,
    /// The package of each test binary, by binary id.
    pub packages: BTreeMap<String, String>,
    /// The tests with usable data.
    pub tests: Vec<TestId>,
    /// The tests with no usable data: a failed test, or a test whose profiles
    /// did not convert. A selection always includes them.
    pub unmapped: Vec<TestId>,
    /// The functions of each file, by the path from the workspace root.
    pub files: BTreeMap<String, FileFunctions>,
}

/// The lines of a file that a change touches in the map commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The change edits or removes the lines of the closed range.
    Lines(LineRange),
    /// The change adds lines after this line, and before the next line. Line 0
    /// means the start of the file.
    Insertion(u32),
}

/// What the map knows about some lines of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineTests {
    /// The map cannot tell which tests the change affects.
    Unknown,
    /// The change is in known functions. `tests` run one of them, and can be
    /// empty when no test runs them. `functions` holds the range of each.
    Tests {
        /// The tests, as indexes into [`TestMap::tests`].
        tests: BTreeSet<u32>,
        /// The range of each touched function.
        functions: Vec<LineRange>,
    },
}

impl TestMap {
    /// The tests that run a function that the change touches. The answer is
    /// [`LineTests::Unknown`] for these changes:
    ///
    /// - A line outside each known function: it can change a type, a constant
    ///   or an attribute, and no counter sees that.
    /// - The first line of a function: the change can rename the function, and a
    ///   renamed test has a name that the map does not know.
    /// - An insertion that no single function holds on both sides: the new lines
    ///   can be a new function, for example a new test.
    pub fn tests_on(&self, file: &str, change: Change) -> LineTests {
        let Some(found) = self.files.get(file) else {
            return LineTests::Unknown;
        };
        let touched: Vec<usize> = match change {
            Change::Insertion(after) => {
                let inside = |&(start, end): &LineRange| start <= after && after < end;
                found
                    .functions
                    .iter()
                    .enumerate()
                    .filter(|(_, range)| inside(range))
                    .map(|(index, _)| index)
                    .collect()
            }
            Change::Lines((first, last)) => {
                let touched: Vec<usize> = found
                    .functions
                    .iter()
                    .enumerate()
                    .filter(|(_, range)| range.0 <= last && first <= range.1)
                    .map(|(index, _)| index)
                    .collect();
                let renames = touched.iter().any(|&index| {
                    found
                        .functions
                        .get(index)
                        .is_some_and(|range| first <= range.0 && range.0 <= last)
                });
                if renames || !holds_each_line(found, &touched, (first, last)) {
                    return LineTests::Unknown;
                }
                touched
            }
        };
        if touched.is_empty() {
            return LineTests::Unknown;
        }
        LineTests::Tests {
            tests: touched
                .iter()
                .filter_map(|&index| found.tests.get(index))
                .flatten()
                .copied()
                .collect(),
            functions: touched
                .iter()
                .filter_map(|&index| found.functions.get(index).copied())
                .collect(),
        }
    }

    /// Reads a map file. A file of another layout version, or a file whose data
    /// does not fit together, is an error: a hole in the data must not become a
    /// smaller selection.
    pub fn read(path: &Path) -> io::Result<Self> {
        let text = fsio::read_bounded(path, MAX_MAP_BYTES)?;
        let map: Self = serde_json::from_str(&text).map_err(io::Error::other)?;
        if map.format != MAP_FORMAT {
            return Err(io::Error::other(format!(
                "the map has layout version {}, and this cargo-fallow reads version {MAP_FORMAT}",
                map.format
            )));
        }
        map.check().map_err(io::Error::other)?;
        Ok(map)
    }

    /// The first problem of the data, if any.
    fn check(&self) -> Result<(), String> {
        if !is_commit_id(&self.commit) {
            return Err(format!(
                "the map names `{}` as its commit, which is not a full commit id",
                self.commit
            ));
        }
        if !are_feature_flags(&self.feature_flags) {
            return Err(format!(
                "the map has the feature flags {:?}, and `tests map` does not write them",
                self.feature_flags
            ));
        }
        let count = self.tests.len();
        for (file, functions) in &self.files {
            if functions.functions.len() != functions.tests.len() {
                return Err(format!(
                    "the map has no test list for each function of `{file}`"
                ));
            }
            let out_of_range = functions
                .tests
                .iter()
                .flatten()
                .any(|&index| index as usize >= count);
            if out_of_range {
                return Err(format!(
                    "the map names a test that it does not list, in `{file}`"
                ));
            }
        }
        let unknown = self
            .tests
            .iter()
            .chain(&self.unmapped)
            .find(|test| !self.packages.contains_key(&test.binary_id));
        if let Some(test) = unknown {
            return Err(format!(
                "the map has no package for the binary `{}`",
                test.binary_id
            ));
        }
        Ok(())
    }

    /// Replaces the cached map, even if the cache path is a symbolic link.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        fsio::write_owned(path, &self.prepare_write(path)?, Mode::Keep)
    }

    /// Writes the copy for `--out` through any symbolic link at the path.
    pub fn write_out(&self, path: &Path) -> io::Result<()> {
        fsio::write_atomic(path, &self.prepare_write(path)?)
    }

    fn prepare_write(&self, path: &Path) -> io::Result<Vec<u8>> {
        let folder = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(folder)?;
        Ok(serde_json::to_vec(self)?)
    }
}

/// True when the functions hold each line of the closed range.
fn holds_each_line(found: &FileFunctions, touched: &[usize], (first, last): LineRange) -> bool {
    let mut ranges: Vec<LineRange> = touched
        .iter()
        .filter_map(|&index| found.functions.get(index).copied())
        .collect();
    ranges.sort_unstable();
    let mut next = u64::from(first);
    for (start, end) in ranges {
        if u64::from(start) > next {
            return false;
        }
        next = next.max(u64::from(end) + 1);
    }
    next > u64::from(last)
}

/// True for a full git object id: 40 or 64 hex digits. A map file can come
/// from another machine, so its commit must not reach git as a flag.
pub fn is_commit_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// True when the list holds only feature flags in the form that `tests map`
/// writes. The `run:` line repeats them, so a map must not add another flag or a
/// second line to it.
fn are_feature_flags(flags: &[String]) -> bool {
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        let known = match flag.as_str() {
            "--all-features" | "--no-default-features" => true,
            "--features" => flags.next().is_some_and(|value| {
                !value.starts_with('-') && !value.chars().any(char::is_control)
            }),
            _ => false,
        };
        if !known {
            return false;
        }
    }
    true
}

/// The path of the cached map of `commit` in the map folder.
pub fn cached_path(folder: &Path, commit: &str) -> PathBuf {
    folder.join(format!("map-{commit}.json"))
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

    fn map() -> TestMap {
        let mut files = BTreeMap::new();
        files.insert(
            "src/lib.rs".to_owned(),
            FileFunctions {
                functions: vec![(1, 5), (3, 4), (10, 20)],
                tests: vec![vec![0], vec![1], vec![]],
            },
        );
        let test = |name: &str| TestId {
            binary_id: "core".to_owned(),
            name: name.to_owned(),
        };
        TestMap {
            format: MAP_FORMAT,
            commit: COMMIT.to_owned(),
            packages: BTreeMap::from([("core".to_owned(), "core".to_owned())]),
            tests: vec![test("a"), test("b")],
            files,
            ..TestMap::default()
        }
    }

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_map_whose_commit_is_not_a_commit_id_does_not_load() {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let path = folder.path().join("map.json");
        let bad = TestMap {
            commit: "--output=/tmp/x".to_owned(),
            ..map()
        };
        fs::write(
            &path,
            serde_json::to_string(&bad).expect("the map serializes"),
        )
        .expect("write the map");
        assert!(TestMap::read(&path).is_err());
        assert!(is_commit_id(COMMIT));
        assert!(!is_commit_id("HEAD"));
    }

    #[test]
    fn a_map_loads_only_with_the_feature_flags_that_tests_map_writes() {
        let check = |flags: &[&str]| {
            let feature_flags = flags.iter().map(|&flag| flag.to_owned()).collect();
            TestMap {
                feature_flags,
                ..map()
            }
            .check()
        };
        let build = ["--features", "a b", "--features", "", "--all-features"];
        assert_eq!(check(&build), Ok(()));
        assert_eq!(check(&["--no-default-features"]), Ok(()));
        let bad: [&[&str]; 5] = [
            &["--config", "a"],
            &["--features"],
            &["--features", "--config"],
            &["--features", "a\nb"],
            &["a"],
        ];
        for flags in bad {
            assert!(check(flags).is_err(), "{flags:?}");
        }
    }

    fn tests(list: &[u32]) -> BTreeSet<u32> {
        list.iter().copied().collect()
    }

    fn run(map: &TestMap, change: Change) -> Option<BTreeSet<u32>> {
        match map.tests_on("src/lib.rs", change) {
            LineTests::Tests { tests, .. } => Some(tests),
            LineTests::Unknown => None,
        }
    }

    #[test]
    fn a_line_in_nested_functions_selects_the_tests_of_each() {
        assert_eq!(run(&map(), Change::Lines((4, 4))), Some(tests(&[0, 1])));
    }

    #[test]
    fn a_function_that_no_test_runs_selects_no_test() {
        assert_eq!(run(&map(), Change::Lines((12, 14))), Some(tests(&[])));
    }

    #[test]
    fn a_change_to_the_first_line_of_a_function_is_unknown() {
        // Line 10 is the signature of the function at lines 10-20.
        assert_eq!(run(&map(), Change::Lines((10, 10))), None);
        // Line 3 is the first line of the nested function at lines 3-4.
        assert_eq!(run(&map(), Change::Lines((3, 3))), None);
    }

    #[test]
    fn an_insertion_inside_one_function_selects_its_tests() {
        assert_eq!(run(&map(), Change::Insertion(11)), Some(tests(&[])));
        assert_eq!(run(&map(), Change::Insertion(1)), Some(tests(&[0])));
    }

    #[test]
    fn an_insertion_between_two_functions_is_unknown() {
        // Lines 5 and 6 are in no function. With adjacent functions at 1-5 and
        // 6-9, each side is known, but the new lines can be a new test.
        let mut adjacent = map();
        adjacent.files.insert(
            "src/lib.rs".to_owned(),
            FileFunctions {
                functions: vec![(1, 5), (6, 9)],
                tests: vec![vec![0], vec![1]],
            },
        );
        assert_eq!(run(&adjacent, Change::Insertion(5)), None);
        assert_eq!(run(&map(), Change::Insertion(5)), None);
        assert_eq!(run(&map(), Change::Insertion(0)), None);
    }

    #[test]
    fn a_range_with_a_line_outside_each_function_is_unknown() {
        assert_eq!(run(&map(), Change::Lines((5, 6))), None);
        assert_eq!(
            map().tests_on("src/other.rs", Change::Lines((1, 1))),
            LineTests::Unknown
        );
    }

    #[test]
    fn a_map_with_a_hole_in_its_data_does_not_load() {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let path = folder.path().join("map.json");
        let mut short = map();
        if let Some(file) = short.files.get_mut("src/lib.rs") {
            file.tests.pop();
        }
        let mut beyond = map();
        if let Some(file) = beyond.files.get_mut("src/lib.rs") {
            file.tests[0] = vec![9];
        }
        for bad in [short, beyond] {
            fs::write(
                &path,
                serde_json::to_string(&bad).expect("the map serializes"),
            )
            .expect("write the map");
            assert!(TestMap::read(&path).is_err());
        }
    }

    /// Unix only: the test needs a symlink and a file mode.
    #[test]
    #[cfg(unix)]
    fn an_out_map_keeps_the_mode_and_the_link() -> io::Result<()> {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let folder = tempfile::tempdir()?;
        let target = folder.path().join("map.json");
        fs::write(&target, b"old")?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640))?;
        map().write_out(&target)?;
        assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o640);
        assert_eq!(TestMap::read(&target)?, map());

        let link = folder.path().join("out.json");
        symlink(&target, &link)?;
        fs::write(&target, b"old")?;
        map().write_out(&link)?;
        assert_eq!(fs::read_link(link)?, target);
        assert_eq!(TestMap::read(&target)?, map());
        assert_eq!(fs::read_dir(folder.path())?.count(), 2);
        Ok(())
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[test]
    #[cfg(unix)]
    fn a_cached_map_replaces_a_link() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = cached_path(folder.path(), COMMIT);
        let target = folder.path().join("target");
        fs::write(&target, b"keep")?;
        std::os::unix::fs::symlink(&target, &path)?;

        map().write(&path)?;
        assert!(fs::symlink_metadata(&path)?.is_file());
        assert_eq!(fs::read(target)?, b"keep");
        assert_eq!(TestMap::read(&path)?, map());
        assert_eq!(fs::read_dir(folder.path())?.count(), 2);
        Ok(())
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[test]
    #[cfg(unix)]
    fn a_planted_link_at_the_partial_name_is_not_followed() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("map.json");
        let victim = folder.path().join("victim");
        fs::write(&victim, "keep")?;
        let partial = path.with_extension(format!("json.{}.partial", std::process::id()));
        std::os::unix::fs::symlink(&victim, partial)?;
        map().write(&path)?;
        assert_eq!(fs::read(&victim)?, b"keep");
        assert_eq!(TestMap::read(&path)?, map());
        Ok(())
    }

    #[test]
    fn a_map_of_another_layout_does_not_load() {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let path = folder.path().join("map.json");
        let old = TestMap {
            format: MAP_FORMAT + 1,
            commit: COMMIT.to_owned(),
            ..TestMap::default()
        };
        fs::write(
            &path,
            serde_json::to_string(&old).expect("the map serializes"),
        )
        .expect("write the old map");
        assert!(TestMap::read(&path).is_err());
        map().write(&path).expect("write the map");
        assert_eq!(
            fs::read_dir(folder.path())
                .expect("read the folder")
                .count(),
            1
        );
        assert_eq!(TestMap::read(&path).expect("read the map"), map());
    }
}
