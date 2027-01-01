//! The command-line interface.

mod api;
mod audit;
mod config;
mod duplication;
mod health;
mod lookup;
mod mutation;
mod project;
mod reporting;
pub mod session;
mod similar_code;
mod standalone;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use fallow_report_protocol::exit_code::{EXIT_INVALID_INPUT, EXIT_OK};

use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::mutation::guard::{DEFAULT_LIMIT_MIB, DEFAULT_LOW_PERCENT};
use crate::mutation::kill_matrix::proposal::Weight;
use crate::mutation::run::{TierChoice, safe_build_jobs, safe_jobs};
use crate::render::output::Output;
use crate::rules::RuleSurface;
use crate::runner::AnalysisKind;
use crate::runner::spec::{CloneSearch, GatePolicy, Limits, RuleFilter};
use crate::structure::{ArchitectureArgs, DuplicationArgs, RuleFilterArgs};
use crate::visibility::config::{VisibilityOptions, parse_production};

/// The name that Cargo passes as the first argument to a subcommand binary.
const CARGO_SUBCOMMAND: &str = "fallow";

/// The result of argument parsing.
#[derive(Debug)]
pub enum Parsed {
    /// Render a saved report.
    Report {
        from: PathBuf,
        mutation_report: Option<PathBuf>,
        format: Format,
    },
    /// Write the interactive map.
    Viz {
        manifest_path: Option<PathBuf>,
        cargo_flags: Vec<String>,
        quiet: bool,
    },
    /// Run `watch`, `mcp` or `lsp`.
    Session(session::Session),
    /// Search for pairs of similar functions.
    SimilarCode(crate::structure::similar::Options),
    /// Inspect candidates from a saved `similar-code` JSON snapshot.
    SimilarCodeInspect(crate::structure::similar::inspect::Options),
    /// Inspect a target, list boundary rules or find an import route.
    Lookup(Box<crate::check::lookup::Options>),
    /// Run bare combined analysis, `dead-code`, or `health`.
    Run(Box<crate::check::Options>),
    /// Run `dead-code --trace <CRATE::PATH>`.
    DeadCodeTrace {
        /// Visibility options for the trace.
        options: VisibilityOptions,
        /// Target item path (`crate::module::item`).
        target: String,
    },
    /// Run `dead-code --trace-dependency <DEPENDENCY>`.
    DependencyTrace {
        /// Manifest path, if given.
        manifest_path: Option<PathBuf>,
        /// Output format.
        format: Format,
        /// Hide progress lines on stderr.
        quiet: bool,
        /// Cargo flags.
        cargo_flags: Vec<String>,
        /// Target dependency name.
        target: String,
        /// Include concrete reference sites with column, names, and source line.
        sites: bool,
    },
    /// Run `dead-code --precise`.
    DeadCodePrecise(Box<crate::check::Options>),
    /// Run `architecture` (boundaries).
    Architecture {
        /// The runner specification for the boundaries check.
        spec: Box<crate::runner::spec::RunSpec>,
        /// Output format.
        format: Format,
    },
    /// Run `duplication`.
    Duplication {
        /// Manifest path, if given.
        manifest_path: Option<PathBuf>,
        /// Output format.
        format: Format,
        /// Hide progress lines on stderr.
        quiet: bool,
        /// Scope options.
        scope: crate::scope::ScopeArgs,
        /// Cargo flags.
        cargo_flags: Vec<String>,
        /// Rule selection filter.
        rule_filter: Option<RuleFilter>,
        /// Gate enforcement policy.
        gate_policy: GatePolicy,
        /// Enforce `parse-error` gate.
        fail_on_parse_error: bool,
        /// Duplication search flags.
        clones: CloneSearch,
        /// Optional clone trace fingerprint.
        trace: Option<String>,
    },
    /// Run `api`.
    Api(Box<crate::api::ApiOptions>),
    /// Run `security`.
    Security {
        /// The options of the command.
        options: Box<crate::structure::standalone::Options>,
        /// Report also the low-confidence candidates.
        candidates: bool,
    },
    /// Run `flags`.
    Flags(Box<crate::structure::standalone::Options>),
    /// Run `mutation`.
    Mutation(Box<crate::mutation::run::Options>),
    /// Run `audit`.
    Audit(Box<crate::audit::Options>),
    /// Run the hidden worker of `dead-code --precise`.
    PreciseWorker(crate::visibility::precise::WorkerArgs),
    /// Run `init`.
    Init(crate::init::InitOptions),
    /// Run `doctor`.
    Doctor(crate::doctor::DoctorOptions),
    /// Run `project` inspection subcommands.
    Project(crate::project::Options),
    /// Run `config` subcommands (`show`, `baselines prune`).
    Config(crate::config_cmd::Options),
    /// Run `explain`.
    Explain {
        /// Rule name.
        rule: String,
        /// Output format.
        format: Format,
    },
    /// Run `fix`.
    Fix(crate::fix::FixOptions),
    /// Run `setup hooks` or hidden `hooks gate-runtime`.
    Hooks(crate::hooks::Action),
    /// Run `setup agent`.
    Agent(crate::agent::Action),
    /// Run `setup ci-template github`.
    CiTemplate(crate::init::Ci),
    /// Run `tests`.
    Tests(crate::affected::Action),
    /// Print the JSON Schema of the output.
    Schema,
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
    /// Stop with this exit code. The parser already wrote its output.
    Exit(u8),
}

#[derive(Debug, Parser)]
#[command(
    name = "cargo-fallow",
    bin_name = "cargo fallow",
    version,
    disable_version_flag = true,
    about = "Keep Rust workspaces clean: dead code, duplication, architecture rules, complexity health, API diffs, and mutation testing"
)]
struct Cli {
    #[command(flatten)]
    output: Output,
    /// Print version. Accepts `-v`, `-V`, and `--version`.
    #[arg(
        short = 'v',
        visible_short_alias = 'V',
        long = "version",
        action = clap::ArgAction::Version
    )]
    version: Option<bool>,
    /// Run only these analyses in bare combined mode (comma-separated, repeatable).
    ///
    /// Values: `dead-code`, `duplication`, `health`, `architecture`, `test-integrity`.
    #[arg(
        long = "only-analyses",
        value_name = "LIST",
        value_delimiter = ',',
        conflicts_with = "skip_analyses",
        help_heading = "Scope"
    )]
    only_analyses: Vec<String>,
    /// Skip these analyses in bare combined mode (comma-separated, repeatable).
    ///
    /// Values: `dead-code`, `duplication`, `health`, `architecture`, `test-integrity`.
    #[arg(
        long = "skip-analyses",
        value_name = "LIST",
        value_delimiter = ',',
        help_heading = "Scope"
    )]
    skip_analyses: Vec<String>,
    /// Enable opt-in preview rules (such as test-integrity) at `warn` severity
    /// unless overridden in `[workspace.metadata.fallow.rules]`.
    #[arg(long, help_heading = "Scope")]
    preview: bool,
    /// Run the file-growth gate of `health` on staged `.rs` files compared with HEAD.
    #[arg(long, help_heading = "Scope")]
    staged: bool,
    #[command(flatten)]
    hotspots: crate::hotspots::HealthArgs,
    #[command(flatten)]
    coverage: crate::structure::crap::CoverageArgs,
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    global: GlobalArgs,
}

#[derive(Debug, Clone, Args)]
struct GlobalArgs {
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, global = true, value_name = "PATH", help_heading = "Project")]
    manifest_path: Option<PathBuf>,
    /// Output format.
    #[arg(
        short = 'f',
        long,
        global = true,
        value_enum,
        default_value_t = Format::Human,
        help_heading = "Output"
    )]
    format: Format,
    /// Suppress progress output on stderr. Warnings and stdout stay unchanged.
    #[arg(short = 'q', long, global = true, help_heading = "Output")]
    quiet: bool,
    /// Scope findings to files changed since this git ref (alias `--base`).
    ///
    /// Also sets the base ref for `api`, file-growth checks in `health` and bare
    /// `cargo fallow`, and `--in-diff` on `mutation`.
    #[arg(
        long,
        visible_alias = "base",
        global = true,
        value_name = "REF",
        help_heading = "Scope"
    )]
    changed_since: Option<String>,
    /// Compare findings against a saved baseline file from `--save-baseline`.
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        conflicts_with_all = ["save_baseline", "no_baseline"],
        help_heading = "Baselines"
    )]
    baseline: Option<PathBuf>,
    /// Save the current findings as a baseline file and exit 0.
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        conflicts_with_all = ["changed_since", "no_baseline", "packages"],
        help_heading = "Baselines"
    )]
    save_baseline: Option<PathBuf>,
    /// Ignore the `baseline` key in `[workspace.metadata.fallow]` for this run.
    #[arg(long, global = true, help_heading = "Baselines")]
    no_baseline: bool,
    /// Exit 1 when a loaded baseline has entries matching no finding in this run.
    #[arg(long, global = true, help_heading = "Gates")]
    fail_on_stale_baseline: bool,
    /// Exit 1 when a target root file does not parse.
    #[arg(long, global = true, help_heading = "Gates")]
    fail_on_parse_error: bool,
    /// Add `_meta.rules` with rule descriptions and fixes to JSON output.
    #[arg(long, global = true, help_heading = "Output")]
    explain: bool,
    /// Scope findings to this workspace member (repeatable).
    #[arg(
        long = "package",
        short = 'p',
        global = true,
        value_name = "NAME",
        help_heading = "Scope"
    )]
    packages: Vec<String>,
    /// Exclude test code from duplication analysis.
    #[arg(
        long,
        global = true,
        conflicts_with = "no_production",
        help_heading = "Scope"
    )]
    production: bool,
    /// Keep test code in duplication analysis, overriding `production = true`
    /// in config.
    #[arg(
        long,
        global = true,
        conflicts_with = "production",
        help_heading = "Scope"
    )]
    no_production: bool,
    /// CI mode: equivalent to `--format sarif --fail-on-findings --quiet`.
    #[arg(long, global = true, help_heading = "Gates")]
    ci: bool,
    /// Promote warnings to fail gates and fail on any clone group. Each finding
    /// keeps its severity.
    #[arg(long, global = true, help_heading = "Gates")]
    fail_on_findings: bool,
    /// Keep default findings gates advisory while leaving explicit gates active.
    #[arg(
        long,
        global = true,
        conflicts_with_all = ["fail_on_findings", "ci"],
        help_heading = "Gates"
    )]
    no_findings_gate: bool,
    /// Print findings and gate verdicts without failing the run on them.
    /// Invalid input and execution errors still exit 2.
    #[arg(long, global = true, help_heading = "Gates")]
    report_only: bool,
    /// Give `--locked` to Cargo: Cargo.lock must stay up to date.
    #[arg(long, global = true, help_heading = "Cargo")]
    locked: bool,
    /// Give `--offline` to Cargo: run without accessing the network.
    #[arg(long, global = true, help_heading = "Cargo")]
    offline: bool,
    /// Give `--frozen` to Cargo: require `--locked` and `--offline`.
    #[arg(long, global = true, help_heading = "Cargo")]
    frozen: bool,
}

impl GlobalArgs {
    fn cargo_flags(&self) -> Vec<String> {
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

    fn scope_args(&self) -> crate::scope::ScopeArgs {
        crate::scope::ScopeArgs {
            changed_since: self.changed_since.clone(),
            baseline: self.baseline.clone(),
            save_baseline: self.save_baseline.clone(),
            no_baseline: self.no_baseline,
            fail_on_stale_baseline: self.fail_on_stale_baseline,
            explain: self.explain,
            packages: self.packages.clone(),
        }
    }

    const fn gate_policy(&self) -> GatePolicy {
        GatePolicy::from_flags(
            self.report_only,
            self.no_findings_gate,
            self.fail_on_findings,
            self.ci,
        )
    }

    const fn effective_format(&self, explicit_format: bool) -> Format {
        if self.ci && !explicit_format {
            Format::Sarif
        } else {
            self.format
        }
    }

    const fn effective_quiet(&self) -> bool {
        self.quiet || self.ci
    }

    const fn production_override(&self) -> Option<bool> {
        if self.production {
            Some(true)
        } else if self.no_production {
            Some(false)
        } else {
            None
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Render an existing JSON report without a workspace.
    Report {
        /// Full JSON report from an analysis command.
        #[arg(long, value_name = "JSON")]
        from: PathBuf,
        /// Include mutation results in the comment, review or summary.
        #[arg(long, value_name = "PATH")]
        mutation_report: Option<PathBuf>,
    },
    /// Write a self-contained HTML map of module dependencies and hotspots.
    Viz,
    /// Show items, references, complexity, hotspots and active findings.
    Inspect(lookup::InspectArgs),
    /// List the architecture rules for existing or proposed files.
    Guard {
        /// File paths relative to the workspace root.
        #[arg(required = true, value_name = "FILE")]
        files: Vec<String>,
    },
    /// Trace a symbol, a dependency, a clone group or an import path.
    Trace(lookup::TraceArgs),
    #[command(flatten)]
    Session(session::SessionCommand),
    /// Analyze unused dependencies, unused `.rs` files, and overly broad
    /// visibility (`pub` / `pub(crate)`).
    #[command(name = "dead-code")]
    DeadCode(DeadCodeArgs),
    /// Find exact, structural, and loose code duplication across the workspace.
    Duplication(DuplicationArgs),
    /// Find functions that do the same work with other names or another
    /// structure. The search is local, and it never fails the run.
    #[command(name = "similar-code")]
    SimilarCode(similar_code::SimilarCodeArgs),
    /// Check crate, module, source, item, glob re-export, and `cfg` boundary rules.
    Architecture(ArchitectureArgs),
    /// Analyze complexity, CRAP scores, file and function size, health score,
    /// file scores, and hotspots.
    Health(health::HealthSubArgs),
    /// Measure how well tests detect small source mutations in one package.
    Mutation(Box<MutationArgs>),
    /// Report public API changes of published libraries against `--base <REF>`.
    Api(crate::api::ApiArgs),
    /// Judge a change: a `pass`, `warn` or `fail` verdict on the findings that
    /// it introduces, and a review brief.
    Audit(audit::AuditArgs),
    /// Find code that can be a security defect. Each finding is a candidate to
    /// verify. No other command includes this check.
    Security(crate::security::SecurityArgs),
    /// List the Cargo features and the environment toggles, and find flags
    /// that are undeclared, unused, always on or dead.
    Flags(RuleFilterArgs),
    /// Explain a rule: its meaning, an example, and the fix.
    Explain(crate::explain::ExplainArgs),
    /// Apply `auto_fixable` edits for unused/misplaced dependencies and
    /// visibility findings.
    Fix(crate::fix::FixArgs),
    /// Generate a starting `[workspace.metadata.fallow]` configuration and
    /// baseline.
    Init(crate::init::InitArgs),
    /// Check workspace setup, hook and agent installation health, and
    /// sequential `cargo fallow` invocations in scripts and CI workflows.
    Doctor(crate::doctor::DoctorArgs),
    /// Inspect workspace metadata, boundary rules, and active suppressions.
    #[command(subcommand)]
    Project(project::ProjectCommand),
    /// Show effective configuration and prune stale baseline entries.
    #[command(subcommand)]
    Config(config::ConfigCommand),
    /// Print the JSON Schema of each JSON document that the tool writes.
    Schema,
    /// Set up hooks, coding agents, and CI templates.
    #[command(subcommand)]
    Setup(SetupCommand),
    /// Run only the tests that a change can affect (`map` and `select`).
    #[command(subcommand)]
    Tests(crate::affected::Command),
    /// Hidden runtime invoked by generated hook scripts.
    #[command(hide = true, subcommand)]
    Hooks(crate::hooks::HiddenCommand),
    /// Hidden worker of `dead-code --precise`.
    #[command(hide = true, name = "visibility-precise-worker")]
    PreciseWorker(crate::visibility::precise::WorkerArgs),
    /// Hidden watchdog of the mutation memory guard.
    #[command(hide = true, name = "mutation-watchdog")]
    MutationWatchdog {
        /// The file that lists the root of each process tree.
        roots: PathBuf,
        /// The folder of the run.
        #[arg(long, value_name = "DIR")]
        sweep: Option<PathBuf>,
        /// Another folder whose processes die with the parent.
        #[arg(long, value_name = "DIR")]
        sweep_only: Option<PathBuf>,
        /// Remove the folder of the run when the parent is gone.
        #[arg(long)]
        remove: bool,
    },
}

#[derive(Debug, Subcommand)]
enum SetupCommand {
    /// Install, remove, or show the agent commit gate and git pre-commit hook.
    #[command(subcommand)]
    Hooks(crate::hooks::Command),
    /// Set up coding-agent files (`AGENTS.md`, skill, and commit gate).
    #[command(subcommand)]
    Agent(crate::agent::Command),
    /// Print CI workflow templates.
    #[command(name = "ci-template", subcommand)]
    CiTemplate(CiTemplateCommand),
}

#[derive(Debug, Subcommand)]
enum CiTemplateCommand {
    /// Print a GitHub Actions workflow using the `cargo-fallow` action.
    Github,
}

#[derive(Debug, Args)]
struct DeadCodeArgs {
    #[command(flatten)]
    rules: RuleFilterArgs,
    /// A production binary as `PACKAGE:BIN` for visibility reachability
    /// (repeatable).
    #[arg(long = "production-bin", value_name = "PACKAGE:BIN", value_parser = parse_production)]
    production_bin: Vec<(String, String)>,
    /// A library crate whose public items are an external API (repeatable).
    #[arg(long, value_name = "CRATE")]
    exclude_crate: Vec<String>,
    /// A library whose exported items are an external API (`*` glob, repeatable).
    #[arg(long, value_name = "CRATE")]
    public_crate: Vec<String>,
    /// Narrow all fields of a struct as a group when they share one visibility.
    #[arg(long)]
    uniform_fields: bool,
    /// Decide visibility candidates that syntax cannot decide using
    /// rust-analyzer (requires the `precise` Cargo feature).
    #[arg(long)]
    precise: bool,
    /// Time limit of `--precise` mode in seconds.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = crate::visibility::precise::DEFAULT_TIMEOUT_SECONDS,
        value_parser = clap::value_parser!(u64).range(1..),
        requires = "precise"
    )]
    precise_timeout: u64,
    /// Memory limit of `--precise` mode in MiB.
    #[arg(
        long,
        value_name = "MIB",
        default_value_t = crate::visibility::precise::DEFAULT_MEMORY_MIB,
        value_parser = clap::value_parser!(u64).range(1..),
        requires = "precise"
    )]
    precise_memory_limit: u64,
    /// Maximum source file size in KiB searched by `--precise` mode.
    #[arg(
        long,
        value_name = "KIB",
        default_value_t = crate::visibility::precise::DEFAULT_FILE_LIMIT_KIB,
        value_parser = clap::value_parser!(u64).range(1..),
        requires = "precise"
    )]
    precise_file_limit: u64,
    /// Trace why one visibility item is reported or kept (`CRATE::PATH`).
    #[arg(
        long,
        value_name = "CRATE::PATH",
        conflicts_with_all = ["precise", "trace_dependency"]
    )]
    trace: Option<String>,
    /// Trace each declaration and use site of one Cargo dependency.
    #[arg(
        long,
        value_name = "DEPENDENCY",
        conflicts_with_all = ["precise", "trace"]
    )]
    trace_dependency: Option<String>,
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
struct MutationArgs {
    #[command(flatten)]
    gates: mutation::GateArgs,
    #[command(flatten)]
    depth: mutation::DepthArgs,
    /// A new folder for the copies and the build output.
    #[arg(long, value_name = "PATH")]
    work_dir: Option<PathBuf>,
    /// A dedicated Cargo target folder to reuse dependency builds across runs.
    #[arg(long, value_name = "PATH")]
    target_cache: Option<PathBuf>,
    /// Run only the mutants on lines changed since the fork point of this ref.
    /// Equivalent to global `--changed-since <REF>` / `--base <REF>`.
    #[arg(long, value_name = "REF")]
    in_diff: Option<String>,
    /// Show one mutant and the tests that execute it without running mutants.
    #[arg(long, value_name = "ID", conflicts_with_all = [
        "in_diff", "tier", "timeout", "time_budget", "max_mutants",
        "no_retry", "no_doctests", "no_schema", "no_selection", "no_cache", "no_run", "files",
        "exclude", "list", "kill_matrix",
    ])]
    inspect: Option<String>,
    /// With `--inspect`: read the coverage map only from the cache.
    #[arg(long, requires = "inspect", conflicts_with = "target_cache")]
    no_build: bool,
    /// List the mutants of the package without compiling or running tests.
    #[arg(long, visible_alias = "plan", conflicts_with_all = [
        "timeout", "time_budget", "max_mutants", "no_retry",
        "no_doctests", "no_run", "keep_work_dir", "test_workspace", "kill_matrix",
        "target_cache",
    ])]
    list: bool,
    /// The mutants to run.
    #[arg(long, value_enum, default_value_t = TierArg::All)]
    tier: TierArg,
    /// Test processes running at the same time.
    #[arg(long, short = 'j', value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    jobs: Option<u32>,
    /// Kill a test process above this footprint, in MiB.
    #[arg(long = "memory-limit", value_name = "MIB", default_value_t = DEFAULT_LIMIT_MIB, value_parser = clap::value_parser!(u64).range(1..))]
    memory_limit_mib: u64,
    /// Kill the largest process tree when free memory falls under this percentage.
    #[arg(long, value_name = "PERCENT", default_value_t = DEFAULT_LOW_PERCENT, value_parser = clap::value_parser!(u32).range(0..=100))]
    low_memory_percent: u32,
    /// Run without the memory guard.
    #[arg(long)]
    no_memory_guard: bool,
    /// Time limit of each mutant run in seconds.
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    timeout: Option<u64>,
    /// Start no new mutant after this many seconds.
    #[arg(long, value_name = "SECONDS")]
    time_budget: Option<u64>,
    /// Run at most this many mutants.
    #[arg(long, value_name = "N")]
    max_mutants: Option<usize>,
    /// Give no mutant a second run.
    #[arg(long)]
    no_retry: bool,
    /// Run each selected test of each mutant to its end and include the kill matrix.
    #[arg(long)]
    kill_matrix: bool,
    /// With `--kill-matrix` or `--from-report`: pin tests matching this value.
    #[arg(long, value_name = "TEST", requires = "matrix", value_parser = non_empty_keep)]
    keep: Vec<String>,
    /// With `--kill-matrix` or `--from-report`: removal proposal weight.
    #[arg(long, value_enum, requires = "matrix")]
    weight: Option<Weight>,
    /// Recompute the removal proposal of a saved `--kill-matrix --format json` report.
    #[arg(long, value_name = "PATH", conflicts_with_all = [
        "work_dir", "target_cache", "in_diff", "inspect", "no_build", "list", "tier",
        "jobs", "memory_limit_mib", "low_memory_percent", "no_memory_guard", "timeout",
        "time_budget", "max_mutants", "no_retry", "kill_matrix", "no_doctests", "no_schema",
        "no_selection", "no_cache", "no_run", "keep_work_dir", "test_workspace", "files",
        "exclude",
    ])]
    from_report: Option<PathBuf>,
    /// Skip doctests in baselines and mutants.
    #[arg(long)]
    no_doctests: bool,
    /// Run schema operators through rebuilds instead of one schema build.
    #[arg(long)]
    no_schema: bool,
    /// Run every test for every mutant without coverage selection.
    #[arg(long)]
    no_selection: bool,
    /// Do not read or write the coverage map or journal.
    #[arg(long)]
    no_cache: bool,
    /// Compile and run baselines without running mutants.
    #[arg(long)]
    no_run: bool,
    /// Keep the temporary work folder after the run.
    #[arg(long)]
    keep_work_dir: bool,
    /// Run surviving package mutants against workspace-wide tests.
    #[arg(long)]
    test_workspace: bool,
    /// Exclude mutant IDs (16 hex digits, repeatable).
    #[arg(long = "exclude", value_name = "ID", value_parser = mutant_id_arg)]
    exclude: Vec<String>,
    /// Put mutants only in this file or folder (workspace-relative, repeatable).
    #[arg(long = "file", value_name = "PATH")]
    files: Vec<String>,
}

fn non_empty_keep(value: &str) -> Result<String, String> {
    if value.is_empty() {
        Err("a `--keep` value cannot be empty".to_owned())
    } else {
        Ok(value.to_owned())
    }
}

fn parse_non_negative_f64(value: &str) -> Result<f64, String> {
    let parsed: f64 = value
        .parse()
        .map_err(|_| format!("`{value}` is not a number"))?;
    if parsed.is_finite() && parsed >= 0.0 {
        Ok(parsed)
    } else {
        Err(format!("`{value}` must be a finite number of 0 or more"))
    }
}

/// An id of `--exclude` or `--allow-no-coverage`: 16 hexadecimal digits, normalized to lower case.
pub fn mutant_id_arg(value: &str) -> Result<String, String> {
    if value.len() == 16 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(format!(
            "`{value}` is no mutant id: an id is 16 hexadecimal digits"
        ))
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
#[cfg(test)]
pub fn parse(args: &[OsString]) -> Parsed {
    parse_with_output(args).0
}

/// Parse the command and its output options.
pub fn parse_with_output(args: &[OsString]) -> (Parsed, Output) {
    if let Some(err) = removed_command_or_flag_error(args) {
        return (emit_cli_error(&err, args), Output::default());
    }
    let usage_error = |err: &clap::Error| {
        (
            Parsed::Exit(report_usage_error(err, args)),
            Output::default(),
        )
    };
    let matches = match Cli::command().try_get_matches_from(args) {
        Ok(matches) => matches,
        Err(err) => return usage_error(&err),
    };
    let explicit_format = reporting::format_was_explicit(&matches);
    let mut cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => return usage_error(&err),
    };
    let output = std::mem::take(&mut cli.output);
    let parsed = build_parsed(cli, explicit_format)
        .and_then(|parsed| reporting::validate(parsed, &output, &matches))
        .inspect(|parsed| {
            crate::workspace::set_outputs(reporting::written_files(parsed, &output, &matches));
        });
    (
        parsed.unwrap_or_else(|err| emit_cli_error(&err, args)),
        output,
    )
}

struct ResolvedGlobal {
    global: GlobalArgs,
    format: Format,
    quiet: bool,
    gate_policy: GatePolicy,
    cargo_flags: Vec<String>,
    scope: crate::scope::ScopeArgs,
}

impl ResolvedGlobal {
    fn from_args(global: GlobalArgs, explicit_format: bool) -> Self {
        let format = global.effective_format(explicit_format);
        let quiet = global.effective_quiet();
        let gate_policy = global.gate_policy();
        let cargo_flags = global.cargo_flags();
        let scope = global.scope_args();
        Self {
            global,
            format,
            quiet,
            gate_policy,
            cargo_flags,
            scope,
        }
    }
}

fn build_parsed(cli: Cli, explicit_format: bool) -> Result<Parsed, CliError> {
    if cli.command.is_some()
        && (!cli.only_analyses.is_empty()
            || !cli.skip_analyses.is_empty()
            || cli.preview
            || cli.staged)
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--only-analyses`, `--skip-analyses`, `--preview`, and root `--staged` apply only to bare `cargo fallow`",
        )
        .with_help("Remove the subcommand, or pass `--only-rules` / `--skip-rules` to the subcommand."));
    }

    let resolved = ResolvedGlobal::from_args(cli.global, explicit_format);
    match cli.command {
        None => build_combined(
            CombinedArgs {
                only_analyses: cli.only_analyses,
                skip_analyses: cli.skip_analyses,
                preview: cli.preview,
                staged: cli.staged,
                hotspots: cli.hotspots,
                coverage: cli.coverage,
            },
            resolved,
        ),
        Some(Command::DeadCode(args)) => Ok(build_dead_code(args, resolved)),
        Some(Command::Duplication(args)) => duplication::build_duplication(args, resolved),
        Some(Command::Architecture(args)) => Ok(build_architecture(args, resolved)),
        Some(Command::Health(args)) => Ok(health::build(args, resolved)),
        Some(Command::Mutation(args)) => build_mutation(*args, resolved),
        Some(Command::Api(args)) => api::build(args, resolved),
        Some(Command::Audit(args)) => audit::build(&args, resolved, explicit_format),
        Some(Command::Security(args)) => Ok(standalone::security(args, resolved)),
        Some(Command::Flags(args)) => Ok(standalone::flags(args, resolved)),
        Some(other) => build_utility(other, resolved, explicit_format),
    }
}

fn build_utility(
    command: Command,
    resolved: ResolvedGlobal,
    explicit_format: bool,
) -> Result<Parsed, CliError> {
    match command {
        Command::Report {
            from,
            mutation_report,
        } => Ok(Parsed::Report {
            from,
            mutation_report,
            format: resolved.format,
        }),
        Command::Viz => Ok(Parsed::Viz {
            manifest_path: resolved.global.manifest_path,
            cargo_flags: resolved.cargo_flags,
            quiet: resolved.quiet,
        }),
        Command::SimilarCode(args) => similar_code::build(args, resolved),
        Command::Inspect(args) => lookup::inspect(args, resolved),
        Command::Guard { files } => {
            lookup::build(crate::check::lookup::Request::Guard(files), resolved)
        }
        Command::Trace(args) => lookup::trace(args, resolved),
        Command::Session(command) => session::build(command, resolved),
        Command::Explain(args) => {
            require_human_or_json(resolved.format, "explain")?;
            Ok(Parsed::Explain {
                rule: args.rule,
                format: resolved.format,
            })
        }
        Command::Fix(args) => build_fix(args, resolved),
        Command::Init(args) => {
            require_human_or_json(resolved.format, "init")?;
            Ok(Parsed::Init(crate::init::InitOptions {
                manifest_path: resolved.global.manifest_path,
                format: resolved.format,
                quiet: resolved.quiet,
                write: args.write,
                ci_template: args.ci_template,
                agents: args.agents,
                cargo_flags: resolved.cargo_flags,
            }))
        }
        Command::Doctor(args) => {
            require_human_or_json(resolved.format, "doctor")?;
            Ok(Parsed::Doctor(crate::doctor::DoctorOptions {
                manifest_path: resolved.global.manifest_path,
                format: resolved.format,
                quiet: resolved.quiet,
                fail_on_warnings: args.fail_on_warnings || resolved.gate_policy.promotes_warnings(),
            }))
        }
        other => build_tool_command(other, resolved, explicit_format),
    }
}

fn build_tool_command(
    command: Command,
    resolved: ResolvedGlobal,
    explicit_format: bool,
) -> Result<Parsed, CliError> {
    match command {
        Command::Project(command) => project::build(command, resolved),
        Command::Config(command) => config::build(&command, resolved),
        Command::Schema => Ok(Parsed::Schema),
        Command::Setup(setup) => build_setup(setup, resolved.global.manifest_path, resolved.format),
        Command::Tests(command) => build_tests(
            command,
            resolved.global.manifest_path,
            resolved.format,
            explicit_format,
            resolved.quiet,
            resolved.cargo_flags,
        ),
        Command::Hooks(crate::hooks::HiddenCommand::GateRuntime { operation }) => {
            Ok(Parsed::Hooks(crate::hooks::Action::GateRuntime(operation)))
        }
        Command::PreciseWorker(args) => Ok(Parsed::PreciseWorker(args)),
        Command::MutationWatchdog {
            roots,
            sweep,
            sweep_only,
            remove,
        } => Ok(Parsed::Watchdog {
            roots,
            sweep,
            extra_sweep: sweep_only,
            remove,
        }),
        _ => unreachable!("handled in build_parsed or build_utility"),
    }
}

struct CombinedArgs {
    only_analyses: Vec<String>,
    skip_analyses: Vec<String>,
    preview: bool,
    staged: bool,
    hotspots: crate::hotspots::HealthArgs,
    coverage: crate::structure::crap::CoverageArgs,
}

fn build_combined(args: CombinedArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    let only_analyses = parse_analyses("--only-analyses", &args.only_analyses)?;
    let skip_analyses = parse_analyses("--skip-analyses", &args.skip_analyses)?;
    let production = resolved.global.production_override();
    Ok(Parsed::Run(Box::new(crate::check::Options {
        kind: "combined",
        manifest_path: resolved.global.manifest_path,
        format: resolved.format,
        quiet: resolved.quiet,
        only_analyses,
        skip_analyses,
        rule_filter: None,
        gate_policy: resolved.gate_policy,
        fail_on_parse_error: resolved.global.fail_on_parse_error,
        base: resolved.global.changed_since,
        staged: args.staged,
        cargo_flags: resolved.cargo_flags,
        scope: resolved.scope,
        health: args.hotspots,
        limits: Limits::default(),
        coverage: args.coverage,
        coverage_gaps: false,
        visibility: VisibilityOptions::table_only(),
        production,
        preview: args.preview,
    })))
}

fn build_architecture(args: ArchitectureArgs, resolved: ResolvedGlobal) -> Parsed {
    let rule_filter = rule_filter_of(RuleSurface::Architecture, args.rules);
    let fail_on_parse_error = resolved.global.fail_on_parse_error;
    let checks = if fail_on_parse_error {
        vec![
            crate::runner::CheckName::Parse,
            crate::runner::CheckName::Boundaries,
        ]
    } else {
        vec![crate::runner::CheckName::Boundaries]
    };
    let enforced = crate::runner::spec::RunSpec::enforced_gates(
        &checks,
        resolved.gate_policy,
        fail_on_parse_error,
    );
    let spec = crate::runner::spec::RunSpec {
        manifest_path: resolved.global.manifest_path,
        cargo_flags: resolved.cargo_flags,
        quiet: resolved.quiet,
        scope: resolved.scope,
        rule_filter,
        gate_policy: resolved.gate_policy,
        enforced,
        ..crate::runner::spec::RunSpec::new("architecture", checks)
    };
    Parsed::Architecture {
        spec: Box::new(spec),
        format: resolved.format,
    }
}

fn build_fix(args: crate::fix::FixArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    require_human_or_json(resolved.format, "fix")?;
    Ok(Parsed::Fix(crate::fix::FixOptions {
        manifest_path: resolved.global.manifest_path,
        format: resolved.format,
        quiet: resolved.quiet,
        dry_run: args.dry_run,
        yes: args.yes,
        locked: resolved.global.locked,
        offline: resolved.global.offline,
        frozen: resolved.global.frozen,
        packages: resolved.global.packages,
        only_rules: args.only_rules,
        skip_rules: args.skip_rules,
        plan: args.plan,
    }))
}

fn build_dead_code(args: DeadCodeArgs, resolved: ResolvedGlobal) -> Parsed {
    let ResolvedGlobal {
        global,
        format,
        quiet,
        gate_policy,
        cargo_flags,
        scope,
    } = resolved;
    if let Some(target) = args.trace_dependency {
        return Parsed::DependencyTrace {
            manifest_path: global.manifest_path,
            format,
            quiet,
            cargo_flags,
            target,
            sites: false,
        };
    }
    let visibility = VisibilityOptions {
        manifest_path: global.manifest_path.clone(),
        format,
        quiet,
        production: args.production_bin,
        exclude: args.exclude_crate,
        public: (!args.public_crate.is_empty()).then_some(args.public_crate),
        consumers: None,
        cargo_flags: cargo_flags.clone(),
        uniform_fields: args.uniform_fields,
        kinds: Vec::new(),
        fail_on_issues: gate_policy.enforces_findings(),
        scope: scope.clone(),
        precise: args.precise.then_some(crate::visibility::precise::Limits {
            timeout: Duration::from_secs(args.precise_timeout),
            memory_mib: args.precise_memory_limit,
            file_limit_kib: args.precise_file_limit,
        }),
    };
    if let Some(target) = args.trace {
        return Parsed::DeadCodeTrace {
            options: visibility,
            target,
        };
    }
    let rule_filter = rule_filter_of(RuleSurface::DeadCode, args.rules);
    let options = crate::check::Options {
        kind: "dead-code",
        manifest_path: global.manifest_path,
        format,
        quiet,
        only_analyses: Vec::new(),
        skip_analyses: Vec::new(),
        rule_filter,
        gate_policy,
        fail_on_parse_error: global.fail_on_parse_error,
        base: None,
        staged: false,
        cargo_flags,
        scope,
        health: crate::hotspots::HealthArgs::default(),
        limits: Limits::default(),
        coverage: crate::structure::crap::CoverageArgs::default(),
        coverage_gaps: false,
        visibility,
        production: None,
        preview: false,
    };
    if args.precise {
        Parsed::DeadCodePrecise(Box::new(options))
    } else {
        Parsed::Run(Box::new(options))
    }
}

fn validate_mutation_globals(args: &MutationArgs, global: &GlobalArgs) -> Result<(), CliError> {
    if global.baseline.is_some()
        || global.save_baseline.is_some()
        || global.no_baseline
        || global.fail_on_stale_baseline
        || global.explain
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`mutation` does not take `--baseline`, `--save-baseline`, `--no-baseline`, `--fail-on-stale-baseline`, or `--explain`",
        )
        .with_help("Remove the unsupported flag, or run it on a static analysis command."));
    }
    if global.packages.len() > 1 {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`mutation` takes at most one `--package` (`-p`) value",
        )
        .with_help("Run `cargo fallow mutation -p <PACKAGE>` for one package at a time."));
    }
    if args.in_diff.is_some() && global.changed_since.is_some() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "pass either `--in-diff` or `--changed-since` (`--base`), not both",
        ));
    }
    Ok(())
}

fn build_mutation(args: MutationArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    let ResolvedGlobal {
        global,
        format,
        quiet,
        gate_policy,
        cargo_flags,
        ..
    } = resolved;
    validate_mutation_globals(&args, &global)?;
    let in_diff = args.in_diff.or(global.changed_since);
    if args.from_report.is_some()
        && (global.manifest_path.is_some()
            || !global.packages.is_empty()
            || in_diff.is_some()
            || global.locked
            || global.offline
            || global.frozen)
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--from-report` cannot be combined with workspace, diff, or cargo flags",
        )
        .with_help("Pass only `--from-report <PATH>`, `--keep`, `--weight`, and `--format`."));
    }
    if args.inspect.is_some() && in_diff.is_some() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--inspect` cannot be combined with `--changed-since`, `--base`, or `--in-diff`",
        ));
    }
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let mut gates = args.gates.flags(gate_policy);
    gates.survivors &= !args.list && args.inspect.is_none() && args.from_report.is_none();
    Ok(Parsed::Mutation(Box::new(crate::mutation::run::Options {
        manifest_path: global.manifest_path,
        cargo_flags,
        package: global.packages.into_iter().next(),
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
        build_jobs: args
            .jobs
            .map_or_else(|| safe_build_jobs(cores), |jobs| jobs as usize),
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
        in_diff,
        gates,
        inspect: args.inspect,
        no_build: args.no_build,
        list: args.list,
        show_skipped: args.depth.skipped,
        typecheck: args.depth.typecheck,
        format,
        quiet,
    })))
}

fn build_setup(
    setup: SetupCommand,
    manifest_path: Option<PathBuf>,
    format: Format,
) -> Result<Parsed, CliError> {
    match setup {
        SetupCommand::Hooks(cmd) => {
            require_human_or_json(format, "setup hooks")?;
            let action = match cmd {
                crate::hooks::Command::Install(args) => {
                    crate::hooks::Action::Install(crate::hooks::InstallArgs {
                        target: args.target,
                        agent: args.agent,
                        manifest_path,
                        dry_run: args.dry_run,
                        force: args.force,
                        format,
                    })
                }
                crate::hooks::Command::Uninstall(args) => {
                    crate::hooks::Action::Uninstall(crate::hooks::InstallArgs {
                        target: args.target,
                        agent: args.agent,
                        manifest_path,
                        dry_run: args.dry_run,
                        force: args.force,
                        format,
                    })
                }
                crate::hooks::Command::Status => {
                    crate::hooks::Action::Status(crate::hooks::StatusArgs {
                        manifest_path,
                        format,
                    })
                }
            };
            Ok(Parsed::Hooks(action))
        }
        SetupCommand::Agent(cmd) => {
            require_human_or_json(format, "setup agent")?;
            let user = match &cmd {
                crate::agent::Command::Install(args) | crate::agent::Command::Uninstall(args) => {
                    args.user
                }
                crate::agent::Command::Status(args) => args.user,
            };
            if user && manifest_path.is_some() {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    "`--user` cannot be combined with `--manifest-path`",
                )
                .with_help(
                    "Remove `--manifest-path` for user-level setup, or remove `--user` for a workspace.",
                ));
            }
            let action = match cmd {
                crate::agent::Command::Install(args) => {
                    crate::agent::Action::Install(crate::agent::InstallArgs {
                        harness: args.harness,
                        without: args.without,
                        manifest_path,
                        user: args.user,
                        dry_run: args.dry_run,
                        force: args.force,
                        format,
                    })
                }
                crate::agent::Command::Uninstall(args) => {
                    crate::agent::Action::Uninstall(crate::agent::InstallArgs {
                        harness: args.harness,
                        without: args.without,
                        manifest_path,
                        user: args.user,
                        dry_run: args.dry_run,
                        force: args.force,
                        format,
                    })
                }
                crate::agent::Command::Status(args) => {
                    crate::agent::Action::Status(crate::agent::StatusArgs {
                        manifest_path,
                        user: args.user,
                        format,
                    })
                }
            };
            Ok(Parsed::Agent(action))
        }
        SetupCommand::CiTemplate(CiTemplateCommand::Github) => {
            Ok(Parsed::CiTemplate(crate::init::Ci::Github))
        }
    }
}

fn build_tests(
    command: crate::affected::Command,
    manifest_path: Option<PathBuf>,
    format: Format,
    explicit_format: bool,
    quiet: bool,
    cargo_flags: Vec<String>,
) -> Result<Parsed, CliError> {
    let action = match command {
        crate::affected::Command::Map(args) => {
            require_human_or_json(format, "tests map")?;
            crate::affected::Action::Map(crate::affected::MapOptions {
                manifest_path,
                format,
                quiet,
                out: args.out,
                cargo_flags,
                features: args.features,
                all_features: args.all_features,
                no_default_features: args.no_default_features,
            })
        }
        crate::affected::Command::Select(args) => {
            if args.print_filter && explicit_format {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    "`--print-filter` cannot be combined with `--format`",
                )
                .with_help("Remove `--format`, or omit `--print-filter` to print a report."));
            }
            require_human_or_json(format, "tests select")?;
            crate::affected::Action::Select(crate::affected::SelectOptions {
                manifest_path,
                format,
                map: args.map,
                print_filter: args.print_filter,
                cargo_flags,
            })
        }
        crate::affected::Command::ProfileRunner { args } => {
            crate::affected::Action::ProfileRunner { args }
        }
    };
    Ok(Parsed::Tests(action))
}

fn require_human_or_json(format: Format, command: &str) -> Result<(), CliError> {
    if matches!(format, Format::Human | Format::Json) {
        Ok(())
    } else {
        Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{command}` supports only `--format human` and `--format json`"),
        )
        .with_help("Use `--format human` or `--format json`."))
    }
}

fn rule_filter_of(surface: RuleSurface, args: RuleFilterArgs) -> Option<RuleFilter> {
    if args.only_rules.is_empty() && args.skip_rules.is_empty() {
        None
    } else {
        Some(RuleFilter {
            surface,
            only: args.only_rules,
            skip: args.skip_rules,
        })
    }
}

fn parse_analyses(flag: &str, values: &[String]) -> Result<Vec<AnalysisKind>, CliError> {
    let mut parsed = Vec::with_capacity(values.len());
    for raw in values {
        let token = raw.trim().to_ascii_lowercase();
        let kind = match token.as_str() {
            "dead-code" => AnalysisKind::DeadCode,
            "duplication" => AnalysisKind::Duplication,
            "health" => AnalysisKind::Health,
            "architecture" => AnalysisKind::Architecture,
            "test-integrity" => AnalysisKind::TestIntegrity,
            "dupes" => {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("{flag}: `dupes` was renamed to `duplication`"),
                )
                .with_help(format!("Use `{flag} duplication`.")));
            }
            other => {
                let rule_flag = if flag == "--only-analyses" {
                    "--only-rules"
                } else {
                    "--skip-rules"
                };
                if let Some(surface) = RuleSurface::owner_of(other) {
                    return Err(CliError::new(
                        ErrorCode::InvalidArgument,
                        format!("{flag}: `{other}` is a rule or group, not an analysis"),
                    )
                    .with_help(format!(
                        "Use `cargo fallow {} {rule_flag} {other}`.",
                        surface.command()
                    )));
                }
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("unknown analysis `{other}` for {flag}"),
                )
                .with_help(
                    "Valid analyses: dead-code, duplication, health, architecture, test-integrity.",
                ));
            }
        };
        if !parsed.contains(&kind) {
            parsed.push(kind);
        }
    }
    Ok(parsed)
}

/// Checks raw arguments for removed v3/0.8 subcommands and flags so callers get
/// an exact replacement hint with exit code 2 (and JSON error output when
/// requested).
fn removed_command_or_flag_error(args: &[OsString]) -> Option<CliError> {
    let tokens: Vec<String> = args
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let first_sub = first_positional(&tokens);
    if let Some((idx, sub)) = first_sub {
        if sub == "tests" && tokens.get(idx + 1).map(String::as_str) == Some("profile-runner") {
            return None;
        }
        if let Some(err) = removed_subcommand_error(&tokens, idx, sub) {
            return Some(err);
        }
    }
    removed_flag_error(&tokens)
}

fn removed_subcommand_error(tokens: &[String], idx: usize, sub: &str) -> Option<CliError> {
    let removed = match sub {
        "check" => Some((
            "`cargo fallow check` was removed",
            "Run bare `cargo fallow` for all analyses, or `cargo fallow dead-code` for unused code and dependencies.",
        )),
        "deps" => Some((
            "`cargo fallow deps` was removed",
            "Use `cargo fallow dead-code --only-rules unused-deps,misplaced-deps` (or `--only-rules deps`).",
        )),
        "files" => Some((
            "`cargo fallow files` was removed",
            "Use `cargo fallow dead-code --only-rules unused-file`.",
        )),
        "visibility" => Some((
            "`cargo fallow visibility` was removed",
            "Use `cargo fallow dead-code --only-rules visibility`.",
        )),
        "boundaries" => Some((
            "`cargo fallow boundaries` was removed",
            "Use `cargo fallow architecture`.",
        )),
        "dupes" => Some((
            "`cargo fallow dupes` was removed",
            "Use `cargo fallow duplication`.",
        )),
        "size" => Some((
            "`cargo fallow size` was removed",
            "Use `cargo fallow health --only-rules size`.",
        )),
        "complexity" => Some((
            "`cargo fallow complexity` was removed",
            "Use `cargo fallow health --only-rules complexity`.",
        )),
        "mutants" => Some((
            "`cargo fallow mutants` was removed",
            "Use `cargo fallow mutation`.",
        )),
        "agent" => Some((
            "`cargo fallow agent` moved under `setup`",
            "Use `cargo fallow setup agent`.",
        )),
        "hooks" => {
            if tokens.get(idx + 1).map(String::as_str) == Some("gate-runtime") {
                None
            } else {
                Some((
                    "`cargo fallow hooks` moved under `setup`",
                    "Use `cargo fallow setup hooks`.",
                ))
            }
        }
        _ => None,
    };
    if let Some((message, help)) = removed {
        return Some(CliError::new(ErrorCode::InvalidArgument, message).with_help(help));
    }
    if sub == "init"
        && tokens
            .iter()
            .enumerate()
            .any(|(i, t)| t == "--ci" && tokens.get(i + 1).is_some_and(|v| v == "github"))
    {
        return Some(
            CliError::new(
                ErrorCode::InvalidArgument,
                "`cargo fallow init --ci github` was replaced because `--ci` is now the global CI gate flag",
            )
            .with_help("Use `cargo fallow setup ci-template github` or `cargo fallow init --ci-template github`."),
        );
    }
    if sub == "dead-code" {
        return removed_dead_code_flag_error(tokens);
    }
    None
}

fn removed_dead_code_flag_error(tokens: &[String]) -> Option<CliError> {
    for (i, token) in tokens.iter().enumerate() {
        let flag = token.split('=').next().unwrap_or(token.as_str());
        if flag == "--kind" {
            return Some(
                CliError::new(ErrorCode::InvalidArgument, "`--kind` was removed")
                    .with_help("Use `--only-rules` (for example `--only-rules dead-public`)."),
            );
        }
        if flag == "--production" {
            let has_pair = token.contains('=')
                || tokens
                    .get(i + 1)
                    .is_some_and(|next| !next.starts_with('-') && next.contains(':'));
            if has_pair {
                return Some(
                    CliError::new(
                        ErrorCode::InvalidArgument,
                        "`--production <PACKAGE:BIN>` was renamed to `--production-bin`",
                    )
                    .with_help(
                        "Use `--production-bin <PACKAGE:BIN>` for visibility reachability, or `--production` without a value to exclude tests from duplication.",
                    ),
                );
            }
        }
    }
    None
}

fn removed_flag_error(tokens: &[String]) -> Option<CliError> {
    for token in tokens {
        if token == "--" {
            break;
        }
        let flag = token.split('=').next().unwrap_or(token.as_str());
        match flag {
            "--only" => {
                return Some(
                    CliError::new(ErrorCode::InvalidArgument, "`--only` was removed").with_help(
                        "Use `--only-analyses` on bare `cargo fallow`, or `--only-rules` on a subcommand.",
                    ),
                );
            }
            "--skip" => {
                return Some(
                    CliError::new(ErrorCode::InvalidArgument, "`--skip` was removed").with_help(
                        "Use `--skip-analyses` on bare `cargo fallow`, or `--skip-rules` on a subcommand.",
                    ),
                );
            }
            "--fail-on-issues"
            | "--fail-on-violations"
            | "--fail-on-complexity"
            | "--fail-on-clones"
            | "--fail-on-growth"
            | "--fail-on-survivors" => {
                return Some(
                    CliError::new(ErrorCode::InvalidArgument, format!("`{flag}` was removed"))
                        .with_help("Error-severity findings now fail by default. Use `--fail-on-findings` to also fail on warnings, or `--report-only` to never fail on findings."),
                );
            }
            _ => {}
        }
    }
    None
}

/// Finds the first positional token (potential subcommand), skipping global
/// flags and their values.
fn first_positional(tokens: &[String]) -> Option<(usize, &str)> {
    const GLOBAL_VALUE_FLAGS: &[&str] = &[
        "-f",
        "--format",
        "--output-file",
        "-o",
        "--sarif-file",
        "--json-file",
        "--manifest-path",
        "--changed-since",
        "--base",
        "--baseline",
        "--save-baseline",
        "-p",
        "--package",
        "--only-analyses",
        "--skip-analyses",
        "--only-rules",
        "--skip-rules",
        "--only",
        "--skip",
        "--since",
        "--min-commits",
        "--save-snapshot",
        "--trend-from",
        "--coverage",
        "--coverage-root",
    ];
    let mut idx = 0;
    while idx < tokens.len() {
        let tok = tokens[idx].as_str();
        if tok == "--" {
            return None;
        }
        if GLOBAL_VALUE_FLAGS.contains(&tok) {
            idx += 2;
            continue;
        }
        if tok.starts_with('-') {
            idx += 1;
            continue;
        }
        return Some((idx, tok));
    }
    None
}

fn emit_cli_error(err: &CliError, args: &[OsString]) -> Parsed {
    let format = requested_format(args, None).unwrap_or(Format::Human);
    crate::render::error::emit(err, format);
    Parsed::Exit(EXIT_INVALID_INPUT)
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
        crate::render::error::emit(
            &CliError::new(ErrorCode::InvalidArgument, first_line(err))
                .with_help("Run `cargo fallow --help` for the list of flags."),
            format,
        );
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
    let arg = err.get(ContextKind::InvalidArg)?.to_string();
    if !arg.starts_with("--format") && !arg.starts_with("-f") {
        return None;
    }
    match err.get(ContextKind::InvalidValue)? {
        ContextValue::String(value) => Some(value.as_str()),
        _ => None,
    }
}

fn format_flag_value<'a>(args: &'a [OsString], index: usize, text: &'a str) -> Option<&'a str> {
    let next = || args.get(index + 1).and_then(|arg| arg.to_str());
    if let Some(rest) = text.strip_prefix("--format") {
        return if rest.is_empty() {
            next()
        } else {
            rest.strip_prefix('=')
        };
    }
    if text == "-f" {
        return next();
    }
    if let Some(rest) = text.strip_prefix("-f=") {
        return Some(rest);
    }
    if let Some(rest) = text.strip_prefix("-f") {
        return Some(rest);
    }
    if text.starts_with('-') && !text.starts_with("--") {
        let (_, rest) = text.split_once('f')?;
        return if rest.is_empty() { next() } else { Some(rest) };
    }
    None
}

/// The stdout error format that the raw arguments ask for. Supports `--format`,
/// `--format=`, `-f`, `-f=`, and grouped short flags such as `-qfjson`.
fn requested_format(args: &[OsString], rejected: Option<&str>) -> Option<Format> {
    let mut github = None;
    for (index, arg) in args.iter().enumerate() {
        let Some(value) = arg
            .to_str()
            .and_then(|text| format_flag_value(args, index, text))
        else {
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

/// Validates rule selection tests and CLI contracts.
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
        let direct = strip_cargo_subcommand(os(&["cargo-fallow", "dead-code"]));
        assert_eq!(direct, os(&["cargo-fallow", "dead-code"]));
    }

    #[test]
    fn the_requested_format_is_found_in_long_and_short_spellings() {
        let requested = |args: &[&str]| requested_format(&os(args), None);
        assert_eq!(
            requested(&["x", "--format", "json", "--bogus"]),
            Some(Format::Json)
        );
        assert_eq!(
            requested(&["x", "-f", "json", "--bogus"]),
            Some(Format::Json)
        );
        assert_eq!(requested(&["x", "-qfjson", "--bogus"]), Some(Format::Json));
        assert_eq!(
            requested(&["x", "--bogus", "--format=github-summary"]),
            Some(Format::GithubSummary)
        );
        assert_eq!(requested(&["x", "--format", "sarif", "json"]), None);
        assert_eq!(
            requested(&["x", "--format", "human", "--format", "json"]),
            Some(Format::Json)
        );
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
    fn bare_command_runs_combined_with_default_gates_and_ci_defaults() {
        let Parsed::Run(options) = parse(&os(&["cargo-fallow", "-f", "sarif", "-q"])) else {
            panic!("the arguments are valid");
        };
        assert_eq!(options.kind, "combined");
        assert_eq!(options.format, Format::Sarif);
        assert!(options.quiet);
        assert_eq!(options.gate_policy, GatePolicy::Default);
        assert!(!options.fail_on_parse_error);

        let Parsed::Run(ci_opts) = parse(&os(&["cargo-fallow", "--ci"])) else {
            panic!("--ci is valid");
        };
        assert_eq!(ci_opts.format, Format::Sarif);
        assert!(ci_opts.quiet);
        assert_eq!(ci_opts.gate_policy, GatePolicy::FailOnFindings);

        let Parsed::Run(ci_json) = parse(&os(&["cargo-fallow", "--ci", "-f", "json"])) else {
            panic!("--ci -f json is valid");
        };
        assert_eq!(ci_json.format, Format::Json);
        assert!(ci_json.quiet);
        assert_eq!(ci_json.gate_policy, GatePolicy::FailOnFindings);

        let Parsed::Run(report_only) = parse(&os(&["cargo-fallow", "--report-only"])) else {
            panic!("--report-only is valid");
        };
        assert_eq!(report_only.gate_policy, GatePolicy::ReportOnly);
    }

    #[test]
    fn removed_v3_commands_and_flags_exit_2() {
        for legacy in [
            &["cargo-fallow", "check"][..],
            &["cargo-fallow", "deps"],
            &["cargo-fallow", "files"],
            &["cargo-fallow", "visibility"],
            &["cargo-fallow", "boundaries"],
            &["cargo-fallow", "dupes"],
            &["cargo-fallow", "size"],
            &["cargo-fallow", "complexity"],
            &["cargo-fallow", "mutants"],
            &["cargo-fallow", "agent", "status"],
            &["cargo-fallow", "hooks", "status"],
            &["cargo-fallow", "--only", "deps"],
            &["cargo-fallow", "--skip", "dupes"],
            &["cargo-fallow", "--fail-on-issues"],
            &["cargo-fallow", "duplication", "--mode", "mild"],
            &["cargo-fallow", "duplication", "--mode", "strict"],
            &["cargo-fallow", "duplication", "--mode", "weak"],
            &["cargo-fallow", "duplication", "--mode", "semantic"],
        ] {
            assert!(
                matches!(parse(&os(legacy)), Parsed::Exit(EXIT_INVALID_INPUT)),
                "expected exit 2 for {legacy:?}"
            );
        }
    }

    #[test]
    fn hidden_hooks_gate_runtime_keeps_working() {
        assert!(matches!(
            parse(&os(&["cargo-fallow", "hooks", "gate-runtime", "probe"])),
            Parsed::Hooks(crate::hooks::Action::GateRuntime(
                crate::hooks::runtime::Operation::Probe
            ))
        ));
    }

    #[test]
    fn from_report_takes_the_pins_and_keep_needs_a_matrix() {
        let Parsed::Mutation(options) = parse(&os(&[
            "cargo-fallow",
            "mutation",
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
            (&["mutation"][..], None),
            (
                &["mutation", "--kill-matrix", "--weight", "time"],
                Some(Weight::Time),
            ),
            (
                &["mutation", "--from-report", "r.json", "--weight", "count"],
                Some(Weight::Count),
            ),
        ] {
            let mut full = vec!["cargo-fallow"];
            full.extend_from_slice(args);
            let Parsed::Mutation(options) = parse(&os(&full)) else {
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
            &["--from-report", "r.json", "--base", "HEAD"],
            &["--from-report", "r.json", "--tier", "schema"],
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
            let mut args = vec!["cargo-fallow", "mutation"];
            args.extend_from_slice(invalid);
            assert!(
                matches!(parse(&os(&args)), Parsed::Exit(EXIT_INVALID_INPUT)),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn mutation_enforces_survivors_by_default_unless_report_only() {
        let Parsed::Mutation(default_opts) = parse(&os(&["cargo-fallow", "mutation"])) else {
            panic!("valid mutation args");
        };
        assert!(default_opts.gates.survivors);

        let Parsed::Mutation(report_only) =
            parse(&os(&["cargo-fallow", "mutation", "--report-only"]))
        else {
            panic!("valid mutation --report-only args");
        };
        assert!(!report_only.gates.survivors);
    }

    #[test]
    fn fix_only_rules_accepts_comma_and_repeated_values() {
        use crate::fix::FixCheck;
        for valid in [
            &[
                "cargo-fallow",
                "fix",
                "--dry-run",
                "--only-rules",
                "deps,visibility",
            ][..],
            &[
                "cargo-fallow",
                "fix",
                "--dry-run",
                "--only-rules",
                "deps",
                "--only-rules",
                "visibility",
            ],
        ] {
            let args: Vec<OsString> = valid.iter().map(Into::into).collect();
            let Parsed::Fix(options) = parse(&args) else {
                panic!("expected valid fix args: {valid:?}");
            };
            assert_eq!(
                options.only_rules,
                [FixCheck::Deps, FixCheck::Visibility],
                "{valid:?}"
            );
            assert!(options.selects(FixCheck::Deps), "{valid:?}");
            assert!(options.selects(FixCheck::Visibility), "{valid:?}");
        }
    }
}
