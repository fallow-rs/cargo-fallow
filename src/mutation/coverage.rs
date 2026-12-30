//! Builds the map from each test to the lines that it executes.
//!
//! One build has `-C instrument-coverage`. Each test then runs alone through
//! nextest, with its own profile folder. A separate pool converts the profiles
//! to line ranges. The queue has a limit because one profile can be 20 MB.
//!
//! A map must never say that a test reaches nothing when the data is only
//! missing. So a test with no usable data stays out of the map, and each mutant
//! runs a test that the map does not know.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::mutation::guard::Scope;
use crate::mutation::process::{Exit, new_command, run_to_files};
use crate::mutation::testrun::{
    BuildMeta, NEXTEST_TESTS_FAILED, RunSpec, TestName, TestTree, run_nextest,
};

/// The version of the map layout. A change of the layout changes this value.
pub const MAP_FORMAT: u32 = 2;
/// The compiler flag of the coverage build.
pub const INSTRUMENT: &str = "-C instrument-coverage";
/// The time limit of one call of an LLVM tool.
const TOOL_LIMIT: Duration = Duration::from_mins(10);
/// An instrumented test is slower than a plain one. This limit only stops a test
/// that hangs, so it is far above the baseline.
const COVERAGE_FACTOR: u32 = 20;
/// The shortest time limit of one coverage run.
const MIN_COVERAGE_LIMIT: Duration = Duration::from_mins(1);

/// A closed range of lines, from 1.
pub type LineRange = (u32, u32);

/// The LLVM tools of the active toolchain.
#[derive(Debug, Clone)]
pub struct Tools {
    profdata: PathBuf,
    cov: PathBuf,
}

impl Tools {
    /// The path of `llvm-profdata`.
    pub fn profdata(&self) -> &Path {
        &self.profdata
    }

    /// The path of `llvm-cov`.
    pub fn cov(&self) -> &Path {
        &self.cov
    }
}

/// The output of `rustc -vV` in `dir`, so that the toolchain file of the project
/// applies. The value is empty when the call fails.
pub fn rustc_version(dir: &Path) -> String {
    rustc(dir, &["-vV"]).unwrap_or_default()
}

fn rustc(dir: &Path, args: &[&str]) -> Option<String> {
    let program = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = new_command(program)
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Finds the LLVM tools in the sysroot of the active toolchain. The error names
/// the first tool that is missing.
pub fn find_tools(dir: &Path) -> Result<Tools, String> {
    let sysroot = rustc(dir, &["--print", "sysroot"])
        .ok_or_else(|| "`rustc --print sysroot` failed".to_owned())?;
    let version = rustc_version(dir);
    let host = version
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .ok_or_else(|| "`rustc -vV` does not name the host".to_owned())?;
    let bin = Path::new(sysroot.trim_end_matches(['\r', '\n']))
        .join("lib/rustlib")
        .join(host)
        .join("bin");
    let tool = |name: &str| {
        let path = bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        if path.is_file() {
            Ok(path)
        } else {
            Err(format!("cannot find `{name}` in `{}`", bin.display()))
        }
    };
    Ok(Tools {
        profdata: tool("llvm-profdata")?,
        cov: tool("llvm-cov")?,
    })
}

/// The lines of one file in the map.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCoverage {
    /// The lines with coverage data in any test.
    known: Vec<LineRange>,
    /// The lines that each test executes, by the index of the test.
    hits: BTreeMap<u32, Vec<LineRange>>,
}

/// The tests that execute some lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineTests {
    /// No test has data on these lines, so the map says nothing about them.
    NoData,
    /// The map has data, and these tests execute a line.
    Tests(BTreeSet<u32>),
}

/// The map from each test to the lines that it executes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageMap {
    /// The layout version.
    pub format: u32,
    /// The tests with data, as the full nextest names.
    pub tests: Vec<String>,
    /// The tests with no usable data, as the full nextest names.
    pub unmapped: Vec<String>,
    /// The tests that fail when they run alone with no mutant, and pass in the
    /// baseline. Such a test needs another test, so its result says nothing about a
    /// mutant in a run of selected tests.
    pub fail_alone: Vec<String>,
    /// The data of each file, by the path from the workspace root.
    pub files: BTreeMap<String, FileCoverage>,
}

impl CoverageMap {
    /// The tests that execute a line in the closed range, from the first to the
    /// last line of the mutated text.
    pub fn tests_on(&self, file: &str, lines: LineRange) -> LineTests {
        let Some(found) = self.files.get(file) else {
            return LineTests::NoData;
        };
        if !overlaps(&found.known, lines) {
            return LineTests::NoData;
        }
        LineTests::Tests(
            found
                .hits
                .iter()
                .filter(|(_, ranges)| overlaps(ranges, lines))
                .map(|(test, _)| *test)
                .collect(),
        )
    }

    /// The number of lines that each test executes and no other test executes, by
    /// the index of the test. Only the files in `files` count. A line in a file's
    /// excluded ranges does not count.
    pub fn own_lines(&self, files: &BTreeMap<String, Vec<LineRange>>) -> Vec<u32> {
        let mut own = vec![0_u32; self.tests.len()];
        for (file, skip) in files {
            let Some(found) = self.files.get(file) else {
                continue;
            };
            for (test, count) in line_tests(found, skip).into_values() {
                if count == 1
                    && let Some(slot) = own.get_mut(test as usize)
                {
                    *slot += 1;
                }
            }
        }
        own
    }
}

/// Each line of `found` outside `skip`, with the first test that executes it and
/// the count of tests that do.
fn line_tests(found: &FileCoverage, skip: &[LineRange]) -> BTreeMap<u32, (u32, u32)> {
    let mut lines: BTreeMap<u32, (u32, u32)> = BTreeMap::new();
    for (test, ranges) in &found.hits {
        for line in ranges.iter().flat_map(|range| range.0..=range.1) {
            if !overlaps(skip, (line, line)) {
                lines.entry(line).or_insert((*test, 0)).1 += 1;
            }
        }
    }
    lines
}

/// True when a sorted list of closed ranges has a line in `lines`.
fn overlaps(ranges: &[LineRange], lines: LineRange) -> bool {
    let at = ranges.partition_point(|range| range.1 < lines.0);
    ranges.get(at).is_some_and(|range| range.0 <= lines.1)
}

/// Joins sorted lines into closed ranges.
fn to_ranges(lines: &BTreeSet<u32>) -> Vec<LineRange> {
    let mut ranges: Vec<LineRange> = Vec::new();
    for &line in lines {
        match ranges.last_mut() {
            Some(last) if last.1 + 1 == line => last.1 = line,
            _ => ranges.push((line, line)),
        }
    }
    ranges
}

/// The lines of one test, from one LCOV text.
#[derive(Debug, Default, PartialEq, Eq)]
struct TestLines {
    /// True when the test executes any line in the export.
    executed_any: bool,
    /// The lines with data in the files of the map.
    known: BTreeMap<String, BTreeSet<u32>>,
    /// The executed lines in the files of the map.
    hit: BTreeMap<String, BTreeSet<u32>>,
}

/// Reads an LCOV text. A path outside `root` or outside `files` only counts for
/// `executed_any`, and a line with another shape does not count.
fn parse_lcov(text: &str, root: &Path, files: &BTreeSet<String>) -> TestLines {
    let mut out = TestLines::default();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("SF:") {
            current = relative_key(root, path).filter(|key| files.contains(key));
        } else if let Some(data) = line.strip_prefix("DA:") {
            let mut fields = data.split(',');
            let Some(number) = fields.next().and_then(|field| field.parse::<u32>().ok()) else {
                continue;
            };
            let executed = fields.next().is_some_and(|count| count != "0");
            out.executed_any |= executed;
            if let Some(key) = &current {
                out.known.entry(key.clone()).or_default().insert(number);
                if executed {
                    out.hit.entry(key.clone()).or_default().insert(number);
                }
            }
        }
    }
    out
}

/// The map key of a path: relative to `root`, with `/` separators.
fn relative_key(root: &Path, path: &str) -> Option<String> {
    let relative = Path::new(path).strip_prefix(root).ok()?;
    Some(relative.to_string_lossy().replace('\\', "/"))
}

/// The inputs of one map.
pub struct MapInput<'a> {
    /// The instrumented tree.
    pub tree: TestTree<'a>,
    /// The instrumented build.
    pub meta: &'a BuildMeta,
    /// The LLVM tools.
    pub tools: &'a Tools,
    /// The tests that pass in the baseline, with their baseline time.
    pub tests: &'a [(String, u64)],
    /// The files with mutants, by the path from the workspace root.
    pub files: &'a BTreeSet<String>,
    /// The workspace root of the instrumented tree.
    pub root: &'a Path,
    /// The test processes that run at the same time.
    pub jobs: usize,
}

/// The result of one map.
#[derive(Debug)]
pub struct Built {
    /// The map.
    pub map: CoverageMap,
    /// False when the memory guard killed a run. Then the map stays out of the
    /// cache, because the next run can have better data.
    pub complete: bool,
}

/// What one test gave.
enum OneTest {
    Mapped(TestLines),
    Unmapped,
    Killed,
    /// Another test or a concurrent conversion can cause a failure.
    Failed {
        during_conversion: bool,
    },
}

/// The coverage runs that go at the same time, for the profiles with the default name.
///
/// A child with an empty environment writes its profile under the default name, in
/// its working folder: the package folder, unless the test sets another. Each run has
/// the same package folder. A run that finds such a file is not always the run that
/// wrote it. The writer is that run or a run that has not ended yet. Each of them is
/// a suspect, and runs again alone.
///
/// Two limits stay. A grandchild that outlives its test and writes its file after the
/// run looked makes a later run the suspect. A child with another working folder
/// writes its file where no run looks, so its test stays mapped without those lines.
#[derive(Debug, Default)]
struct Flight {
    /// The runs that started and have not looked for the files yet.
    running: BTreeSet<usize>,
    /// The runs that can have written a file with the default name.
    suspects: BTreeSet<usize>,
    /// Profile folders in the queue or with a converter.
    pending: usize,
}

impl Flight {
    fn start(&mut self, index: usize) {
        self.running.insert(index);
    }

    /// Ends the run `index`. `found` is true when the run found a file with the
    /// default name. The caller looks for the files with the lock held, so a run
    /// that ended before looked for its own file first.
    fn finish(&mut self, index: usize, found: bool) {
        self.running.remove(&index);
        if found {
            self.suspects.insert(index);
            self.suspects.extend(self.running.iter().copied());
        }
    }
}

/// The queue owns the profile folder until a worker converts or drops it.
enum TestOutput<'a> {
    Done(OneTest),
    Profiles(TestName<'a>, TempDir),
}

impl TestOutput<'_> {
    fn finish(
        self,
        input: &MapInput<'_>,
        objects: &Objects,
        flight: &Mutex<Flight>,
    ) -> io::Result<OneTest> {
        match self {
            Self::Done(one) => Ok(one),
            Self::Profiles(test, folder) => {
                let result = convert(input, objects, &test, folder.path());
                flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pending -= 1;
                result
            }
        }
    }
}

type Pending<'a> = (usize, io::Result<TestOutput<'a>>);

/// Each converter can have two more folders in the queue. Each test worker
/// holds at most one more folder while it waits for space.
fn profile_queue<'a>(jobs: usize) -> (SyncSender<Pending<'a>>, Receiver<Pending<'a>>) {
    sync_channel(2 * jobs)
}

fn parallel_runs(
    input: &MapInput<'_>,
    objects: &Objects,
    flight: &Mutex<Flight>,
) -> Vec<(usize, io::Result<OneTest>)> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    thread::scope(|scope| {
        let converters = input.tree.build_jobs.min(input.tests.len());
        let (send, receive) = profile_queue(converters);
        let receive = Arc::new(Mutex::new(receive));
        for _ in 0..converters {
            let receive = Arc::clone(&receive);
            let results = &results;
            scope.spawn(move || {
                loop {
                    // Release the lock before either LLVM tool starts.
                    let job = receive
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .recv();
                    let Ok((index, run)) = job else { return };
                    let one = run.and_then(|run| run.finish(input, objects, flight));
                    results
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((index, one));
                }
            });
        }
        for _ in 0..input.jobs.min(input.tests.len()) {
            let send = send.clone();
            let next = &next;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    if index >= input.tests.len() {
                        return;
                    }
                    let run = run_one(input, flight, index);
                    if send.send((index, run)).is_err() {
                        return;
                    }
                }
            });
        }
    });
    results.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Runs each test alone and builds the map.
pub fn build_map(input: &MapInput<'_>) -> io::Result<Built> {
    let objects = input.meta.read_objects()?;
    let kills = input.tree.guard.kills();
    let flight = Mutex::new(Flight::default());
    let mut results = parallel_runs(input, &objects, &flight);
    // Test names give stable map indexes even when baseline times change.
    results.sort_unstable_by_key(|(index, _)| &input.tests[*index].0);
    let suspects = std::mem::take(
        &mut flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .suspects,
    );
    let mut collector = Collector::default();
    for (index, one) in results {
        let (name, _) = &input.tests[index];
        let mut one = one?;
        // No other test runs now. A second failure is the result of the test, and
        // a file with the default name is the file of the test.
        if run_again(&one, suspects.contains(&index), input.jobs) {
            one = run_one(input, &flight, index)?.finish(input, &objects, &flight)?;
        }
        collector.add(name, one);
    }
    // A tool failure leaves the test unmapped. A guard kill also prevents a cache write.
    collector.killed |= input.tree.guard.kills() != kills;
    Ok(collector.finish())
}

/// A conversion can overlap a test even with one test job. A profile with the
/// default name has more than one possible writer only with multiple test jobs.
fn run_again(one: &OneTest, suspect: bool, jobs: usize) -> bool {
    match one {
        OneTest::Failed { during_conversion } => jobs > 1 || *during_conversion,
        _ => suspect && jobs > 1,
    }
}

/// Adds the results of each test, in the order of the tests.
#[derive(Default)]
struct Collector {
    map: CoverageMap,
    known: BTreeMap<String, BTreeSet<u32>>,
    killed: bool,
}

impl Collector {
    fn add(&mut self, name: &str, one: OneTest) {
        match one {
            OneTest::Killed => {
                self.killed = true;
                self.map.unmapped.push(name.to_owned());
            }
            OneTest::Unmapped => self.map.unmapped.push(name.to_owned()),
            OneTest::Failed { .. } => self.map.fail_alone.push(name.to_owned()),
            // A test always executes its own lines. No executed line means that
            // the profile of the test process is missing, and that only a listing
            // process wrote a profile.
            OneTest::Mapped(lines) if !lines.executed_any => {
                self.map.unmapped.push(name.to_owned());
            }
            OneTest::Mapped(lines) => {
                let index = u32::try_from(self.map.tests.len()).unwrap_or(u32::MAX);
                self.map.tests.push(name.to_owned());
                for (file, known) in lines.known {
                    self.known.entry(file).or_default().extend(known);
                }
                for (file, hit) in lines.hit {
                    let entry = self.map.files.entry(file).or_default();
                    entry.hits.insert(index, to_ranges(&hit));
                }
            }
        }
    }

    fn finish(mut self) -> Built {
        for (file, known) in &self.known {
            let entry = self.map.files.entry(file.clone()).or_default();
            entry.known = to_ranges(known);
        }
        self.map.format = MAP_FORMAT;
        Built {
            map: self.map,
            complete: !self.killed,
        }
    }
}

fn run_one<'a>(
    input: &MapInput<'a>,
    flight: &Mutex<Flight>,
    index: usize,
) -> io::Result<TestOutput<'a>> {
    let (name, baseline_ms) = &input.tests[index];
    let Some(parsed) = TestName::parse(name) else {
        return Ok(TestOutput::Done(OneTest::Unmapped));
    };
    let folder = tempfile::Builder::new()
        .prefix("coverage-")
        .tempdir_in(input.tree.logs)?;
    let limit = (Duration::from_millis(*baseline_ms) * COVERAGE_FACTOR).max(MIN_COVERAGE_LIMIT);
    let spec = RunSpec {
        label: format!("coverage-{index:06}"),
        limit,
        only: Some(parsed.filter()),
        profile_file: Some(folder.path().join("%p-%m.profraw")),
        remove_logs: true,
        ..RunSpec::new(1)
    };
    let lock = || flight.lock().unwrap_or_else(PoisonError::into_inner);
    let during_conversion = {
        let mut flight = lock();
        flight.start(index);
        flight.pending > 0
    };
    let ran = run_nextest(input.tree, input.meta, &spec);
    let lost_profile = {
        let mut flight = lock();
        let found = take_default_profiles(input.tree.dir);
        flight.finish(index, found);
        found
    };
    let (exit, suite) = ran?;
    let one = match exit {
        Exit::Killed(_) => OneTest::Killed,
        // A child with an empty environment writes its profile under the default
        // name. Its lines are not in the data of the test, so that data is too small.
        // With other runs at the same time, the file can be the file of another run:
        // `Flight` makes each suspect run again alone.
        Exit::Code(Some(0)) if lost_profile => OneTest::Unmapped,
        Exit::Code(Some(0)) if suite.pass >= 1 => {
            lock().pending += 1;
            return Ok(TestOutput::Profiles(parsed, folder));
        }
        Exit::Code(Some(NEXTEST_TESTS_FAILED)) if suite.fail >= 1 => {
            OneTest::Failed { during_conversion }
        }
        _ => OneTest::Unmapped,
    };
    Ok(TestOutput::Done(one))
}

/// Removes the profiles with the default name from the working folder of the tests,
/// and returns true when one exists. Another run can have written the file, so the
/// caller holds the lock of [`Flight`].
fn take_default_profiles(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut found = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("default") && name.ends_with(".profraw") {
            // A failed removal only makes a later test run for each mutant.
            let _ = fs::remove_file(entry.path());
            found = true;
        }
    }
    found
}

/// Joins the profiles of one test, deletes them, and reads the lines of the test.
fn convert(
    input: &MapInput<'_>,
    objects: &Objects,
    test: &TestName<'_>,
    folder: &Path,
) -> io::Result<OneTest> {
    let profiles: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension() == Some(OsStr::new("profraw")))
        .collect();
    let suite = format!("{}::{}", test.package, test.binary);
    let Some((first, others)) = objects
        .tests
        .get(&suite)
        .and_then(|paths| paths.split_first())
    else {
        return Ok(OneTest::Unmapped);
    };
    if profiles.is_empty() {
        return Ok(OneTest::Unmapped);
    }
    let joined = folder.join("joined.profdata");
    let mut command = new_command(&input.tools.profdata);
    command
        .args(["merge", "-sparse", "-o"])
        .arg(&joined)
        .args(&profiles);
    if !run_tool(command, input, folder, "profdata")? {
        return Ok(OneTest::Unmapped);
    }
    for profile in &profiles {
        // A failed removal only leaves a file until the folder goes.
        let _ = fs::remove_file(profile);
    }
    let mut command = new_command(&input.tools.cov);
    command
        .args([
            "export",
            "--format=lcov",
            "--skip-branches",
            "--skip-functions",
        ])
        .arg(format!("--instr-profile={}", joined.display()))
        .arg(first);
    for object in others.iter().chain(&objects.non_test) {
        command.arg("--object").arg(object);
    }
    // The whole package, also for a narrow run: a test with no executed line counts
    // as a test with no data, and a narrow export cannot tell that apart.
    command.arg(input.tree.dir);
    if !run_tool(command, input, folder, "export")? {
        return Ok(OneTest::Unmapped);
    }
    let text = fs::read_to_string(folder.join("export.out"))?;
    Ok(OneTest::Mapped(parse_lcov(&text, input.root, input.files)))
}

fn run_tool(
    command: Command,
    input: &MapInput<'_>,
    folder: &Path,
    label: &str,
) -> io::Result<bool> {
    let out = folder.join(format!("{label}.out"));
    let err = folder.join(format!("{label}.err"));
    let guard = input.tree.guard;
    let exit = run_to_files(command, &out, &err, TOOL_LIMIT, guard, Scope::Build)?;
    Ok(exit == Exit::Code(Some(0)))
}

/// The binaries that can hold the coverage data of a test.
#[derive(Debug, Default, Clone)]
pub struct Objects {
    /// The test binaries of each suite name, `package::binary`.
    pub tests: BTreeMap<String, Vec<PathBuf>>,
    /// The other binaries of the package. A test can start these binaries.
    pub non_test: Vec<PathBuf>,
}

/// Builds a map from LCOV texts, for the tests of other modules.
#[cfg(test)]
pub fn parse_test_map(root: &Path, file: &str, tests: &[(&str, &str)]) -> CoverageMap {
    let files = [file.to_owned()].into();
    let mut collector = Collector::default();
    for (name, text) in tests {
        collector.add(name, OneTest::Mapped(parse_lcov(text, root, &files)));
    }
    collector.finish().map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::TrySendError;

    #[test]
    fn a_full_queue_limits_profiles_and_releases_abandoned_folders() -> io::Result<()> {
        let logs = tempfile::tempdir()?;
        let job = |index| {
            let folder = tempfile::tempdir_in(logs.path())?;
            fs::write(folder.path().join("test.profraw"), b"profile")?;
            let test = TestName {
                package: "p",
                binary: "b",
                test: "t",
            };
            Ok::<_, io::Error>((index, Ok(TestOutput::Profiles(test, folder))))
        };
        let (send, receive) = profile_queue(2);
        for index in 0..4 {
            assert!(send.try_send(job(index)?).is_ok());
        }
        assert!(matches!(send.try_send(job(4)?), Err(TrySendError::Full(_))));
        assert_eq!(fs::read_dir(logs.path())?.count(), 4);
        drop(receive);
        assert!(matches!(
            send.try_send(job(5)?),
            Err(TrySendError::Disconnected(_))
        ));
        assert_eq!(fs::read_dir(logs.path())?.count(), 0);
        Ok(())
    }

    fn files(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    const LCOV: &str = "SF:/w/src/lib.rs\nFNF:1\nDA:1,3\nDA:2,0\nDA:4,18446744073709551615\nDA:x,1\nend_of_record\nSF:/w/tests/t.rs\nDA:9,1\nend_of_record\nSF:/other/lib.rs\nDA:7,1\nend_of_record\n";

    #[test]
    fn lcov_keeps_only_the_files_of_the_map() {
        let parsed = parse_lcov(LCOV, Path::new("/w"), &files(&["src/lib.rs"]));
        assert!(parsed.executed_any);
        assert_eq!(parsed.known["src/lib.rs"], [1, 2, 4].into());
        assert_eq!(parsed.hit["src/lib.rs"], [1, 4].into());
        assert_eq!(parsed.known.len(), 1);
    }

    #[test]
    fn lines_in_another_file_count_as_executed() {
        let parsed = parse_lcov("SF:/w/t.rs\nDA:1,1\n", Path::new("/w"), &files(&["a.rs"]));
        assert!(parsed.executed_any);
        assert!(parsed.known.is_empty());
    }

    #[test]
    fn a_profile_with_no_executed_line_executes_nothing() {
        let parsed = parse_lcov("SF:/w/a.rs\nDA:1,0\n", Path::new("/w"), &files(&["a.rs"]));
        assert!(!parsed.executed_any);
    }

    #[test]
    fn lines_join_into_ranges() {
        assert_eq!(
            to_ranges(&[1, 2, 3, 7, 9, 10].into()),
            [(1, 3), (7, 7), (9, 10)]
        );
        assert!(to_ranges(&BTreeSet::new()).is_empty());
    }

    #[test]
    fn overlap_checks_each_edge() {
        let ranges = [(2, 4), (8, 8)];
        for (lines, wanted) in [
            ((1, 1), false),
            ((1, 2), true),
            ((4, 4), true),
            ((5, 7), false),
            ((5, 8), true),
            ((9, 20), false),
            ((1, 20), true),
        ] {
            assert_eq!(overlaps(&ranges, lines), wanted, "{lines:?}");
        }
    }

    fn sample() -> CoverageMap {
        let mut collector = Collector::default();
        let lines =
            |text: &str| OneTest::Mapped(parse_lcov(text, Path::new("/w"), &files(&["a.rs"])));
        collector.add("b$one", lines("SF:/w/a.rs\nDA:1,1\nDA:2,0\nDA:3,0\n"));
        collector.add("b$two", lines("SF:/w/a.rs\nDA:1,0\nDA:2,1\nDA:3,0\n"));
        collector.add("b$none", lines("SF:/w/a.rs\nDA:1,0\n"));
        collector.add("b$gone", OneTest::Unmapped);
        collector.finish().map
    }

    #[test]
    fn a_line_gives_the_tests_that_execute_it() {
        let map = sample();
        assert_eq!(map.tests, ["b$one", "b$two"]);
        assert_eq!(map.tests_on("a.rs", (1, 1)), LineTests::Tests([0].into()));
        assert_eq!(map.tests_on("a.rs", (2, 2)), LineTests::Tests([1].into()));
        assert_eq!(
            map.tests_on("a.rs", (1, 2)),
            LineTests::Tests([0, 1].into())
        );
        assert_eq!(
            map.tests_on("a.rs", (3, 3)),
            LineTests::Tests(BTreeSet::new())
        );
    }

    #[test]
    fn a_line_with_no_data_says_nothing() {
        let map = sample();
        assert_eq!(map.tests_on("a.rs", (4, 9)), LineTests::NoData);
        assert_eq!(map.tests_on("other.rs", (1, 1)), LineTests::NoData);
    }

    #[test]
    fn a_test_with_no_data_is_not_in_the_map() {
        let map = sample();
        assert_eq!(map.unmapped, ["b$none", "b$gone"]);
    }

    #[test]
    fn a_run_alone_that_finds_a_default_profile_is_the_only_suspect() {
        let mut flight = Flight::default();
        flight.start(0);
        flight.finish(0, true);
        flight.start(1);
        flight.finish(1, false);
        assert_eq!(flight.suspects, [0].into());
    }

    #[test]
    fn a_default_profile_makes_each_run_in_flight_a_suspect() {
        // Run 1 writes the file, and run 2 ends first and finds it: run 1 then finds
        // nothing, and must still run again alone.
        let mut flight = Flight::default();
        flight.start(0);
        flight.finish(0, false);
        flight.start(1);
        flight.start(2);
        flight.finish(2, true);
        flight.finish(1, false);
        flight.start(3);
        flight.finish(3, false);
        assert_eq!(flight.suspects, [1, 2].into());
        assert!(flight.running.is_empty());
    }

    #[test]
    fn a_failure_needs_a_retry_beside_other_tests_or_a_conversion() {
        let failure = |during_conversion| OneTest::Failed { during_conversion };
        assert!(run_again(&failure(false), false, 2));
        assert!(run_again(&failure(true), false, 1));
        assert!(!run_again(&failure(false), true, 1));
        assert!(run_again(&OneTest::Unmapped, true, 2));
        assert!(run_again(&OneTest::Mapped(TestLines::default()), true, 2));
        assert!(!run_again(&OneTest::Unmapped, false, 2));
        assert!(!run_again(&OneTest::Mapped(TestLines::default()), false, 2));
        assert!(!run_again(&OneTest::Unmapped, true, 1));
    }

    #[test]
    fn a_run_that_ended_before_the_find_is_no_suspect() {
        let mut flight = Flight::default();
        flight.start(0);
        flight.start(1);
        flight.finish(0, false);
        flight.start(2);
        flight.finish(1, true);
        flight.finish(2, false);
        assert_eq!(flight.suspects, [1, 2].into());
    }

    #[test]
    fn a_guard_kill_keeps_the_map_out_of_the_cache() {
        let mut collector = Collector::default();
        collector.add("b$one", OneTest::Killed);
        let built = collector.finish();
        assert!(!built.complete);
        assert_eq!(built.map.unmapped, ["b$one"]);
    }

    #[test]
    fn own_lines_are_the_lines_of_one_test_outside_the_excluded_lines() {
        let mut collector = Collector::default();
        let lines = |text: &str| {
            OneTest::Mapped(parse_lcov(
                text,
                Path::new("/w"),
                &files(&["a.rs", "other.rs"]),
            ))
        };
        collector.add(
            "b$one",
            lines("SF:/w/a.rs\nDA:1,1\nDA:2,1\nDA:3,1\nDA:4,1\nSF:/w/other.rs\nDA:1,1\n"),
        );
        collector.add(
            "b$two",
            lines("SF:/w/a.rs\nDA:1,1\nDA:2,0\nDA:3,0\nDA:4,0\n"),
        );
        collector.add(
            "b$three",
            lines("SF:/w/a.rs\nDA:1,1\nDA:2,0\nDA:3,0\nDA:4,0\n"),
        );
        let map = collector.finish().map;
        let only_a = [("a.rs".to_owned(), Vec::new())].into();
        assert_eq!(map.own_lines(&only_a), [3, 0, 0]);
        let both = [
            ("a.rs".to_owned(), Vec::new()),
            ("other.rs".to_owned(), Vec::new()),
        ]
        .into();
        assert_eq!(map.own_lines(&both), [4, 0, 0]);
        let excluded = [("a.rs".to_owned(), vec![(3, 4)])].into();
        assert_eq!(map.own_lines(&excluded), [1, 0, 0]);
        let elsewhere = [("b.rs".to_owned(), vec![(1, 9)])].into();
        assert_eq!(map.own_lines(&elsewhere), [0, 0, 0]);
    }
}
