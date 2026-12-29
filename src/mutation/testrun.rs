//! Runs the tests of one source tree and reads the results.
//!
//! nextest runs through its CLI with one process for each test, and the runner
//! reads its JSON. The doctests run separately through `cargo test --doc`,
//! because nextest does not run them.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::mutation::coverage::Objects;
use crate::mutation::guard::{Guard, Scope};
use crate::mutation::process::{
    Exit, cargo_with_flags, offline, run_to_files, stay_offline, with_active_mutant,
};
use crate::mutation::status::{Status, Verdict};
use crate::mutation::wrapper;

/// The exit code of nextest when tests ran and one failed.
pub const NEXTEST_TESTS_FAILED: i32 = 100;
/// The time limit of one compile.
pub const BUILD_LIMIT: Duration = Duration::from_hours(1);
/// The time limit of one `cargo metadata` call.
const METADATA_LIMIT: Duration = Duration::from_secs(600);

/// How a test suite ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SuiteStatus {
    /// The suite ran to its end.
    Completed,
    /// The suite passed the time limit.
    TimedOut,
    /// The command skipped the suite, or the runner or build failed before the tests ended.
    DidNotRun,
}

/// The result of one test suite.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct Suite {
    /// How the suite ended.
    pub status: SuiteStatus,
    /// The number of passed tests.
    pub pass: u32,
    /// The number of failed tests.
    pub fail: u32,
    /// The number of ignored tests.
    pub ignored: u32,
    /// The wall time in milliseconds.
    pub elapsed_ms: u64,
    /// The passes of each test name. A doctest name can repeat.
    #[serde(skip)]
    pub passes: BTreeMap<String, u32>,
    /// The failed tests, in the order of their results.
    #[serde(skip)]
    pub failed: Vec<String>,
    /// The time of each passed test in milliseconds, when the runner reports it.
    #[serde(skip)]
    pub times: BTreeMap<String, u64>,
    /// The failed tests that the nextest config of the project ended at its time
    /// limit. No assert failed in these tests.
    #[serde(skip)]
    pub timed_out: BTreeSet<String>,
    /// The tests that started, also the ones with no result at the end of the run.
    #[serde(skip)]
    pub started: u32,
}

impl Suite {
    pub(super) fn new(status: SuiteStatus) -> Self {
        Self {
            status,
            pass: 0,
            fail: 0,
            ignored: 0,
            elapsed_ms: 0,
            passes: BTreeMap::new(),
            failed: Vec::new(),
            times: BTreeMap::new(),
            timed_out: BTreeSet::new(),
            started: 0,
        }
    }

    fn record(&mut self, name: &str, outcome: Outcome) {
        match outcome {
            Outcome::Pass => {
                self.pass += 1;
                *self.passes.entry(name.to_owned()).or_default() += 1;
            }
            Outcome::Fail => {
                self.fail += 1;
                self.passes.entry(name.to_owned()).or_default();
                self.failed.push(name.to_owned());
            }
            Outcome::Ignored => self.ignored += 1,
        }
    }

    /// The tests that ran, also the ones that the end of the run stopped. nextest
    /// keeps its lines in a buffer, so a run that the time limit ended can have no
    /// line. Such a run spent its time in at least one test.
    pub fn tests_run(&self) -> u32 {
        let stopped = u32::from(self.status == SuiteStatus::TimedOut);
        self.started.max(self.pass + self.fail).max(stopped)
    }
}

/// The failures of each test name that a run with no mutant has. A doctest name
/// has no line number, so two doctests of one item share a name.
pub type KnownFailures = BTreeMap<String, u32>;

/// Counts the failures of each name.
pub fn known_failures<'a>(names: impl Iterator<Item = &'a String>) -> KnownFailures {
    let mut known = KnownFailures::new();
    for name in names {
        *known.entry(name.clone()).or_default() += 1;
    }
    known
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Pass,
    Fail,
    Ignored,
}

/// The two suites of one tree.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct TestRun {
    /// The nextest suite.
    pub nextest: Suite,
    /// The doctest suite.
    pub doc: Suite,
}

/// One source tree with its build output.
#[derive(Clone, Copy)]
pub struct TestTree<'a> {
    /// The package folder in a workspace copy. cargo selects the package from
    /// this folder, because `-p name` is ambiguous when a dependency has the
    /// same name.
    pub dir: &'a Path,
    /// The target folder.
    pub target_dir: &'a Path,
    /// The folder for the output files.
    pub logs: &'a Path,
    /// The number of parallel build jobs.
    pub build_jobs: usize,
    /// The memory guard.
    pub guard: &'a Guard,
    /// More compiler flags for each crate of the build.
    pub rustflags: &'a str,
    /// The flags that select the packages of a build and of the doctests.
    pub select: &'a [String],
    /// The flags of the user for each cargo call, for example `--offline`.
    pub cargo_flags: &'a [String],
}

impl TestTree<'_> {
    /// A cargo command for this tree. An instrumented build script writes a
    /// profile, so the command sends each profile to the log folder.
    fn cargo(&self) -> Command {
        let mut command =
            cargo_with_flags(self.dir, self.target_dir, self.build_jobs, self.rustflags);
        if !self.rustflags.is_empty() {
            command.env("LLVM_PROFILE_FILE", self.logs.join("build-%p-%m.profraw"));
        }
        if offline(self.cargo_flags) {
            stay_offline(&mut command);
        }
        command
    }
}

/// What one test run does.
#[derive(Debug, Clone)]
pub struct RunSpec {
    /// The name prefix of the output files.
    pub label: String,
    /// The active mutant of a schema build.
    pub mutant: Option<u64>,
    /// The time limit of the suite.
    pub limit: Duration,
    /// True when the suite stops at the first failure.
    pub fail_fast: bool,
    /// The test processes that run at the same time.
    pub jobs: usize,
    /// The tests that stay out of the run.
    pub exclude: BTreeSet<String>,
    /// The filter of the tests to run. With a value, `exclude` has no effect.
    pub only: Option<String>,
    /// The value of `LLVM_PROFILE_FILE` for the tests.
    pub profile_file: Option<PathBuf>,
    /// A nextest tool config with the order of the tests.
    pub order: Option<PathBuf>,
    /// True when the run removes its output files.
    pub remove_logs: bool,
}

impl RunSpec {
    /// A run of each test with `jobs` processes, with no mutant and with the time
    /// limit of one hour.
    pub fn new(jobs: usize) -> Self {
        Self {
            label: String::new(),
            mutant: None,
            limit: Duration::from_hours(1),
            fail_fast: false,
            jobs,
            exclude: BTreeSet::new(),
            only: None,
            profile_file: None,
            order: None,
            remove_logs: false,
        }
    }
}

/// The files that let nextest run without a call of cargo.
#[derive(Debug, Clone)]
pub struct BuildMeta {
    binaries: PathBuf,
    cargo: PathBuf,
}

/// The JSON of `nextest list --list-type binaries-only`.
#[derive(Deserialize)]
struct BinaryList {
    #[serde(rename = "rust-build-meta")]
    meta: BinaryListMeta,
    #[serde(rename = "rust-binaries")]
    binaries: BTreeMap<String, BinaryListEntry>,
}

#[derive(Deserialize)]
struct BinaryListMeta {
    #[serde(rename = "target-directory")]
    target_directory: PathBuf,
    #[serde(rename = "non-test-binaries", default)]
    non_test_binaries: BTreeMap<String, Vec<NonTestBinary>>,
}

#[derive(Deserialize)]
struct NonTestBinary {
    path: PathBuf,
}

#[derive(Deserialize)]
struct BinaryListEntry {
    #[serde(rename = "binary-id")]
    id: String,
    #[serde(rename = "binary-name")]
    name: String,
    #[serde(rename = "binary-path")]
    path: PathBuf,
}

impl BuildMeta {
    /// Reads the binaries of this build. A path in the list is relative to the
    /// target folder when it is not absolute.
    pub fn read_objects(&self) -> io::Result<Objects> {
        let text = fs::read_to_string(&self.binaries)?;
        let list: BinaryList = serde_json::from_str(&text)?;
        let root = &list.meta.target_directory;
        let mut tests: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for entry in list.binaries.into_values() {
            let package = entry
                .id
                .split_once("::")
                .map_or(entry.id.as_str(), |(package, _)| package);
            let suite = format!("{package}::{}", entry.name);
            tests.entry(suite).or_default().push(root.join(entry.path));
        }
        Ok(Objects {
            tests,
            non_test: list
                .meta
                .non_test_binaries
                .into_values()
                .flatten()
                .map(|binary| root.join(binary.path))
                .collect(),
        })
    }
}

impl BuildMeta {
    /// The cargo flags that build each test binary, by `package::binary`. A
    /// rebuild with these flags builds only the binaries of the selected tests.
    pub fn target_flags(&self) -> io::Result<BTreeMap<String, Vec<String>>> {
        let text = fs::read_to_string(&self.binaries)?;
        let list: BinaryList = serde_json::from_str(&text)?;
        let mut flags: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for entry in list.binaries.into_values() {
            let (package, target) = entry
                .id
                .split_once("::")
                .map_or((entry.id.as_str(), None), |(package, target)| {
                    (package, Some(target))
                });
            let added: Vec<String> = match target {
                None => vec!["--lib".to_owned()],
                Some(target) => {
                    let (flag, name) = [
                        ("bin/", "--bin"),
                        ("example/", "--example"),
                        ("bench/", "--bench"),
                    ]
                    .into_iter()
                    .find_map(|(prefix, flag)| Some((flag, target.strip_prefix(prefix)?)))
                    .unwrap_or(("--test", target));
                    vec![flag.to_owned(), name.to_owned()]
                }
            };
            flags
                .entry(format!("{package}::{}", entry.name))
                .or_default()
                .extend(added);
        }
        Ok(flags)
    }
}

/// The cargo flags that build only the binaries of `suites`. The list is empty,
/// so the build makes each binary, when a suite has no known flags or when no
/// filter selects the suites.
pub fn build_targets(
    targets: Option<&BTreeMap<String, Vec<String>>>,
    suites: Option<&BTreeSet<String>>,
) -> Vec<String> {
    let (Some(targets), Some(suites)) = (targets, suites) else {
        return Vec::new();
    };
    let mut flags = Vec::new();
    for suite in suites {
        let Some(found) = targets.get(suite) else {
            return Vec::new();
        };
        flags.extend(found.iter().cloned());
    }
    flags
}

/// A step of [`prepare`] that failed: why it ended, and its stderr text.
#[derive(Debug)]
pub struct ListFailure {
    /// Why the step ended, for example the time limit or the memory guard.
    reason: String,
    /// The stderr text of the step.
    pub stderr: String,
    /// True when the step ended with an exit code, so the code is its result.
    pub ended: bool,
}

impl ListFailure {
    pub fn new(step: &str, exit: &Exit, limit: Duration, stderr: String) -> Self {
        let reason = match exit {
            Exit::TimedOut => format!(
                "`{step}` passed the time limit of {} seconds",
                limit.as_secs_f64()
            ),
            Exit::Killed(why) => format!("the memory guard stopped `{step}`: {why}"),
            Exit::Code(Some(code)) => format!("`{step}` ended with exit code {code}"),
            Exit::Code(None) => format!("a signal stopped `{step}`"),
        };
        Self {
            reason,
            stderr,
            ended: matches!(exit, Exit::Code(Some(_))),
        }
    }
}

impl std::fmt::Display for ListFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// Builds the tests and lists the binaries. Returns why a step failed, with
/// its stderr text.
pub fn prepare(tree: TestTree<'_>, label: &str) -> io::Result<Result<BuildMeta, ListFailure>> {
    let binaries = tree.logs.join(format!("{label}-binaries.json"));
    let err = tree.logs.join(format!("{label}-binaries.err"));
    let mut command = tree.cargo();
    command.args([
        "nextest",
        "list",
        "--list-type",
        "binaries-only",
        "--message-format",
        "json",
    ]);
    command.args(tree.cargo_flags);
    command.args(tree.select);
    let step = "cargo nextest list";
    // This step builds each test binary, and the first one builds each dependency.
    if let Err(failure) = list_step(command, step, &binaries, &err, BUILD_LIMIT, tree.guard)? {
        return Ok(Err(failure));
    }
    let meta = tree.logs.join(format!("{label}-metadata.json"));
    let err = tree.logs.join(format!("{label}-metadata.err"));
    let mut command = tree.cargo();
    command.args([
        "metadata",
        "--format-version=1",
        "--all-features",
        "--no-deps",
    ]);
    command.args(tree.cargo_flags);
    let step = "cargo metadata";
    if let Err(failure) = list_step(command, step, &meta, &err, METADATA_LIMIT, tree.guard)? {
        return Ok(Err(failure));
    }
    Ok(Ok(BuildMeta {
        binaries,
        cargo: meta,
    }))
}

/// Runs one step of [`prepare`] with its output in two files.
fn list_step(
    command: Command,
    step: &str,
    out: &Path,
    err: &Path,
    limit: Duration,
    guard: &Guard,
) -> io::Result<Result<(), ListFailure>> {
    let exit = run_to_files(command, out, err, limit, guard, Scope::Build)?;
    if exit != Exit::Code(Some(0)) {
        // A stop at the limit can cut a character in two.
        let stderr = String::from_utf8_lossy(&fs::read(err)?).into_owned();
        return Ok(Err(ListFailure::new(step, &exit, limit, stderr)));
    }
    Ok(Ok(()))
}

/// Runs nextest on the prepared binaries. The call runs no build and no cargo
/// command, so it gets no cargo flags. nextest refuses them next to
/// `--binaries-metadata`.
pub fn run_nextest(
    tree: TestTree<'_>,
    meta: &BuildMeta,
    spec: &RunSpec,
) -> io::Result<(Exit, Suite)> {
    let mut command = tree.cargo();
    command
        .env("NEXTEST_EXPERIMENTAL_LIBTEST_JSON", "1")
        .args(["nextest", "run", "--no-tests=pass", "--retries=0"])
        .arg(if spec.fail_fast {
            "--fail-fast"
        } else {
            "--no-fail-fast"
        })
        .arg("--binaries-metadata")
        .arg(&meta.binaries)
        .arg("--cargo-metadata")
        .arg(&meta.cargo)
        .args([
            "-j",
            &spec.jobs.to_string(),
            "--message-format",
            "libtest-json",
        ]);
    if let Some(filter) = spec.only.clone().or_else(|| exclude_filter(&spec.exclude)) {
        command.args(["-E", &filter]);
    }
    if let Some(order) = &spec.order {
        command.arg("--tool-config-file").arg(tool_config(order));
    }
    if let Some(profile) = &spec.profile_file {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    // This run builds nothing, and a test that starts cargo gets a plain compiler.
    wrapper::remove(&mut command);
    activate(&mut command, tree, spec)?;
    let out = tree.logs.join(format!("{}-nextest.json", spec.label));
    let err = tree.logs.join(format!("{}-nextest.err", spec.label));
    let start = Instant::now();
    let exit = run_to_files(command, &out, &err, spec.limit, tree.guard, Scope::Tests)?;
    let status = match exit {
        Exit::TimedOut | Exit::Killed(_) => SuiteStatus::TimedOut,
        Exit::Code(Some(0 | NEXTEST_TESTS_FAILED)) => SuiteStatus::Completed,
        Exit::Code(_) => SuiteStatus::DidNotRun,
    };
    let mut suite = parse_nextest(&fs::read_to_string(&out)?, status);
    suite.elapsed_ms = elapsed_ms(start);
    if spec.remove_logs {
        remove_logs(&[out, err, record_path(tree, spec)]);
    }
    Ok((exit, suite))
}

/// Selects the mutant of `spec` in `command`.
fn activate(command: &mut Command, tree: TestTree<'_>, spec: &RunSpec) -> io::Result<()> {
    let Some(mutant) = spec.mutant else {
        return Ok(());
    };
    with_active_mutant(command, &record_path(tree, spec), mutant)
}

/// The file that holds the record of the active mutant.
fn record_path(tree: TestTree<'_>, spec: &RunSpec) -> PathBuf {
    tree.logs.join(format!("{}.active", spec.label))
}

/// The filter that leaves out `exclude`. Each term has the package and the binary:
/// a test with the same name in another binary stays in the run. A name that a
/// filter cannot hold also leaves out the same name in another binary, and that only
/// loses a test.
fn exclude_filter(exclude: &BTreeSet<String>) -> Option<String> {
    if exclude.is_empty() {
        return None;
    }
    let terms: Vec<String> = exclude
        .iter()
        .map(|name| match TestName::parse(name) {
            Some(parsed) => format!("({})", parsed.filter()),
            None => {
                let test = name
                    .rsplit_once('$')
                    .map_or(name.as_str(), |(_, test)| test);
                format!("test(={})", escape_filter(test))
            }
        })
        .collect();
    Some(format!("not ({})", terms.join(" | ")))
}

/// The argument of `--tool-config-file`.
fn tool_config(path: &Path) -> OsString {
    let mut value = OsString::from("cargo-fallow:");
    value.push(path);
    value
}

/// A test name of the JSON of nextest: `package::binary$test`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestName<'a> {
    /// The package.
    pub package: &'a str,
    /// The name of the test binary.
    pub binary: &'a str,
    /// The name of the test.
    pub test: &'a str,
}

impl<'a> TestName<'a> {
    /// Reads a name. A package name and a binary name have no `$` and no `:`. A
    /// custom test harness can use any text as a name. Such a name gets `None`,
    /// because a filter that nextest refuses stops each run that has the filter.
    pub fn parse(name: &'a str) -> Option<Self> {
        let (suite, test) = name.split_once('$')?;
        let (package, binary) = suite.split_once("::")?;
        let plain = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.');
        if !name.replacen('$', "", 1).chars().all(plain) {
            return None;
        }
        Some(Self {
            package,
            binary,
            test,
        })
    }

    /// The filter of the binary of this test.
    pub fn binary_filter(&self) -> String {
        format!(
            "package(={}) & binary(={})",
            escape_filter(self.package),
            escape_filter(self.binary)
        )
    }

    /// The filter of this test. A bin target and a test target with one name share
    /// this filter, and that only runs one more test.
    pub fn filter(&self) -> String {
        format!(
            "{} & test(={})",
            self.binary_filter(),
            escape_filter(self.test)
        )
    }
}

/// A longer filter does not fit in one command-line argument. Linux allows
/// 128 KiB per argument and Windows allows 32 KiB for the full command line.
#[cfg(windows)]
const MAX_FILTER_BYTES: usize = 24 * 1024;
#[cfg(not(windows))]
const MAX_FILTER_BYTES: usize = 96 * 1024;

/// The filter that selects `names`, grouped by binary. Returns `None` when a
/// name cannot form a filter or the filter exceeds the argument size limit.
pub fn only_filter<'a>(names: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut by_binary: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for name in names {
        let parsed = TestName::parse(name)?;
        by_binary
            .entry(parsed.binary_filter())
            .or_default()
            .insert(parsed.test);
    }
    let mut out = String::new();
    for (binary, tests) in by_binary {
        if !out.is_empty() {
            out.push_str(" | ");
        }
        // A write to a `String` cannot fail.
        let _ = write!(out, "({binary} & (");
        let mut first = true;
        for test in tests {
            if !first {
                out.push_str(" | ");
            }
            first = false;
            let _ = write!(out, "test(={})", escape_filter(test));
            if out.len() > MAX_FILTER_BYTES {
                return None;
            }
        }
        out.push_str("))");
        if out.len() > MAX_FILTER_BYTES {
            return None;
        }
    }
    Some(out)
}

/// One nextest filter for `names`. Returns `None` when the list is empty, a
/// name cannot form a filter, the filter exceeds the argument limit, or
/// `alone` reports that a test does not pass alone with no mutant.
pub fn filter_of_each(names: &[String], alone: impl Fn(&str) -> bool) -> Option<String> {
    if names.is_empty() || !names.iter().all(|name| alone(name)) {
        return None;
    }
    if let [one] = names {
        return TestName::parse(one)
            .map(|name| name.filter())
            .filter(|filter| filter.len() <= MAX_FILTER_BYTES);
    }
    only_filter(names.iter().map(String::as_str))
}

/// Escapes a text for a filter of nextest.
pub fn escape_filter(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '(' | ')' | ',' | '\\' | '/' | '|' | '&' | ' ') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// A mutant run writes one file per mutant, so a large crate does not fill the
/// disk. A failed removal only leaves a file in a work folder.
fn remove_logs(paths: &[PathBuf]) {
    for path in paths {
        let _ = fs::remove_file(path);
    }
}

#[derive(Deserialize)]
struct NextestLine {
    #[serde(rename = "type")]
    kind: String,
    event: String,
    name: Option<String>,
    exec_time: Option<f64>,
    reason: Option<String>,
}

/// The reason of nextest for a test that its config ended.
const TIME_LIMIT_REASON: &str = "time limit exceeded";

fn parse_nextest(stdout: &str, status: SuiteStatus) -> Suite {
    let mut suite = Suite::new(status);
    for line in stdout.lines() {
        let Ok(parsed) = serde_json::from_str::<NextestLine>(line) else {
            continue;
        };
        let Some(name) = parsed.name.filter(|_| parsed.kind == "test") else {
            continue;
        };
        let outcome = match parsed.event.as_str() {
            "started" => {
                suite.started += 1;
                continue;
            }
            "ok" => Outcome::Pass,
            "failed" | "timeout" => Outcome::Fail,
            "ignored" => Outcome::Ignored,
            _ => continue,
        };
        suite.record(&name, outcome);
        if parsed.event == "timeout" || parsed.reason.as_deref() == Some(TIME_LIMIT_REASON) {
            suite.timed_out.insert(name.clone());
        }
        if outcome == Outcome::Pass
            && let Some(seconds) = parsed.exec_time
        {
            suite.times.insert(name, seconds_to_ms(seconds));
        }
    }
    suite
}

/// A time from the JSON of nextest. A value that is not a time counts as 0.
fn seconds_to_ms(seconds: f64) -> u64 {
    Duration::try_from_secs_f64(seconds).map_or(0, |time| {
        u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Runs the doctests of the tree.
pub fn run_doctests(tree: TestTree<'_>, spec: &RunSpec) -> io::Result<(Exit, Suite)> {
    let mut command = tree.cargo();
    command.args(["test", "--doc", "--no-fail-fast"]);
    command.args(tree.cargo_flags);
    command.args(tree.select);
    command.args(["--", "--test-threads", &spec.jobs.to_string()]);
    activate(&mut command, tree, spec)?;
    let out = tree.logs.join(format!("{}-doc.out", spec.label));
    let err = tree.logs.join(format!("{}-doc.err", spec.label));
    let start = Instant::now();
    let exit = run_to_files(command, &out, &err, spec.limit, tree.guard, Scope::Tests)?;
    let suite = parse_doctests(&fs::read_to_string(&out)?);
    let errors = fs::read_to_string(&err)?;
    let status = match exit {
        Exit::TimedOut | Exit::Killed(_) => SuiteStatus::TimedOut,
        Exit::Code(Some(0)) => SuiteStatus::Completed,
        // cargo refuses `--doc` for a package with no library.
        Exit::Code(_) if errors.contains("no library targets found") => SuiteStatus::Completed,
        Exit::Code(_) if suite.pass + suite.fail > 0 => SuiteStatus::Completed,
        Exit::Code(_) => SuiteStatus::DidNotRun,
    };
    if spec.remove_logs {
        remove_logs(&[out, err, record_path(tree, spec)]);
    }
    Ok((
        exit,
        Suite {
            status,
            elapsed_ms: elapsed_ms(start),
            ..suite
        },
    ))
}

/// Reads the text of a doctest run. libtest has no JSON format on stable. The
/// name leaves out the line number, because a schema can move a doctest. The
/// file path in the name has `/` separators on each system.
fn parse_doctests(stdout: &str) -> Suite {
    let mut suite = Suite::new(SuiteStatus::Completed);
    for line in stdout.lines() {
        let Some((name, result)) = line
            .strip_prefix("test ")
            .and_then(|rest| rest.rsplit_once(" ... "))
        else {
            continue;
        };
        let outcome = match result {
            "ok" => Outcome::Pass,
            "FAILED" => Outcome::Fail,
            result if result.starts_with("ignored") => Outcome::Ignored,
            _ => continue,
        };
        let name = if cfg!(windows) {
            slash_file_path(name)
        } else {
            name.to_owned()
        };
        suite.record(&strip_line_number(&name), outcome);
    }
    suite
}

/// The first failure of a run that a run with no mutant does not have.
pub fn new_failure<'a>(suite: &'a Suite, known: &KnownFailures) -> Option<&'a str> {
    new_failures(suite, known).into_iter().next()
}

/// Each failure of a run that a run with no mutant does not have, in the order of
/// the results, each name once.
pub fn new_failures<'a>(suite: &'a Suite, known: &KnownFailures) -> Vec<&'a str> {
    let mut seen: BTreeMap<&str, u32> = BTreeMap::new();
    let mut found: Vec<&str> = Vec::new();
    for name in suite.failed.iter().map(String::as_str) {
        let count = seen.entry(name).or_default();
        *count += 1;
        if *count > known.get(name).copied().unwrap_or(0) && !found.contains(&name) {
            found.push(name);
        }
    }
    found
}

/// Each new failure of a run but a test that the config of the project ended at
/// its time limit: such a test failed no assert, so it is no killer.
pub fn killers<'a>(suite: &'a Suite, known: &KnownFailures) -> Vec<&'a str> {
    let mut killers = new_failures(suite, known);
    killers.retain(|name| !suite.timed_out.contains(*name));
    killers
}

/// The verdict of one suite with an active mutant, or `None` when each test that
/// counts passed. A test in `known` fails with no mutant, so it decides nothing.
pub fn classify(
    runner: &str,
    exit: &Exit,
    suite: &Suite,
    known: &KnownFailures,
) -> Option<Verdict> {
    let code = match exit {
        Exit::Killed(reason) => {
            return Some(Verdict::with_reason(
                Status::RuntimeError,
                reason.to_string(),
            ));
        }
        Exit::TimedOut => return Some(Verdict::new(Status::Timeout)),
        Exit::Code(Some(0)) => return None,
        Exit::Code(code) => code,
    };
    let found = killers(suite, known);
    if !found.is_empty() {
        let names = found
            .into_iter()
            .map(|name| name.replace('$', " "))
            .collect();
        return Some(Verdict::killed_by_each(names));
    }
    if new_failure(suite, known).is_some() {
        return Some(Verdict::with_reason(
            Status::Timeout,
            "the nextest config of the project ended the test at its time limit",
        ));
    }
    if !suite.failed.is_empty() {
        return None;
    }
    if suite.status == SuiteStatus::Completed && *code != Some(NEXTEST_TESTS_FAILED) {
        return None;
    }
    let text = code.map_or_else(|| "a signal".to_owned(), |code| format!("exit code {code}"));
    Some(Verdict::with_reason(
        Status::RuntimeError,
        format!("{runner} ended with {text} and no failed test"),
    ))
}

/// Gives the file path of a doctest name `/` separators. The path ends at the last
/// ` - ` before the line number, because a folder name can also hold ` - `.
fn slash_file_path(name: &str) -> String {
    let head = name.rsplit_once("(line ").map_or(name, |(head, _)| head);
    let (file, rest) = name.split_at(head.rfind(" - ").unwrap_or(0));
    format!("{}{rest}", file.replace('\\', "/"))
}

/// `src/lib.rs - f (line 12) - compile fail` gives `src/lib.rs - f - compile fail`.
fn strip_line_number(name: &str) -> String {
    let Some((head, tail)) = name.split_once(" (line ") else {
        return name.to_owned();
    };
    let tail = tail.split_once(')').map_or("", |(_, rest)| rest);
    format!("{head}{tail}")
}

/// The comparison of a clean run and a schema run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct Comparison {
    /// The tests that pass in the clean run and do not pass in the schema run.
    pub regressions: Vec<String>,
    /// True when both runs completed and `regressions` is empty.
    pub tests_pass_with_schema: bool,
}

/// The tests that fail in a run.
pub fn failures(run: &TestRun) -> BTreeSet<String> {
    run.nextest
        .failed
        .iter()
        .chain(&run.doc.failed)
        .cloned()
        .collect()
}

/// Compares the two runs.
pub fn compare(clean: &TestRun, schema: &TestRun, doctests: bool) -> Comparison {
    let mut regressions = lost_passes(&clean.nextest, &schema.nextest);
    if doctests {
        regressions.extend(lost_passes(&clean.doc, &schema.doc));
    }
    let completed = [clean, schema].iter().all(|run| {
        run.nextest.status == SuiteStatus::Completed
            && (!doctests || run.doc.status == SuiteStatus::Completed)
    });
    Comparison {
        tests_pass_with_schema: completed && regressions.is_empty(),
        regressions,
    }
}

/// The tests with fewer passes in `schema` than in `clean`.
pub fn lost_passes(clean: &Suite, schema: &Suite) -> Vec<String> {
    clean
        .passes
        .iter()
        .filter(|&(name, &passes)| schema.passes.get(name).copied().unwrap_or(0) < passes)
        .map(|(name, _)| name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mutation::guard::KillReason;
    use crate::mutation::process::shell;

    fn suite(tests: &[(&str, Outcome)]) -> Suite {
        let mut suite = Suite::new(SuiteStatus::Completed);
        for (name, outcome) in tests {
            suite.record(name, *outcome);
        }
        suite
    }

    fn run(nextest: Suite) -> TestRun {
        TestRun {
            nextest,
            doc: Suite::new(SuiteStatus::Completed),
        }
    }

    /// Runs a script of the shell as one listing step and returns the text of its
    /// failure. The folder of the step has the file `bytes`, which is not UTF-8.
    fn failed_step(unix: &str, windows: &str, limit: Duration) -> String {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        let Ok(()) = std::fs::write(dir.path().join("bytes"), b"boom\xff") else {
            panic!("write a file");
        };
        let (out, err) = (dir.path().join("out"), dir.path().join("err"));
        let mut command = shell(unix, windows);
        command.current_dir(dir.path());
        match list_step(command, "sh", &out, &err, limit, &Guard::disabled()) {
            Ok(Err(failure)) => failure.to_string(),
            Ok(Ok(())) => panic!("the step must fail"),
            Err(err) => panic!("the shell must start: {err}"),
        }
    }

    #[test]
    fn a_listing_step_over_the_limit_reports_the_limit() {
        let text = failed_step("sleep 5", "ping -n 6 127.0.0.1", Duration::from_millis(200));
        assert!(text.contains("time limit of 0.2 seconds"), "{text}");
    }

    #[test]
    fn a_listing_step_with_bytes_that_are_not_utf8_keeps_the_reason() {
        let text = failed_step(
            "cat bytes >&2; exit 101",
            "type bytes>&2&exit /b 101",
            Duration::from_secs(30),
        );
        assert!(text.contains("exit code 101"), "{text}");
    }

    #[test]
    fn a_failed_listing_step_reports_its_exit_code() {
        let text = failed_step(
            "echo boom >&2; exit 101",
            "echo boom>&2&exit /b 101",
            Duration::from_secs(30),
        );
        assert!(text.contains("exit code 101"), "{text}");
    }

    #[test]
    fn a_listing_step_that_the_guard_stops_names_the_guard() {
        let exit = Exit::Killed(KillReason::Blind);
        let failure = ListFailure::new("cargo metadata", &exit, METADATA_LIMIT, String::new());
        assert_eq!(
            failure.to_string(),
            "the memory guard stopped `cargo metadata`: memory guard: it cannot read the memory data"
        );
    }

    #[test]
    fn nextest_lines_are_counted() {
        let stdout = concat!(
            "not json\n",
            r#"{"type":"suite","event":"started","test_count":3}"#,
            "\n",
            r#"{"type":"test","event":"started","name":"p::p$a"}"#,
            "\n",
            r#"{"type":"test","event":"ok","name":"p::p$a","exec_time":0.1}"#,
            "\n",
            r#"{"type":"test","event":"failed","name":"p::p$b"}"#,
            "\n",
            r#"{"type":"test","event":"ignored","name":"p::p$c"}"#,
            "\n",
            r#"{"type":"suite","event":"failed","passed":1,"failed":1}"#,
            "\n",
        );
        let parsed = parse_nextest(stdout, SuiteStatus::Completed);
        assert_eq!((parsed.pass, parsed.fail, parsed.ignored), (1, 1, 1));
        assert_eq!(parsed.passes.get("p::p$a"), Some(&1));
        assert_eq!(parsed.passes.get("p::p$b"), Some(&0));
        assert_eq!(parsed.times.get("p::p$a"), Some(&100));
        assert_eq!(parsed.times.get("p::p$b"), None);
    }

    #[test]
    fn a_test_name_has_three_parts() {
        let name = TestName::parse("my-p::my_p$t::a").filter(|name| name.test == "t::a");
        assert_eq!(
            name.map(|name| name.filter()).as_deref(),
            Some("package(=my-p) & binary(=my_p) & test(=t::a)")
        );
        assert_eq!(TestName::parse("no-dollar::x"), None);
        assert_eq!(TestName::parse("no-suite$t"), None);
        assert_eq!(TestName::parse("p::b$a test (with) text"), None);
    }

    #[test]
    fn a_time_that_is_not_a_time_counts_as_zero() {
        assert_eq!(seconds_to_ms(-1.0), 0);
        assert_eq!(seconds_to_ms(f64::NAN), 0);
        assert_eq!(seconds_to_ms(1.5), 1500);
    }

    #[test]
    fn the_binary_list_gives_the_objects() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        let binaries = dir.path().join("list.json");
        let text = r#"{"rust-build-meta":{"target-directory":"/t","non-test-binaries":{"p":[{"name":"m","path":"debug/m"}]}},"rust-binaries":{"x":{"binary-id":"p::bin/x","binary-name":"x","binary-path":"/t/debug/deps/x"},"l":{"binary-id":"my-p","binary-name":"my_p","binary-path":"/t/debug/deps/l"}}}"#;
        let Ok(()) = fs::write(&binaries, text) else {
            panic!("write the list");
        };
        let meta = BuildMeta {
            binaries,
            cargo: PathBuf::new(),
        };
        let Ok(objects) = meta.read_objects() else {
            panic!("the list is valid");
        };
        assert_eq!(objects.tests["p::x"], [Path::new("/t/debug/deps/x")]);
        assert_eq!(objects.tests["my-p::my_p"], [Path::new("/t/debug/deps/l")]);
        assert_eq!(objects.non_test, [Path::new("/t/debug/m")]);
    }

    #[test]
    fn a_rebuild_builds_only_the_binaries_of_the_selected_tests() {
        let targets: BTreeMap<String, Vec<String>> = [
            ("p::p", vec!["--lib"]),
            ("p::it", vec!["--test", "it"]),
            ("p::x", vec!["--bin", "x", "--test", "x"]),
        ]
        .into_iter()
        .map(|(suite, flags)| {
            (
                suite.to_owned(),
                flags.into_iter().map(str::to_owned).collect(),
            )
        })
        .collect();
        let suites = |names: &[&str]| -> BTreeSet<String> {
            names.iter().map(|name| (*name).to_owned()).collect()
        };
        assert_eq!(
            build_targets(Some(&targets), Some(&suites(&["p::it", "p::p"]))),
            ["--test", "it", "--lib"]
        );
        assert_eq!(
            build_targets(Some(&targets), Some(&suites(&["p::x"]))),
            ["--bin", "x", "--test", "x"]
        );
        // An unknown binary, no filter, no test or no list: the whole build.
        assert!(build_targets(Some(&targets), Some(&suites(&["p::it", "q::q"]))).is_empty());
        assert!(build_targets(Some(&targets), None).is_empty());
        assert!(build_targets(Some(&targets), Some(&suites(&[]))).is_empty());
        assert!(build_targets(None, Some(&suites(&["p::it"]))).is_empty());
    }

    #[test]
    fn the_binary_list_gives_the_cargo_flags_of_each_suite() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        let binaries = dir.path().join("list.json");
        let text = r#"{"rust-build-meta":{"target-directory":"/t"},"rust-binaries":{
            "a":{"binary-id":"p::bin/x","binary-name":"x","binary-path":"/t/a"},
            "b":{"binary-id":"my-p","binary-name":"my_p","binary-path":"/t/b"},
            "c":{"binary-id":"p::it-one","binary-name":"it-one","binary-path":"/t/c"},
            "d":{"binary-id":"p::example/e","binary-name":"e","binary-path":"/t/d"},
            "e":{"binary-id":"p::bench/b","binary-name":"b","binary-path":"/t/e"},
            "f":{"binary-id":"p::x","binary-name":"x","binary-path":"/t/f"}}}"#;
        let Ok(()) = fs::write(&binaries, text) else {
            panic!("write the list");
        };
        let meta = BuildMeta {
            binaries,
            cargo: PathBuf::new(),
        };
        let Ok(flags) = meta.target_flags() else {
            panic!("the list is valid");
        };
        let strings = |items: &[&str]| -> Vec<String> {
            items.iter().map(|item| (*item).to_owned()).collect()
        };
        assert_eq!(flags["my-p::my_p"], strings(&["--lib"]));
        assert_eq!(flags["p::it-one"], strings(&["--test", "it-one"]));
        assert_eq!(flags["p::e"], strings(&["--example", "e"]));
        assert_eq!(flags["p::b"], strings(&["--bench", "b"]));
        // A bin target and a test target can share a name, and a suite then
        // needs both.
        assert_eq!(flags["p::x"], strings(&["--bin", "x", "--test", "x"]));
    }

    #[test]
    fn doctest_lines_are_counted_and_names_lose_the_line() {
        let stdout = "\nrunning 5 tests\n\
                      test src/lib.rs - (line 1) ... ok\n\
                      test src/lib.rs - f (line 2) ... ok\n\
                      test src/lib.rs - f (line 9) ... ok\n\
                      test src/lib.rs - g (line 12) - compile fail ... FAILED\n\
                      test src/lib.rs - h (line 14) ... ignored, reason\n\
                      test result: FAILED. 3 passed; 1 failed\n";
        let parsed = parse_doctests(stdout);
        assert_eq!((parsed.pass, parsed.fail, parsed.ignored), (3, 1, 1));
        assert_eq!(parsed.passes.get("src/lib.rs -"), Some(&1));
        assert_eq!(parsed.passes.get("src/lib.rs - f"), Some(&2));
        assert_eq!(parsed.passes.get("src/lib.rs - g - compile fail"), Some(&0));
    }

    #[test]
    fn the_file_path_of_a_doctest_name_gets_slashes() {
        for (name, expected) in [
            (r"src\lib.rs - (line 1)", "src/lib.rs - (line 1)"),
            (
                r"src\a - b\mod.rs - f (line 3) - compile",
                "src/a - b/mod.rs - f (line 3) - compile",
            ),
        ] {
            assert_eq!(slash_file_path(name), expected);
        }
    }

    #[test]
    fn exclude_filter_keeps_the_binary_and_escapes() {
        assert_eq!(exclude_filter(&BTreeSet::new()), None);
        let names: BTreeSet<String> = ["p::p$t::a".to_owned(), "b(x, 1)".to_owned()].into();
        assert_eq!(
            exclude_filter(&names).as_deref(),
            Some("not (test(=b\\(x\\,\\ 1\\)) | (package(=p) & binary(=p) & test(=t::a)))")
        );
    }

    #[test]
    fn a_second_failure_of_a_known_doctest_name_is_new() {
        let suite = failed_suite(&["src/lib.rs - f", "src/lib.rs - f"]);
        let known = known_failures(["src/lib.rs - f".to_owned()].iter());
        assert_eq!(new_failure(&suite, &known), Some("src/lib.rs - f"));
        let known = known_failures(suite.failed.iter());
        assert_eq!(new_failure(&suite, &known), None);
    }

    #[test]
    fn a_test_that_the_config_ends_is_a_timeout_and_not_a_kill() {
        let stdout = concat!(
            r#"{"type":"test","event":"started","name":"p::p$a"}"#,
            "\n",
            r#"{"type":"test","event":"failed","name":"p::p$a","reason":"time limit exceeded"}"#,
            "\n",
        );
        let suite = parse_nextest(stdout, SuiteStatus::Completed);
        let status = verdict(&Exit::Code(Some(100)), &suite, &[]).map(|verdict| verdict.status);
        assert_eq!(status, Some(Status::Timeout));
        assert_eq!(suite.tests_run(), 1);
    }

    #[test]
    fn a_started_test_with_no_result_counts_as_run() {
        let stdout = r#"{"type":"test","event":"started","name":"p::p$a"}"#;
        assert_eq!(parse_nextest(stdout, SuiteStatus::Completed).tests_run(), 1);
        assert_eq!(parse_nextest("", SuiteStatus::TimedOut).tests_run(), 1);
        assert_eq!(parse_nextest("", SuiteStatus::Completed).tests_run(), 0);
    }

    fn failed_suite(names: &[&str]) -> Suite {
        let mut suite = Suite::new(SuiteStatus::Completed);
        for name in names {
            suite.record(name, Outcome::Fail);
        }
        suite
    }

    fn verdict(exit: &Exit, suite: &Suite, known: &[&str]) -> Option<Verdict> {
        let names: Vec<String> = known.iter().map(|name| (*name).to_owned()).collect();
        classify("nextest", exit, suite, &known_failures(names.iter()))
    }

    #[test]
    fn exit_zero_decides_nothing() {
        let suite = failed_suite(&[]);
        assert_eq!(verdict(&Exit::Code(Some(0)), &suite, &[]), None);
    }

    #[test]
    fn each_new_failure_is_a_killer_once_in_the_order_of_its_results() {
        let suite = failed_suite(&["old", "p::p$a", "p::p$b", "p::p$a"]);
        let result = verdict(&Exit::Code(Some(100)), &suite, &["old"]);
        assert_eq!(
            result,
            Some(Verdict::killed_by_each(vec![
                "p::p a".to_owned(),
                "p::p b".to_owned()
            ]))
        );
        assert_eq!(result.and_then(|v| v.killed_by), Some("p::p a".to_owned()));
        // A known failure that fails more often than with no mutant is new too.
        let twice = failed_suite(&["old", "old"]);
        assert_eq!(
            verdict(&Exit::Code(Some(100)), &twice, &["old"]),
            Some(Verdict::killed("old"))
        );
    }

    #[test]
    fn a_timed_out_test_does_not_hide_a_killer_that_finishes_later() {
        let stdout = concat!(
            r#"{"type":"test","event":"started","name":"p::p$slow"}"#,
            "\n",
            r#"{"type":"test","event":"failed","name":"p::p$slow","reason":"time limit exceeded"}"#,
            "\n",
            r#"{"type":"test","event":"started","name":"p::p$fast"}"#,
            "\n",
            r#"{"type":"test","event":"failed","name":"p::p$fast"}"#,
            "\n",
        );
        let suite = parse_nextest(stdout, SuiteStatus::Completed);
        assert_eq!(
            verdict(&Exit::Code(Some(100)), &suite, &[]),
            Some(Verdict::killed("p::p fast"))
        );
    }

    #[test]
    fn only_a_known_failure_decides_nothing() {
        let suite = failed_suite(&["old"]);
        assert_eq!(verdict(&Exit::Code(Some(100)), &suite, &["old"]), None);
    }

    #[test]
    fn a_timeout_and_a_guard_kill_have_their_own_status() {
        let suite = failed_suite(&["x"]);
        let timeout = verdict(&Exit::TimedOut, &suite, &[]);
        assert_eq!(timeout, Some(Verdict::new(Status::Timeout)));
        let killed = verdict(&Exit::Killed(KillReason::Blind), &suite, &[]);
        assert_eq!(
            killed.map(|verdict| verdict.status),
            Some(Status::RuntimeError)
        );
    }

    #[test]
    fn a_runner_failure_without_a_test_is_a_runtime_error() {
        let suite = Suite::new(SuiteStatus::DidNotRun);
        for (exit, text) in [
            (Exit::Code(Some(104)), "exit code 104"),
            (Exit::Code(None), "a signal"),
        ] {
            let result = verdict(&exit, &suite, &[]);
            let reason = result
                .and_then(|verdict| verdict.reason)
                .unwrap_or_default();
            assert!(reason.contains(text), "{reason}");
        }
    }

    #[test]
    fn lost_pass_is_a_regression() {
        let clean = run(suite(&[("a", Outcome::Pass), ("b", Outcome::Pass)]));
        let schema = run(suite(&[("a", Outcome::Pass), ("b", Outcome::Fail)]));
        let result = compare(&clean, &schema, true);
        assert_eq!(result.regressions, ["b"]);
        assert!(!result.tests_pass_with_schema);
    }

    #[test]
    fn missing_test_is_a_regression() {
        let result = compare(&run(suite(&[("a", Outcome::Pass)])), &run(suite(&[])), true);
        assert_eq!(result.regressions, ["a"]);
    }

    #[test]
    fn same_failure_in_both_runs_is_no_regression() {
        let clean = run(suite(&[("a", Outcome::Fail)]));
        let schema = run(suite(&[("a", Outcome::Fail)]));
        assert!(compare(&clean, &schema, true).tests_pass_with_schema);
    }

    #[test]
    fn suite_that_did_not_complete_fails_the_comparison() {
        let clean = run(Suite::new(SuiteStatus::Completed));
        let schema = run(Suite::new(SuiteStatus::TimedOut));
        let result = compare(&clean, &schema, true);
        assert!(result.regressions.is_empty());
        assert!(!result.tests_pass_with_schema);
    }

    #[test]
    fn a_filter_of_each_killer_needs_each_killer_to_pass_alone() {
        let names = ["p::b$one".to_owned(), "p::b$two".to_owned()];
        let each = filter_of_each(&names, |_| true);
        assert_eq!(
            each.as_deref(),
            Some("(package(=p) & binary(=b) & (test(=one) | test(=two)))")
        );
        let one = |name: &str| TestName::parse(name).map_or_default(|n| n.filter());
        let first = filter_of_each(&names[..1], |_| true);
        assert_eq!(
            first,
            Some(one("p::b$one")),
            "one killer uses its plain filter without outer parentheses"
        );
        assert_eq!(filter_of_each(&names, |name| name.ends_with("one")), None);
        assert_eq!(filter_of_each(&["a doctest".to_owned()], |_| true), None);
        assert_eq!(filter_of_each(&[], |_| true), None);

        let many: Vec<String> = (0..20_000)
            .map(|n| format!("p::b$test_number_{n}"))
            .collect();
        assert_eq!(filter_of_each(&many, |_| true), None);
    }
}
