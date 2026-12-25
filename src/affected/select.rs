//! Picks the tests that a change can affect, from the test map and a diff.
//!
//! The rules choose a larger set when the map cannot tell. A rule only adds
//! tests: one file can add single tests and whole packages.
//!
//! - A changed line in a known function selects each test that runs the
//!   function. A function that no test runs selects no test.
//! - The map cannot tell for these changes, so they select the tests of the
//!   package and of each package that depends on it:
//!   - a line outside each known function, for example a type, a constant, an
//!     attribute, a comment or a new function;
//!   - a change after which the function no longer holds the lines of the hunk:
//!     a new function can follow an edit in the same hunk;
//!   - a line in a crate that runs at compile time: a proc-macro crate, a build
//!     dependency, or a dependency of one of these. No test of a dependent
//!     package runs its functions;
//!   - the first line of a function, which can rename a test;
//!   - a line in a `const fn`, whose result can be a constant that the compiler
//!     computes, so no test runs it;
//!   - a new, deleted or renamed file, a modified file with no line data, and a
//!     file that is not Rust. A rename selects the package of each side.
//! - `Cargo.lock`, the root `Cargo.toml`, a toolchain file, a file under
//!   `.cargo/`, and a file outside each package select every test, unless an
//!   input rule names the packages that read the file.
//! - An input rule adds its packages for each file under its prefix.
//! - Each test without usable data in the map is always part of the selection.

use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet};

use ra_ap_syntax::AstNode;
use serde::Serialize;

use crate::affected::map::{Change, LineRange, LineTests, TestId, TestMap};
use crate::mutation::diff::hunk_counts;
use crate::parse::{Edition, with_parsed};
use crate::structure::complexity::functions;
use crate::structure::source::LineIndex;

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
    /// The part of `deps` in `[build-dependencies]`.
    pub build_deps: BTreeSet<String>,
    /// True for a proc-macro crate.
    pub proc_macro: bool,
    /// The edition of the source.
    pub edition: Edition,
}

/// One changed hunk of a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hunk {
    /// The first line of the hunk in the map commit. For an insertion, the line
    /// after which the new lines go.
    pub old_start: u32,
    /// The number of lines of the hunk in the map commit.
    pub old_count: u32,
    /// The first line of the hunk in the working tree.
    pub new_start: u32,
    /// The number of lines of the hunk in the working tree.
    pub new_count: u32,
}

/// The kind of change of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The file exists on both sides with the same path.
    Modified,
    /// The file is new, deleted, renamed or copied, or its type changed.
    Other,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// The path in the working tree, or the old path of a deleted file. A path
    /// that starts with `../` is outside the workspace root.
    pub path: String,
    /// The path in the map commit, when the file exists there.
    pub old_path: Option<String>,
    /// The kind of change.
    pub status: Status,
    /// The changed hunks of a modified file.
    pub hunks: Vec<Hunk>,
    /// The text of a modified Rust file in the map commit.
    pub old_text: Option<String>,
    /// The text of a modified Rust file in the working tree.
    pub new_text: Option<String>,
}

/// The selection of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "TestsSelectOutcome")]
pub enum Outcome {
    /// The changed lines are in known functions. The file adds the tests that
    /// run them, which can be no test.
    Tests,
    /// The map cannot tell. The file adds the tests of each package in
    /// `packages` and of each package that depends on one.
    Package,
    /// The file selects every test.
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
    /// The number of single tests that the file adds.
    pub tests: usize,
    /// The packages whose tests the file adds, before the packages that depend
    /// on them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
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

/// What one file adds to the selection.
#[derive(Debug, Default)]
struct FileResult {
    all: bool,
    tests: BTreeSet<u32>,
    packages: BTreeSet<String>,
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
    let compile_time = compile_time(packages);
    let mut selection = Selection::default();
    let mut fallback = BTreeSet::new();
    let mut tests = BTreeSet::new();
    for file in changed {
        let result = file_result(map, packages, &compile_time, inputs, file);
        let outcome = if result.all {
            Outcome::All
        } else if result.packages.is_empty() {
            Outcome::Tests
        } else {
            Outcome::Package
        };
        selection.files.push(FileSelection {
            path: file.path.clone(),
            outcome,
            tests: result.tests.len(),
            packages: result.packages.iter().cloned().collect(),
        });
        selection.all |= result.all;
        tests.extend(result.tests);
        fallback.extend(result.packages);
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

/// True when a change to `path` (and its previous path `old_path`) selects
/// every test of the workspace.
pub fn triggers_all(
    packages: &[PackageInfo],
    inputs: &BTreeMap<String, Vec<String>>,
    path: &str,
    old_path: Option<&str>,
) -> bool {
    let ruled = std::iter::once(path)
        .chain(old_path)
        .any(|candidate| !input_packages(inputs, candidate).is_empty());
    let has_owner = std::iter::once(path)
        .chain(old_path)
        .any(|candidate| owner(packages, candidate).is_some());
    let workspace_file = std::iter::once(path).chain(old_path).any(workspace_wide);
    workspace_file || (!has_owner && !ruled)
}

fn file_result(
    map: &TestMap,
    packages: &[PackageInfo],
    compile_time: &BTreeSet<&str>,
    inputs: &BTreeMap<String, Vec<String>>,
    file: &ChangedFile,
) -> FileResult {
    let mut result = FileResult::default();
    for path in std::iter::once(&file.path).chain(&file.old_path) {
        result
            .packages
            .extend(input_packages(inputs, path).into_iter().cloned());
    }
    let owners: Vec<&PackageInfo> = std::iter::once(&file.path)
        .chain(&file.old_path)
        .filter_map(|path| owner(packages, path))
        .collect();
    if triggers_all(packages, inputs, &file.path, file.old_path.as_deref()) {
        result.all = true;
        return result;
    }
    if owners.is_empty() {
        return result;
    }
    let owner_names = || owners.iter().map(|pkg| pkg.name.clone());
    let rust = std::path::Path::new(&file.path)
        .extension()
        .is_some_and(|ext| ext == "rs");
    let (Some(old_path), Status::Modified, true) = (&file.old_path, file.status, rust) else {
        result.packages.extend(owner_names());
        return result;
    };
    if file.hunks.is_empty() {
        // git shows no lines, for example for a file that `.gitattributes`
        // marks as binary.
        result.packages.extend(owner_names());
        return result;
    }
    let compile_time = owners
        .iter()
        .any(|pkg| compile_time.contains(pkg.name.as_str()));
    let edition = owners.first().map_or(Edition::CURRENT, |pkg| pkg.edition);
    let can_move_an_end = can_move_an_end(file);
    let new_functions =
        LazyCell::new(|| function_ranges(file.new_text.as_deref().unwrap_or_default(), edition));
    for hunk in &file.hunks {
        let LineTests::Tests { tests, functions } = map.tests_on(old_path, change_of(*hunk)) else {
            result.packages.extend(owner_names());
            continue;
        };
        result.tests.extend(tests);
        let const_fn = functions
            .iter()
            .any(|range| is_const_fn(file.old_text.as_deref(), *range));
        // A nested function starts below the function around it.
        let start = functions.iter().map(|range| range.0).min().unwrap_or(0);
        let start = new_line(&file.hunks, start);
        if compile_time || const_fn || (can_move_an_end && !is_held(&new_functions, start, *hunk)) {
            result.packages.extend(owner_names());
        }
    }
    result
}

/// The packages whose code runs at compile time: each proc-macro crate, each
/// build dependency, and each package that one of these uses.
fn compile_time(packages: &[PackageInfo]) -> BTreeSet<&str> {
    let mut queue: Vec<&str> = packages
        .iter()
        .flat_map(|pkg| {
            let proc_macro = pkg.proc_macro.then_some(pkg.name.as_str());
            pkg.build_deps.iter().map(String::as_str).chain(proc_macro)
        })
        .collect();
    let mut found = BTreeSet::new();
    while let Some(name) = queue.pop() {
        if found.insert(name) {
            let used = packages.iter().filter(|pkg| pkg.name == name);
            queue.extend(used.flat_map(|pkg| pkg.deps.iter().map(String::as_str)));
        }
    }
    found
}

/// True when a changed line of the file can move the end of a function: a line
/// with a brace, a string quote or a block comment delimiter. The check reads
/// each hunk, because one hunk can move the end of the function above another
/// hunk. With no text, the answer is true.
fn can_move_an_end(file: &ChangedFile) -> bool {
    let (Some(old), Some(new)) = (&file.old_text, &file.new_text) else {
        return true;
    };
    let size = |value: u32| usize::try_from(value).unwrap_or(usize::MAX);
    let has_mark = |lines: &[&str], start: u32, count: u32| {
        lines
            .iter()
            .skip(size(start.saturating_sub(1)))
            .take(size(count))
            .any(|line| {
                line.contains(['{', '}', '"']) || line.contains("/*") || line.contains("*/")
            })
    };
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    file.hunks.iter().any(|hunk| {
        has_mark(&old, hunk.old_start, hunk.old_count)
            || has_mark(&new, hunk.new_start, hunk.new_count)
    })
}

/// The line in the working tree of a line of the map commit that no hunk
/// changes.
fn new_line(hunks: &[Hunk], line: u32) -> u32 {
    hunks
        .iter()
        // The old start of an insertion is the line above it.
        .filter(|hunk| hunk.old_start < line)
        .fold(line, |line, hunk| {
            line.saturating_add(hunk.new_count)
                .saturating_sub(hunk.old_count)
        })
}

/// True when one function of the working tree holds the line `start` and also
/// the change of the hunk. `start` is the first line of the function that holds
/// the old lines. The last line of a function does not count, because another
/// item can follow the `}` on it.
fn is_held(functions: &[LineRange], start: u32, hunk: Hunk) -> bool {
    let end = hunk
        .new_start
        .saturating_add(hunk.new_count.saturating_sub(1));
    functions
        .iter()
        .any(|&(first, last)| first <= start && end < last)
}

/// The line range of each function and closure of a source, with its attributes:
/// the code of an attribute macro can have the line of the attribute in the map.
/// A source that does not parse has no range, so the caller falls back to the
/// package.
fn function_ranges(text: &str, edition: Edition) -> Vec<LineRange> {
    with_parsed(text, edition, |file, text| {
        functions(file.syntax(), &LineIndex::new(text))
            .iter()
            .map(|function| (function.attr_line, function.end_line))
            .collect()
    })
    .unwrap_or_default()
}

/// The change of a hunk in the lines of the map commit.
const fn change_of(hunk: Hunk) -> Change {
    if hunk.old_count > 0 {
        let last = hunk.old_start.saturating_add(hunk.old_count - 1);
        Change::Lines((hunk.old_start, last))
    } else {
        Change::Insertion(hunk.old_start)
    }
}

/// True when the first line of the function is a `const fn` signature. With no
/// text, the answer is true, so the caller falls back to the package.
fn is_const_fn(text: Option<&str>, (start, _): LineRange) -> bool {
    let Some(text) = text else {
        return true;
    };
    let index = usize::try_from(start.saturating_sub(1)).unwrap_or(usize::MAX);
    text.lines()
        .nth(index)
        .is_none_or(|line| line.contains("const fn") || line.contains("const unsafe fn"))
}

/// True for a file that can change the build of each package: the lock file,
/// the root manifest, a toolchain file, a Cargo config file, and a file
/// outside the workspace root.
fn workspace_wide(path: &str) -> bool {
    path.starts_with("../")
        || matches!(
            path,
            "Cargo.lock" | "Cargo.toml" | "rust-toolchain" | "rust-toolchain.toml"
        )
        || path.starts_with(".cargo/")
}

/// The package whose folder holds `path`. The deepest folder wins.
fn owner<'a>(packages: &'a [PackageInfo], path: &str) -> Option<&'a PackageInfo> {
    if path.starts_with("../") {
        return None;
    }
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
        .map(|name| format!("package({})", matcher(name)))
        .collect();
    parts.extend(selection.tests.iter().map(|test| {
        format!(
            "(binary_id({}) & test({}))",
            matcher(&test.binary_id),
            matcher(&test.name)
        )
    }));
    if parts.is_empty() {
        "none()".to_owned()
    } else {
        parts.join(" | ")
    }
}

/// An exact nextest matcher for `text`. A text with a character outside a Rust
/// path becomes an anchored regular expression, so `)` and `,` cannot end the
/// matcher. `<` and `>` stay as they are: `\<` and `\>` match a word boundary.
fn matcher(text: &str) -> String {
    let plain = text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-'));
    if plain {
        return format!("={text}");
    }
    let mut escaped = String::from("/^");
    for c in text.chars() {
        if c.is_ascii() && !c.is_ascii_alphanumeric() && !matches!(c, '_' | '<' | '>') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped.push_str("$/");
    escaped
}

/// Reads the output of `git diff --unified=0` into hunks, keyed by the path in
/// the new tree. The caller takes the file list and the status from
/// `git diff --name-status`, so this parser needs only the hunks.
pub fn parse_hunks(text: &str) -> BTreeMap<String, Vec<Hunk>> {
    let mut files: BTreeMap<String, Vec<Hunk>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut remaining = 0_u64;
    for line in text.split('\n') {
        if remaining > 0 {
            remaining -= 1;
            continue;
        }
        if let Some(path) = line.strip_prefix("+++ ") {
            // git ends the header with a tab when the path has a space.
            let path = path.strip_suffix('\t').unwrap_or(path);
            current = path.strip_prefix("b/").map(str::to_owned);
        } else if let Some(((old_start, old_count), (new_start, new_count))) = hunk_counts(line) {
            remaining = u64::from(old_count) + u64::from(new_count);
            if let Some(path) = &current {
                files.entry(path.clone()).or_default().push(Hunk {
                    old_start,
                    old_count,
                    new_start,
                    new_count,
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
            build_deps: BTreeSet::new(),
            proc_macro: false,
            edition: Edition::CURRENT,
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

    const SOURCE: &str = "fn parse() {\n    a();\n    b();\n    c();\n}\n\n\n\nconst fn limit() -> u8 {\n    1\n}\nfn unused() {\n    d();\n}\n";

    // In crates/core/src/lib.rs, `parse` (lines 1-5) runs tests 0 and 1,
    // `limit` (lines 9-11) is a `const fn` that test 1 runs, and `unused`
    // (lines 12-14) runs no test. Test 2 is in the leaf package.
    fn map() -> TestMap {
        let mut files = BTreeMap::new();
        files.insert(
            "crates/core/src/lib.rs".to_owned(),
            FileFunctions {
                functions: vec![(1, 5), (9, 11), (12, 14)],
                tests: vec![vec![0, 1], vec![1], vec![]],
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

    fn modified(path: &str, hunks: &[(u32, u32)]) -> ChangedFile {
        ChangedFile {
            path: path.to_owned(),
            old_path: Some(path.to_owned()),
            status: Status::Modified,
            hunks: hunks
                .iter()
                .map(|&(old_start, old_count)| Hunk {
                    old_start,
                    old_count,
                    new_start: old_start,
                    new_count: old_count,
                })
                .collect(),
            old_text: Some(SOURCE.to_owned()),
            new_text: Some(SOURCE.to_owned()),
        }
    }

    fn other(path: &str, old_path: Option<&str>) -> ChangedFile {
        ChangedFile {
            path: path.to_owned(),
            old_path: old_path.map(str::to_owned),
            status: Status::Other,
            hunks: Vec::new(),
            old_text: None,
            new_text: None,
        }
    }

    fn run(changed: &[ChangedFile]) -> Selection {
        select(&map(), &packages(), &BTreeMap::new(), changed)
    }

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_change_in_a_function_selects_the_tests_that_run_it_and_the_unmapped_tests() {
        let selection = run(&[modified("crates/core/src/lib.rs", &[(2, 1)])]);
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
        assert_eq!(selection.files[0].outcome, Outcome::Tests);
        assert_eq!(
            filter(&selection),
            "(binary_id(=cli::integration) & test(=parses_a_file)) | \
             (binary_id(=core) & test(=parse::tests::empty)) | \
             (binary_id(=leaf) & test(=flaky))"
        );
    }

    #[test]
    fn a_change_in_a_function_that_no_test_runs_selects_only_the_unmapped_tests() {
        let selection = run(&[modified("crates/core/src/lib.rs", &[(13, 1)])]);
        assert_eq!(selection.tests, BTreeSet::from([test("leaf", "flaky")]));
        assert_eq!(selection.files[0].outcome, Outcome::Tests);
        assert_eq!(selection.files[0].tests, 0);
    }

    #[test]
    fn a_change_outside_each_function_selects_the_package_and_its_dependents() {
        // Line 7 is between the functions: a comment, a type or a new test.
        for hunks in [&[(7, 1)][..], &[(6, 0)], &[(0, 0)], &[(5, 0)]] {
            let selection = run(&[modified("crates/core/src/lib.rs", hunks)]);
            assert_eq!(selection.files[0].outcome, Outcome::Package, "{hunks:?}");
            assert_eq!(selection.packages, names(&["cli", "core", "tool"]));
        }
    }

    #[test]
    fn a_known_hunk_keeps_its_tests_next_to_a_package_fallback() {
        // The leaf package has a mapped test that runs `parse` of core.
        let mut map = map();
        if let Some(file) = map.files.get_mut("crates/core/src/lib.rs") {
            file.tests[0].push(2);
        }
        let changed = [modified("crates/core/src/lib.rs", &[(2, 1), (7, 1)])];
        let selection = select(&map, &packages(), &BTreeMap::new(), &changed);
        assert_eq!(selection.packages, names(&["cli", "core", "tool"]));
        assert!(selection.tests.contains(&test("leaf", "works")));
    }

    #[test]
    fn a_change_to_a_const_fn_or_a_signature_selects_the_package() {
        for hunks in [&[(10, 1)][..], &[(1, 1)]] {
            let selection = run(&[modified("crates/core/src/lib.rs", hunks)]);
            assert_eq!(selection.files[0].outcome, Outcome::Package, "{hunks:?}");
        }
    }

    #[test]
    fn a_modified_file_without_line_data_selects_its_package() {
        let selection = run(&[modified("crates/core/src/lib.rs", &[])]);
        assert_eq!(selection.files[0].outcome, Outcome::Package);
    }

    #[test]
    fn new_and_other_files_select_their_package_and_a_rename_selects_both_sides() {
        let selection = run(&[
            other("crates/leaf/src/new.rs", None),
            modified("crates/leaf/tests/data.json", &[(1, 1)]),
        ]);
        assert_eq!(selection.packages, names(&["leaf"]));
        assert!(selection.tests.is_empty());
        let renamed = other(
            "crates/leaf/tests/data.json",
            Some("crates/core/tests/data.json"),
        );
        let selection = run(&[renamed]);
        assert_eq!(selection.packages, names(&["cli", "core", "leaf", "tool"]));
    }

    #[test]
    fn workspace_files_and_files_outside_each_package_select_every_test() {
        for path in [
            "Cargo.lock",
            "Cargo.toml",
            ".cargo/config.toml",
            "rust-toolchain.toml",
            "../.cargo/config.toml",
            "tests/fixtures/a/main.rs",
        ] {
            let selection = run(&[other(path, Some(path))]);
            assert!(selection.all, "{path}");
            assert_eq!(filter(&selection), "all()");
        }
        // A root package does not own the workspace files.
        let mut with_root = packages();
        with_root.push(package("root", "", &[], &[]));
        let selection = select(
            &map(),
            &with_root,
            &BTreeMap::new(),
            &[other("Cargo.lock", Some("Cargo.lock"))],
        );
        assert!(selection.all);
    }

    #[test]
    fn an_input_rule_adds_its_packages() {
        let inputs = BTreeMap::from([
            ("tests/fixtures/".to_owned(), vec!["leaf".to_owned()]),
            ("crates/core/data".to_owned(), vec!["leaf".to_owned()]),
        ]);
        let fixture = other("tests/fixtures/a/main.rs", Some("tests/fixtures/a/main.rs"));
        let selection = select(&map(), &packages(), &inputs, &[fixture]);
        assert!(!selection.all);
        assert_eq!(selection.packages, names(&["leaf"]));
        // A file in a package keeps its own package too.
        let data = other("crates/core/data/x.json", Some("crates/core/data/x.json"));
        let selection = select(&map(), &packages(), &inputs, &[data]);
        assert_eq!(selection.packages, names(&["cli", "core", "leaf", "tool"]));
    }

    #[test]
    fn a_folder_whose_name_starts_like_a_package_folder_is_not_that_package() {
        let selection = run(&[modified("crates/core-extra/x.rs", &[(1, 1)])]);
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
    fn a_name_with_a_filter_character_becomes_an_anchored_regex() {
        assert_eq!(matcher("a::b_c"), "=a::b_c");
        assert_eq!(matcher("case)one, two"), "/^case\\)one\\,\\ two$/");
        assert_eq!(matcher("a/b.c"), "/^a\\/b\\.c$/");
        // In a regex, `\<` and `\>` match a word boundary, not the character.
        assert_eq!(matcher("conv<u8>"), "/^conv<u8>$/");
    }

    #[test]
    fn the_hunk_parser_reads_old_lines_and_paths_with_a_space() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\n\
                    --- a/src/a.rs\n\
                    +++ b/src/a.rs\n\
                    @@ -3,2 +3 @@ fn f() {\n\
                    -    one();\n\
                    -    two();\n\
                    +    three();\n\
                    @@ -9,0 +9,1 @@\n\
                    +// note\n\
                    diff --git a/src/my module.rs b/src/my module.rs\n\
                    --- a/src/my module.rs\t\n\
                    +++ b/src/my module.rs\t\n\
                    @@ -1 +1 @@\n\
                    -a\n\
                    +b\n";
        let hunks = parse_hunks(diff);
        let hunk = |(old_start, old_count), (new_start, new_count)| Hunk {
            old_start,
            old_count,
            new_start,
            new_count,
        };
        assert_eq!(
            hunks["src/a.rs"],
            vec![hunk((3, 2), (3, 1)), hunk((9, 0), (9, 1))]
        );
        assert_eq!(hunks["src/my module.rs"], vec![hunk((1, 1), (1, 1))]);
    }
}
