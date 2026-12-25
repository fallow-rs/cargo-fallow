//! `cargo fallow`: codebase analysis for Rust workspaces.
//!
//! The `cargo-fallow` binary is a thin wrapper around [`run`]. The library
//! holds every module, so the `missing_docs` lint checks the public API.
//! The public API is [`run`] only. The modules are internal.

// Only the workspace loader, the mutation runner, the git reader of the
// structure checks and the base export of the hook gate spawn a process. See
// `.clippy.toml`.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

mod affected;
mod agent;
mod api;
mod attrs;
mod baseline;
mod check;
mod cli;
mod deps;
mod diff;
mod error;
mod explain;
mod files;
mod finding;
mod fix;
mod format;
mod fsio;
mod gates;
mod graph;
mod health;
mod hooks;
mod hotspots;
mod init;
mod macro_modules;
mod modules;
mod mutation;
mod parse;
mod part;
mod policy;
mod registry;
mod render;
mod report;
mod rules;
mod runner;
mod schema;
mod scope;
mod section;
mod structure;
mod suppress;
mod trace;
mod visibility;
mod workspace;

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::ExitCode;

use fallow_report_protocol::exit_code::{EXIT_INVALID_INPUT, EXIT_OK};

use crate::cli::Parsed;
use crate::error::CliError;
use crate::format::Format;

/// Runs the CLI with the process arguments and returns the exit code.
///
/// `args` starts with the binary name. Cargo runs the binary as
/// `cargo-fallow fallow <args>`, and a direct call runs it as
/// `cargo-fallow <args>`. Both forms give the same result.
/// A build of `cargo fallow mutants` also starts the binary as its compiler wrapper.
pub fn run(args: Vec<OsString>) -> ExitCode {
    mutation::wrapper::run_if_wrapper(&args).unwrap_or_else(|| run_cli(args))
}

fn run_cli(args: Vec<OsString>) -> ExitCode {
    let args = cli::strip_cargo_subcommand(args);
    let parsed = cli::parse(&args);
    if let Some(code) = refuse_badge(&parsed) {
        return ExitCode::from(code);
    }
    let code = match parsed {
        Parsed::Run(options) => check::run(&options),
        Parsed::Mutants(options) => run_mutants(&options),
        Parsed::Deps(options) => run_deps(&options),
        Parsed::Init(args) => init::run(&args).unwrap_or_else(|err| {
            err.emit(args.format());
            EXIT_INVALID_INPUT
        }),
        Parsed::Explain(args) => explain::run(&args).unwrap_or_else(|err| {
            err.emit(args.format());
            EXIT_INVALID_INPUT
        }),
        Parsed::Fix(args) => fix::run(&args).unwrap_or_else(|err| {
            err.emit(args.format());
            EXIT_INVALID_INPUT
        }),
        Parsed::Files(args) => run_files(&args),
        Parsed::Visibility(options) => run_visibility(&options),
        Parsed::PreciseWorker(args) => visibility::precise::run_worker_command(&args),
        Parsed::Structure(command) => structure::run(&command),
        Parsed::Watchdog {
            roots,
            sweep,
            extra_sweep,
            remove,
        } => {
            mutation::guard::run_watchdog(&roots, sweep.as_deref(), extra_sweep.as_deref(), remove);
            EXIT_OK
        }
        Parsed::Hooks(command) => hooks::run(&command),
        Parsed::Agent(command) => agent::run(&command),
        Parsed::Tests(command) => affected::run(&command),
        Parsed::Schema => match render::write_stdout(schema::text().trim_end()) {
            Ok(()) => EXIT_OK,
            Err(err) => {
                CliError::output(&err).emit(Format::Human);
                EXIT_INVALID_INPUT
            }
        },
        Parsed::Exit(code) => code,
    };
    ExitCode::from(code)
}

/// Stops a command other than `check` that asks for `--format badge`, before
/// it runs: only `check` has the health score.
fn refuse_badge(parsed: &Parsed) -> Option<u8> {
    let format = match parsed {
        Parsed::Mutants(options) => options.format,
        Parsed::Deps(options) => options.format,
        Parsed::Visibility(options) => options.format,
        Parsed::Files(args) => args.format(),
        Parsed::Fix(args) => args.format(),
        Parsed::Explain(args) => args.format(),
        Parsed::Init(args) => args.format(),
        Parsed::Structure(command) => command.format(),
        Parsed::Tests(command) => command.format(),
        _ => return None,
    };
    (format == Format::Badge).then(|| {
        CliError::new(
            error::ErrorCode::InvalidArgument,
            "`--format badge` needs the health score of `cargo fallow check`",
        )
        .with_help("Run `cargo fallow check --format badge`.")
        .emit(format);
        EXIT_INVALID_INPUT
    })
}

/// Runs the `visibility` command and returns the process exit code.
fn run_visibility(options: &cli::VisibilityOptions) -> u8 {
    visibility_report(options).unwrap_or_else(|err| {
        err.emit(options.format);
        EXIT_INVALID_INPUT
    })
}

fn visibility_report(options: &cli::VisibilityOptions) -> Result<u8, CliError> {
    if options.trace.is_some() {
        crate::trace::check_format(options.format, "visibility")?;
    }
    let progress = render::Progress::new(options.quiet);
    let phase = progress.phase("Reading cargo metadata");
    let workspace = workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
    drop(phase);
    let options = &visibility::config::resolve(&workspace, options)?;
    let scope =
        scope::Scope::load(&workspace, &options.scope)?.with_visibility_kinds(&options.kinds);
    let production = graph::Production {
        bins: options.production.clone(),
    };
    // The code of a consumer workspace counts as a use.
    let extended = visibility::consumers::extend(&workspace, options)?;
    let graph_workspace = extended
        .as_ref()
        .map_or(&workspace, |extended| &extended.workspace);
    let phase = progress.phase(if extended.is_some() {
        "Building the module graph with the consumers"
    } else {
        "Building the module graph"
    });
    let module_graph = graph::build(graph_workspace, &production);
    drop(phase);
    if let Some(target) = &options.trace {
        progress.step("Tracing the item");
        let check_options =
            visibility::check_options(options, workspace.root.as_std_path().to_path_buf());
        let traced =
            visibility::trace::trace(&module_graph, &check_options, &options.kinds, target)?;
        return crate::trace::write(options.format, &traced.human(), &traced);
    }
    let phase = progress.phase("Checking the visibility");
    let Some(limits) = options.precise else {
        let mut fast_options = options.clone();
        fast_options.fail_on_issues = scope.enforces(options.fail_on_issues);
        let single = crate::part::Single::new(
            &scope,
            visibility::fast_report(&module_graph, &fast_options, &workspace, &scope).checked(),
        )?;
        drop(phase);
        return render::single::write(&single, options.format);
    };
    let check_options =
        visibility::check_options(options, workspace.root.clone().into_std_path_buf());
    let mut analysis = visibility::analyze(&module_graph, &check_options);
    drop(phase);
    progress.step("Deciding the undecided candidates with rust-analyzer");
    let run = visibility::precise::Run {
        manifest: workspace.root.join("Cargo.toml").into_std_path_buf(),
        root: workspace.root.as_std_path(),
        target_dir: workspace.target_dir.as_std_path(),
        limits,
    };
    let summary = visibility::precise::decide(&module_graph, &mut analysis, &run)?;
    visibility::refine(&module_graph, &check_options, &mut analysis);
    visibility::skip_generated(&module_graph, &mut analysis);
    // A gate must not pass on a part of the decisions.
    if options.fail_on_issues && summary.incomplete() {
        return Err(error::CliError::new(
            error::ErrorCode::PreciseFailed,
            format!(
                "`--precise` did not decide each candidate. {}",
                summary.human_line()
            ),
        )
        .with_help(
            "Raise `--precise-timeout` or `--precise-memory-limit`, or run without \
             `--precise`.",
        ));
    }
    if summary.left > 0 {
        render::warn(&summary.human_line());
    }
    let precise = Some(summary);
    analysis.retain_kinds(&options.kinds);
    analysis.retain_scope(&module_graph, &scope);
    let mut report = visibility::report::VisibilityReport::new(visibility::report::Inputs {
        graph: &module_graph,
        analysis: &analysis,
        precise,
        enforced: scope.enforces(options.fail_on_issues),
    });
    report.regate(scope.rules());
    let single = crate::part::Single::new(&scope, report.checked())?;
    render::single::write(&single, options.format)
}

/// Runs the `files` command and returns the process exit code.
fn run_files(args: &files::FilesArgs) -> u8 {
    files::run(args)
        .and_then(|section| render::single::write(&section, args.format()))
        .unwrap_or_else(|err| {
            err.emit(args.format());
            EXIT_INVALID_INPUT
        })
}

/// Runs the `deps` command and returns the process exit code.
fn run_deps(options: &deps::Options) -> u8 {
    deps_report(options).unwrap_or_else(|err| {
        err.emit(options.format);
        EXIT_INVALID_INPUT
    })
}

fn deps_report(options: &deps::Options) -> Result<u8, CliError> {
    if let Some(target) = &options.trace {
        return deps::trace::run(options, target);
    }
    let section = deps::run(options)?;
    render::single::write(&section, options.format)
}

/// Runs the `mutants` command and returns the process exit code.
fn run_mutants(options: &mutation::run::Options) -> u8 {
    let result = match (&options.from_report, &options.inspect) {
        (Some(path), _) => replay_report(options, path),
        (None, Some(id)) => inspect_report(options, id),
        (None, None) => mutants_report(options),
    };
    result.unwrap_or_else(|err| {
        err.emit(options.format);
        EXIT_INVALID_INPUT
    })
}

fn mutants_report(options: &mutation::run::Options) -> Result<u8, CliError> {
    let report = mutation::run::run(options)?;
    if report.gate_has_no_verdict() {
        return Err(CliError::new(
            error::ErrorCode::MutationFailed,
            "free memory stayed under the floor, so the run stopped before the gate could judge \
             each mutant",
        )
        .with_help("Run the command again with more free memory. The journal keeps the results."));
    }
    let single = crate::part::Single::plain(render::mutants::checked(report));
    render::single::write(&single, options.format)
}

/// Gives the kill matrix of a saved report the proposal of `--keep`, and prints
/// the report. This compiles nothing and runs no test.
fn replay_report(options: &mutation::run::Options, path: &Path) -> Result<u8, CliError> {
    human_or_json(options.format, "--from-report")?;
    let invalid = |err: String| {
        CliError::new(
            error::ErrorCode::InvalidArgument,
            format!("{}: {err}", path.display()),
        )
    };
    let text = mutation::kill_matrix::replay::read_report(path).map_err(invalid)?;
    let replay = mutation::kill_matrix::replay::replay(&text, &options.keep, options.weight)
        .map_err(|err| {
            invalid(err).with_help(
                "Give the report of `cargo fallow mutants --kill-matrix --format json`; \
                 `--weight time` needs the report of a run that records each test's time.",
            )
        })?;
    let text = match options.format {
        Format::Json => to_json(&replay.report)?,
        _ => render::mutants::replay_human(&replay),
    };
    render::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn inspect_report(options: &mutation::run::Options, id: &str) -> Result<u8, CliError> {
    human_or_json(options.format, "--inspect")?;
    let report = mutation::run::inspect(options, id)?;
    let text = match options.format {
        Format::Json => to_json(&report)?,
        _ => render::mutants::inspect_human(&report),
    };
    render::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

/// Refuses each format but the human one and JSON for the `flag` of `mutants`.
fn human_or_json(format: Format, flag: &str) -> Result<(), CliError> {
    if matches!(
        format,
        Format::Sarif
            | Format::Codeclimate
            | Format::Compact
            | Format::Markdown
            | Format::GithubAnnotations
            | Format::GithubSummary
            | Format::Badge
    ) {
        return Err(CliError::new(
            error::ErrorCode::InvalidArgument,
            format!(
                "`{flag}` has no SARIF, CodeClimate, compact, markdown, GitHub or badge output"
            ),
        )
        .with_help("Use `--format human` or `--format json`."));
    }
    Ok(())
}

fn to_json(value: &impl serde::Serialize) -> Result<String, CliError> {
    serde_json::to_string_pretty(value).map_err(|err| CliError::output(&io::Error::other(err)))
}
