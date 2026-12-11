//! Picks the tests that a change can affect, from the test map and a diff.
//!
//! The rules choose a larger set when the map cannot tell:
//!
//! - A changed line in a known function selects each test that runs the
//!   function. A function that no test runs selects no test.
//! - A changed line outside each known function selects the tests of its
//!   package and of each package that depends on it. Such a line can change a
//!   type, a constant or an attribute, and no counter sees that.
//! - An added, deleted or renamed file, and a file that is not Rust, selects the
//!   tests of its package and of each package that depends on it.
//! - A file outside each package selects every test, unless an input rule names
//!   the packages that read it.
//! - A hunk that changes only blank lines and comments selects no test.
//! - Each test without usable data in the map is always part of the selection.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::affected::map::{Change, LineTests, TestId, TestMap};
use crate::mutation::diff::hunk_counts;

/// One package of the workspace, for the selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInfo {
    /// The package name.
    pub name: String,
    /// The package folder, relative to the workspace root, with `/` separators.
    /// The root package has an empty folder.
    pub dir: String,
    /// The workspace packages that this package uses through `[dependencies]` or
    /// `[build-dependencies]`.
    pub deps: BTreeSet<String>,
    /// The workspace packages that this package uses through
    /// `[dev-dependencies]`.
    pub dev_deps: BTreeSet<String>,
}

/// One changed hunk of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hunk {
    /// The first line of the hunk in the map commit. For an insertion, the line
    /// after which the new lines go.
    pub old_start: u32,
    /// The number of lines of the hunk in the map commit.
    pub old_count: u32,
    /// The text of each removed and each added line.
    pub lines: Vec<String>,
}

/// The kind of change of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The file exists on both sides.
    Modified,
    /// The file is new, deleted or renamed, or git cannot show its lines.
    Other,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// The path in the working tree, or the old path of a deleted file.
    pub path: String,
    /// The path in the map commit, when the file exists there.
    pub old_path: Option<String>,
    /// The kind of change.
    pub status: Status,
    /// The changed hunks. A file of the status `Other` needs none.
    pub hunks: Vec<Hunk>,
}

/// The selection of one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "TestsSelectOutcome")]
pub enum Outcome {
    /// Each changed hunk changes only blank lines and comments.
    CommentsOnly,
    /// The changed lines are in known functions. The file adds the tests that
    /// run them, which can be no test.
    Tests,
    /// The map cannot tell. The file adds the tests of its package and of each
    /// package that depends on it.
    Package,
    /// An input rule names the packages that read the file.
    InputRule,
    /// The file is outside each package and no input rule names it, so the file
    /// selects every test.
    All,
}

/// The selection of one file, for the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(rename = "TestsSelectFile")]
pub struct FileSelection {
    /// The path from the workspace root.
    pub path: String,
    /// What the file selects.
    pub outcome: Outcome,
    /// The number of tests that the file adds, for the outcome `tests`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<usize>,
    /// The package of the file, for the outcome `package`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
}

/// The tests to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// True when the change selects every test.
    pub all: bool,
    /// The packages whose tests all run.
    pub packages: BTreeSet<String>,
    /// The single tests to run, outside the packages above.
    pub tests: BTreeSet<TestId>,
    /// The tests that run because the map has no data for them.
    pub unmapped: usize,
    /// The selection of each file.
    pub files: Vec<FileSelection>,
}

/// Picks the tests for the changed files.
///
/// `inputs` maps a path prefix to the packages that read the files under it.
pub fn select(
    map: &TestMap,
    packages: &[PackageInfo],
    inputs: &BTreeMap<String, Vec<String>>,
    changed: &[ChangedFile],
) -> Selection {
    let mut selection = Selection::default();
    let mut fallback = BTreeSet::new();
    let mut tests = BTreeSet::new();
    for file in changed {
        let (outcome, found) = file_outcome(map, packages, inputs, file);
        let mut row = FileSelection {
            path: file.path.clone(),
            outcome,
            tests: None,
            package: None,
        };
        match &row.outcome {
            Outcome::CommentsOnly => {}
            Outcome::Tests => {
                row.tests = Some(found.len());
                tests.extend(found);
            }
            Outcome::Package => {
                let owner = owner(packages, &file.path).map(|pkg| pkg.name.clone());
                fallback.extend(owner.clone());
                row.package = owner;
            }
            Outcome::InputRule => {
                fallback.extend(input_packages(inputs, &file.path).into_iter().cloned());
            }
            Outcome::All => selection.all = true,
        }
        selection.files.push(row);
    }
    if selection.all {
        return selection;
    }
    selection.packages = with_dependents(packages, &fallback);
    for index in tests {
        let Some(test) = map.tests.get(index as usize) else {
            continue;
        };
        if !covered_by(map, &selection.packages, test) {
            selection.tests.insert(test.clone());
        }
    }
    for test in &map.unmapped {
        if !covered_by(map, &selection.packages, test) && selection.tests.insert(test.clone()) {
            selection.unmapped += 1;
        }
    }
    selection
}

fn file_outcome(
    map: &TestMap,
    packages: &[PackageInfo],
    inputs: &BTreeMap<String, Vec<String>>,
    file: &ChangedFile,
) -> (Outcome, BTreeSet<u32>) {
    let empty = BTreeSet::new();
    if !input_packages(inputs, &file.path).is_empty() {
        return (Outcome::InputRule, empty);
    }
    if owner(packages, &file.path).is_none() {
        return (Outcome::All, empty);
    }
    let rust = std::path::Path::new(&file.path)
        .extension()
        .is_some_and(|ext| ext == "rs");
    let old_path = match (&file.old_path, file.status) {
        (Some(old_path), Status::Modified) if rust => old_path,
        _ => return (Outcome::Package, empty),
    };
    let mut found = BTreeSet::new();
    let mut code = false;
    for hunk in &file.hunks {
        if hunk.lines.iter().all(|line| comment_or_blank(line)) {
            continue;
        }
        code = true;
        match map.tests_on(old_path, change_of(hunk)) {
            LineTests::Tests(tests) => found.extend(tests),
            LineTests::Unknown => return (Outcome::Package, BTreeSet::new()),
        }
    }
    if code {
        (Outcome::Tests, found)
    } else {
        (Outcome::CommentsOnly, found)
    }
}

/// The change of a hunk in the lines of the map commit. An insertion sits
/// between two lines, so an insertion inside a function selects that function,
/// and an insertion between two functions is unknown.
fn change_of(hunk: &Hunk) -> Change {
    if hunk.old_count > 0 {
        let last = hunk.old_start.saturating_add(hunk.old_count - 1);
        Change::Lines((hunk.old_start, last))
    } else {
        Change::Insertion(hunk.old_start.max(1))
    }
}

/// True for a blank line and a line comment. A doc comment counts as a comment:
/// nextest does not run doctests.
fn comment_or_blank(line: &str) -> bool {
    let text = line.trim();
    text.is_empty() || text.starts_with("//")
}

/// The package whose folder holds `path`. The deepest folder wins.
fn owner<'a>(packages: &'a [PackageInfo], path: &str) -> Option<&'a PackageInfo> {
    packages
        .iter()
        .filter(|pkg| {
            pkg.dir.is_empty()
                || path
                    .strip_prefix(pkg.dir.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|pkg| pkg.dir.len())
}

/// The packages of the input rules whose prefix holds `path`.
fn input_packages<'a>(
    inputs: &'a BTreeMap<String, Vec<String>>,
    path: &str,
) -> BTreeSet<&'a String> {
    inputs
        .iter()
        .filter(|(prefix, _)| {
            let prefix = prefix.trim_end_matches('/');
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .flat_map(|(_, names)| names)
        .collect()
}

/// The packages and each package whose tests can see a change in them: each
/// package that depends on one through `[dependencies]` or
/// `[build-dependencies]`, and each package with a `[dev-dependencies]` entry on
/// one of those.
pub fn with_dependents(packages: &[PackageInfo], changed: &BTreeSet<String>) -> BTreeSet<String> {
    let mut found = changed.clone();
    let mut queue: Vec<String> = changed.iter().cloned().collect();
    while let Some(name) = queue.pop() {
        for pkg in packages {
            if pkg.deps.contains(&name) && found.insert(pkg.name.clone()) {
                queue.push(pkg.name.clone());
            }
        }
    }
    let dev: Vec<String> = packages
        .iter()
        .filter(|pkg| pkg.dev_deps.iter().any(|dep| found.contains(dep)))
        .map(|pkg| pkg.name.clone())
        .collect();
    found.extend(dev);
    found
}

fn covered_by(map: &TestMap, packages: &BTreeSet<String>, test: &TestId) -> bool {
    map.packages
        .get(&test.binary_id)
        .is_some_and(|package| packages.contains(package))
}

/// The nextest filter expression of a selection.
pub fn filter(selection: &Selection) -> String {
    if selection.all {
        return "all()".to_owned();
    }
    let mut parts: Vec<String> = selection
        .packages
        .iter()
        .map(|name| format!("package(={name})"))
        .collect();
    parts.extend(
        selection
            .tests
            .iter()
            .map(|test| format!("(binary_id(={}) & test(={}))", test.binary_id, test.name)),
    );
    if parts.is_empty() {
        "none()".to_owned()
    } else {
        parts.join(" | ")
    }
}

/// Reads the output of `git diff --unified=0` into hunks, keyed by the path in
/// the working tree. The caller takes the file list and the status from
/// `git diff --name-status`, so this parser needs only the hunks.
pub fn parse_hunks(text: &str) -> BTreeMap<String, Vec<Hunk>> {
    let mut files: BTreeMap<String, Vec<Hunk>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut remaining = 0_u64;
    for line in text.split('\n') {
        if remaining > 0 {
            remaining -= 1;
            if let Some(hunk) = current
                .as_ref()
                .and_then(|path| files.get_mut(path))
                .and_then(|hunks| hunks.last_mut())
            {
                hunk.lines
                    .push(line.get(1..).unwrap_or_default().to_owned());
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("+++ ") {
            current = path.strip_prefix("b/").map(str::to_owned);
        } else if let Some(((old_start, old_count), (_, new_count))) = hunk_counts(line) {
            remaining = u64::from(old_count) + u64::from(new_count);
            if let Some(path) = &current {
                files.entry(path.clone()).or_default().push(Hunk {
                    old_start,
                    old_count,
                    lines: Vec::new(),
                });
            }
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::affected::map::{FileFunctions, MAP_FORMAT};

    fn test(binary_id: &str, name: &str) -> TestId {
        TestId {
            binary_id: binary_id.to_owned(),
            name: name.to_owned(),
        }
    }

    fn package(name: &str, dir: &str, deps: &[&str], dev_deps: &[&str]) -> PackageInfo {
        PackageInfo {
            name: name.to_owned(),
            dir: dir.to_owned(),
            deps: deps.iter().map(|dep| (*dep).to_owned()).collect(),
            dev_deps: dev_deps.iter().map(|dep| (*dep).to_owned()).collect(),
        }
    }

    // core <- cli, and tool dev-depends on cli.
    fn packages() -> Vec<PackageInfo> {
        vec![
            package("core", "crates/core", &[], &[]),
            package("cli", "crates/cli", &["core"], &[]),
            package("tool", "crates/tool", &[], &["cli"]),
            package("leaf", "crates/leaf", &[], &[]),
        ]
    }

    // In crates/core/src/lib.rs, `parse` (lines 1-5) runs tests 0 and 1, and
    // `unused` (lines 10-12) runs no test. Test 2 is in the leaf package.
    fn map() -> TestMap {
        let mut files = BTreeMap::new();
        files.insert(
            "crates/core/src/lib.rs".to_owned(),
            FileFunctions {
                functions: vec![(1, 5), (10, 12)],
                tests: vec![vec![0, 1], vec![]],
            },
        );
        TestMap {
            format: MAP_FORMAT,
            packages: BTreeMap::from([
                ("core".to_owned(), "core".to_owned()),
                ("cli::integration".to_owned(), "cli".to_owned()),
                ("leaf".to_owned(), "leaf".to_owned()),
            ]),
            tests: vec![
                test("core", "parse::tests::empty"),
                test("cli::integration", "parses_a_file"),
                test("leaf", "works"),
            ],
            unmapped: vec![test("leaf", "flaky")],
            files,
            ..TestMap::default()
        }
    }

    fn modified(path: &str, hunks: Vec<Hunk>) -> ChangedFile {
        ChangedFile {
            path: path.to_owned(),
            old_path: Some(path.to_owned()),
            status: Status::Modified,
            hunks,
        }
    }

    fn hunk(old_start: u32, old_count: u32, lines: &[&str]) -> Hunk {
        Hunk {
            old_start,
            old_count,
            lines: lines.iter().map(|line| (*line).to_owned()).collect(),
        }
    }

    fn run(changed: &[ChangedFile]) -> Selection {
        select(&map(), &packages(), &BTreeMap::new(), changed)
    }

    #[test]
    fn a_change_in_a_function_selects_the_tests_that_run_it_and_the_unmapped_tests() {
        let selection = run(&[modified(
            "crates/core/src/lib.rs",
            vec![hunk(2, 1, &["let x = 1;", "let x = 2;"])],
        )]);
        assert!(!selection.all);
        assert!(selection.packages.is_empty());
        assert_eq!(
            selection.tests,
            BTreeSet::from([
                test("core", "parse::tests::empty"),
                test("cli::integration", "parses_a_file"),
                test("leaf", "flaky"),
            ])
        );
        assert_eq!(selection.unmapped, 1);
        assert_eq!(
            filter(&selection),
            "(binary_id(=cli::integration) & test(=parses_a_file)) | \
             (binary_id(=core) & test(=parse::tests::empty)) | \
             (binary_id(=leaf) & test(=flaky))"
        );
    }

    #[test]
    fn a_change_in_a_function_that_no_test_runs_selects_only_the_unmapped_tests() {
        let selection = run(&[modified(
            "crates/core/src/lib.rs",
            vec![hunk(11, 1, &["a()", "b()"])],
        )]);
        assert_eq!(selection.tests, BTreeSet::from([test("leaf", "flaky")]));
        assert_eq!(selection.files[0].outcome, Outcome::Tests);
        assert_eq!(selection.files[0].tests, Some(0));
    }

    #[test]
    fn an_insertion_inside_a_function_selects_its_tests() {
        let selection = run(&[modified(
            "crates/core/src/lib.rs",
            vec![hunk(3, 0, &["new_line();"])],
        )]);
        assert_eq!(selection.files[0].outcome, Outcome::Tests);
        assert!(
            selection
                .tests
                .contains(&test("core", "parse::tests::empty"))
        );
    }

    #[test]
    fn a_change_outside_each_function_selects_the_package_and_its_dependents() {
        // Line 7 is between the two functions, for example a new test function.
        let selection = run(&[modified(
            "crates/core/src/lib.rs",
            vec![hunk(7, 0, &["#[test]", "fn new_test() {}"])],
        )]);
        assert_eq!(selection.files[0].outcome, Outcome::Package);
        assert_eq!(
            selection.packages,
            BTreeSet::from(["cli".to_owned(), "core".to_owned(), "tool".to_owned()])
        );
        // The unmapped test of the leaf package is outside these packages.
        assert_eq!(selection.tests, BTreeSet::from([test("leaf", "flaky")]));
        assert_eq!(
            filter(&selection),
            "package(=cli) | package(=core) | package(=tool) | \
             (binary_id(=leaf) & test(=flaky))"
        );
    }

    #[test]
    fn a_comment_change_selects_no_test() {
        let selection = run(&[modified(
            "crates/core/src/lib.rs",
            vec![hunk(7, 1, &["// old note", "/// new doc", ""])],
        )]);
        assert_eq!(selection.files[0].outcome, Outcome::CommentsOnly);
        assert_eq!(selection.tests, BTreeSet::from([test("leaf", "flaky")]));
    }

    #[test]
    fn a_new_file_and_a_file_that_is_not_rust_select_their_package() {
        let added = ChangedFile {
            path: "crates/leaf/src/new.rs".to_owned(),
            old_path: None,
            status: Status::Other,
            hunks: Vec::new(),
        };
        let data = modified("crates/leaf/tests/data.json", vec![hunk(1, 1, &["{}"])]);
        // A rename changes the module path, also with the same lines.
        let renamed = ChangedFile {
            path: "crates/leaf/src/b.rs".to_owned(),
            old_path: Some("crates/leaf/src/a.rs".to_owned()),
            status: Status::Other,
            hunks: Vec::new(),
        };
        let selection = run(&[added, data, renamed]);
        assert!(
            selection
                .files
                .iter()
                .all(|file| file.outcome == Outcome::Package)
        );
        assert_eq!(selection.packages, BTreeSet::from(["leaf".to_owned()]));
        assert!(selection.tests.is_empty());
        assert_eq!(selection.unmapped, 0);
    }

    #[test]
    fn a_file_outside_each_package_selects_every_test_unless_an_input_rule_names_it() {
        let fixture = modified("tests/fixtures/a/main.rs", vec![hunk(1, 1, &["x"])]);
        let selection = run(std::slice::from_ref(&fixture));
        assert!(selection.all);
        assert_eq!(filter(&selection), "all()");

        let inputs = BTreeMap::from([("tests/fixtures/".to_owned(), vec!["leaf".to_owned()])]);
        let selection = select(&map(), &packages(), &inputs, &[fixture]);
        assert!(!selection.all);
        assert_eq!(selection.files[0].outcome, Outcome::InputRule);
        assert_eq!(selection.packages, BTreeSet::from(["leaf".to_owned()]));
    }

    #[test]
    fn a_folder_whose_name_starts_like_a_package_folder_is_not_that_package() {
        let selection = run(&[modified("crates/core-extra/x.rs", vec![hunk(1, 1, &["x"])])]);
        assert!(selection.all);
    }

    #[test]
    fn no_change_selects_only_the_unmapped_tests() {
        let selection = run(&[]);
        assert_eq!(filter(&selection), "(binary_id(=leaf) & test(=flaky))");
        let empty = select(&TestMap::default(), &packages(), &BTreeMap::new(), &[]);
        assert_eq!(filter(&empty), "none()");
    }

    #[test]
    fn the_hunk_parser_keeps_the_old_lines_and_the_text() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\n\
                    --- a/src/a.rs\n\
                    +++ b/src/a.rs\n\
                    @@ -3,2 +3 @@ fn f() {\n\
                    -    one();\n\
                    -    two();\n\
                    +    three();\n\
                    @@ -9,0 +9,1 @@\n\
                    +// note\n";
        let hunks = parse_hunks(diff);
        assert_eq!(
            hunks["src/a.rs"],
            vec![
                hunk(3, 2, &["    one();", "    two();", "    three();"]),
                hunk(9, 0, &["// note"]),
            ]
        );
    }
}
