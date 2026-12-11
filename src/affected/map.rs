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
    /// The change adds lines after this line, and before the next line.
    Insertion(u32),
}

impl Change {
    /// The lines that must be in a known function: the edited lines, or the
    /// line before and the line after an insertion.
    const fn bounds(self) -> LineRange {
        match self {
            Self::Lines(range) => range,
            Self::Insertion(after) => (after, after.saturating_add(1)),
        }
    }

    /// True when the change is inside the body of the function `inner`: a
    /// first or last line can hold code of the outer function too, for example
    /// the call that takes a closure.
    const fn inside(self, (start, end): LineRange) -> bool {
        match self {
            Self::Lines((first, last)) => start < first && last < end,
            Self::Insertion(after) => start <= after && after < end,
        }
    }
}

/// What the map knows about some lines of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineTests {
    /// The lines are outside each known function, so the map cannot tell which
    /// tests run them.
    Unknown,
    /// The lines are in known functions, and these tests run one of them. An
    /// empty set means that no test runs these functions.
    Tests(BTreeSet<u32>),
}

impl TestMap {
    /// The tests that run a function that the change touches. A change in the
    /// body of a nested function, for example a closure, selects only the tests
    /// of the nested function. A change that no function holds in full is
    /// [`LineTests::Unknown`]: it can change a type, a constant or an attribute,
    /// and no counter sees that.
    pub fn tests_on(&self, file: &str, change: Change) -> LineTests {
        let (first, last) = change.bounds();
        let Some(found) = self.files.get(file) else {
            return LineTests::Unknown;
        };
        let mut overlapping: Vec<(LineRange, usize)> = found
            .functions
            .iter()
            .enumerate()
            .filter(|(_, range)| range.0 <= last && first <= range.1)
            .map(|(index, &range)| (range, index))
            .collect();
        overlapping.sort_unstable();
        // The ranges must hold each line from `first` to `last`.
        let mut next = u64::from(first);
        for &((start, end), _) in &overlapping {
            if u64::from(start) > next {
                return LineTests::Unknown;
            }
            next = next.max(u64::from(end) + 1);
        }
        if next <= u64::from(last) {
            return LineTests::Unknown;
        }
        let nested_holds = |outer: LineRange| {
            overlapping.iter().any(|&(inner, _)| {
                inner != outer && outer.0 <= inner.0 && inner.1 <= outer.1 && change.inside(inner)
            })
        };
        let tests = overlapping
            .iter()
            .filter(|&&(range, _)| !nested_holds(range))
            .filter_map(|&(_, index)| found.tests.get(index))
            .flatten()
            .copied()
            .collect();
        LineTests::Tests(tests)
    }

    /// Reads a map file. A file of another layout version is an error.
    pub fn read(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        let map: Self = serde_json::from_str(&text).map_err(io::Error::other)?;
        if map.format != MAP_FORMAT {
            return Err(io::Error::other(format!(
                "the map has layout version {}, and this cargo-fallow reads version {MAP_FORMAT}",
                map.format
            )));
        }
        Ok(map)
    }

    /// Writes the map as compact JSON, through a temporary file in the same
    /// folder, so a reader never sees half a file.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        let folder = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(folder)?;
        let text = serde_json::to_string(self).map_err(io::Error::other)?;
        let partial = path.with_extension("json.partial");
        fs::write(&partial, text)?;
        fs::rename(&partial, path)
    }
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
        TestMap {
            format: MAP_FORMAT,
            files,
            ..TestMap::default()
        }
    }

    // `outer` spans lines 1-5 and runs test 0. The closure `inner` spans lines
    // 2-4 inside it and runs test 1.
    fn map_nested() -> TestMap {
        let mut nested = map();
        nested.files.insert(
            "src/nested.rs".to_owned(),
            FileFunctions {
                functions: vec![(1, 5), (2, 4)],
                tests: vec![vec![0], vec![1]],
            },
        );
        nested
    }

    #[test]
    fn the_first_line_of_a_nested_function_selects_the_tests_of_both() {
        assert_eq!(
            map().tests_on("src/lib.rs", Change::Lines((3, 3))),
            LineTests::Tests(BTreeSet::from([0, 1]))
        );
    }

    #[test]
    fn a_change_inside_a_nested_function_selects_only_its_tests() {
        let map = map_nested();
        let only_inner = LineTests::Tests(BTreeSet::from([1]));
        assert_eq!(
            map.tests_on("src/nested.rs", Change::Lines((3, 3))),
            only_inner
        );
        assert_eq!(
            map.tests_on("src/nested.rs", Change::Insertion(2)),
            only_inner
        );
        assert_eq!(
            map.tests_on("src/nested.rs", Change::Insertion(3)),
            only_inner
        );
        let both = LineTests::Tests(BTreeSet::from([0, 1]));
        assert_eq!(map.tests_on("src/nested.rs", Change::Lines((2, 3))), both);
        assert_eq!(map.tests_on("src/nested.rs", Change::Lines((4, 4))), both);
        // A line after the last line of the closure touches that line too.
        assert_eq!(map.tests_on("src/nested.rs", Change::Insertion(4)), both);
    }

    #[test]
    fn a_function_that_no_test_runs_selects_no_test() {
        assert_eq!(
            map().tests_on("src/lib.rs", Change::Lines((12, 14))),
            LineTests::Tests(BTreeSet::new())
        );
    }

    #[test]
    fn a_range_with_a_line_outside_each_function_is_unknown() {
        assert_eq!(
            map().tests_on("src/lib.rs", Change::Lines((5, 6))),
            LineTests::Unknown
        );
        assert_eq!(
            map().tests_on("src/lib.rs", Change::Insertion(5)),
            LineTests::Unknown
        );
        assert_eq!(
            map().tests_on("src/other.rs", Change::Lines((1, 1))),
            LineTests::Unknown
        );
    }

    #[test]
    fn a_map_of_another_layout_does_not_load() {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let path = folder.path().join("map.json");
        let old = TestMap {
            format: MAP_FORMAT + 1,
            ..TestMap::default()
        };
        fs::write(
            &path,
            serde_json::to_string(&old).expect("the map serializes"),
        )
        .expect("write the old map");
        assert!(TestMap::read(&path).is_err());
        map().write(&path).expect("write the map");
        assert_eq!(TestMap::read(&path).expect("read the map"), map());
    }
}
