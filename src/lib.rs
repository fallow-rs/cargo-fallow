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
mod audit;
mod baseline;
mod call;
mod check;
mod cli;
mod config_cmd;
mod console;
mod coverage_gaps;
mod deps;
mod diff;
mod doctor;
mod error;
mod explain;
mod files;
mod finding;
mod fix;
mod flags;
mod format;
mod fsio;
mod gates;
mod graph;
mod health;
mod hooks;
mod hotspots;
mod init;
mod lsp;
mod macro_modules;
mod mcp;
mod modules;
mod mutation;
mod parse;
mod part;
mod policy;
mod project;
mod registry;
mod render;
mod report;
mod rpc;
mod rule_texts;
mod rules;
mod runner;
mod schema;
mod scope;
mod section;
mod security;
mod source_set;
mod structure;
mod suppress;
mod test_integrity;
mod trace;
mod visibility;
mod watch;
mod work;
mod workspace;

#[cfg(test)]
mod golden_tests;

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use fallow_report_protocol::exit_code::{EXIT_GATE_FAILED, EXIT_INVALID_INPUT, EXIT_OK};

use crate::cli::Parsed;
use crate::error::CliError;
use crate::format::Format;
use crate::render::output::Output;
use crate::runner::CheckName;
use crate::runner::session::Session;
use crate::runner::spec::{CloneSearch, GatePolicy, RuleFilter, RunSpec, Staleness};

/// Runs the CLI with the process arguments and returns the exit code.
///
/// `args` starts with the binary name. Cargo runs the binary as
/// `cargo-fallow fallow <args>`, and a direct call runs it as
/// `cargo-fallow <args>`. Both forms give the same result.
/// A build of `cargo fallow mutation` also starts the binary as its compiler wrapper.
pub fn run(args: Vec<OsString>) -> ExitCode {
    mutation::wrapper::run_if_wrapper(&args).unwrap_or_else(|| run_cli(args))
}

fn run_cli(args: Vec<OsString>) -> ExitCode {
    ExitCode::from(run_command(args))
}

/// Runs one command and returns its exit code. The `mcp` session also calls
/// this function for each tool call.
fn run_command(args: Vec<OsString>) -> u8 {
    workspace::forget_loaded();
    let args = cli::strip_cargo_subcommand(args);
    let (parsed, output) = cli::parse_with_output(&args);
    if let Some(code) = refuse_badge(&parsed) {
        return code;
    }
    match parsed {
        Parsed::Report {
            from,
            mutation_report,
            format,
        } => exit_code(
            render::saved::run(&from, mutation_report.as_deref(), format, &output),
            format,
        ),
        Parsed::Viz {
            manifest_path,
            cargo_flags,
            quiet,
        } => exit_code(
            check::viz::run(manifest_path.as_deref(), &cargo_flags, quiet, &output),
            Format::Human,
        ),
        Parsed::Run(options) => check::run(&options, &output),
        Parsed::DeadCodePrecise(options) => {
            exit_code(dead_code_precise(&options, &output), options.format)
        }
        Parsed::DeadCodeTrace { options, target } => {
            exit_code(visibility_trace(&options, &target), options.format)
        }
        Parsed::DependencyTrace {
            manifest_path,
            format,
            quiet,
            cargo_flags,
            target,
            sites,
        } => exit_code(
            deps_trace(
                manifest_path.as_deref(),
                format,
                quiet,
                &cargo_flags,
                &target,
                sites,
            ),
            format,
        ),
        Parsed::Architecture { spec, format } => {
            exit_code(run_single(&spec, format, &output), format)
        }
        Parsed::Duplication {
            manifest_path,
            format,
            quiet,
            scope,
            cargo_flags,
            rule_filter,
            gate_policy,
            fail_on_parse_error,
            clones,
            trace,
        } => exit_code(
            run_duplication(
                manifest_path,
                format,
                quiet,
                scope,
                cargo_flags,
                rule_filter,
                gate_policy,
                fail_on_parse_error,
                clones,
                trace.as_deref(),
                &output,
            ),
            format,
        ),
        Parsed::Api(options) => exit_code(run_api(&options, &output), options.format),
        Parsed::Security {
            options,
            candidates,
        } => exit_code(run_security(&options, candidates, &output), options.format),
        Parsed::Flags(options, retirement) => {
            exit_code(run_flags(&options, retirement, &output), options.format)
        }
        Parsed::Mutation(options) => run_mutation(&options, &output),
        Parsed::MutationTasks(options) => exit_code(run_mutation_tasks(&options), options.format),
        Parsed::MutationRecheck(options) => {
            exit_code(run_mutation_recheck(&options, &output), options.run.format)
        }
        Parsed::MutationCompare(options) => {
            exit_code(run_mutation_compare(&options), options.format)
        }
        Parsed::Audit(options) => exit_code(audit::run(&options, &output), options.format),
        other => run_utility(other),
    }
}

fn run_utility(parsed: Parsed) -> u8 {
    match parsed {
        Parsed::Session(session) => run_session(&session),
        Parsed::SimilarCode(options) => {
            exit_code(structure::similar::run(&options), options.format)
        }
        Parsed::SimilarCodeInspect(options) => {
            exit_code(structure::similar::inspect::run(&options), options.format)
        }
        Parsed::Lookup(options) => exit_code(check::lookup::run(&options), options.format),
        Parsed::PreciseWorker(args) => visibility::precise::run_worker_command(&args),
        Parsed::Init(args) => exit_code(init::run(&args), args.format),
        Parsed::Doctor(args) => exit_code(doctor::run(&args), args.format),
        Parsed::Project(args) => exit_code(project::run(&args), args.format),
        Parsed::Config(args) => exit_code(config_cmd::run(&args), args.format),
        Parsed::Explain { rule, format } => exit_code(explain::run(&rule, format), format),
        Parsed::Fix(args) => exit_code(fix::run(&args), args.format()),
        Parsed::Hooks(action) => hooks::run(&action),
        Parsed::Agent(action) => agent::run(&action),
        Parsed::CiTemplate(init::Ci::Github) => {
            exit_code(init::write_github_workflow(), Format::Human)
        }
        Parsed::Tests(action) => exit_code(run_tests(&action), action.format()),
        Parsed::Schema => write_schema(),
        Parsed::Watchdog {
            roots,
            sweep,
            extra_sweep,
            remove,
        } => {
            mutation::guard::run_watchdog(&roots, sweep.as_deref(), extra_sweep.as_deref(), remove);
            EXIT_OK
        }
        Parsed::Exit(code) => code,
        Parsed::Report { .. }
        | Parsed::Viz { .. }
        | Parsed::Run(_)
        | Parsed::DeadCodePrecise(_)
        | Parsed::DeadCodeTrace { .. }
        | Parsed::DependencyTrace { .. }
        | Parsed::Architecture { .. }
        | Parsed::Duplication { .. }
        | Parsed::Api(_)
        | Parsed::Security { .. }
        | Parsed::Flags(..)
        | Parsed::Mutation(_)
        | Parsed::MutationTasks(_)
        | Parsed::MutationRecheck(_)
        | Parsed::MutationCompare(_)
        | Parsed::Audit(_) => unreachable!("analysis commands are dispatched in run_cli"),
    }
}

fn run_session(session: &cli::session::Session) -> u8 {
    use cli::session::Session as Open;
    match session {
        Open::Watch(options) => exit_code(watch::run(options), options.run.format),
        Open::Mcp(options) => exit_code(mcp::run(options, run_command), Format::Human),
        Open::Lsp(options) => exit_code(lsp::run(options), Format::Human),
    }
}

fn write_schema() -> u8 {
    match schema::text()
        .map_err(std::io::Error::other)
        .and_then(|text| console::write_stdout(&text))
    {
        Ok(()) => EXIT_OK,
        Err(err) => {
            render::error::emit(&CliError::output(&err), Format::Human);
            EXIT_INVALID_INPUT
        }
    }
}

/// Stops commands that do not compute a health score when `--format badge` is
/// requested.
fn refuse_badge(parsed: &Parsed) -> Option<u8> {
    let format = match parsed {
        Parsed::Run(options) if options.kind != "combined" => options.format,
        Parsed::DeadCodePrecise(options) => options.format,
        Parsed::DeadCodeTrace { options, .. } => options.format,
        Parsed::DependencyTrace { format, .. }
        | Parsed::Architecture { format, .. }
        | Parsed::Duplication { format, .. }
        | Parsed::Explain { format, .. } => *format,
        Parsed::Api(options) => options.format,
        Parsed::Security { options, .. } | Parsed::Flags(options, _) => options.format,
        Parsed::Mutation(options) => options.format,
        Parsed::MutationTasks(options) => options.format,
        Parsed::MutationRecheck(options) => options.run.format,
        Parsed::MutationCompare(options) => options.format,
        Parsed::Audit(options) => options.format,
        Parsed::Fix(args) => args.format(),
        Parsed::Init(args) => args.format,
        Parsed::Doctor(args) => args.format,
        Parsed::Project(args) => args.format,
        Parsed::Config(args) => args.format,
        Parsed::SimilarCodeInspect(args) => args.format,
        Parsed::Tests(action) => action.format(),
        _ => return None,
    };
    (format == Format::Badge).then(|| {
        render::error::emit(
            &CliError::new(
                error::ErrorCode::InvalidArgument,
                "`--format badge` needs the workspace health score of bare `cargo fallow`",
            )
            .with_help("Run `cargo fallow --format badge`."),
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

/// Runs a `tests` action and writes its output.
fn run_tests(action: &affected::Action) -> Result<u8, CliError> {
    let text = match affected::run(action)? {
        affected::Output::Json(report) => section::pretty(&section::with_header(report)?)?,
        affected::Output::Text(text) => text,
        affected::Output::Exit(code) => return Ok(code),
    };
    console::write_report(&text).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

/// Runs a command with one check and writes its report.
fn run_single(spec: &RunSpec, format: Format, output: &Output) -> Result<u8, CliError> {
    render::single::write(&runner::run(spec)?.single()?, format, output)
}

#[expect(
    clippy::too_many_arguments,
    reason = "duplication dispatch carries resolved CLI options directly"
)]
fn run_duplication(
    manifest_path: Option<std::path::PathBuf>,
    format: Format,
    quiet: bool,
    scope: scope::ScopeArgs,
    cargo_flags: Vec<String>,
    rule_filter: Option<RuleFilter>,
    gate_policy: GatePolicy,
    fail_on_parse_error: bool,
    clones: CloneSearch,
    trace: Option<&str>,
    output: &Output,
) -> Result<u8, CliError> {
    let checks = if fail_on_parse_error {
        vec![CheckName::Parse, CheckName::Duplication]
    } else {
        vec![CheckName::Duplication]
    };
    let enforced = RunSpec::enforced_gates(&checks, gate_policy, fail_on_parse_error);
    let spec = RunSpec {
        manifest_path,
        cargo_flags,
        quiet,
        scope,
        rule_filter,
        gate_policy,
        staleness: Staleness::unless(clones.narrows()),
        enforced,
        clones,
        ..RunSpec::new("duplication", checks)
    };
    if let Some(fingerprint) = trace {
        return duplication_trace(&spec, format, fingerprint);
    }
    run_single(&spec, format, output)
}

fn run_api(options: &api::ApiOptions, output: &Output) -> Result<u8, CliError> {
    let (scope, checked) = api::run(options)?;
    render::single::write(&part::Single::new(&scope, checked)?, options.format, output)
}

fn run_security(
    options: &structure::standalone::Options,
    candidates: bool,
    output: &Output,
) -> Result<u8, CliError> {
    let (scope, checked) = security::run(options, candidates)?;
    render::single::write(&part::Single::new(&scope, checked)?, options.format, output)
}

fn run_flags(
    options: &structure::standalone::Options,
    retirement: bool,
    output: &Output,
) -> Result<u8, CliError> {
    let (scope, checked) = flags::run(options, retirement)?;
    render::single::write(&part::Single::new(&scope, checked)?, options.format, output)
}

/// Runs `dead-code --precise`: runs non-visibility dead-code checks if selected
/// alongside rust-analyzer precise visibility resolution.
fn dead_code_precise(options: &check::Options, output: &Output) -> Result<u8, CliError> {
    let spec = options.spec()?;
    let Some(limits) = options.visibility.precise else {
        return Ok(check::run(options, output));
    };
    let progress = console::Progress::new(options.quiet);
    let run = runner::resolve(&spec, progress)?;
    let session = run.session();
    let mut parts = runner::run_dead_code_siblings(&run, &session)?;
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
    if options.gate_policy.enforces_findings() && summary.incomplete() {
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
    analysis.retain_kinds(&run.visibility.kinds);
    analysis.retain_scope(module_graph, &run.scope);
    let mut report = visibility::report::VisibilityReport::new(visibility::report::Inputs {
        graph: module_graph,
        analysis: &analysis,
        precise: Some(summary),
        enforced: run.enforces(report::RustGateName::VisibilityFindings),
    });
    report.regate(&run.scope);
    parts.push((
        CheckName::Visibility,
        part::Part::new(report.checked(), policy::CheckPolicy::default()),
    ));
    parts.sort_by_key(|(name, _)| *name);
    let (run_policy, check_policies) = policy::apply(
        &run.scope,
        "dead-code",
        parts.iter_mut().map(|(_, p)| &mut p.section),
    )?;
    for ((_, part), cp) in parts.iter_mut().zip(check_policies) {
        part.policy = cp;
    }
    let combined = check::report::CheckReport::new("dead-code", run.workspace, parts, None)?
        .with_policy(run_policy);
    combined.write(options.format, output)
}

/// Runs `dead-code --trace` and writes the trace.
fn visibility_trace(
    options: &visibility::config::VisibilityOptions,
    target: &str,
) -> Result<u8, CliError> {
    trace::check_format(options.format, "dead-code")?;
    let spec = RunSpec {
        manifest_path: options.manifest_path.clone(),
        cargo_flags: options.cargo_flags.clone(),
        quiet: options.quiet,
        scope: options.scope.clone(),
        visibility: options.clone(),
        ..RunSpec::new("dead-code", vec![CheckName::Visibility])
    };
    let progress = console::Progress::new(spec.quiet);
    let run = runner::resolve(&spec, progress)?;
    let session = run.session();
    let module_graph = &*session.visibility_graph()?.graph;
    progress.step("Tracing the item");
    let check_options = visibility::check_options(
        &run.visibility,
        run.workspace.root.clone().into_std_path_buf(),
    );
    let traced =
        visibility::trace::trace(module_graph, &check_options, &run.visibility.kinds, target)?;
    trace::write(options.format, &traced.human(), &traced)
}

/// Runs `dead-code --trace-dependency` and writes the trace.
fn deps_trace(
    manifest_path: Option<&Path>,
    format: Format,
    quiet: bool,
    cargo_flags: &[String],
    target: &str,
    sites: bool,
) -> Result<u8, CliError> {
    trace::check_format(format, "dead-code")?;
    let progress = console::Progress::new(quiet);
    let (workspace, metadata) = runner::load_resolved(manifest_path, cargo_flags, progress)?;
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
    let traced = deps::trace::trace(&workspace, &metadata, module_graph, target, sites)?;
    trace::write(format, &traced.human(), &traced)
}

/// Runs `duplication --trace` for the fingerprint and writes the trace.
fn duplication_trace(spec: &RunSpec, format: Format, fingerprint: &str) -> Result<u8, CliError> {
    use structure::{dupes, source};
    trace::check_format(format, "duplication")?;
    let progress = console::Progress::new(spec.quiet);
    let workspace = runner::load(spec.manifest_path.as_deref(), &spec.cargo_flags, progress)?;
    let settings = runner::clone_settings(&workspace, &spec.clones)?;
    let phase = progress.phase("Reading the source files");
    let loaded = source::load(
        &workspace,
        source::Needs {
            functions: false,
            tokens: Some((
                settings.mode,
                settings.ignore_imports,
                settings.ignore_string_values,
            )),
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

/// Runs the `mutation` command and returns the process exit code.
fn run_mutation(options: &mutation::run::Options, output: &Output) -> u8 {
    let result = match (&options.from_report, &options.inspect) {
        (Some(path), _) => replay_report(options, path),
        (None, Some(id)) => inspect_report(options, id),
        (None, None) => mutation_report(options, output),
    };
    exit_code(result, options.format)
}

fn mutation_report(options: &mutation::run::Options, output: &Output) -> Result<u8, CliError> {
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
    render::single::write(&single, options.format, output)
}

/// Gives the kill matrix of a saved report the proposal of `--keep`, and prints
/// the report. Also applies optional `--verdicts`. This compiles nothing and runs no test.
fn replay_report(options: &mutation::run::Options, path: &Path) -> Result<u8, CliError> {
    human_or_json(options.format, "--from-report")?;
    let invalid = |err: String| {
        CliError::new(
            error::ErrorCode::InvalidArgument,
            format!("{}: {err}", path.display()),
        )
    };
    let text = mutation::kill_matrix::replay::read_report(path).map_err(invalid)?;
    if let Some(verdicts_path) = &options.verdicts
        && options.keep.is_empty()
        && options.weight.is_none()
        && serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("kill_matrix").cloned())
            .is_none_or(|m| m.is_null())
    {
        let outcome = mutation::recheck::apply_verdicts_only(path, verdicts_path, &options.gates)?;
        let rendered = match options.format {
            Format::Json => section::report_text(&outcome.report_json)?,
            _ => mutation::recheck::render_human(&outcome),
        };
        console::write_stdout(rendered.trim_end()).map_err(|err| CliError::output(&err))?;
        return Ok(EXIT_OK);
    }
    let mut replay = mutation::kill_matrix::replay::replay(&text, &options.keep, options.weight)
        .map_err(|err| {
            invalid(err).with_help(
                "Give the report of `cargo fallow mutation --kill-matrix --format json`; \
                 `--weight time` needs the report of a run that records each test's time.",
            )
        })?;
    if let Some(verdicts_path) = &options.verdicts {
        let verdicts = mutation::verdicts::VerdictMap::load(verdicts_path, None)?;
        mutation::saved::apply_verdicts_to_json(&mut replay.report, &verdicts, &options.gates)?;
    }
    let text = match options.format {
        Format::Json => section::report_text(&replay.report)?,
        _ => render::mutants::replay_human(&replay),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn run_mutation_tasks(options: &mutation::tasks::Options) -> Result<u8, CliError> {
    human_or_json(options.format, "mutation tasks")?;
    let report = mutation::tasks::run(options)?;
    let text = match options.format {
        Format::Json => section::report_text(&report)?,
        _ => mutation::tasks::render_human(&report),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn run_mutation_recheck(
    options: &mutation::recheck::Options,
    output: &Output,
) -> Result<u8, CliError> {
    human_or_json(options.run.format, "mutation recheck")?;
    let mut effective = options.clone();
    if let Some(json_file) = &output.json_file {
        effective.write_reports.push(json_file.clone());
    }
    let outcome = mutation::recheck::run(&effective)?;
    let text = match options.run.format {
        Format::Json => section::report_text(&outcome.report_json)?,
        _ => mutation::recheck::render_human(&outcome),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    if outcome.enforced_failed {
        Ok(EXIT_GATE_FAILED)
    } else {
        Ok(EXIT_OK)
    }
}

fn run_mutation_compare(options: &mutation::compare::Options) -> Result<u8, CliError> {
    human_or_json(options.format, "mutation compare")?;
    let report = mutation::compare::run(options)?;
    let failed = report
        .gate_outcomes
        .values()
        .any(fallow_report_protocol::GateOutcome::fails_run);
    let text = match options.format {
        Format::Json => section::report_text(&report)?,
        _ => mutation::compare::render_human(&report),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    if failed {
        Ok(EXIT_GATE_FAILED)
    } else {
        Ok(EXIT_OK)
    }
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

/// Refuses each format but the human one and JSON for the `flag` of `mutation`.
fn human_or_json(format: Format, flag: &str) -> Result<(), CliError> {
    if !matches!(format, Format::Human | Format::Json) {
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
