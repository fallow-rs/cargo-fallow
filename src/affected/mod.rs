//! `cargo fallow tests`: run only the tests that a change can affect.
//!
//! `tests map` runs each test of the workspace once with coverage and writes a
//! map from each function to the tests that run it. `tests select` compares the
//! working tree with the commit of a map and prints the tests to run, as a list
//! or as a nextest filter expression.
//!
//! The parts are:
//!
//! - [`map`] holds the map and its lookup.
//! - [`runner`] is the target runner that keeps the data of each test.
//! - [`build`] runs the instrumented tests and writes the map.
//! - [`select`] picks the tests for a diff.

mod build;
mod map;
pub mod runner;
mod select;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use clap::{Args, Subcommand};
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde_json::Value;

use crate::console::{self, printable};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::mutation::run::shell_word;
use crate::parse::Edition;
use crate::workspace::parse_edition;
use crate::workspace::{LinkKind, Workspace};

pub use map::TestId;
pub use select::{FileSelection, Outcome};

use build::{BuildInput, Dirs};
use map::TestMap;
use select::{ChangedFile, PackageInfo, Status};

/// The `tests` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Run each test once with coverage and write the map from each function to
    /// the tests that run it.
    ///
    /// The command needs `cargo-nextest`, the `llvm-tools` component and a
    /// clean working tree: the map describes the commit of `HEAD`. The build
    /// uses its own target folder under `target/fallow/tests`. A failed test
    /// stays in the map without data, so each selection runs it.
    Map(MapArgs),
    /// Print the tests that the changes since the commit of a map can affect.
    ///
    /// The command reads the newest map of a commit that `HEAD` contains, and
    /// compares that commit with the working tree. `--print-filter` prints one
    /// nextest filter expression, for
    /// `cargo nextest run -E "$(cargo fallow tests select --print-filter)"`.
    Select(SelectArgs),
    /// The target runner of `tests map`. nextest starts each test binary
    /// through it.
    #[command(hide = true, name = "profile-runner")]
    ProfileRunner {
        /// The test binary and its arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 1..)]
        args: Vec<OsString>,
    },
}

/// Resolved `tests` action to execute.
#[derive(Debug, Clone)]
pub enum Action {
    /// Run `tests map`.
    Map(MapOptions),
    /// Run `tests select`.
    Select(SelectOptions),
    /// Run the hidden `profile-runner`.
    ProfileRunner {
        /// The test binary and its arguments.
        args: Vec<OsString>,
    },
}

impl Action {
    /// The output format.
    pub const fn format(&self) -> Format {
        match self {
            Self::Map(args) => args.format,
            Self::Select(args) => args.format,
            Self::ProfileRunner { .. } => Format::Human,
        }
    }
}

/// The flags of `tests map`.
#[derive(Debug, Clone, Args)]
pub struct MapArgs {
    /// Also write the map to this file, for example to share it as a CI
    /// artifact. `tests select --map` reads such a file.
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
    /// Activate these features, as `cargo --features` does. A comma or a space
    /// separates two features.
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Activate all features.
    #[arg(long)]
    pub all_features: bool,
    /// Do not activate the `default` feature.
    #[arg(long)]
    pub no_default_features: bool,
}

/// Resolved options for `tests map`.
#[derive(Debug, Clone)]
pub struct MapOptions {
    /// Path to the Cargo.toml of the workspace.
    pub manifest_path: Option<PathBuf>,
    /// The output format (`human` or `json`).
    pub format: Format,
    /// Hide progress lines.
    pub quiet: bool,
    /// Also write the map to this file.
    pub out: Option<PathBuf>,
    /// Cargo flags (`--locked`, `--offline`, `--frozen`).
    pub cargo_flags: Vec<String>,
    /// Activated features.
    pub features: Vec<String>,
    /// Activate all features.
    pub all_features: bool,
    /// Do not activate the `default` feature.
    pub no_default_features: bool,
}

impl MapOptions {
    /// The feature flags for each cargo call of the build.
    fn feature_flags(&self) -> Vec<String> {
        let mut flags: Vec<String> = self
            .features
            .iter()
            .flat_map(|value| ["--features".to_owned(), normalize_features(value)])
            .collect();
        if self.all_features {
            flags.push("--all-features".to_owned());
        }
        if self.no_default_features {
            flags.push("--no-default-features".to_owned());
        }
        flags
    }
}

/// Collapses whitespace (including newlines and tabs) in a `--features` list
/// into single spaces so the stored map matches what `tests select` accepts.
fn normalize_features(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The flags of `tests select`.
#[derive(Debug, Clone, Args)]
pub struct SelectArgs {
    /// Read this map file, not the newest cached map.
    #[arg(long, value_name = "FILE")]
    pub map: Option<PathBuf>,
    /// Print only the nextest filter expression.
    #[arg(long)]
    pub print_filter: bool,
}

/// Resolved options for `tests select`.
#[derive(Debug, Clone)]
pub struct SelectOptions {
    /// Path to the Cargo.toml of the workspace.
    pub manifest_path: Option<PathBuf>,
    /// The output format (`human` or `json`).
    pub format: Format,
    /// Read this map file, not the newest cached map.
    pub map: Option<PathBuf>,
    /// Print only the nextest filter expression.
    pub print_filter: bool,
    /// Cargo flags (`--locked`, `--offline`, `--frozen`).
    pub cargo_flags: Vec<String>,
}

/// The report of `tests map`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MapReport {
    /// The version of the document shape.
    pub schema_version: u32,
    /// Always `tests-map`.
    pub kind: &'static str,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// The commit that the map describes.
    pub commit: String,
    /// The path of the cached map.
    pub map: String,
    /// The tests with data.
    pub tests: usize,
    /// The tests with no usable data. Each selection runs them.
    pub unmapped: usize,
    /// The source files with a function in the map.
    pub files: usize,
    /// The functions in the map.
    pub functions: usize,
    /// The coverage profiles that child processes wrote under the default name
    /// and the build deleted. A test that starts a child with an empty
    /// environment loses the lines of the child, so the map can miss tests for
    /// those lines.
    pub lost_profiles: usize,
    /// The time of the build in milliseconds.
    pub elapsed_ms: u64,
}

/// The report of `tests select`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct SelectReport {
    /// The version of the document shape.
    pub schema_version: u32,
    /// Always `tests-select`.
    pub kind: &'static str,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// The commit of the map. The diff starts from this commit.
    pub commit: String,
    /// The feature flags of the map build, as cargo arguments. Give the same
    /// flags to `cargo nextest run`. The list is empty for the default features
    /// and for a map of an older version.
    pub feature_flags: Vec<String>,
    /// True when the change selects every test.
    pub all: bool,
    /// The packages whose tests all run.
    pub packages: Vec<String>,
    /// The single tests to run, outside those packages.
    pub tests: Vec<TestId>,
    /// The tests in `tests` that run because the map has no data for them.
    pub unmapped: usize,
    /// The nextest filter expression of the selection.
    pub filter: String,
    /// What each changed file selects.
    pub files: Vec<FileSelection>,
}

/// Runs one `tests` action and returns its output.
pub fn run(action: &Action) -> Result<Output, CliError> {
    match action {
        Action::Map(args) => run_map(args),
        Action::Select(args) => run_select(args),
        Action::ProfileRunner { args } => Ok(Output::Exit(runner::run(args))),
    }
}

/// The result of a `tests` command. The caller writes it.
pub enum Output {
    /// The report, with no report header.
    Json(Value),
    /// The text for a person, or the nextest filter.
    Text(String),
    /// The exit code of a test process that already wrote its output.
    Exit(u8),
}

impl Output {
    fn json(report: &impl Serialize) -> Result<Self, CliError> {
        serde_json::to_value(report)
            .map(Self::Json)
            .map_err(|err| CliError::output(&std::io::Error::other(err)))
    }
}

fn run_map(args: &MapOptions) -> Result<Output, CliError> {
    let start = Instant::now();
    let workspace = crate::workspace::load(args.manifest_path.as_deref(), &args.cargo_flags)?;
    let root = workspace.root.as_std_path();
    let commit = git(root, &["rev-parse", "HEAD"])?;
    let dirty = git(
        root,
        &["status", "--porcelain", "--untracked-files=no", "--", "."],
    )?;
    if !dirty.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "the working tree has changes, and the map must describe the commit of `HEAD`",
        )
        .with_help("Commit or stash the changes, then run `cargo fallow tests map` again."));
    }
    let dirs = Dirs::new(workspace.target_dir.as_std_path(), root);
    let progress = console::Progress::new(args.quiet || args.format == Format::Json);
    let _phase = progress.phase("cargo fallow tests map: running each test with coverage");
    let package_dirs: Vec<PathBuf> = std::iter::once(root.to_path_buf())
        .chain(workspace.members.iter().filter_map(|member| {
            Path::new(&member.manifest_path)
                .parent()
                .map(|dir| root.join(dir))
        }))
        .collect();
    let built = build::build(&BuildInput {
        root,
        package_dirs: &package_dirs,
        dirs: &dirs,
        commit: &commit,
        cargo_flags: &args.cargo_flags,
        feature_flags: &args.feature_flags(),
    })?;
    if let Some(out) = &args.out {
        built
            .map
            .write_out(out)
            .map_err(|err| CliError::output(&err))?;
    }
    let report = MapReport {
        schema_version: 1,
        kind: "tests-map",
        version: env!("CARGO_PKG_VERSION"),
        commit,
        map: built
            .path
            .strip_prefix(root)
            .unwrap_or(&built.path)
            .to_string_lossy()
            .replace('\\', "/"),
        tests: built.map.tests.len(),
        unmapped: built.map.unmapped.len(),
        files: built.map.files.len(),
        functions: built.functions,
        lost_profiles: built.lost_profiles,
        elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
    };
    if report.lost_profiles > 0 && args.format != Format::Json {
        console::warn(&format!(
            "{} child processes ran with an empty environment, so the map does not have \
             their lines. Keep `LLVM_PROFILE_FILE` in the environment of a child that a test \
             starts.",
            report.lost_profiles
        ));
    }
    if args.format == Format::Json {
        return Output::json(&report);
    }
    Ok(Output::Text(format!(
        "cargo fallow tests map: {} tests with data, {} without, {} functions in {} files\nmap: {}",
        report.tests,
        report.unmapped,
        report.functions,
        report.files,
        console::printable(&report.map)
    )))
}

fn run_select(args: &SelectOptions) -> Result<Output, CliError> {
    let workspace = crate::workspace::load(args.manifest_path.as_deref(), &args.cargo_flags)?;
    let root = workspace.root.as_std_path();
    let map = match &args.map {
        Some(path) => TestMap::read(path).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot read the map `{}`: {err}", path.display()),
            )
        })?,
        None => newest_map(
            root,
            &Dirs::new(workspace.target_dir.as_std_path(), root).maps,
        )?,
    };
    let packages = package_infos(&workspace);
    let inputs = input_rules(&workspace)?;
    let Some(changed) = changed_files(root, &map, &packages, &inputs, args.print_filter)? else {
        return Ok(Output::Text("all()".to_owned()));
    };
    let selection = select::select(&map, &packages, &inputs, &changed);
    let filter = select::filter(&selection);
    if args.print_filter {
        return Ok(Output::Text(filter));
    }
    let report = SelectReport {
        schema_version: 1,
        kind: "tests-select",
        version: env!("CARGO_PKG_VERSION"),
        commit: map.commit,
        feature_flags: map.feature_flags,
        all: selection.all,
        packages: selection.packages.iter().cloned().collect(),
        tests: selection.tests.iter().cloned().collect(),
        unmapped: selection.unmapped,
        filter,
        files: selection.files,
    };
    match args.format {
        Format::Json => Output::json(&report),
        _ => Ok(Output::Text(human_select(args, &report))),
    }
}

fn human_select(args: &SelectOptions, report: &SelectReport) -> String {
    let short = report.commit.get(..12).unwrap_or(&report.commit);
    let mut text = format!("cargo fallow tests select: changes since {short}\n");
    for file in &report.files {
        let what = match file.outcome {
            Outcome::Tests => format!("{} tests", file.tests),
            Outcome::Package => format!(
                "{} tests, and each test of {} and the packages that depend on it",
                file.tests,
                file.packages
                    .iter()
                    .map(|name| format!("`{}`", printable(name)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Outcome::All => "every test".to_owned(),
        };
        let _ = writeln!(text, "  {}: {what}", printable(&file.path));
    }
    if report.all {
        text.push_str("selected: every test\n");
    } else {
        let _ = writeln!(
            text,
            "selected: {} packages and {} single tests ({} without map data)",
            report.packages.len(),
            report.tests.len(),
            report.unmapped
        );
    }
    text.push_str(&printable(&run_line(args, &report.feature_flags)));
    text
}

/// The command that runs the selected tests. It repeats the paths of this call, so
/// its `tests select` reads the same map.
fn run_line(args: &SelectOptions, feature_flags: &[String]) -> String {
    let manifest = path_flag("--manifest-path", args.manifest_path.as_deref());
    let map = path_flag("--map", args.map.as_deref());
    let mut text = format!("run: cargo nextest run --workspace{manifest}");
    for flag in feature_flags {
        let _ = write!(text, " {}", shell_word(flag));
    }
    let _ = write!(
        text,
        " -E \"$(cargo fallow tests select{manifest}{map} --print-filter)\""
    );
    text
}

/// A flag with its path as words for a shell, and a space before them.
fn path_flag(name: &str, path: Option<&Path>) -> String {
    path.map_or_else(String::new, |path| {
        format!(" {name} {}", shell_word(&path.to_string_lossy()))
    })
}

/// Runs git in `root` without the variables that a hook sets.
fn git(root: &Path, args: &[&str]) -> Result<String, CliError> {
    let output = crate::diff::git(root, args).map_err(|detail| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("`git {}` failed: {}", args.join(" "), detail.trim()),
        )
    })?;
    Ok(String::from_utf8_lossy(&output).trim_end().to_owned())
}

/// The cached map of the commit closest to `HEAD` among the ancestors of `HEAD`.
fn newest_map(root: &Path, folder: &Path) -> Result<TestMap, CliError> {
    let candidates = cached_maps(folder);
    if candidates.is_empty() {
        return Err(no_test_map());
    }
    let head = git(root, &["rev-parse", "HEAD"]).map_err(|_| no_test_map())?;
    if let Some(path) = candidates.get(&head) {
        return read_cached_map(path);
    }
    if candidates.len() == 1
        && let Some((commit, path)) = candidates.iter().next()
    {
        return if git(root, &["merge-base", "--is-ancestor", commit, "HEAD"]).is_ok() {
            read_cached_map(path)
        } else {
            Err(no_test_map())
        };
    }
    let history =
        git(root, &["rev-list", "--topo-order", "--parents", "HEAD"]).map_err(|_| no_test_map())?;
    let Some(path) = closest_ancestor(&history, &candidates) else {
        return Err(no_test_map());
    };
    read_cached_map(path)
}

fn no_test_map() -> CliError {
    CliError::new(
        ErrorCode::NoTestMap,
        "no test map of a commit that `HEAD` contains",
    )
    .with_help("Run `cargo fallow tests map` on a clean commit, or pass `--map <file>`.")
}

fn read_cached_map(path: &Path) -> Result<TestMap, CliError> {
    TestMap::read(path).map_err(|err| {
        CliError::new(
            ErrorCode::NoTestMap,
            format!("cannot read the map `{}`: {err}", path.display()),
        )
        .with_help("Run `cargo fallow tests map` again.")
    })
}

/// Collects valid `map-<commit>.json` files from `folder`, keyed by commit id.
fn cached_maps(folder: &Path) -> BTreeMap<String, PathBuf> {
    let mut maps = BTreeMap::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(commit) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("map-"))
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        if map::is_commit_id(commit) {
            maps.insert(commit.to_owned(), path);
        }
    }
    maps
}

fn set_bit(words: &mut [u64], index: usize) {
    if let Some(word) = words.get_mut(index / 64) {
        *word |= 1_u64 << (index % 64);
    }
}

fn visit_set_bits(words: &[u64], mut visit: impl FnMut(usize)) {
    for (word_index, &(mut word)) in words.iter().enumerate() {
        let base = word_index * 64;
        while word != 0 {
            let bit = word.trailing_zeros() as usize;
            visit(base + bit);
            word &= word - 1;
        }
    }
}

/// Finds the ancestor candidate with the smallest `rev-list --count <c>..HEAD`
/// distance from the output of `git rev-list --topo-order --parents HEAD`.
fn closest_ancestor<'a>(
    history: &str,
    candidates: &'a BTreeMap<String, PathBuf>,
) -> Option<&'a PathBuf> {
    let count = candidates.len();
    let words = count.div_ceil(64);
    let index_by_commit: FxHashMap<&str, usize> = candidates
        .keys()
        .enumerate()
        .map(|(index, commit)| (commit.as_str(), index))
        .collect();
    let mut seen = vec![false; count];
    let mut ancestors = vec![0_u64; count];
    let mut reach: FxHashMap<&str, Vec<u64>> = FxHashMap::default();
    let mut total = 0_u64;

    for line in history.lines() {
        let mut parts = line.split(' ');
        let Some(commit) = parts.next().filter(|commit| !commit.is_empty()) else {
            continue;
        };
        total += 1;
        let mut mask = reach.remove(commit);
        if let Some(&index) = index_by_commit.get(commit) {
            if let Some(flag) = seen.get_mut(index) {
                *flag = true;
            }
            if count == 1 {
                return candidates.values().next();
            }
            set_bit(mask.get_or_insert_with(|| vec![0_u64; words]), index);
        }
        if let Some(bits) = mask {
            propagate_mask(&bits, parts, words, &mut ancestors, &mut reach);
        }
    }

    let best_index = seen
        .iter()
        .enumerate()
        .filter(|(_, found)| **found)
        .min_by_key(|(index, _)| {
            let reached = ancestors.get(*index).copied().unwrap_or(0);
            total.saturating_sub(reached)
        })
        .map(|(index, _)| index)?;
    candidates.values().nth(best_index)
}

fn propagate_mask<'a>(
    bits: &[u64],
    parents: impl Iterator<Item = &'a str>,
    words: usize,
    ancestors: &mut [u64],
    reach: &mut FxHashMap<&'a str, Vec<u64>>,
) {
    visit_set_bits(bits, |index| {
        if let Some(slot) = ancestors.get_mut(index) {
            *slot += 1;
        }
    });
    for parent in parents.filter(|parent| !parent.is_empty()) {
        let entry = reach.entry(parent).or_insert_with(|| vec![0_u64; words]);
        for (dst, src) in entry.iter_mut().zip(bits) {
            *dst |= *src;
        }
    }
}

fn member_names(workspace: &Workspace) -> std::collections::BTreeSet<&str> {
    workspace
        .members
        .iter()
        .map(|member| member.name.as_str())
        .collect()
}

fn package_infos(workspace: &Workspace) -> Vec<PackageInfo> {
    workspace
        .members
        .iter()
        .map(|member| {
            let dir = Path::new(&member.manifest_path)
                .parent()
                .map_or_else(String::new, |dir| dir.to_string_lossy().replace('\\', "/"));
            let mut info = PackageInfo {
                name: member.name.clone(),
                dir,
                deps: std::collections::BTreeSet::new(),
                dev_deps: std::collections::BTreeSet::new(),
                build_deps: std::collections::BTreeSet::new(),
                proc_macro: member
                    .targets
                    .iter()
                    .any(|target| target.kind.iter().any(|kind| kind == "proc-macro")),
                edition: member
                    .targets
                    .first()
                    .map_or(Edition::CURRENT, |target| parse_edition(&target.edition)),
            };
            for link in member.links.iter().filter(|link| link.workspace) {
                if link.kind == LinkKind::Build {
                    info.build_deps.insert(link.package.clone());
                }
                match link.kind {
                    LinkKind::Dev => info.dev_deps.insert(link.package.clone()),
                    LinkKind::Normal | LinkKind::Build => info.deps.insert(link.package.clone()),
                };
            }
            info
        })
        .collect()
}

/// The `[workspace.metadata.fallow.tests.inputs]` table: a path prefix, and the
/// packages that read the files under it.
fn input_rules(workspace: &Workspace) -> Result<BTreeMap<String, Vec<String>>, CliError> {
    let Some(table) = workspace.metadata.pointer("/fallow/tests/inputs") else {
        return Ok(BTreeMap::new());
    };
    let invalid = || {
        CliError::new(
            ErrorCode::InvalidConfig,
            "`[workspace.metadata.fallow.tests.inputs]` must map a path prefix to a list of package names",
        )
        .with_help("For example: `\"tests/fixtures\" = [\"my-cli\"]`.")
    };
    let table = table.as_object().ok_or_else(invalid)?;
    let names = member_names(workspace);
    let mut rules = BTreeMap::new();
    for (prefix, value) in table {
        let packages: Vec<String> = value
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(|name| name.as_str().map(str::to_owned).ok_or_else(invalid))
            .collect::<Result<_, _>>()?;
        if let Some(unknown) = packages.iter().find(|name| !names.contains(name.as_str())) {
            return Err(CliError::new(
                ErrorCode::InvalidConfig,
                format!(
                    "the input rule `{prefix}` names `{unknown}`, which is not a workspace package"
                ),
            ));
        }
        rules.insert(prefix.clone(), packages);
    }
    Ok(rules)
}

/// One raw changed entry before hunk and blob lookup.
struct RawChangedFile {
    file: ChangedFile,
    repo_path: String,
    old_oid: Option<String>,
}

/// The files that differ between `map.commit` and the working tree, with the
/// untracked files, by the path from the workspace root.
///
/// Returns `Ok(None)` when `short_circuit_all` is true and a changed file
/// selects every test, avoiding diff hunk and blob reads.
///
/// git gives paths from the repository root. A file outside the workspace root
/// stays only when Cargo reads it for this workspace: a Cargo config file or a
/// toolchain file in a parent folder. Its path then starts with `../`.
fn changed_files(
    root: &Path,
    map: &TestMap,
    packages: &[PackageInfo],
    inputs: &BTreeMap<String, Vec<String>>,
    short_circuit_all: bool,
) -> Result<Option<Vec<ChangedFile>>, CliError> {
    let commit = map.commit.as_str();
    let prefix = git(root, &["rev-parse", "--show-prefix"])?;
    let statuses = git(
        root,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--find-renames",
            "--no-relative",
            "--end-of-options",
            commit,
            "--",
        ],
    )?;
    let untracked = git(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
            "--",
            ":/",
        ],
    )?;

    let mut entries = parse_raw_statuses(&statuses);
    entries.extend(
        untracked
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(|path| RawChangedFile {
                file: ChangedFile {
                    path: path.to_owned(),
                    old_path: None,
                    status: Status::Other,
                    hunks: Vec::new(),
                    old_text: None,
                    new_text: None,
                },
                repo_path: path.to_owned(),
                old_oid: None,
            }),
    );

    let mut kept = Vec::new();
    for mut entry in entries {
        let path = workspace_path(&prefix, &entry.file.path);
        let old_path = entry
            .file
            .old_path
            .as_deref()
            .and_then(|old| workspace_path(&prefix, old));
        if path.is_none() && old_path.is_none() {
            continue;
        }
        entry.file.path = path.or_else(|| old_path.clone()).unwrap_or_default();
        entry.file.old_path = old_path;
        if short_circuit_all
            && select::triggers_all(
                packages,
                inputs,
                &entry.file.path,
                entry.file.old_path.as_deref(),
            )
        {
            return Ok(None);
        }
        kept.push(entry);
    }

    let needs_diff = kept.iter().any(|entry| needs_line_data(entry, map));
    if needs_diff {
        attach_hunks_and_blobs(root, commit, map, &mut kept)?;
    }

    Ok(Some(kept.into_iter().map(|entry| entry.file).collect()))
}

fn needs_line_data(entry: &RawChangedFile, map: &TestMap) -> bool {
    entry.file.status == Status::Modified
        && Path::new(&entry.file.path)
            .extension()
            .is_some_and(|ext| ext == "rs")
        && entry
            .file
            .old_path
            .as_deref()
            .is_some_and(|old| map.files.contains_key(old))
}

fn attach_hunks_and_blobs(
    root: &Path,
    commit: &str,
    map: &TestMap,
    entries: &mut [RawChangedFile],
) -> Result<(), CliError> {
    let diff = git(
        root,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--unified=0",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--find-renames",
            "--no-relative",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--end-of-options",
            commit,
            "--",
        ],
    )?;
    let mut hunks = select::parse_hunks(&diff);
    let mut blob_targets: Vec<(usize, String)> = Vec::new();
    for (index, entry) in entries.iter_mut().enumerate() {
        if !needs_line_data(entry, map) {
            continue;
        }
        entry.file.hunks = hunks.remove(&entry.repo_path).unwrap_or_default();
        if !entry.file.hunks.is_empty()
            && let Some(oid) = &entry.old_oid
        {
            blob_targets.push((index, oid.clone()));
        }
    }
    if blob_targets.is_empty() {
        return Ok(());
    }
    let oids: Vec<&str> = blob_targets.iter().map(|(_, oid)| oid.as_str()).collect();
    // A failed read gives no text, and the selection then falls back to the package.
    let Ok(blobs) = crate::diff::cat_blobs(root, &oids) else {
        return Ok(());
    };
    for ((index, _), blob) in blob_targets.into_iter().zip(blobs) {
        if let Some(bytes) = blob
            && let Some(entry) = entries.get_mut(index)
        {
            entry.file.old_text = Some(String::from_utf8_lossy(&bytes).trim_end().to_owned());
            entry.file.new_text = std::fs::read_to_string(root.join(&entry.file.path)).ok();
        }
    }
    Ok(())
}

/// The path from the workspace root of a path from the repository root.
/// `prefix` is the workspace root from the repository root, with a `/` at the
/// end, or empty. A path outside the workspace gives `None`, except a file
/// that Cargo reads from a parent folder.
fn workspace_path(prefix: &str, path: &str) -> Option<String> {
    if let Some(inside) = path.strip_prefix(prefix) {
        return Some(inside.to_owned());
    }
    let cargo_file = [
        ".cargo/config",
        ".cargo/config.toml",
        "rust-toolchain",
        "rust-toolchain.toml",
    ]
    .into_iter()
    .find_map(|name| path.strip_suffix(name))?;
    let in_parent = cargo_file.is_empty() || prefix.starts_with(cargo_file);
    in_parent.then(|| format!("../{path}"))
}

/// Reads `git diff --raw -z --no-abbrev`: a metadata record
/// `:<old_mode> <new_mode> <old_oid> <new_oid> <status>`, then one path, or
/// two paths for a rename or a copy.
fn parse_raw_statuses(text: &str) -> Vec<RawChangedFile> {
    let mut parts = text.split('\0').filter(|part| !part.is_empty());
    let mut files = Vec::new();
    while let Some(meta) = parts.next() {
        let Some((old_oid, status)) = parse_raw_meta(meta) else {
            continue;
        };
        let Some(entry) = parse_raw_entry(old_oid, status, &mut parts) else {
            break;
        };
        files.push(entry);
    }
    files
}

fn parse_raw_meta(meta: &str) -> Option<(&str, &str)> {
    let rest = meta.strip_prefix(':')?;
    let mut fields = rest.split_ascii_whitespace();
    let _old_mode = fields.next()?;
    let _new_mode = fields.next()?;
    let old_oid = fields.next()?;
    let _new_oid = fields.next()?;
    let status = fields.next()?;
    fields.next().is_none().then_some((old_oid, status))
}

fn parse_raw_entry<'a>(
    old_oid: &str,
    status: &str,
    parts: &mut impl Iterator<Item = &'a str>,
) -> Option<RawChangedFile> {
    let first = parts.next()?;
    if status.starts_with('R') || status.starts_with('C') {
        let second = parts.next()?;
        return Some(RawChangedFile {
            file: ChangedFile {
                path: second.to_owned(),
                old_path: Some(first.to_owned()),
                status: Status::Other,
                hunks: Vec::new(),
                old_text: None,
                new_text: None,
            },
            repo_path: second.to_owned(),
            old_oid: None,
        });
    }
    let is_modified = status == "M";
    let valid_oid = is_modified && map::is_commit_id(old_oid);
    Some(RawChangedFile {
        file: ChangedFile {
            path: first.to_owned(),
            old_path: (status != "A").then(|| first.to_owned()),
            status: if is_modified {
                Status::Modified
            } else {
                Status::Other
            },
            hunks: Vec::new(),
            old_text: None,
            new_text: None,
        },
        repo_path: first.to_owned(),
        old_oid: valid_oid.then(|| old_oid.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_outside_the_workspace_stays_only_for_a_cargo_file_of_a_parent() {
        assert_eq!(
            workspace_path("rust/", "rust/src/a.rs").as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(workspace_path("", "src/a.rs").as_deref(), Some("src/a.rs"));
        assert_eq!(
            workspace_path("rust/", ".cargo/config.toml").as_deref(),
            Some("../.cargo/config.toml")
        );
        assert_eq!(workspace_path("rust/", "web/app.ts"), None);
        assert_eq!(workspace_path("rust/", "web/.cargo/config.toml"), None);
    }

    #[test]
    fn the_status_parser_reads_renames_and_additions() {
        let oid = "1111111111111111111111111111111111111111";
        let zero = "0000000000000000000000000000000000000000";
        let text = format!(
            ":100644 100644 {oid} {zero} M\0src/a.rs\0\
             :100644 100644 {oid} {oid} R087\0src/old.rs\0src/new.rs\0\
             :000000 100644 {zero} {oid} A\0src/b.rs\0\
             :100644 000000 {oid} {zero} D\0src/c.rs\0"
        );
        let files = parse_raw_statuses(&text);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].file.status, Status::Modified);
        assert_eq!(files[0].old_oid.as_deref(), Some(oid));
        assert_eq!(files[1].file.path, "src/new.rs");
        assert_eq!(files[1].file.old_path.as_deref(), Some("src/old.rs"));
        assert_eq!(files[1].file.status, Status::Other);
        assert_eq!(files[1].old_oid, None);
        assert_eq!(files[2].file.old_path, None);
        assert_eq!(files[3].file.path, "src/c.rs");
        assert_eq!(files[3].file.status, Status::Other);
    }

    #[test]
    fn feature_lists_collapse_multiline_whitespace() {
        assert_eq!(normalize_features("a\nb\tc"), "a b c");
        assert_eq!(normalize_features("  a,\n  b  "), "a, b");
        assert_eq!(normalize_features(""), "");
    }

    #[test]
    fn closest_ancestor_matches_rev_list_count_on_merge_graphs() {
        // Merge M has parents P1 (1 commit above Base) and F3 (3 commits above Base).
        // P1..M has 4 commits (M, F3, F2, F1); F3..M has 2 commits (M, P1).
        let history = "M P1 F3\nP1 Base\nF3 F2\nF2 F1\nF1 Base\nBase\n";
        let candidates = BTreeMap::from([
            ("P1".to_owned(), PathBuf::from("map-P1.json")),
            ("F3".to_owned(), PathBuf::from("map-F3.json")),
            ("OtherBranch".to_owned(), PathBuf::from("map-other.json")),
        ]);
        assert_eq!(
            closest_ancestor(history, &candidates),
            Some(&PathBuf::from("map-F3.json"))
        );
    }

    #[test]
    fn closest_ancestor_handles_more_than_64_candidates() {
        let mut history = String::new();
        let mut candidates = BTreeMap::new();
        for index in 0..70_usize {
            let commit = format!("{index:040x}");
            let parent = format!("{:040x}", index + 1);
            let _ = writeln!(history, "{commit} {parent}");
            if index >= 2 {
                candidates.insert(commit.clone(), PathBuf::from(format!("map-{commit}.json")));
            }
        }
        let _ = writeln!(history, "{:040x}", 70);
        let expected = PathBuf::from(format!("map-{:040x}.json", 2));
        assert_eq!(closest_ancestor(&history, &candidates), Some(&expected));
    }
}
