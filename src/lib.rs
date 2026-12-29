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
mod console;
mod deps;
mod diff;
mod doctor;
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
mod rule_texts;
mod rules;
mod runner;
mod schema;
mod scope;
mod section;
mod source_set;
mod structure;
mod suppress;
mod test_integrity;
mod trace;
mod visibility;
mod work;
mod workspace;

#[cfg(test)]
mod golden_tests;

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use fallow_report_protocol::exit_code::{EXIT_INVALID_INPUT, EXIT_OK};

use crate::cli::Parsed;
use crate::error::CliError;
use crate::format::Format;
use crate::runner::session::Session;
use crate::runner::spec::RunSpec;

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
        Parsed::Run { options, preview } => check::run_with_preview(&options, preview),
        Parsed::Mutants(options) => run_mutants(&options),
        Parsed::Deps(options) => exit_code(deps_report(&options), options.format),
        Parsed::Init(args) => exit_code(init::run(&args), args.format()),
        Parsed::Doctor(args) => exit_code(doctor::run(&args), args.format()),
        Parsed::Explain(args) => exit_code(explain::run(&args), args.format()),
        Parsed::Fix(args) => exit_code(fix::run(&args), args.format()),
        Parsed::Files(args) => exit_code(
            run_single(&RunSpec::files(&args), args.format()),
            args.format(),
        ),
        Parsed::Visibility(options) => exit_code(visibility_report(&options), options.format),
        Parsed::PreciseWorker(args) => visibility::precise::run_worker_command(&args),
        Parsed::Structure(command) => exit_code(run_structure(&command), command.format()),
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
        Parsed::Tests(command) => exit_code(run_tests(&command), command.format()),
        Parsed::Schema => write_schema(),
        Parsed::Exit(code) => code,
    };
    ExitCode::from(code)
}

fn write_schema() -> u8 {
    match console::write_stdout(schema::text().trim_end()) {
        Ok(()) => EXIT_OK,
        Err(err) => {
            render::error::emit(&CliError::output(&err), Format::Human);
            EXIT_INVALID_INPUT
        }
    }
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
        Parsed::Doctor(args) => args.format(),
        Parsed::Structure(command) => command.format(),
        Parsed::Tests(command) => command.format(),
        _ => return None,
    };
    (format == Format::Badge).then(|| {
        render::error::emit(
            &CliError::new(
                error::ErrorCode::InvalidArgument,
                "`--format badge` needs the health score of `cargo fallow check`",
            )
            .with_help("Run `cargo fallow check --format badge`."),
            format,
        );
        EXIT_INVALID_INPUT
    })
}

/// The exit code of a command. An error goes to the output of `format`.
fn exit_code(result: Result<u8, CliError>, format: Format) -> u8 {
    result.unwrap_or_else(|err| {
        render::error::emit(&err, format);
        EXIT_INVALID_INPUT
    })
}

/// Runs a `tests` command and writes its output.
fn run_tests(command: &affected::Command) -> Result<u8, CliError> {
    let text = match affected::run(command)? {
        affected::Output::Json(report) => section::pretty(&section::with_header(report)?)?,
        affected::Output::Text(text) => text,
        affected::Output::Exit(code) => return Ok(code),
    };
    console::write_report(&text).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

/// Runs a command with one check and writes its report.
fn run_single(spec: &RunSpec, format: Format) -> Result<u8, CliError> {
    render::single::write(&runner::run(spec)?.single()?, format)
}

/// Runs one structure subcommand and writes its report.
fn run_structure(command: &cli::StructureCommand) -> Result<u8, CliError> {
    use cli::StructureCommand as Command;
    let format = command.format();
    match command {
        Command::Boundaries(args) => run_single(&RunSpec::boundaries(args), format),
        Command::Size(args) => run_single(&RunSpec::size(args)?, format),
        Command::Complexity(args) => run_single(&RunSpec::complexity(args), format),
        Command::Dupes(args) => match &args.trace {
            Some(fingerprint) => dupes_trace(args, fingerprint),
            None => run_single(&RunSpec::dupes(args), format),
        },
        Command::Api(args) => {
            let (scope, checked) = api::run(args)?;
            render::single::write(&part::Single::new(&scope, checked)?, format)
        }
    }
}

/// Runs the `visibility` command.
fn visibility_report(options: &visibility::config::VisibilityOptions) -> Result<u8, CliError> {
    let spec = RunSpec::visibility(options);
    if let Some(target) = &options.trace {
        return visibility_trace(&spec, options.format, target);
    }
    let Some(limits) = options.precise else {
        return run_single(&spec, options.format);
    };
    let progress = console::Progress::new(options.quiet);
    let run = runner::resolve(&spec, progress)?;
    let session = run.session();
    let module_graph = &*session.visibility_graph()?.graph;
    let phase = progress.phase("Checking the visibility");
    let workspace = &run.workspace;
    let check_options =
        visibility::check_options(&run.visibility, workspace.root.clone().into_std_path_buf());
    let mut analysis = visibility::analyze(module_graph, &check_options);
    drop(phase);
    progress.step("Deciding the undecided candidates with rust-analyzer");
    let precise_run = visibility::precise::Run {
        manifest: workspace.root.join("Cargo.toml").into_std_path_buf(),
        root: workspace.root.as_std_path(),
        target_dir: workspace.target_dir.as_std_path(),
        limits,
    };
    let summary = visibility::precise::decide(module_graph, &mut analysis, &precise_run)?;
    visibility::refine(module_graph, &check_options, &mut analysis);
    visibility::skip_generated(module_graph, &mut analysis);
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
        console::warn(&summary.human_line());
    }
    let precise = Some(summary);
    analysis.retain_kinds(&run.visibility.kinds);
    analysis.retain_scope(module_graph, &run.scope);
    let mut report = visibility::report::VisibilityReport::new(visibility::report::Inputs {
        graph: module_graph,
        analysis: &analysis,
        precise,
        enforced: run.enforces(report::RustGateName::VisibilityFindings),
    });
    report.regate(run.scope.rules());
    let single = crate::part::Single::new(&run.scope, report.checked())?;
    render::single::write(&single, options.format)
}

/// Runs `visibility --trace` and writes the trace.
fn visibility_trace(spec: &RunSpec, format: Format, target: &str) -> Result<u8, CliError> {
    trace::check_format(format, "visibility")?;
    let progress = console::Progress::new(spec.quiet);
    let run = runner::resolve(spec, progress)?;
    let session = run.session();
    let module_graph = &*session.visibility_graph()?.graph;
    progress.step("Tracing the item");
    let check_options = visibility::check_options(
        &run.visibility,
        run.workspace.root.clone().into_std_path_buf(),
    );
    let traced =
        visibility::trace::trace(module_graph, &check_options, &run.visibility.kinds, target)?;
    trace::write(format, &traced.human(), &traced)
}

/// Runs the `deps` command.
fn deps_report(options: &deps::Options) -> Result<u8, CliError> {
    if let Some(target) = &options.trace {
        return deps_trace(options, target);
    }
    run_single(&RunSpec::deps(options), options.format)
}

/// Runs `deps --trace` and writes the trace. It reads no scope, no rules table
/// and no baseline.
fn deps_trace(options: &deps::Options, target: &str) -> Result<u8, CliError> {
    trace::check_format(options.format, "deps")?;
    let progress = console::Progress::new(options.quiet);
    let (workspace, metadata) = runner::load_resolved(
        options.manifest_path.as_deref(),
        &options.cargo_flags,
        progress,
    )?;
    let no_flags = visibility::config::VisibilityOptions::table_only();
    let files = runner::make_source_set(
        workspace.root.as_std_path(),
        runner::SourceNeeds {
            graph: true,
            ..Default::default()
        },
    );
    let session = Session::new(&workspace, &no_flags, progress, &files);
    let module_graph = session.graph();
    progress.step("Tracing the dependency");
    let traced = deps::trace::trace(&workspace, &metadata, module_graph, target)?;
    trace::write(options.format, &traced.human(), &traced)
}

/// Runs `dupes --trace` for the fingerprint and writes the trace. It reads no
/// scope, no rules table and no baseline.
fn dupes_trace(args: &structure::DupesArgs, fingerprint: &str) -> Result<u8, CliError> {
    use structure::{dupes, source};
    let format = args.common.format;
    trace::check_format(format, "dupes")?;
    let spec = RunSpec::dupes(args);
    let progress = console::Progress::new(spec.quiet);
    let workspace = runner::load(spec.manifest_path.as_deref(), &spec.cargo_flags, progress)?;
    let settings = runner::clone_settings(&workspace, &spec.clones)?;
    let phase = progress.phase("Reading the source files");
    let loaded = source::load(
        &workspace,
        source::Needs {
            functions: false,
            tokens: Some((settings.mode, settings.ignore_imports)),
        },
    );
    drop(phase);
    let no_gates = dupes::Enforce {
        clones: false,
        threshold: false,
    };
    let scope = scope::Scope::default();
    let all = dupes::report(&loaded, &settings, no_gates, &scope, progress)?;
    let traced = dupes::trace::trace(&all.findings, fingerprint)?;
    trace::write(format, &traced.human(), &traced)
}

/// Runs the `mutants` command and returns the process exit code.
fn run_mutants(options: &mutation::run::Options) -> u8 {
    let result = match (&options.from_report, &options.inspect) {
        (Some(path), _) => replay_report(options, path),
        (None, Some(id)) => inspect_report(options, id),
        (None, None) => mutants_report(options),
    };
    exit_code(result, options.format)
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
        Format::Json => section::report_text(&replay.report)?,
        _ => render::mutants::replay_human(&replay),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn inspect_report(options: &mutation::run::Options, id: &str) -> Result<u8, CliError> {
    human_or_json(options.format, "--inspect")?;
    let report = mutation::run::inspect(options, id)?;
    let text = match options.format {
        Format::Json => section::report_text(&report)?,
        _ => render::mutants::inspect_human(&report),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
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
