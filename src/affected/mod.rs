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
use fallow_report_protocol::exit_code::{EXIT_INVALID_INPUT, EXIT_OK};
use serde::Serialize;

use crate::cli::CargoArgs;
use crate::console::{self, printable};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::gates::parse_edition;
use crate::mutation::run::shell_word;
use crate::parse::Edition;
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

impl Command {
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
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    manifest_path: Option<PathBuf>,
    /// The output format: `human` or `json`.
    #[arg(long, default_value = "human", value_parser = crate::format::human_or_json())]
    format: Format,
    /// Hide the progress lines.
    #[arg(long)]
    quiet: bool,
    /// Also write the map to this file, for example to share it as a CI
    /// artifact. `tests select --map` reads such a file.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    #[command(flatten)]
    cargo: CargoArgs,
    /// Activate these features, as `cargo --features` does. A comma or a space
    /// separates two features.
    #[arg(long, value_name = "FEATURES")]
    features: Vec<String>,
    /// Activate all features.
    #[arg(long)]
    all_features: bool,
    /// Do not activate the `default` feature.
    #[arg(long)]
    no_default_features: bool,
}

impl MapArgs {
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
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    manifest_path: Option<PathBuf>,
    /// The output format: `human` or `json`.
    #[arg(long, default_value = "human", value_parser = crate::format::human_or_json())]
    format: Format,
    /// Read this map file, not the newest cached map.
    #[arg(long, value_name = "FILE")]
    map: Option<PathBuf>,
    /// Print only the nextest filter expression.
    #[arg(long, conflicts_with = "format")]
    print_filter: bool,
    #[command(flatten)]
    cargo: CargoArgs,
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

/// Runs one `tests` subcommand and returns the exit code.
pub fn run(command: &Command) -> u8 {
    let format = command.format();
    let result = match command {
        Command::Map(args) => run_map(args),
        Command::Select(args) => run_select(args),
        Command::ProfileRunner { args } => return runner::run(args),
    };
    match result {
        Ok(()) => EXIT_OK,
        Err(err) => {
            err.emit(format);
            EXIT_INVALID_INPUT
        }
    }
}

fn run_map(args: &MapArgs) -> Result<(), CliError> {
    let start = Instant::now();
    let workspace = crate::workspace::load(args.manifest_path.as_deref(), &args.cargo.flags())?;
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
        cargo_flags: &args.cargo.flags(),
        feature_flags: &args.feature_flags(),
    })?;
    if let Some(out) = &args.out {
        built.map.write(out).map_err(|err| CliError::output(&err))?;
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
    let text = match args.format {
        Format::Json => serde_json::to_string_pretty(&report)
            .map_err(|err| CliError::output(&std::io::Error::other(err)))?,
        _ => format!(
            "cargo fallow tests map: {} tests with data, {} without, {} functions in {} files\nmap: {}",
            report.tests,
            report.unmapped,
            report.functions,
            report.files,
            console::printable(&report.map)
        ),
    };
    console::write_report(&text).map_err(|err| CliError::output(&err))
}

fn run_select(args: &SelectArgs) -> Result<(), CliError> {
    let workspace = crate::workspace::load(args.manifest_path.as_deref(), &args.cargo.flags())?;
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
    let changed = changed_files(root, &map.commit)?;
    let selection = select::select(&map, &packages, &inputs, &changed);
    let filter = select::filter(&selection);
    if args.print_filter {
        return console::write_report(&filter).map_err(|err| CliError::output(&err));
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
    let text = match args.format {
        Format::Json => serde_json::to_string_pretty(&report)
            .map_err(|err| CliError::output(&std::io::Error::other(err)))?,
        _ => human_select(args, &report),
    };
    console::write_report(&text).map_err(|err| CliError::output(&err))
}

fn human_select(args: &SelectArgs, report: &SelectReport) -> String {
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
fn run_line(args: &SelectArgs, feature_flags: &[String]) -> String {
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
    let mut best: Option<(u64, PathBuf)> = None;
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
        if !map::is_commit_id(commit)
            || git(root, &["merge-base", "--is-ancestor", commit, "HEAD"]).is_err()
        {
            continue;
        }
        let Ok(distance) = git(root, &["rev-list", "--count", &format!("{commit}..HEAD")])
            .map(|count| count.parse::<u64>().unwrap_or(u64::MAX))
        else {
            continue;
        };
        if best.as_ref().is_none_or(|(known, _)| distance < *known) {
            best = Some((distance, path));
        }
    }
    let Some((_, path)) = best else {
        return Err(CliError::new(
            ErrorCode::NoTestMap,
            "no test map of a commit that `HEAD` contains",
        )
        .with_help("Run `cargo fallow tests map` on a clean commit, or pass `--map <file>`."));
    };
    TestMap::read(&path).map_err(|err| {
        CliError::new(
            ErrorCode::NoTestMap,
            format!("cannot read the map `{}`: {err}", path.display()),
        )
        .with_help("Run `cargo fallow tests map` again.")
    })
}

fn member_names(workspace: &Workspace) -> std::collections::BTreeSet<&str> {
    workspace
        .members
        .iter()
        .map(|member| member.name.as_str())
        .collect()
}

fn package_infos(workspace: &Workspace) -> Vec<PackageInfo> {
    let names = member_names(workspace);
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
            for link in &member.links {
                if !names.contains(link.package.as_str()) {
                    continue;
                }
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

/// The files that differ between `commit` and the working tree, with the
/// untracked files, by the path from the workspace root.
///
/// git gives paths from the repository root. A file outside the workspace root
/// stays only when Cargo reads it for this workspace: a Cargo config file or a
/// toolchain file in a parent folder. Its path then starts with `../`.
fn changed_files(root: &Path, commit: &str) -> Result<Vec<ChangedFile>, CliError> {
    let prefix = git(root, &["rev-parse", "--show-prefix"])?;
    let statuses = git(
        root,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-status",
            "-z",
            "--find-renames",
            "--no-relative",
            "--end-of-options",
            commit,
            "--",
        ],
    )?;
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
    let mut hunks = select::parse_hunks(&diff);
    let mut files = parse_statuses(&statuses);
    files.extend(
        untracked
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(|path| ChangedFile {
                path: path.to_owned(),
                old_path: None,
                status: Status::Other,
                hunks: Vec::new(),
                old_text: None,
                new_text: None,
            }),
    );
    let mut found = Vec::new();
    for mut file in files {
        if file.status == Status::Modified {
            file.hunks = hunks.remove(&file.path).unwrap_or_default();
            if Path::new(&file.path)
                .extension()
                .is_some_and(|ext| ext == "rs")
            {
                // A failed read gives no text, and the selection then falls
                // back to the package.
                file.old_text = git(
                    root,
                    &[
                        "show",
                        "--end-of-options",
                        &format!("{commit}:{}", file.path),
                    ],
                )
                .ok();
            }
        }
        let path = workspace_path(&prefix, &file.path);
        let old_path = file
            .old_path
            .as_deref()
            .and_then(|old| workspace_path(&prefix, old));
        if path.is_none() && old_path.is_none() {
            continue;
        }
        file.path = path.or_else(|| old_path.clone()).unwrap_or_default();
        file.old_path = old_path;
        if file.old_text.is_some() {
            // A failed read gives no text, as above.
            file.new_text = std::fs::read_to_string(root.join(&file.path)).ok();
        }
        found.push(file);
    }
    Ok(found)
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

/// Reads `git diff --name-status -z`: a status, then one path, or two paths for
/// a rename or a copy.
fn parse_statuses(text: &str) -> Vec<ChangedFile> {
    let mut parts = text.split('\0').filter(|part| !part.is_empty());
    let mut files = Vec::new();
    while let Some(status) = parts.next() {
        let two_paths = status.starts_with('R') || status.starts_with('C');
        let Some(first) = parts.next() else {
            break;
        };
        let file = if two_paths {
            let Some(second) = parts.next() else {
                break;
            };
            ChangedFile {
                path: second.to_owned(),
                old_path: Some(first.to_owned()),
                status: Status::Other,
                hunks: Vec::new(),
                old_text: None,
                new_text: None,
            }
        } else {
            ChangedFile {
                path: first.to_owned(),
                old_path: (status != "A").then(|| first.to_owned()),
                status: if status == "M" {
                    Status::Modified
                } else {
                    Status::Other
                },
                hunks: Vec::new(),
                old_text: None,
                new_text: None,
            }
        };
        files.push(file);
    }
    files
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
        let text = "M\0src/a.rs\0R087\0src/old.rs\0src/new.rs\0A\0src/b.rs\0D\0src/c.rs\0";
        let files = parse_statuses(text);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].status, Status::Modified);
        assert_eq!(files[1].path, "src/new.rs");
        assert_eq!(files[1].old_path.as_deref(), Some("src/old.rs"));
        assert_eq!(files[1].status, Status::Other);
        assert_eq!(files[2].old_path, None);
        assert_eq!(files[3].path, "src/c.rs");
        assert_eq!(files[3].status, Status::Other);
    }

    #[test]
    fn feature_lists_collapse_multiline_whitespace() {
        assert_eq!(normalize_features("a\nb\tc"), "a b c");
        assert_eq!(normalize_features("  a,\n  b  "), "a, b");
        assert_eq!(normalize_features(""), "");
    }
}
