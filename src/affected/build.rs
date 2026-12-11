//! Builds the test map of the workspace at `HEAD`.
//!
//! The build has four steps:
//!
//! 1. One instrumented `cargo nextest run` of the workspace. The target runner
//!    of [`crate::affected::runner`] gives each test its own profiles and keeps
//!    the names of the functions that ran.
//! 2. `cargo nextest list` names each test binary and each other binary.
//! 3. One `llvm-cov export` of each binary gives the line range of each
//!    function of the workspace.
//! 4. The join gives each function the tests that ran it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;

use rustc_hash::FxHashMap;
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::affected::map::{LineRange, MAP_FORMAT, TestId, TestMap, cached_path};
use crate::affected::runner::{
    self, NEXT_RUNNER_ENV, PROFDATA_ENV, PROFILES_ENV, RESTORE_ENV, Record, SEED,
};
use crate::error::{CliError, ErrorCode};
use crate::mutation::coverage::{Tools, find_tools, rustc_version};
use crate::mutation::process::new_command;

/// The exit code of `cargo nextest run` when a test failed.
const NEXTEST_TESTS_FAILED: i32 = 100;

/// The folders of one map build.
pub struct Dirs {
    /// The folder of the maps: `<target>/fallow/tests`.
    pub maps: PathBuf,
    /// The target folder of the instrumented build.
    pub target: PathBuf,
    /// The folder of the profile folders.
    pub profiles: PathBuf,
}

impl Dirs {
    /// The folders under the target folder of the workspace.
    pub fn new(target_dir: &Path) -> Self {
        let maps = target_dir.join("fallow").join("tests");
        Self {
            target: maps.join("target"),
            profiles: maps.join("profiles"),
            maps,
        }
    }
}

/// The inputs of one build.
pub struct BuildInput<'a> {
    /// The workspace root.
    pub root: &'a Path,
    /// The folders.
    pub dirs: &'a Dirs,
    /// The commit of `HEAD`.
    pub commit: &'a str,
    /// The cargo flags of the user, for example `--locked`.
    pub cargo_flags: &'a [String],
    /// More arguments for `cargo nextest run`.
    pub nextest_args: &'a [String],
    /// The folder of each package. A test runs in the folder of its package.
    pub package_dirs: &'a [PathBuf],
}

/// The result of one build.
pub struct Built {
    /// The map.
    pub map: TestMap,
    /// The path of the cached map.
    pub path: PathBuf,
    /// The number of functions in the map.
    pub functions: usize,
    /// The profiles with the default name that the run left in a package
    /// folder. A child process that a test starts with an empty environment
    /// writes such a profile, and the map does not have its lines.
    pub lost_profiles: usize,
}

/// Builds the map and writes it to the map folder.
pub fn build(input: &BuildInput<'_>) -> Result<Built, CliError> {
    let tools = find_tools(input.root).map_err(|message| {
        failed(format!("the test map needs the LLVM tools: {message}"))
            .with_help("Run `rustup component add llvm-tools`.")
    })?;
    let rustc = rustc_version(input.root);
    let host = rustc
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .ok_or_else(|| failed("`rustc -vV` does not name the host".to_owned()))?
        .to_owned();
    let dirs = input.dirs;
    remove_folder(&dirs.profiles)?;
    fs::create_dir_all(&dirs.profiles)
        .map_err(|err| io_failed("create the profile folder", &err))?;
    let env = Env::new(input, &tools, &host)?;
    let before = default_profiles(input.package_dirs);
    run_tests(input, &env)?;
    let lost: Vec<PathBuf> = default_profiles(input.package_dirs)
        .difference(&before)
        .cloned()
        .collect();
    for profile in &lost {
        // A failed removal only leaves a file that the run wrote.
        let _ = fs::remove_file(profile);
    }
    let suites = list(input, &env)?;
    let functions = export(input.root, &tools, dirs, &suites)?;
    let records = read_records(&dirs.profiles);
    let map = join(input.commit, rustc, &suites, &functions, records);
    let path = cached_path(&dirs.maps, input.commit);
    map.write(&path)
        .map_err(|err| io_failed("write the test map", &err))?;
    // The profiles are only an input of the map.
    let _ = fs::remove_dir_all(&dirs.profiles);
    Ok(Built {
        lost_profiles: lost.len(),
        functions: functions.spans,
        map,
        path,
    })
}

fn failed(message: String) -> CliError {
    CliError::new(ErrorCode::TestMapFailed, message)
}

fn io_failed(action: &str, err: &io::Error) -> CliError {
    failed(format!("cannot {action}: {err}"))
}

fn remove_folder(path: &Path) -> Result<(), CliError> {
    match fs::remove_dir_all(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => {
            Err(io_failed(&format!("remove `{}`", path.display()), &err))
        }
        _ => Ok(()),
    }
}

/// The environment of the instrumented cargo calls.
struct Env {
    vars: Vec<(String, String)>,
}

impl Env {
    fn new(input: &BuildInput<'_>, tools: &Tools, host: &str) -> Result<Self, CliError> {
        let exe = std::env::current_exe()
            .map_err(|err| io_failed("find the path of cargo-fallow", &err))?;
        let exe = exe.to_string_lossy().into_owned();
        if exe.chars().any(char::is_whitespace) {
            return Err(failed(format!(
                "the path of cargo-fallow has a space, and a cargo runner cannot hold it: `{exe}`"
            ))
            .with_help("Install cargo-fallow in a folder without a space in its path."));
        }
        let runner_var = format!(
            "CARGO_TARGET_{}_RUNNER",
            host.to_ascii_uppercase().replace(['-', '.'], "_")
        );
        let mut rustflags = std::env::var("RUSTFLAGS").unwrap_or_default();
        rustflags.push_str(" -C instrument-coverage");
        let dirs = input.dirs;
        let mut vars = vec![
            ("CARGO_TARGET_DIR".to_owned(), path_text(&dirs.target)),
            ("RUSTFLAGS".to_owned(), rustflags.trim().to_owned()),
            (runner_var.clone(), format!("{exe} tests profile-runner")),
            (PROFILES_ENV.to_owned(), path_text(&dirs.profiles)),
            (PROFDATA_ENV.to_owned(), path_text(tools.profdata())),
            // Build scripts and proc macros write profiles too. They go to a
            // folder that the map does not read.
            (
                "LLVM_PROFILE_FILE".to_owned(),
                path_text(&dirs.profiles.join("build").join("%p-%m.profraw")),
            ),
        ];
        let restore: BTreeMap<&str, Option<String>> = vars
            .iter()
            .map(|(key, _)| (key.as_str(), std::env::var(key).ok()))
            .collect();
        let restore = serde_json::to_string(&restore).map_err(|err| failed(err.to_string()))?;
        if let Ok(next) = std::env::var(&runner_var) {
            vars.push((NEXT_RUNNER_ENV.to_owned(), next));
        }
        vars.push((RESTORE_ENV.to_owned(), restore));
        Ok(Self { vars })
    }

    fn cargo(&self, root: &Path) -> Command {
        let mut command = new_command("cargo");
        command.current_dir(root);
        for (key, value) in &self.vars {
            command.env(key, value);
        }
        command
    }
}

/// The profiles with the default name, `default*.profraw`, in the folders.
fn default_profiles(folders: &[PathBuf]) -> BTreeSet<PathBuf> {
    folders
        .iter()
        .filter_map(|folder| fs::read_dir(folder).ok())
        .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("default") && name.ends_with(".profraw"))
        })
        .collect()
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn run_tests(input: &BuildInput<'_>, env: &Env) -> Result<(), CliError> {
    let log = input.dirs.maps.join("nextest-run.log");
    let mut command = env.cargo(input.root);
    command
        .args(["nextest", "run", "--workspace", "--no-fail-fast"])
        .args(input.cargo_flags)
        .args(input.nextest_args);
    let status = run_logged(command, &log)?;
    match status.code() {
        Some(0 | NEXTEST_TESTS_FAILED) => Ok(()),
        _ => Err(failed(format!(
            "`cargo nextest run` of the instrumented build failed. The log is `{}`:\n{}",
            log.display(),
            tail(&log)
        ))
        .with_help("Run `cargo nextest run --workspace` to see the error.")),
    }
}

fn run_logged(mut command: Command, log: &Path) -> Result<std::process::ExitStatus, CliError> {
    let file = fs::File::create(log).map_err(|err| io_failed("create the log", &err))?;
    let err_file = file
        .try_clone()
        .map_err(|err| io_failed("open the log", &err))?;
    command
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(err_file)
        .status()
        .map_err(|err| {
            failed(format!("cannot start cargo: {err}"))
                .with_help("Install cargo-nextest: https://nexte.st")
        })
}

fn tail(log: &Path) -> String {
    let text = fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

/// The binaries of the instrumented build.
#[derive(Debug, Default)]
struct Suites {
    /// The binary id and package of each test binary, by its path.
    tests: BTreeMap<PathBuf, (String, String)>,
    /// The other binaries, for example a binary that an integration test starts.
    other: BTreeSet<PathBuf>,
}

#[derive(Deserialize)]
struct ListJson {
    #[serde(rename = "rust-build-meta")]
    meta: ListMeta,
    #[serde(rename = "rust-suites")]
    suites: BTreeMap<String, ListSuite>,
}

#[derive(Deserialize)]
struct ListMeta {
    #[serde(rename = "target-directory")]
    target_directory: PathBuf,
    #[serde(rename = "non-test-binaries", default)]
    non_test_binaries: BTreeMap<String, Vec<ListBinary>>,
}

#[derive(Deserialize)]
struct ListBinary {
    path: PathBuf,
}

#[derive(Deserialize)]
struct ListSuite {
    #[serde(rename = "binary-id")]
    binary_id: String,
    #[serde(rename = "binary-path")]
    binary_path: PathBuf,
    #[serde(rename = "package-name")]
    package_name: String,
}

fn list(input: &BuildInput<'_>, env: &Env) -> Result<Suites, CliError> {
    let log = input.dirs.maps.join("nextest-list.json");
    let mut command = env.cargo(input.root);
    command
        .args(["nextest", "list", "--workspace", "--message-format", "json"])
        .args(input.cargo_flags);
    let file = fs::File::create(&log).map_err(|err| io_failed("create the list file", &err))?;
    let status = command
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(Stdio::null())
        .status()
        .map_err(|err| failed(format!("cannot start cargo: {err}")))?;
    if !status.success() {
        return Err(failed(
            "`cargo nextest list` of the instrumented build failed".to_owned(),
        ));
    }
    let text = fs::read_to_string(&log).map_err(|err| io_failed("read the test list", &err))?;
    let parsed: ListJson = serde_json::from_str(&text)
        .map_err(|err| failed(format!("cannot read the test list of nextest: {err}")))?;
    let mut suites = Suites::default();
    for suite in parsed.suites.into_values() {
        suites.tests.insert(
            canonical(&suite.binary_path),
            (suite.binary_id, suite.package_name),
        );
    }
    // A non-test binary path is relative to the target folder.
    let target = parsed.meta.target_directory;
    for binaries in parsed.meta.non_test_binaries.into_values() {
        suites.other.extend(
            binaries
                .iter()
                .map(|binary| canonical(&target.join(&binary.path))),
        );
    }
    Ok(suites)
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The line range of each function, by the hash of its name.
#[derive(Debug, Default)]
struct Functions {
    by_hash: FxHashMap<u64, Vec<(String, LineRange)>>,
    spans: usize,
}

#[derive(Deserialize)]
struct Export {
    data: Vec<ExportData>,
}

#[derive(Deserialize)]
struct ExportData {
    functions: Vec<ExportFunction>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "serde skips the large file section without a copy"
    )]
    files: IgnoredAny,
}

#[derive(Deserialize)]
struct ExportFunction {
    name: String,
    filenames: Vec<String>,
    regions: Vec<Vec<i64>>,
}

/// Runs `llvm-cov export` on each binary and reads the line range of each
/// function in the workspace.
fn export(root: &Path, tools: &Tools, dirs: &Dirs, suites: &Suites) -> Result<Functions, CliError> {
    let seeds = dirs.profiles.join(SEED);
    let mut inputs: Vec<PathBuf> = fs::read_dir(&seeds).map_or_else(
        |_| Vec::new(),
        |entries| entries.flatten().map(|entry| entry.path()).collect(),
    );
    inputs.sort();
    if inputs.is_empty() {
        return Err(failed(
            "no test wrote a coverage profile, so the build has no function data".to_owned(),
        ));
    }
    let seed = dirs.profiles.join("seed.profdata");
    let status = new_command(tools.profdata())
        .arg("merge")
        .arg("-o")
        .arg(&seed)
        .args(&inputs)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| failed(format!("cannot start llvm-profdata: {err}")))?;
    if !status.success() {
        return Err(failed(
            "`llvm-profdata merge` of the seed profiles failed".to_owned(),
        ));
    }
    let next = Mutex::new(suites.tests.keys().chain(&suites.other));
    let found: Mutex<Functions> = Mutex::new(Functions::default());
    let jobs = thread::available_parallelism().map_or(1, std::num::NonZero::get);
    thread::scope(|scope| {
        for index in 0..jobs {
            let (next, found, seed) = (&next, &found, &seed);
            scope.spawn(move || {
                loop {
                    let Some(binary) = next.lock().ok().and_then(|mut queue| queue.next()) else {
                        return;
                    };
                    let out = dirs.profiles.join(format!("export-{index}.json"));
                    let Some(export) = export_one(tools, seed, binary, &out) else {
                        continue;
                    };
                    if let Ok(mut found) = found.lock() {
                        add_functions(&mut found, root, export);
                    }
                }
            });
        }
    });
    found
        .into_inner()
        .map_err(|_| failed("a thread of the export stopped".to_owned()))
}

fn export_one(tools: &Tools, seed: &Path, binary: &Path, out: &Path) -> Option<Export> {
    let file = fs::File::create(out).ok()?;
    let status = new_command(tools.cov())
        .args([
            "export",
            "--format=text",
            "--skip-expansions",
            "--skip-branches",
        ])
        .arg(format!("--instr-profile={}", seed.display()))
        .arg(binary)
        .stdout(file)
        .stderr(Stdio::null())
        .status()
        .ok()?;
    // A binary with no instrumented code of the workspace has no export.
    if !status.success() {
        return None;
    }
    let reader = io::BufReader::new(fs::File::open(out).ok()?);
    let export = serde_json::from_reader(reader).ok();
    let _ = fs::remove_file(out);
    export
}

fn add_functions(found: &mut Functions, root: &Path, export: Export) {
    for data in export.data {
        for function in data.functions {
            let Some(file) = function
                .filenames
                .first()
                .and_then(|name| relative(root, name))
            else {
                continue;
            };
            let Some(range) = span(&function.regions) else {
                continue;
            };
            let entry = found
                .by_hash
                .entry(runner::name_hash(&function.name))
                .or_default();
            if !entry.contains(&(file.clone(), range)) {
                entry.push((file, range));
                found.spans += 1;
            }
        }
    }
}

/// The lines from the first to the last region of the function in its own file.
/// A region is `[line start, column start, line end, column end, count, file
/// id, expanded file id, kind]`.
fn span(regions: &[Vec<i64>]) -> Option<LineRange> {
    let mut range: Option<(i64, i64)> = None;
    for region in regions {
        let (Some(&start), Some(&end), Some(&file_id)) =
            (region.first(), region.get(2), region.get(5))
        else {
            continue;
        };
        if file_id != 0 {
            continue;
        }
        range = Some(match range {
            Some((first, last)) => (first.min(start), last.max(end)),
            None => (start, end),
        });
    }
    let (first, last) = range?;
    Some((u32::try_from(first).ok()?, u32::try_from(last).ok()?))
}

/// The path of a source file from the workspace root, when the file is in the
/// workspace. A build cache can remap the workspace root to a token such as
/// `${workspace}`, so a path that starts with such tokens counts from the root.
/// The file must exist under the root.
fn relative(root: &Path, name: &str) -> Option<String> {
    let path = Path::new(name);
    let relative = match path.strip_prefix(root) {
        Ok(relative) => relative.to_path_buf(),
        Err(_) => {
            let mut text = name;
            while let Some(rest) = text
                .strip_prefix("${")
                .and_then(|rest| rest.split_once("}/"))
                .map(|(_, rest)| rest)
            {
                text = rest;
            }
            if text.len() == name.len() || Path::new(text).is_absolute() {
                return None;
            }
            PathBuf::from(text)
        }
    };
    if relative
        .components()
        .any(|part| part.as_os_str() == OsStr::new("target"))
        || !root.join(&relative).is_file()
    {
        return None;
    }
    Some(relative.to_string_lossy().replace('\\', "/"))
}

fn read_records(profiles: &Path) -> Vec<Record> {
    let Ok(entries) = fs::read_dir(profiles) else {
        return Vec::new();
    };
    let mut records: Vec<Record> = entries
        .flatten()
        .filter_map(|entry| fs::read_to_string(entry.path().join(runner::RECORD)).ok())
        .filter_map(|text| serde_json::from_str(&text).ok())
        .collect();
    records.sort_by(|a, b| (&a.binary, &a.name).cmp(&(&b.binary, &b.name)));
    records
}

/// The tests of each function, by file and range.
type Runs = BTreeMap<String, BTreeMap<LineRange, BTreeSet<u32>>>;

fn join(
    commit: &str,
    rustc: String,
    suites: &Suites,
    functions: &Functions,
    records: Vec<Record>,
) -> TestMap {
    let mut map = TestMap {
        format: MAP_FORMAT,
        commit: commit.to_owned(),
        rustc,
        ..TestMap::default()
    };
    for (binary_id, package) in suites.tests.values() {
        map.packages.insert(binary_id.clone(), package.clone());
    }
    let mut runs: Runs = BTreeMap::new();
    for (file, range) in functions.by_hash.values().flatten() {
        runs.entry(file.clone())
            .or_default()
            .entry(*range)
            .or_default();
    }
    for record in records {
        add_record(&mut map, &mut runs, suites, functions, record);
    }
    for (file, ranges) in runs {
        let entry = map.files.entry(file).or_default();
        for (range, tests) in ranges {
            entry.functions.push(range);
            entry.tests.push(tests.into_iter().collect());
        }
    }
    map
}

/// Adds one test to the map and to the functions that it ran. A test with no
/// usable data goes to `unmapped`.
fn add_record(
    map: &mut TestMap,
    runs: &mut Runs,
    suites: &Suites,
    functions: &Functions,
    record: Record,
) {
    let Some((binary_id, _)) = suites.tests.get(&canonical(&record.binary)) else {
        return;
    };
    let test = TestId {
        binary_id: binary_id.clone(),
        name: record.name,
    };
    let index = u32::try_from(map.tests.len())
        .ok()
        .filter(|_| record.usable);
    let Some(index) = index else {
        map.unmapped.push(test);
        return;
    };
    map.tests.push(test);
    let spans = record
        .functions
        .iter()
        .filter_map(|hash| functions.by_hash.get(hash))
        .flatten();
    for (file, range) in spans {
        if let Some(tests) = runs.get_mut(file).and_then(|ranges| ranges.get_mut(range)) {
            tests.insert(index);
        }
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

    #[test]
    fn the_span_of_a_function_covers_its_own_file_only() {
        let regions = vec![
            vec![10, 1, 12, 2, 1, 0, 0, 0],
            vec![14, 5, 20, 6, 0, 0, 0, 0],
            vec![1, 1, 99, 1, 1, 1, 0, 0],
        ];
        assert_eq!(span(&regions), Some((10, 20)));
        assert_eq!(span(&[]), None);
    }

    #[test]
    fn a_remapped_or_absolute_path_in_the_workspace_counts_from_the_root() {
        let root = tempfile::tempdir().expect("a temporary directory");
        fs::create_dir_all(root.path().join("src")).expect("create a folder");
        fs::write(root.path().join("src/lib.rs"), "").expect("write a file");
        let absolute = root.path().join("src/lib.rs");
        let absolute = absolute.to_string_lossy();
        for name in [
            absolute.as_ref(),
            "${workspace}/src/lib.rs",
            "${workspace}/${workspace}/src/lib.rs",
        ] {
            assert_eq!(
                relative(root.path(), name).as_deref(),
                Some("src/lib.rs"),
                "{name}"
            );
        }
        for name in [
            "/elsewhere/src/lib.rs",
            "${workspace}/src/missing.rs",
            "src/lib.rs",
        ] {
            assert_eq!(relative(root.path(), name), None, "{name}");
        }
    }

    #[test]
    fn the_join_gives_each_function_the_tests_that_ran_it() {
        let mut suites = Suites::default();
        suites.tests.insert(
            PathBuf::from("/t/deps/core-1"),
            ("core".to_owned(), "core".to_owned()),
        );
        let mut functions = Functions::default();
        functions
            .by_hash
            .insert(1, vec![("src/lib.rs".to_owned(), (1, 5))]);
        functions
            .by_hash
            .insert(2, vec![("src/lib.rs".to_owned(), (8, 9))]);
        let record = |name: &str, usable: bool, functions: Vec<u64>| Record {
            binary: PathBuf::from("/t/deps/core-1"),
            name: name.to_owned(),
            usable,
            functions,
        };
        let map = join(
            "abc",
            String::new(),
            &suites,
            &functions,
            vec![
                record("a", true, vec![1]),
                record("b", true, vec![1, 2, 3]),
                record("c", false, vec![2]),
            ],
        );
        assert_eq!(map.tests.len(), 2);
        assert_eq!(map.unmapped.len(), 1);
        assert_eq!(map.files["src/lib.rs"].functions, vec![(1, 5), (8, 9)]);
        assert_eq!(map.files["src/lib.rs"].tests, vec![vec![0, 1], vec![1]]);
        assert_eq!(map.packages["core"], "core");
    }
}
