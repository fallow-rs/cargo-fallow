//! The command-line interface.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Args, Parser, Subcommand, ValueEnum};
use fallow_report_protocol::exit_code::{EXIT_INVALID_INPUT, EXIT_OK};

use crate::error::{CliError, ErrorCode};
use crate::mutation::guard::{DEFAULT_LIMIT_MIB, DEFAULT_LOW_PERCENT};
use crate::mutation::kill_matrix::proposal::Weight;
use crate::mutation::run::{TierChoice, safe_jobs};

/// The name that Cargo passes as the first argument to a subcommand binary.
const CARGO_SUBCOMMAND: &str = "fallow";

/// The output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// A short summary for a person.
    Human,
    /// The report as JSON.
    Json,
    /// A SARIF 2.1.0 log.
    Sarif,
    /// A CodeClimate report: a JSON array of issues, for GitLab code quality.
    Codeclimate,
    /// One line for each finding: `path:line:col: rule: message`.
    Compact,
    /// Markdown with a gate table and one table for each check, for a pull
    /// request body.
    Markdown,
    /// GitHub workflow commands: one annotation for each finding, at most 50,
    /// the errors first.
    GithubAnnotations,
    /// A GitHub job summary in markdown: the gate table and the findings.
    GithubSummary,
    /// A flat SVG badge with the health grade. Only `check` gives it, and it
    /// exits 0 also when a gate fails.
    Badge,
}

/// The value parser of `--format` for a command with only human and JSON
/// output, so the help lists only these two values.
pub fn human_or_json() -> impl clap::builder::TypedValueParser<Value = Format> {
    use clap::builder::TypedValueParser as _;
    clap::builder::PossibleValuesParser::new(["human", "json"]).map(|value| {
        if value == "json" {
            Format::Json
        } else {
            Format::Human
        }
    })
}

/// The options of the `visibility` command.
#[derive(Debug, Clone)]
pub struct VisibilityOptions {
    /// The `Cargo.toml` of the workspace, when the user gave one.
    pub manifest_path: Option<PathBuf>,
    /// The output format.
    pub format: Format,
    /// True when progress lines stay hidden.
    pub quiet: bool,
    /// The production binaries, as `(package, bin)`. Empty means every binary.
    pub production: Vec<(String, String)>,
    /// The library crates whose public items are an external API.
    pub exclude: Vec<String>,
    /// The libraries whose exported items are an external API, as crate or
    /// package names with `*` globs. `None` means each library that a
    /// registry can publish.
    pub public: Option<Vec<String>>,
    /// True when the fields of one struct change visibility as a group.
    pub uniform_fields: bool,
    /// The manifests of the consumer workspaces, relative to the workspace
    /// root. `None` means `fuzz/Cargo.toml` when it exists.
    pub consumers: Option<Vec<String>>,
    /// The finding kinds to report. Empty means each kind.
    pub kinds: Vec<crate::visibility::FindingKind>,
    /// True when a finding fails the run.
    pub fail_on_issues: bool,
    /// The scope flags: `--changed-since` and the baseline flags.
    pub scope: crate::scope::ScopeArgs,
    /// The limits of `--precise` mode, or `None` for the fast mode.
    pub precise: Option<crate::visibility::precise::Limits>,
    /// The flags for each `cargo metadata` call, for example `--offline`.
    pub cargo_flags: Vec<String>,
    /// The item path of `--trace`, as `crate::path`.
    pub trace: Option<String>,
}

/// The result of argument parsing.
#[derive(Debug)]
pub enum Parsed {
    /// Run `check` with these options.
    Run(crate::check::Options),
    /// Run the `mutants` command with these options.
    Mutants(Box<crate::mutation::run::Options>),
    /// Run the visibility check.
    Visibility(VisibilityOptions),
    /// Run the hidden worker of `visibility --precise`.
    PreciseWorker(crate::visibility::precise::WorkerArgs),
    /// Run the unused dependency check.
    Deps(crate::deps::Options),
    /// Write a starting configuration.
    Init(crate::init::InitArgs),
    /// Explain one rule.
    Explain(crate::explain::ExplainArgs),
    /// Apply the fixable actions.
    Fix(crate::fix::FixArgs),
    /// Run the unused file check.
    Files(crate::files::FilesArgs),
    /// Run one structure check: boundaries, size, complexity or dupes.
    Structure(Box<crate::structure::Command>),
    /// Run the hidden watchdog of the memory guard.
    Watchdog {
        /// The file that lists the root of each process tree.
        roots: PathBuf,
        /// The folder of the run.
        sweep: Option<PathBuf>,
        /// Another folder whose processes are swept, but never removed.
        extra_sweep: Option<PathBuf>,
        /// True when the folder of the run goes when the parent is gone.
        remove: bool,
    },
    /// Print the JSON Schema of the output.
    Schema,
    /// Run one `hooks` subcommand.
    Hooks(crate::hooks::Command),
    /// Run one `agent` subcommand.
    Agent(crate::agent::Command),
    /// Run one `tests` subcommand.
    Tests(crate::affected::Command),
    /// Stop with this exit code. The parser already wrote its output.
    Exit(u8),
}

#[derive(Debug, Parser)]
#[command(
    name = "cargo-fallow",
    bin_name = "cargo fallow",
    version,
    about = "Codebase analysis for Rust workspaces",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    check: CheckArgs,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the static checks in one run: parse, deps, files, visibility,
    /// boundaries, size, complexity and dupes. This is the default command.
    ///
    /// The run reads the workspace once and writes one report with a section
    /// for each check. Each check keeps its own gate. `mutants` and `visibility
    /// --precise` are separate commands, because they build and run the tests or
    /// rust-analyzer and take minutes. The `deps` check resolves the
    /// dependencies with `cargo metadata`, so Cargo can use the network: use
    /// `--offline`, `--locked`, `--frozen` or `--skip deps`.
    Check(CheckArgs),
    /// Run the tests against small changes in the source of one package.
    Mutants(MutantsArgs),
    /// Report dependencies in Cargo.toml that no code uses.
    ///
    /// The command resolves the dependencies with `cargo metadata` and all
    /// features on, so Cargo can use the network. The command keeps
    /// `Cargo.lock` as it was before the run. Use `--offline`, `--locked` or
    /// `--frozen` to control the resolution.
    Deps(DepsArgs),
    /// Give a starting configuration for the workspace.
    ///
    /// The command runs the static checks and prints the tables of
    /// `[workspace.metadata.fallow]` with the limits at the current maximum. It
    /// saves the current findings as a baseline, so the first `cargo fallow
    /// check --fail-on-issues` passes. `--write` adds the tables to the root
    /// Cargo.toml and writes `fallow-baseline.json`. `--ci github` prints a
    /// workflow file.
    Init(crate::init::InitArgs),
    /// Explain a rule: its meaning, an example and the fix.
    ///
    /// `--format json` gives `rule`, `check`, `severity`, `meaning`, `example`,
    /// `fix` and `docs`. An unknown rule exits 2 and lists the rules.
    Explain(crate::explain::ExplainArgs),
    /// Apply the actions with `auto_fixable: true`: remove each unused
    /// dependency entry, move each misplaced entry to `[dev-dependencies]`, and
    /// narrow the visibility keyword of each `visibility` finding.
    ///
    /// The edit keeps the comments and the format of each Cargo.toml. A warning
    /// stays. Use `--dry-run` to see the edits first. A process without a
    /// terminal needs `--yes`. With a visibility edit, the command runs `cargo
    /// check --workspace --all-targets` before and after the edits. When the
    /// workspace does not load or build after the edits, the command writes
    /// back each file and exits 2.
    Fix(crate::fix::FixArgs),
    /// Report `.rs` files in the target folders that no target compiles.
    ///
    /// A file counts as used when a `mod` item, a `#[path]` attribute, a
    /// literal `include!` call or a Cargo target reaches it. The check skips
    /// test data folders, generated files and packages whose files the syntax
    /// cannot decide.
    Files(crate::files::FilesArgs),
    /// Report `pub` and `pub(crate)` items that can have a smaller visibility.
    Visibility(VisibilityArgs),
    /// The worker of `visibility --precise`. The `visibility` command starts it
    /// under a time limit and the memory guard.
    #[command(hide = true, name = "visibility-precise-worker")]
    PreciseWorker(crate::visibility::precise::WorkerArgs),
    #[command(flatten)]
    Structure(crate::structure::Command),
    /// Print the JSON Schema of each JSON document that the tool writes: the
    /// report of each command, the baseline file and the error document.
    Schema,
    /// Install, remove or show the agent gate and the git pre-commit hook.
    ///
    /// The agent gate runs before each `git commit` and `git push` of Claude
    /// Code or Codex. It blocks when `cargo fallow check` finds a new finding
    /// in the changed files. A finding that the base commit already has does
    /// not block, and an error of the tool does not block.
    #[command(subcommand)]
    Hooks(crate::hooks::Command),
    /// Set up a repository for coding agents: the guide in `AGENTS.md`, the
    /// `cargo-fallow` skill and the gate, in one step.
    ///
    /// `install` writes the parts for Claude Code and Codex, `status` shows
    /// them, and `uninstall` removes them. A file that someone edited stays,
    /// unless you give `--force`.
    #[command(subcommand)]
    Agent(crate::agent::Command),
    /// Run only the tests that a change can affect.
    ///
    /// `map` runs each test once with coverage and writes a map from each
    /// function to the tests that run it. `select` compares the working tree
    /// with the commit of the newest map and prints the tests to run, also as
    /// a nextest filter expression.
    #[command(subcommand)]
    Tests(crate::affected::Command),
    /// Kill the test processes when the parent process dies. The memory guard
    /// starts this command.
    #[command(hide = true, name = "mutation-watchdog")]
    MutationWatchdog {
        /// The file that lists the root of each process tree.
        roots: PathBuf,
        /// The folder of the run. A test binary in this folder dies with the parent.
        #[arg(long, value_name = "DIR")]
        sweep: Option<PathBuf>,
        /// Another folder whose processes die with the parent. The watchdog does not remove this folder.
        #[arg(long, value_name = "DIR")]
        sweep_only: Option<PathBuf>,
        /// Remove the folder of the run when the parent is gone.
        #[arg(long)]
        remove: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum TierArg {
    /// All mutants in one build, with a runtime switch.
    Schema,
    /// One rebuild for each mutant.
    Rebuild,
    /// Both tiers.
    All,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("matrix").args(["kill_matrix", "from_report"])))]
struct MutantsArgs {
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    manifest_path: Option<PathBuf>,
    /// The package to mutate. A workspace with one package needs no value.
    #[arg(long, short = 'p')]
    package: Option<String>,
    /// A new folder for the copies and the build output. An existing folder or a
    /// symlink is an error, and so is a folder inside the workspace that is not under
    /// its target folder. The folder stays after the run. Without this flag the run
    /// uses a temporary folder.
    #[arg(long, value_name = "PATH")]
    work_dir: Option<PathBuf>,
    /// A dedicated Cargo target folder to reuse dependency builds across runs.
    /// The command creates the folder when it does not exist, locks it
    /// exclusively during the run, and cleans mutated package artifacts between
    /// builds. A symlink, a shared folder writable by other users, or a folder
    /// in use by another run is an error.
    #[arg(long, value_name = "PATH")]
    target_cache: Option<PathBuf>,
    /// The output format.
    #[arg(long, value_enum, default_value_t = Format::Human)]
    format: Format,
    /// Hide the progress lines on stderr. Warnings stay, and the report on stdout does not change.
    #[arg(long)]
    quiet: bool,
    /// Run only the mutants on lines that changed since the fork point of this ref.
    /// The changes of the working tree and the untracked files count.
    #[arg(long, value_name = "REF")]
    in_diff: Option<String>,
    /// Exit 1 when a mutant survives. A mutant with `no_coverage` does not count.
    #[arg(
        long,
        visible_alias = "fail-on-issues",
        overrides_with = "fail_on_survivors"
    )]
    fail_on_survivors: bool,
    /// Show one mutant and the tests that execute it. This runs no mutant. It builds
    /// the coverage map when the cache has no map for this source.
    #[arg(long, value_name = "ID", conflicts_with_all = [
        "in_diff", "fail_on_survivors", "tier", "timeout", "time_budget", "max_mutants",
        "no_retry", "no_doctests", "no_schema", "no_selection", "no_cache", "no_run", "files",
        "exclude", "list", "kill_matrix",
    ])]
    inspect: Option<String>,
    /// With `--inspect`: read the coverage map only from the cache. The command then
    /// compiles nothing and runs no test. Exit 2 when the cache has no map.
    #[arg(long, requires = "inspect", conflicts_with = "target_cache")]
    no_build: bool,
    /// List the mutants of the package, and run nothing. The command compiles
    /// nothing and runs no test. Each mutant has the status `pending`, or `excluded`
    /// when `--exclude` names it.
    #[arg(long, conflicts_with_all = [
        "fail_on_survivors", "timeout", "time_budget", "max_mutants", "no_retry",
        "no_doctests", "no_run", "keep_work_dir", "test_workspace", "kill_matrix",
        "target_cache",
    ])]
    list: bool,
    /// The mutants to run.
    #[arg(long, value_enum, default_value_t = TierArg::All)]
    tier: TierArg,
    /// The test processes that run at the same time. The default is a quarter of
    /// the cores, with a maximum of 2, because a mutant can allocate without limit.
    #[arg(long, short = 'j', value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    jobs: Option<u32>,
    /// Kill a test process above this footprint, in MiB.
    #[arg(long = "memory-limit", value_name = "MIB", default_value_t = DEFAULT_LIMIT_MIB, value_parser = clap::value_parser!(u64).range(1..))]
    memory_limit_mib: u64,
    /// Kill the largest process tree when the free memory is under this percentage.
    #[arg(long, value_name = "PERCENT", default_value_t = DEFAULT_LOW_PERCENT, value_parser = clap::value_parser!(u32).range(0..=100))]
    low_memory_percent: u32,
    /// Run without the memory guard. Use this only when another limit protects
    /// the machine: a mutant can fill the memory and stop the machine.
    #[arg(long)]
    no_memory_guard: bool,
    /// The time limit of each mutant run. The default is 5 times the baseline,
    /// with a minimum of 20 seconds.
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    timeout: Option<u64>,
    /// Start no new mutant after this time. The other mutants stay `pending`.
    #[arg(long, value_name = "SECONDS")]
    time_budget: Option<u64>,
    /// Run at most this many mutants. The other mutants stay `pending`.
    #[arg(long, value_name = "N")]
    max_mutants: Option<usize>,
    /// Give no mutant a second run. Without this flag a survivor, a timeout and a
    /// kill get a second run. A second run stops a flaky test from giving a verdict.
    #[arg(long)]
    no_retry: bool,
    /// Run each selected test of each mutant to its end, and add the kill matrix to
    /// the report. The matrix lists the killers of each mutant, the unique kills, and
    /// the redundant test candidates. This mode is slower than stopping at the first
    /// failure.
    #[arg(long)]
    kill_matrix: bool,
    /// With `--kill-matrix` or `--from-report`: keep each test whose name contains
    /// this value in the removal proposal. The flag can repeat. The report names
    /// each value that matches no test with kills.
    #[arg(long, value_name = "TEST", requires = "matrix", value_parser = non_empty_keep)]
    keep: Vec<String>,
    /// With `--kill-matrix` or `--from-report`: what the removal proposal weighs.
    /// `count` keeps first the test that kills the most uncovered mutants.
    /// `time` keeps first the test that kills the most uncovered mutants per
    /// millisecond of its baseline time.
    /// `time` needs the baseline time of each weighed test: pin a doctest with
    /// `--keep`.
    /// Without this flag, a run uses `count` and `--from-report` uses the saved
    /// proposal weight.
    #[arg(long, value_enum, requires = "matrix")]
    weight: Option<Weight>,
    /// Read the JSON report of a `--kill-matrix` run and make its removal proposal
    /// again with `--keep` and `--weight`.
    /// Prints the kill matrix in human format, or the updated report with
    /// `--format json`.
    /// Reads no workspace, compiles nothing and runs no test.
    #[arg(long, value_name = "PATH", conflicts_with_all = [
        "manifest_path", "package", "work_dir", "target_cache", "in_diff", "fail_on_survivors",
        "inspect", "no_build", "list", "tier", "jobs", "memory_limit_mib", "low_memory_percent",
        "no_memory_guard", "timeout", "time_budget", "max_mutants", "no_retry", "kill_matrix",
        "no_doctests", "no_schema", "no_selection", "no_cache", "no_run", "keep_work_dir",
        "test_workspace", "files", "exclude", "locked", "offline", "frozen",
    ])]
    from_report: Option<PathBuf>,
    /// Do not run the doctests for a survivor.
    #[arg(long)]
    no_doctests: bool,
    /// Run the schema operators through rebuilds, with no schema build. This is
    /// slow, and it checks that the switch behaves as a plain edit of the source.
    #[arg(long)]
    no_schema: bool,
    /// Run each test for each mutant, with no coverage build. This is slow, and it
    /// checks that the selection does not change a verdict.
    #[arg(long)]
    no_selection: bool,
    /// Do not read or write the coverage map and the journal of the run.
    #[arg(long)]
    no_cache: bool,
    /// Compile and run the baselines, and run no mutant.
    #[arg(long)]
    no_run: bool,
    /// Keep the temporary work folder after the run.
    #[arg(long)]
    keep_work_dir: bool,
    /// Run each mutant that the tests of the package do not detect against the tests
    /// of each workspace member. Without this flag only the tests of the package run,
    /// and the report names the other members that depend on it.
    #[arg(long)]
    test_workspace: bool,
    /// Run no mutant with this id, and give it the status `excluded`. Use this
    /// for a mutant that no test can detect. The flag can repeat. An id that
    /// names no mutant of the run changes nothing.
    #[arg(long = "exclude", value_name = "ID", value_parser = mutant_id_arg)]
    exclude: Vec<String>,
    /// Put mutants only in this file or folder, by the path from the workspace root.
    /// The flag can repeat. A value that matches no file of the package is an error.
    #[arg(long = "file", short = 'f', value_name = "PATH")]
    files: Vec<String>,
    #[command(flatten)]
    cargo: CargoArgs,
}

impl From<MutantsArgs> for crate::mutation::run::Options {
    fn from(args: MutantsArgs) -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            manifest_path: args.manifest_path,
            cargo_flags: args.cargo.flags(),
            package: args.package,
            work_dir: args.work_dir,
            target_cache: args.target_cache,
            tier: match args.tier {
                TierArg::Schema => TierChoice::Schema,
                TierArg::Rebuild => TierChoice::Rebuild,
                TierArg::All => TierChoice::All,
            },
            jobs: args
                .jobs
                .map_or_else(|| safe_jobs(cores), |jobs| jobs as usize),
            memory_limit_mib: args.memory_limit_mib,
            low_memory_percent: args.low_memory_percent,
            memory_guard: !args.no_memory_guard,
            timeout: args.timeout.map(Duration::from_secs),
            time_budget: args.time_budget.map(Duration::from_secs),
            max_mutants: args.max_mutants,
            retry: !args.no_retry,
            kill_matrix: args.kill_matrix,
            keep: args.keep,
            weight: args.weight,
            from_report: args.from_report,
            doctests: !args.no_doctests,
            no_schema: args.no_schema,
            selection: !args.no_selection,
            cache: !args.no_cache,
            no_run: args.no_run,
            keep_work_dir: args.keep_work_dir,
            test_workspace: args.test_workspace,
            files: args.files,
            exclude: args.exclude,
            in_diff: args.in_diff,
            fail_on_survivors: args.fail_on_survivors,
            inspect: args.inspect,
            no_build: args.no_build,
            list: args.list,
            format: args.format,
            quiet: args.quiet,
        }
    }
}

#[derive(Debug, Args)]
struct VisibilityArgs {
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    manifest_path: Option<PathBuf>,
    /// The output format.
    #[arg(long, value_enum, default_value_t = Format::Human)]
    format: Format,
    /// Hide the progress lines on stderr. Warnings stay, and the report on stdout does not change.
    #[arg(long)]
    quiet: bool,
    /// A production binary as `PACKAGE:BIN`. The flag can repeat. Without the
    /// flag, every binary of the workspace is a production binary.
    #[arg(long, value_name = "PACKAGE:BIN", value_parser = parse_production)]
    production: Vec<(String, String)>,
    /// A library crate whose public items are an external API. The flag can repeat.
    #[arg(long, value_name = "CRATE")]
    exclude_crate: Vec<String>,
    /// A library whose exported items are an external API. Each other
    /// library is internal, also when a registry can publish it. A crate or
    /// package name, with `*` as a glob. The flag can repeat.
    #[arg(long, value_name = "CRATE")]
    public_crate: Vec<String>,
    /// Change the visibility of the fields of one struct as a group, when all
    /// fields have the same written visibility.
    #[arg(long)]
    uniform_fields: bool,
    /// Report only this finding kind. The flag can repeat.
    #[arg(long = "kind", value_enum, value_name = "KIND")]
    kinds: Vec<VisibilityKindArg>,
    /// Exit 1 when the run has a finding.
    #[arg(long)]
    fail_on_issues: bool,
    #[command(flatten)]
    scope: crate::scope::ScopeArgs,
    /// Decide the findings that the syntax cannot decide with rust-analyzer: method
    /// calls on an unknown type and the output of proc-macros. This needs a build
    /// with the `precise` feature, and it runs the build scripts and proc-macros of
    /// the workspace.
    #[arg(long)]
    precise: bool,
    /// The time limit of `--precise` mode, in seconds. At the limit the undecided
    /// findings that are left stay unreported.
    #[arg(long, value_name = "SECONDS", default_value_t = crate::visibility::precise::DEFAULT_TIMEOUT_SECONDS, value_parser = clap::value_parser!(u64).range(1..), requires = "precise")]
    precise_timeout: u64,
    /// The memory limit of `--precise` mode, in MiB. Above the limit the guard
    /// stops the analysis, and the undecided findings that are left stay unreported.
    #[arg(long, value_name = "MIB", default_value_t = crate::visibility::precise::DEFAULT_MEMORY_MIB, value_parser = clap::value_parser!(u64).range(1..), requires = "precise")]
    precise_memory_limit: u64,
    /// The largest source file, in KiB, that `--precise` mode searches with name
    /// resolution. A candidate whose name is in a larger file keeps its visibility.
    #[arg(long, value_name = "KIB", default_value_t = crate::visibility::precise::DEFAULT_FILE_LIMIT_KIB, value_parser = clap::value_parser!(u64).range(1..), requires = "precise")]
    precise_file_limit: u64,
    /// Show each use and each credit that keeps one item, and the verdict,
    /// instead of the report. Give the crate name and the item path, as the
    /// `crate` and `item` fields of a finding: `my_crate::module::Type::method`.
    /// The trace ignores the baseline, `--changed-since` and `--fail-on-issues`.
    #[arg(long, value_name = "CRATE::PATH", conflicts_with = "precise")]
    trace: Option<String>,
    #[command(flatten)]
    cargo: CargoArgs,
}

/// A finding kind of the `visibility` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum VisibilityKindArg {
    /// A `pub` item that no code reaches.
    DeadPublic,
    /// A `pub` item that only its own crate uses.
    UnnecessaryPublic,
    /// A `pub(crate)`, `pub(super)` or `pub(in path)` item that only its own module
    /// uses.
    UnnecessaryRestrictedVisibility,
}

/// A `--keep` value. An empty value would match every test.
fn non_empty_keep(value: &str) -> Result<String, String> {
    if value.is_empty() {
        Err("a `--keep` value cannot be empty".to_owned())
    } else {
        Ok(value.to_owned())
    }
}

/// An id of `--exclude`: 16 hexadecimal digits, as a report gives them. Upper case
/// is taken and kept as lower case.
pub fn mutant_id_arg(value: &str) -> Result<String, String> {
    if value.len() == 16 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(format!(
            "`{value}` is no mutant id: an id is 16 hexadecimal digits"
        ))
    }
}

pub fn parse_production(value: &str) -> Result<(String, String), String> {
    match value.split_once(':') {
        Some((package, bin)) if !package.is_empty() && !bin.is_empty() => {
            Ok((package.to_owned(), bin.to_owned()))
        }
        _ => Err(format!("`{value}` is not in the form PACKAGE:BIN")),
    }
}

impl From<VisibilityArgs> for VisibilityOptions {
    fn from(args: VisibilityArgs) -> Self {
        Self {
            manifest_path: args.manifest_path,
            format: args.format,
            quiet: args.quiet,
            production: args.production,
            exclude: args.exclude_crate,
            public: (!args.public_crate.is_empty()).then_some(args.public_crate),
            consumers: None,
            cargo_flags: args.cargo.flags(),
            uniform_fields: args.uniform_fields,
            kinds: args
                .kinds
                .into_iter()
                .map(|kind| match kind {
                    VisibilityKindArg::DeadPublic => crate::visibility::FindingKind::DeadPublic,
                    VisibilityKindArg::UnnecessaryPublic => {
                        crate::visibility::FindingKind::UnnecessaryPublic
                    }
                    VisibilityKindArg::UnnecessaryRestrictedVisibility => {
                        crate::visibility::FindingKind::UnnecessaryRestricted
                    }
                })
                .collect(),
            fail_on_issues: args.fail_on_issues,
            scope: args.scope,
            precise: args.precise.then_some(crate::visibility::precise::Limits {
                timeout: Duration::from_secs(args.precise_timeout),
                memory_mib: args.precise_memory_limit,
                file_limit_kib: args.precise_file_limit,
            }),
            trace: args.trace,
        }
    }
}

#[derive(Debug, Args)]
struct DepsArgs {
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    manifest_path: Option<PathBuf>,
    /// The output format.
    #[arg(long, value_enum, default_value_t = Format::Human)]
    format: Format,
    /// Hide the progress lines on stderr. Warnings stay, and the report on stdout does not change.
    #[arg(long)]
    quiet: bool,
    /// Exit 1 when a finding has the `error` severity. A warning does not count.
    #[arg(long)]
    fail_on_issues: bool,
    #[command(flatten)]
    scope: crate::scope::ScopeArgs,
    #[command(flatten)]
    cargo: CargoArgs,
    /// Show each declaration and each use site of one dependency in each
    /// target, and its findings, instead of the report. Give the key in
    /// Cargo.toml or the package name. The trace ignores the baseline,
    /// `--changed-since` and `--fail-on-issues`.
    #[arg(long, value_name = "DEPENDENCY")]
    trace: Option<String>,
}

impl From<DepsArgs> for crate::deps::Options {
    fn from(args: DepsArgs) -> Self {
        let cargo_flags = args.cargo.flags();
        Self {
            manifest_path: args.manifest_path,
            format: args.format,
            quiet: args.quiet,
            fail_on_issues: args.fail_on_issues,
            cargo_flags,
            scope: args.scope,
            trace: args.trace,
        }
    }
}

#[derive(Debug, Args)]
struct CheckArgs {
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    manifest_path: Option<PathBuf>,
    /// The output format.
    #[arg(long, value_enum, default_value_t = Format::Human)]
    format: Format,
    /// Hide the progress lines on stderr. Warnings stay, and the report on stdout does not change.
    #[arg(long)]
    quiet: bool,
    /// Run only these checks. The flag takes a list with commas and can repeat.
    #[arg(
        long,
        value_enum,
        value_name = "CHECK",
        value_delimiter = ',',
        conflicts_with = "skip"
    )]
    only: Vec<crate::check::CheckName>,
    /// Do not run these checks. The flag takes a list with commas and can repeat.
    #[arg(long, value_enum, value_name = "CHECK", value_delimiter = ',')]
    skip: Vec<crate::check::CheckName>,
    /// Exit 1 when the gate of a check that ran fails: parse-error,
    /// error-severity-findings (deps), unused-files, visibility-findings,
    /// boundary-violations, health-findings (complexity) and
    /// duplication-findings (dupes).
    #[arg(long)]
    fail_on_issues: bool,
    /// Exit 1 when a target root file does not parse.
    #[arg(long)]
    fail_on_parse_error: bool,
    /// Run the file-growth gate of the size check: compare each `.rs` file
    /// that HEAD changes with its version at the merge base of HEAD and this
    /// ref.
    #[arg(long, value_name = "REF", conflicts_with = "staged")]
    base: Option<String>,
    /// Run the file-growth gate of the size check on the staged `.rs` files,
    /// compared with HEAD.
    #[arg(long)]
    staged: bool,
    #[command(flatten)]
    scope: crate::scope::ScopeArgs,
    #[command(flatten)]
    cargo: CargoArgs,
    #[command(flatten)]
    health: crate::hotspots::HealthArgs,
    #[command(flatten)]
    coverage: crate::structure::crap::CoverageArgs,
}

/// The flags that the command gives to each of its cargo calls.
#[derive(Debug, Clone, Copy, Default, Args)]
pub struct CargoArgs {
    /// Give `--locked` to each cargo call: fail when `Cargo.lock` must change.
    #[arg(long)]
    pub locked: bool,
    /// Give `--offline` to each cargo call: do not use the network.
    #[arg(long)]
    pub offline: bool,
    /// Give `--frozen` to each cargo call: the same as `--locked` and
    /// `--offline`.
    #[arg(long)]
    pub frozen: bool,
}

impl CargoArgs {
    /// The cargo flags that are on.
    pub fn flags(self) -> Vec<String> {
        [
            (self.locked, "--locked"),
            (self.offline, "--offline"),
            (self.frozen, "--frozen"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, flag)| flag.to_owned())
        .collect()
    }
}

impl From<CheckArgs> for crate::check::Options {
    fn from(args: CheckArgs) -> Self {
        Self {
            manifest_path: args.manifest_path,
            format: args.format,
            quiet: args.quiet,
            only: args.only,
            skip: args.skip,
            fail_on_issues: args.fail_on_issues,
            fail_on_parse_error: args.fail_on_parse_error,
            base: args.base,
            staged: args.staged,
            cargo_flags: args.cargo.flags(),
            scope: args.scope,
            health: args.health,
            coverage: args.coverage,
        }
    }
}

/// Removes the `fallow` argument that Cargo inserts after the binary name.
pub fn strip_cargo_subcommand(mut args: Vec<OsString>) -> Vec<OsString> {
    if args.get(1).is_some_and(|arg| arg == CARGO_SUBCOMMAND) {
        args.remove(1);
    }
    args
}

/// Parses the arguments. On a usage error, writes the error and returns the
/// exit code.
pub fn parse(args: &[OsString]) -> Parsed {
    match Cli::try_parse_from(args) {
        Ok(cli) => match cli.command {
            Some(Command::Mutants(args)) => Parsed::Mutants(Box::new(args.into())),
            Some(Command::Visibility(args)) => Parsed::Visibility(args.into()),
            Some(Command::PreciseWorker(args)) => Parsed::PreciseWorker(args),
            Some(Command::Deps(args)) => Parsed::Deps(args.into()),
            Some(Command::Init(args)) => Parsed::Init(args),
            Some(Command::Explain(args)) => Parsed::Explain(args),
            Some(Command::Fix(args)) => Parsed::Fix(args),
            Some(Command::Files(args)) => Parsed::Files(args),
            Some(Command::Structure(command)) => Parsed::Structure(Box::new(command)),
            Some(Command::Schema) => Parsed::Schema,
            Some(Command::Hooks(command)) => Parsed::Hooks(command),
            Some(Command::Agent(command)) => Parsed::Agent(command),
            Some(Command::Tests(command)) => Parsed::Tests(command),
            Some(Command::MutationWatchdog {
                roots,
                sweep,
                sweep_only,
                remove,
            }) => Parsed::Watchdog {
                roots,
                sweep,
                extra_sweep: sweep_only,
                remove,
            },
            Some(Command::Check(check)) => Parsed::Run(check.into()),
            None => Parsed::Run(cli.check.into()),
        },
        Err(err) => Parsed::Exit(report_usage_error(&err, args)),
    }
}

fn report_usage_error(err: &clap::Error, args: &[OsString]) -> u8 {
    if matches!(
        err.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    ) {
        // A failed write of the help text changes nothing: the exit code stays 0.
        let _ = err.print();
        return EXIT_OK;
    }
    // These formats have the error on stdout. For each other format, clap
    // writes its message and the usage line to stderr.
    if let Some(format) = requested_format(args, rejected_format(err)) {
        CliError::new(ErrorCode::InvalidArgument, first_line(err))
            .with_help("Run `cargo fallow --help` for the list of flags.")
            .emit(format);
    } else {
        // The exit code is 2 also when the write to stderr fails.
        let _ = err.print();
    }
    EXIT_INVALID_INPUT
}

/// The first line of the clap message, without the `error: ` prefix.
fn first_line(err: &clap::Error) -> String {
    let rendered = err.render().to_string();
    let line = rendered.lines().next().unwrap_or_default();
    line.strip_prefix("error: ").unwrap_or(line).to_owned()
}

/// The `--format` value that clap rejected, when the subcommand does not accept
/// it. The command cannot write the error in that format.
fn rejected_format(err: &clap::Error) -> Option<&str> {
    if err.kind() != ErrorKind::InvalidValue {
        return None;
    }
    if !err
        .get(ContextKind::InvalidArg)?
        .to_string()
        .starts_with("--format")
    {
        return None;
    }
    match err.get(ContextKind::InvalidValue)? {
        ContextValue::String(value) => Some(value.as_str()),
        _ => None,
    }
}

/// The stdout error format that the raw arguments ask for. The arguments did
/// not parse, so this reads `--format <value>` and `--format=<value>`. `json`
/// wins over another format so a wrapper that appends `--format json` still
/// gets a JSON error document.
fn requested_format(args: &[OsString], rejected: Option<&str>) -> Option<Format> {
    let mut github = None;
    for (index, arg) in args.iter().enumerate() {
        let Some(rest) = arg.to_str().and_then(|text| text.strip_prefix("--format")) else {
            continue;
        };
        let value = if rest.is_empty() {
            args.get(index + 1).and_then(|next| next.to_str())
        } else {
            rest.strip_prefix('=')
        };
        let Some(value) = value else {
            continue;
        };
        if rejected == Some(value) {
            continue;
        }
        match Format::from_str(value, false).ok() {
            Some(Format::Json) => return Some(Format::Json),
            Some(format @ (Format::GithubAnnotations | Format::GithubSummary)) => {
                github.get_or_insert(format);
            }
            _ => {}
        }
    }
    github
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn cargo_argument_is_removed_once() {
        let stripped = strip_cargo_subcommand(os(&["cargo-fallow", "fallow", "fallow"]));
        assert_eq!(stripped, os(&["cargo-fallow", "fallow"]));
        let direct = strip_cargo_subcommand(os(&["cargo-fallow", "check"]));
        assert_eq!(direct, os(&["cargo-fallow", "check"]));
    }

    #[test]
    fn the_requested_format_is_found_in_both_spellings() {
        let requested = |args: &[&str]| requested_format(&os(args), None);
        assert_eq!(
            requested(&["x", "--format", "json", "--bogus"]),
            Some(Format::Json)
        );
        assert_eq!(
            requested(&["x", "--bogus", "--format=github-summary"]),
            Some(Format::GithubSummary)
        );
        assert_eq!(requested(&["x", "--format", "sarif", "json"]), None);
        // `json` wins when `--format` appears more than once.
        assert_eq!(
            requested(&["x", "--format", "human", "--format", "json"]),
            Some(Format::Json)
        );
        assert_eq!(
            requested(&["x", "--format", "human", "--format=github-annotations"]),
            Some(Format::GithubAnnotations)
        );
        // A value that is no format does not count. The next one decides.
        assert_eq!(
            requested(&["x", "--format", "xml", "--format=json"]),
            Some(Format::Json)
        );
        // A value that clap rejected for the subcommand does not count.
        assert_eq!(
            requested_format(
                &os(&["x", "--format", "github-annotations"]),
                Some("github-annotations"),
            ),
            None
        );
        assert_eq!(requested(&["x", "--format"]), None);
    }

    #[test]
    fn check_is_the_default_command() {
        let Parsed::Run(options) = parse(&os(&["cargo-fallow", "--format", "sarif", "--quiet"]))
        else {
            panic!("the arguments are valid");
        };
        assert_eq!(options.format, Format::Sarif);
        assert!(options.quiet);
        assert!(!options.fail_on_parse_error);
    }

    #[test]
    fn from_report_takes_the_pins_and_keep_needs_a_matrix() {
        let Parsed::Mutants(options) = parse(&os(&[
            "cargo-fallow",
            "mutants",
            "--from-report",
            "r.json",
            "--keep",
            "x",
        ])) else {
            panic!("the arguments are valid");
        };
        assert_eq!(options.from_report, Some(PathBuf::from("r.json")));
        assert_eq!(options.keep, ["x"]);
        assert_eq!(options.weight, None);
        for (args, weight) in [
            (&["mutants"][..], None),
            (
                &["mutants", "--kill-matrix", "--weight", "time"],
                Some(Weight::Time),
            ),
            (
                &["mutants", "--from-report", "r.json", "--weight", "count"],
                Some(Weight::Count),
            ),
        ] {
            let mut full = vec!["cargo-fallow"];
            full.extend_from_slice(args);
            let Parsed::Mutants(options) = parse(&os(&full)) else {
                panic!("{args:?} are valid");
            };
            assert_eq!(options.weight, weight, "{args:?}");
        }
        for invalid in [
            &["--keep", "x"][..],
            &["--weight", "time"],
            &["--kill-matrix", "--weight", "speed"],
            &["--from-report", "r.json", "--kill-matrix"],
            &["--from-report", "r.json", "--list"],
            &["--from-report", "r.json", "--inspect", "0123456789abcdef"],
            &["--from-report", "r.json", "--no-build"],
            &["--from-report", "r.json", "--file", "src/lib.rs"],
            &["--from-report", "r.json", "--in-diff", "HEAD"],
            &["--from-report", "r.json", "--tier", "schema"],
            &["--from-report", "r.json", "--fail-on-survivors"],
            &["--from-report", "r.json", "--fail-on-issues"],
            &["--from-report", "r.json", "--no-retry"],
            &["--from-report", "r.json", "--test-workspace"],
            &["--from-report", "r.json", "--exclude", "0123456789abcdef"],
            &["--from-report", "r.json", "-p", "other"],
            &["--from-report", "r.json", "--manifest-path", "Cargo.toml"],
            &["--from-report", "r.json", "--work-dir", "work"],
            &["--from-report", "r.json", "--locked"],
            &["--from-report", "r.json", "--offline"],
            &["--from-report", "r.json", "--frozen"],
            &["--from-report", "r.json", "-j", "2"],
            &["--from-report", "r.json", "--memory-limit", "512"],
            &["--from-report", "r.json", "--low-memory-percent", "10"],
            &["--from-report", "r.json", "--no-memory-guard"],
            &["--from-report", "r.json", "--timeout", "10"],
            &["--from-report", "r.json", "--time-budget", "10"],
            &["--from-report", "r.json", "--max-mutants", "1"],
            &["--from-report", "r.json", "--no-doctests"],
            &["--from-report", "r.json", "--no-schema"],
            &["--from-report", "r.json", "--no-selection"],
            &["--from-report", "r.json", "--no-cache"],
            &["--from-report", "r.json", "--no-run"],
            &["--from-report", "r.json", "--keep-work-dir"],
            &["--kill-matrix", "--keep", ""],
            &["--from-report", "r.json", "--keep", ""],
        ] {
            let mut args = vec!["cargo-fallow", "mutants"];
            args.extend_from_slice(invalid);
            assert!(
                matches!(parse(&os(&args)), Parsed::Exit(EXIT_INVALID_INPUT)),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn fail_on_issues_is_the_survivor_gate_of_mutants() {
        let Parsed::Mutants(options) = parse(&os(&["cargo-fallow", "mutants", "--fail-on-issues"]))
        else {
            panic!("the arguments are valid");
        };
        assert!(options.fail_on_survivors);
        let Parsed::Mutants(options) = parse(&os(&[
            "cargo-fallow",
            "mutants",
            "--fail-on-survivors",
            "--fail-on-issues",
        ])) else {
            panic!("the two gate flags are valid together");
        };
        assert!(options.fail_on_survivors);
        for conflict in [&["--list"][..], &["--inspect", "x"]] {
            let mut args = vec!["cargo-fallow", "mutants", "--fail-on-issues"];
            args.extend_from_slice(conflict);
            assert!(
                matches!(parse(&os(&args)), Parsed::Exit(EXIT_INVALID_INPUT)),
                "{conflict:?}"
            );
        }
    }

    #[test]
    fn exclude_takes_mutant_ids_and_repeats() {
        let Parsed::Mutants(options) = parse(&os(&[
            "cargo-fallow",
            "mutants",
            "--exclude",
            "00000000000000AB",
            "--exclude",
            "0123456789abcdef",
            "--list",
        ])) else {
            panic!("the arguments are valid");
        };
        assert_eq!(options.exclude, ["00000000000000ab", "0123456789abcdef"]);
        for bad in ["ab", "0123456789abcdefg", "000000000000000x"] {
            assert!(mutant_id_arg(bad).is_err(), "{bad}");
        }
        assert!(matches!(
            parse(&os(&[
                "cargo-fallow",
                "mutants",
                "--inspect",
                "0123456789abcdef",
                "--exclude",
                "0123456789abcdef",
            ])),
            Parsed::Exit(EXIT_INVALID_INPUT)
        ));
    }

    #[test]
    fn kill_matrix_sets_option_and_conflicts_with_list_and_inspect() {
        let Parsed::Mutants(options) = parse(&os(&["cargo-fallow", "mutants", "--kill-matrix"]))
        else {
            panic!("the arguments are valid");
        };
        assert!(options.kill_matrix);
        for conflict in [&["--list"][..], &["--inspect", "0123456789abcdef"]] {
            let mut args = vec!["cargo-fallow", "mutants", "--kill-matrix"];
            args.extend_from_slice(conflict);
            assert!(
                matches!(parse(&os(&args)), Parsed::Exit(EXIT_INVALID_INPUT)),
                "{conflict:?}"
            );
        }
        for invalid in [
            &["cargo-fallow", "mutants", "--list", "--no-run"][..],
            &["cargo-fallow", "mutants", "--list", "--fail-on-survivors"],
            &[
                "cargo-fallow",
                "mutants",
                "--list",
                "--inspect",
                "0000000000000001",
            ],
            &["cargo-fallow", "mutants", "--no-build"],
        ] {
            assert!(
                matches!(parse(&os(invalid)), Parsed::Exit(EXIT_INVALID_INPUT)),
                "{invalid:?}"
            );
        }
    }
}
