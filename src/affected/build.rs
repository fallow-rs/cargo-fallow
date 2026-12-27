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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use std::time::SystemTime;

use rustc_hash::{FxHashMap, FxHashSet};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::affected::map::{LineRange, MAP_FORMAT, TestId, TestMap, cached_path};
use crate::affected::runner::{
    self, NEXT_RUNNER_ENV, PROFDATA_ENV, PROFILES_ENV, RESTORE_ENV, Record, SEED,
};
use crate::error::{CliError, ErrorCode};
use crate::mutation::coverage::{Tools, find_tools, rustc_version};
use crate::mutation::process::new_command;
use crate::mutation::wrapper;

/// The exit code of `cargo nextest run` when a test failed.
const NEXTEST_TESTS_FAILED: i32 = 100;

/// The maximum number of cached `map-<commit>.json` files kept in the map folder.
const MAX_CACHED_MAPS: usize = 16;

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
    /// The folders under the target folder. Two workspaces can share a target
    /// folder, so the folder name holds the hash of the workspace root.
    pub fn new(target_dir: &Path, root: &Path) -> Self {
        let key = xxhash_rust::xxh3::xxh3_64(root.to_string_lossy().as_bytes());
        let maps = target_dir
            .join("fallow")
            .join("tests")
            .join(format!("{key:016x}"));
        Self {
            // Cargo does not track the wrapper's choice of crates for coverage.
            target: maps.join("target-local"),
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
    /// The feature flags for each cargo call, for example `--all-features`.
    pub feature_flags: &'a [String],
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
    fs::create_dir_all(&dirs.maps).map_err(|err| io_failed("create the map folder", &err))?;
    let lock = fs::File::create(dirs.maps.join("lock"))
        .map_err(|err| io_failed("create the lock file", &err))?;
    if lock.try_lock().is_err() {
        return Err(failed(
            "another `cargo fallow tests map` of this workspace runs now".to_owned(),
        )
        .with_help("Wait for the other run to end."));
    }
    remove_folder(&dirs.profiles)?;
    fs::create_dir_all(&dirs.profiles)
        .map_err(|err| io_failed("create the profile folder", &err))?;
    let root = fs::canonicalize(input.root)
        .map_err(|err| io_failed("resolve the workspace root", &err))?;
    let env = Env::new(input, &tools, &host, &root)?;
    let incomplete = incomplete_packages(input, &env, &root, &host)?;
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
    let suites = list(input, &env, &incomplete)?;
    let functions =
        if !suites.incomplete.is_empty() && suites.incomplete.len() == suites.tests.len() {
            Functions::default()
        } else {
            export(input.root, &tools, dirs, &suites)?
        };
    let records = read_records(&dirs.profiles);
    let mut map = join(input.commit, rustc, &suites, &functions, records);
    map.feature_flags = input.feature_flags.to_vec();
    add_missing(&mut map, &suites);
    let path = cached_path(&dirs.maps, input.commit);
    map.write(&path)
        .map_err(|err| io_failed("write the test map", &err))?;
    prune_maps(&dirs.maps, &path, MAX_CACHED_MAPS);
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

/// Removes stale `map-<commit>.json` files from `folder`, keeping `keep` and
/// the newest remaining maps up to `max_maps` total.
fn prune_maps(folder: &Path, keep: &Path, max_maps: usize) {
    let mut others: Vec<(SystemTime, PathBuf)> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path == keep {
                return None;
            }
            let commit = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("map-"))
                .and_then(|name| name.strip_suffix(".json"))?;
            if !crate::affected::map::is_commit_id(commit) {
                return None;
            }
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    let keep_others = max_maps.saturating_sub(1);
    if others.len() <= keep_others {
        return;
    }
    others.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, path) in others.into_iter().skip(keep_others) {
        let _ = fs::remove_file(path);
    }
}

/// The environment of the instrumented cargo calls.
struct Env {
    vars: Vec<(String, String)>,
}

impl Env {
    fn new(
        input: &BuildInput<'_>,
        tools: &Tools,
        host: &str,
        root: &Path,
    ) -> Result<Self, CliError> {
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
        let dirs = input.dirs;
        let mut vars = vec![
            ("CARGO_TARGET_DIR".to_owned(), path_text(&dirs.target)),
            (
                runner_var.clone(),
                format!("{exe} {}", wrapper::MAP_RUNNER_CALL.join(" ")),
            ),
            (PROFILES_ENV.to_owned(), path_text(&dirs.profiles)),
            (PROFDATA_ENV.to_owned(), path_text(tools.profdata())),
            // Build scripts and proc macros write profiles too. They go to a
            // folder that the map does not read.
            (
                "LLVM_PROFILE_FILE".to_owned(),
                path_text(&dirs.profiles.join("build").join("%p-%m.profraw")),
            ),
        ];
        // The coverage flag goes through the compiler wrapper, so each flag
        // source of the user stays in force.
        vars.extend(wrapper::coverage_vars(
            &exe,
            &configured_wrapper(input.root),
            host,
            &path_text(root),
        ));
        let restore: BTreeMap<&str, Option<String>> = vars
            .iter()
            .map(|(key, _)| (key.as_str(), std::env::var(key).ok()))
            .collect();
        let restore = serde_json::to_string(&restore).map_err(|err| failed(err.to_string()))?;
        if let Some(next) = configured_runner(input.root, &runner_var, host)? {
            let next = serde_json::to_string(&next).map_err(|err| failed(err.to_string()))?;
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
        .flat_map(|folder| runner::default_profiles(folder))
        .collect()
}

/// The target runner that Cargo uses for the host: the environment variable,
/// or `target.<host>.runner` of the nearest Cargo config file, then of the
/// Cargo home. A `target.'cfg(...)'.runner` table is an error: this command
/// cannot tell whether it applies.
fn configured_runner(
    root: &Path,
    runner_var: &str,
    host: &str,
) -> Result<Option<Vec<String>>, CliError> {
    if let Ok(value) = std::env::var(runner_var) {
        return Ok(Some(value.split_whitespace().map(str::to_owned).collect()));
    }
    for file in config_files(root) {
        if let Some(runner) = runner_in_file(&file, runner_var, host)? {
            return Ok(Some(runner));
        }
    }
    Ok(None)
}

/// Each Cargo config file that cargo reads for `root`: the nearest first, then
/// the files of the Cargo home.
fn config_files(root: &Path) -> impl Iterator<Item = PathBuf> {
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".cargo"))
        });
    root.ancestors()
        .map(|dir| dir.join(".cargo"))
        .chain(home)
        .flat_map(|dir| [dir.join("config.toml"), dir.join("config")])
}

/// The compiler wrapper that cargo uses without the map build, or an empty
/// text: `RUSTC_WRAPPER`, then `CARGO_BUILD_RUSTC_WRAPPER`, then
/// `build.rustc-wrapper` of the nearest Cargo config file. The first variable
/// that is set wins, also when it is empty: an empty value means no wrapper.
fn configured_wrapper(root: &Path) -> String {
    for var in ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"] {
        if let Ok(value) = std::env::var(var) {
            return program(&value, root);
        }
    }
    config_files(root)
        .find_map(|file| wrapper_in_file(&file))
        .unwrap_or_default()
}

/// The `build.rustc-wrapper` value of one Cargo config file. A relative path
/// counts from the folder that holds `.cargo`.
fn wrapper_in_file(file: &Path) -> Option<String> {
    let doc = fs::read_to_string(file)
        .ok()?
        .parse::<toml_edit::DocumentMut>()
        .ok()?;
    let value = doc.get("build")?.as_table_like()?.get("rustc-wrapper")?;
    Some(program(value.as_str()?, file.parent()?.parent()?))
}

/// A program of a Cargo config value. A name without a separator stays a name
/// for the `PATH` search. A path counts from `base`.
fn program(value: &str, base: &Path) -> String {
    if value.contains(['/', '\\']) {
        path_text(&base.join(value))
    } else {
        value.to_owned()
    }
}

/// The runner of `target.<host>` in one Cargo config file.
fn runner_in_file(
    file: &Path,
    runner_var: &str,
    host: &str,
) -> Result<Option<Vec<String>>, CliError> {
    let Some(doc) = fs::read_to_string(file)
        .ok()
        .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok())
    else {
        return Ok(None);
    };
    let Some(targets) = doc.get("target").and_then(toml_edit::Item::as_table_like) else {
        return Ok(None);
    };
    for (key, item) in targets.iter() {
        let runner = item.as_table_like().and_then(|table| table.get("runner"));
        if key.starts_with("cfg(") && runner.is_some() {
            return Err(failed(format!(
                "`{}` sets a runner for `target.'{key}'`, and the map build cannot tell \
                 whether it applies",
                file.display()
            ))
            .with_help(format!(
                "Set the runner for the host in `{runner_var}` while you build the map."
            )));
        }
        if key == host
            && let Some(value) = runner.and_then(toml_edit::Item::as_value)
        {
            return Ok(Some(runner_parts(value)));
        }
    }
    Ok(None)
}

/// The program and arguments of a runner value: a string with spaces, or a list.
fn runner_parts(value: &toml_edit::Value) -> Vec<String> {
    match value {
        toml_edit::Value::String(text) => {
            text.value().split_whitespace().map(str::to_owned).collect()
        }
        toml_edit::Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn run_tests(input: &BuildInput<'_>, env: &Env) -> Result<(), CliError> {
    let log = input.dirs.maps.join("nextest-run.log");
    let mut command = env.cargo(input.root);
    command
        .args([
            "nextest",
            "run",
            "--workspace",
            "--no-fail-fast",
            "--retries",
            "0",
        ])
        .args(input.cargo_flags)
        .args(input.feature_flags);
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

/// An outside crate can compile a local generic or inline function without
/// counters. No profile can tell which tests ran that copy. Keep the tests of
/// each dependent package unmapped, also for an indirect dependency.
fn incomplete_packages(
    input: &BuildInput<'_>,
    env: &Env,
    root: &Path,
    host: &str,
) -> Result<FxHashSet<String>, CliError> {
    let output = env
        .cargo(input.root)
        .args(["metadata", "--format-version=1", "--filter-platform", host])
        .args(input.cargo_flags)
        .args(input.feature_flags)
        .output()
        .map_err(|err| io_failed("run cargo metadata", &err))?;
    if !output.status.success() {
        return Err(failed(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let metadata: cargo_metadata::Metadata = serde_json::from_slice(&output.stdout)
        .map_err(|err| failed(format!("cannot read cargo metadata: {err}")))?;
    let resolve = metadata
        .resolve
        .ok_or_else(|| failed("cargo metadata gave no dependencies".to_owned()))?;
    let local: FxHashSet<_> = metadata
        .packages
        .iter()
        .filter(|pkg| {
            pkg.manifest_path
                .parent()
                .is_some_and(|dir| canonical(dir.as_std_path()).starts_with(root))
        })
        .map(|pkg| &pkg.id)
        .collect();
    let mut incomplete: FxHashSet<_> = metadata
        .workspace_members
        .iter()
        .filter(|id| !local.contains(*id))
        .collect();
    loop {
        let before = incomplete.len();
        for node in &resolve.nodes {
            let outside = !local.contains(&node.id);
            if node
                .deps
                .iter()
                .any(|dep| incomplete.contains(&dep.pkg) || (outside && local.contains(&dep.pkg)))
            {
                incomplete.insert(&node.id);
            }
        }
        if incomplete.len() == before {
            break;
        }
    }
    Ok(incomplete.into_iter().map(ToString::to_string).collect())
}

/// The binaries of the instrumented build.
#[derive(Debug, Default)]
struct Suites {
    /// The binary id and package of each test binary, by its path.
    tests: BTreeMap<PathBuf, (String, String)>,
    /// Test binaries that can run local code without counters.
    incomplete: FxHashSet<String>,
    /// The other binaries, for example a binary that an integration test starts.
    other: BTreeSet<PathBuf>,
    /// Each test that the run had to run. A test with no record still goes to
    /// the map, with no data.
    expected: Vec<TestId>,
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
    #[serde(rename = "package-id")]
    package_id: String,
    #[serde(rename = "binary-id")]
    binary_id: String,
    #[serde(rename = "binary-path")]
    binary_path: PathBuf,
    #[serde(rename = "package-name")]
    package_name: String,
    #[serde(default)]
    testcases: BTreeMap<String, ListCase>,
}

#[derive(Deserialize)]
struct ListCase {
    #[serde(default)]
    ignored: bool,
    #[serde(rename = "filter-match")]
    filter_match: Option<FilterMatch>,
}

#[derive(Deserialize)]
struct FilterMatch {
    status: String,
}

fn list(
    input: &BuildInput<'_>,
    env: &Env,
    incomplete: &FxHashSet<String>,
) -> Result<Suites, CliError> {
    let log = input.dirs.maps.join("nextest-list.json");
    let mut command = env.cargo(input.root);
    command
        .args(["nextest", "list", "--workspace", "--message-format", "json"])
        .args(input.cargo_flags)
        .args(input.feature_flags);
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
    // Any test can start a non-test binary of the workspace.
    let incomplete_child = parsed
        .meta
        .non_test_binaries
        .keys()
        .any(|id| incomplete.contains(id));
    let mut suites = Suites::default();
    for suite in parsed.suites.into_values() {
        if incomplete_child || incomplete.contains(&suite.package_id) {
            suites.incomplete.insert(suite.binary_id.clone());
        }
        for (name, case) in &suite.testcases {
            let matches = case
                .filter_match
                .as_ref()
                .is_none_or(|found| found.status == "matches");
            if matches && !case.ignored {
                suites.expected.push(TestId {
                    binary_id: suite.binary_id.clone(),
                    name: name.clone(),
                });
            }
        }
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
    /// The hash of each function name in an export, also outside the workspace.
    /// A test that ran a function outside this set ran a binary whose export
    /// failed, so its data is not complete.
    known: FxHashSet<u64>,
    /// Count each file and range once per hash, even across binaries.
    spans: usize,
}

impl Functions {
    fn insert(&mut self, hash: u64, location: (String, LineRange)) {
        let locations = self.by_hash.entry(hash).or_default();
        if !locations.contains(&location) {
            locations.push(location);
            self.spans += 1;
        }
    }

    fn merge(mut self, other: Self) -> Self {
        self.known.extend(other.known);
        for (hash, locations) in other.by_hash {
            for location in locations {
                self.insert(hash, location);
            }
        }
        self
    }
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
    let binaries: Vec<_> = suites.tests.keys().chain(&suites.other).collect();
    let next = AtomicUsize::new(0);
    let jobs = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(binaries.len());
    let mut parts: Vec<_> = std::iter::repeat_with(Functions::default)
        .take(jobs)
        .collect();
    thread::scope(|scope| {
        for (index, found) in parts.iter_mut().enumerate() {
            let (next, binaries, seed) = (&next, &binaries, &seed);
            let out = dirs.profiles.join(format!("export-{index}.json"));
            scope.spawn(move || {
                let mut paths = FxHashMap::default();
                while let Some(binary) = binaries.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Some(export) = export_one(tools, seed, binary, &out) {
                        add_functions(found, root, &mut paths, export);
                    }
                }
            });
        }
    });
    Ok(parts
        .into_iter()
        .reduce(Functions::merge)
        .unwrap_or_default())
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

fn add_functions(
    found: &mut Functions,
    root: &Path,
    paths: &mut FxHashMap<String, Option<String>>,
    export: Export,
) {
    for data in export.data {
        for function in data.functions {
            let hash = runner::name_hash(&function.name);
            found.known.insert(hash);
            let Some(name) = function.filenames.into_iter().next() else {
                continue;
            };
            let Some(file) = paths
                .entry(name)
                .or_insert_with_key(|name| relative(root, name))
            else {
                continue;
            };
            if let Some(range) = span(&function.regions) {
                found.insert(hash, (file.clone(), range));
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

/// Adds each test that the run had to run and that has no record, for example a
/// test that nextest stopped at its time limit, as a test with no data.
fn add_missing(map: &mut TestMap, suites: &Suites) {
    let known: BTreeSet<&TestId> = map.tests.iter().chain(&map.unmapped).collect();
    let missing: Vec<TestId> = suites
        .expected
        .iter()
        .filter(|test| !known.contains(test))
        .cloned()
        .collect();
    map.unmapped.extend(missing);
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
    let complete = record
        .functions
        .iter()
        .all(|hash| functions.known.contains(hash));
    let index = u32::try_from(map.tests.len())
        .ok()
        .filter(|_| record.usable && complete && !suites.incomplete.contains(binary_id));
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
    fn a_cargo_config_runner_is_read_for_the_host_and_a_cfg_runner_is_an_error() {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let file = folder.path().join("config.toml");
        fs::write(
            &file,
            "[target.aarch64-apple-darwin]\nrunner = [\"wrap\", \"--mode\"]\n\n[target.x86_64-unknown-linux-gnu]\nrunner = \"other a\"\n",
        )
        .expect("write the config");
        let found = runner_in_file(&file, "VAR", "aarch64-apple-darwin").expect("a valid config");
        assert_eq!(found, Some(vec!["wrap".to_owned(), "--mode".to_owned()]));
        let found =
            runner_in_file(&file, "VAR", "x86_64-unknown-linux-gnu").expect("a valid config");
        assert_eq!(found, Some(vec!["other".to_owned(), "a".to_owned()]));
        fs::write(&file, "[target.'cfg(unix)']\nrunner = \"wrap\"\n").expect("write the config");
        assert!(runner_in_file(&file, "VAR", "aarch64-apple-darwin").is_err());
    }

    #[test]
    fn a_wrapper_of_a_cargo_config_keeps_a_name_and_resolves_a_path() {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let file = folder.path().join(".cargo/config.toml");
        fs::create_dir_all(folder.path().join(".cargo")).expect("create a folder");
        fs::write(&file, "[build]\nrustc-wrapper = \"sccache\"\n").expect("write the config");
        assert_eq!(wrapper_in_file(&file).as_deref(), Some("sccache"));
        fs::write(&file, "[build]\nrustc-wrapper = \"tools/wrap\"\n").expect("write the config");
        let path = path_text(&folder.path().join("tools/wrap"));
        assert_eq!(wrapper_in_file(&file), Some(path));
        fs::write(&file, "[build]\njobs = 2\n").expect("write the config");
        assert_eq!(wrapper_in_file(&file), None);
    }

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
        let location = ("src/lib.rs".to_owned(), (1, 5));
        let mut first = Functions::default();
        first.known.insert(1);
        first.insert(1, location.clone());
        let mut second = Functions::default();
        // Hash 3 is a function outside the workspace. Hash 4 is in no export.
        second.known.extend([1, 2, 3]);
        second.insert(1, location.clone());
        second.insert(2, location);
        second.insert(2, ("src/lib.rs".to_owned(), (8, 9)));
        let functions = first.merge(second);
        assert_eq!(functions.spans, 3);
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
                record("d", true, vec![2, 4]),
            ],
        );
        assert_eq!(map.tests.len(), 2);
        let unmapped: Vec<&str> = map.unmapped.iter().map(|test| test.name.as_str()).collect();
        assert_eq!(unmapped, ["c", "d"]);
        assert_eq!(map.files["src/lib.rs"].functions, vec![(1, 5), (8, 9)]);
        assert_eq!(map.files["src/lib.rs"].tests, vec![vec![0, 1], vec![1]]);
        assert_eq!(map.packages["core"], "core");
    }

    #[test]
    fn prune_maps_keeps_newest_maps_and_preserves_other_files() {
        use std::time::Duration;

        let dir = tempfile::tempdir().expect("a temporary directory");
        let base_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // Give the kept map the oldest mtime so pruning must protect it explicitly.
        let keep_name = format!("map-{:040x}.json", 0_usize);
        let keep = dir.path().join(&keep_name);
        fs::File::create(&keep)
            .expect("create kept map")
            .set_modified(base_time)
            .expect("set mtime");
        fs::write(dir.path().join("lock"), "").expect("write lock");
        for index in 1..=5_u64 {
            let path = dir.path().join(format!("map-{index:040x}.json"));
            fs::File::create(&path)
                .expect("create cached map")
                .set_modified(base_time + Duration::from_secs(index * 10))
                .expect("set mtime");
        }
        prune_maps(dir.path(), &keep, 3);
        let mut remaining: Vec<String> = fs::read_dir(dir.path())
            .expect("read dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        remaining.sort();
        assert_eq!(
            remaining,
            vec![
                "lock".to_owned(),
                keep_name,
                format!("map-{:040x}.json", 4_u64),
                format!("map-{:040x}.json", 5_u64),
            ]
        );
    }
}
