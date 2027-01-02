//! The gate flags, depth flags, and subcommands of `mutation`.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand};

use super::{
    GatePolicy, GlobalArgs, MutationArgs, Parsed, ResolvedGlobal, TierArg, mutant_id_arg,
    require_human_or_json,
};
use crate::error::{CliError, ErrorCode};
use crate::mutation::guard::{DEFAULT_LIMIT_MIB, DEFAULT_LOW_PERCENT};
use crate::mutation::report::GateFlags;
use crate::mutation::run::{TierChoice, TypecheckMode, safe_build_jobs, safe_jobs};

pub(super) fn build(args: MutationArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    if let Some(subcommand) = args.subcommand {
        return build_subcommand(subcommand, resolved);
    }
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
        .with_help(
            "Pass only `--from-report <PATH>`, `--keep`, `--weight`, `--verdicts`, and `--format`.",
        ));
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
        only_ids: Vec::new(),
        verdicts: args.verdicts,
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

#[derive(Debug, Subcommand)]
pub(super) enum MutationSubcommand {
    /// Extract open survivor and uncovered tasks from a saved mutation JSON report.
    Tasks(TasksArgs),
    /// Re-execute targeted mutant IDs from a saved report and merge the outcomes.
    Recheck(Box<RecheckArgs>),
    /// Compare two saved mutation JSON reports (`--base <PATH>` and `--head <PATH>`).
    Compare(CompareArgs),
}

#[derive(Debug, Args)]
pub(super) struct TasksArgs {
    /// Path to a saved `cargo fallow mutation --format json` report.
    #[arg(long, value_name = "PATH")]
    from_report: PathBuf,
    /// Apply a JSON verdict document to dismiss equivalent or ignored mutants.
    #[arg(long, value_name = "PATH")]
    verdicts: Option<PathBuf>,
    /// Maximum number of tasks to emit (at least 1).
    #[arg(long, value_name = "N", value_parser = parse_positive_usize)]
    limit: Option<usize>,
    /// Restrict tasks to this file or folder (workspace-relative, repeatable).
    #[arg(long = "file", value_name = "PATH")]
    files: Vec<String>,
    /// Include `no_coverage` mutants alongside `survived` mutants (default: true).
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        default_missing_value = "true",
        action = clap::ArgAction::Set
    )]
    include_no_coverage: bool,
}

#[derive(Debug, Args)]
pub(super) struct RecheckArgs {
    /// Path to a saved `cargo fallow mutation --format json` report.
    #[arg(long, value_name = "PATH")]
    from_report: PathBuf,
    /// Recheck only these mutant IDs (16 hex digits, repeatable). Omit to recheck all open mutants.
    #[arg(long = "id", value_name = "ID", value_parser = mutant_id_arg)]
    ids: Vec<String>,
    /// Apply a JSON verdict document before selecting open mutants and after merging.
    #[arg(long, value_name = "PATH")]
    verdicts: Option<PathBuf>,
    /// Atomically write the merged JSON report to this path.
    #[arg(long, value_name = "PATH")]
    write_report: Option<PathBuf>,
    /// A new folder for the copies and the build output.
    #[arg(long, value_name = "PATH")]
    work_dir: Option<PathBuf>,
    /// A dedicated Cargo target folder to reuse dependency builds across runs.
    #[arg(long, value_name = "PATH")]
    target_cache: Option<PathBuf>,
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
    /// Give no mutant a second run.
    #[arg(long)]
    no_retry: bool,
    /// Skip doctests in baselines and mutants.
    #[arg(long)]
    no_doctests: bool,
    /// Run schema operators through rebuilds instead of one schema build.
    #[arg(long)]
    no_schema: bool,
    /// Run every test for every mutant without coverage selection.
    #[arg(long)]
    no_selection: bool,
    /// Do not read or write the coverage map.
    #[arg(long)]
    no_cache: bool,
    /// Keep the temporary work folder after the run.
    #[arg(long)]
    keep_work_dir: bool,
    /// Run surviving package mutants against workspace-wide tests.
    #[arg(long)]
    test_workspace: bool,
    /// Exit 1 when a mutant times out.
    #[arg(long)]
    fail_on_timeout: bool,
    /// Exit 1 when no test executes a mutant.
    #[arg(long)]
    fail_on_no_coverage: bool,
}

#[derive(Debug, Args)]
pub(super) struct CompareArgs {
    /// Path to the head mutation JSON report. Pass the base report with `--base <PATH>`.
    #[arg(long, value_name = "PATH")]
    head: PathBuf,
    /// Apply a JSON verdict document to both reports before comparing.
    #[arg(long, value_name = "PATH")]
    verdicts: Option<PathBuf>,
    /// Enforce the regression gate even when `--no-findings-gate` is passed.
    #[arg(long)]
    fail_on_regression: bool,
    /// Fail the regression gate when `head_score - base_score` falls below this value.
    #[arg(long, value_name = "DELTA", allow_hyphen_values = true, value_parser = parse_finite_f64)]
    min_score_delta: Option<f64>,
}

fn parse_positive_usize(value: &str) -> Result<usize, String> {
    let parsed: usize = value
        .parse()
        .map_err(|_| format!("`{value}` is not a positive integer"))?;
    if parsed >= 1 {
        Ok(parsed)
    } else {
        Err("`--limit` must be at least 1".to_owned())
    }
}

fn parse_finite_f64(value: &str) -> Result<f64, String> {
    let parsed: f64 = value
        .parse()
        .map_err(|_| format!("`{value}` is not a number"))?;
    if parsed.is_finite() {
        Ok(parsed)
    } else {
        Err(format!("`{value}` must be a finite number"))
    }
}

fn build_subcommand(
    subcommand: MutationSubcommand,
    resolved: ResolvedGlobal,
) -> Result<Parsed, CliError> {
    match subcommand {
        MutationSubcommand::Tasks(args) => build_tasks(args, &resolved),
        MutationSubcommand::Recheck(args) => build_recheck(*args, resolved),
        MutationSubcommand::Compare(args) => build_compare(args, resolved),
    }
}

fn reject_offline_report_globals(
    command: &str,
    global: &GlobalArgs,
    allow_base: bool,
) -> Result<(), CliError> {
    if global.baseline.is_some()
        || global.save_baseline.is_some()
        || global.no_baseline
        || global.fail_on_stale_baseline
        || global.explain
        || global.manifest_path.is_some()
        || !global.packages.is_empty()
        || global.locked
        || global.offline
        || global.frozen
        || (!allow_base && global.changed_since.is_some())
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{command}` does not accept workspace, baseline, package, or cargo flags"),
        )
        .with_help("Remove the unsupported flag and pass only report-level flags."));
    }
    Ok(())
}

fn build_tasks(args: TasksArgs, resolved: &ResolvedGlobal) -> Result<Parsed, CliError> {
    reject_offline_report_globals("mutation tasks", &resolved.global, false)?;
    require_human_or_json(resolved.format, "mutation tasks")?;
    Ok(Parsed::MutationTasks(crate::mutation::tasks::Options {
        from_report: args.from_report,
        verdicts: args.verdicts,
        limit: args.limit,
        files: args.files,
        include_no_coverage: args.include_no_coverage,
        format: resolved.format,
    }))
}

fn build_recheck(args: RecheckArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    let ResolvedGlobal {
        global,
        format,
        quiet,
        gate_policy,
        cargo_flags,
        ..
    } = resolved;
    if global.baseline.is_some()
        || global.save_baseline.is_some()
        || global.no_baseline
        || global.fail_on_stale_baseline
        || global.explain
        || global.changed_since.is_some()
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`mutation recheck` does not take `--baseline`, `--save-baseline`, `--no-baseline`, `--fail-on-stale-baseline`, `--explain`, or `--changed-since` (`--base`)",
        )
        .with_help("Remove the unsupported flag."));
    }
    if global.packages.len() > 1 {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`mutation recheck` takes at most one `--package` (`-p`) value",
        )
        .with_help("Run `cargo fallow mutation recheck -p <PACKAGE>` for one package at a time."));
    }
    require_human_or_json(format, "mutation recheck")?;
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let gates = GateFlags {
        survivors: gate_policy.enforces_findings(),
        timeout: args.fail_on_timeout,
        no_coverage: args.fail_on_no_coverage,
        allowed_no_coverage: Vec::new(),
        report_only: !gate_policy.enforces_explicit(),
    };
    let run = crate::mutation::run::Options {
        manifest_path: global.manifest_path,
        cargo_flags,
        package: global.packages.into_iter().next(),
        work_dir: args.work_dir,
        target_cache: args.target_cache,
        tier: TierChoice::All,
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
        time_budget: None,
        max_mutants: None,
        retry: !args.no_retry,
        kill_matrix: false,
        keep: Vec::new(),
        weight: None,
        from_report: None,
        doctests: !args.no_doctests,
        no_schema: args.no_schema,
        selection: !args.no_selection,
        cache: !args.no_cache,
        no_run: false,
        keep_work_dir: args.keep_work_dir,
        test_workspace: args.test_workspace,
        files: Vec::new(),
        exclude: Vec::new(),
        only_ids: Vec::new(),
        verdicts: None,
        in_diff: None,
        gates,
        inspect: None,
        no_build: false,
        list: false,
        show_skipped: false,
        typecheck: None,
        format,
        quiet,
    };
    Ok(Parsed::MutationRecheck(Box::new(
        crate::mutation::recheck::Options {
            from_report: args.from_report,
            ids: args.ids,
            verdicts: args.verdicts,
            write_reports: args.write_report.into_iter().collect(),
            run,
        },
    )))
}

fn build_compare(args: CompareArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    let ResolvedGlobal {
        global,
        format,
        gate_policy,
        ..
    } = resolved;
    reject_offline_report_globals("mutation compare", &global, true)?;
    require_human_or_json(format, "mutation compare")?;
    let Some(base) = global.changed_since else {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`cargo fallow mutation compare` requires `--base <PATH>`",
        )
        .with_help(
            "Pass `--base <BASE_REPORT.json> --head <HEAD_REPORT.json>` to compare two reports.",
        ));
    };
    let enforced = if !gate_policy.enforces_explicit() {
        false
    } else if args.fail_on_regression {
        true
    } else {
        gate_policy.enforces_findings()
    };
    Ok(Parsed::MutationCompare(crate::mutation::compare::Options {
        base: PathBuf::from(base),
        head: args.head,
        verdicts: args.verdicts,
        min_score_delta: args.min_score_delta,
        enforced,
        format,
    }))
}

#[derive(Debug, Args)]
pub(super) struct GateArgs {
    /// Exit 1 when a mutant times out: the tests did not finish in the time limit.
    #[arg(long, conflicts_with_all = ["inspect", "list", "from_report"])]
    fail_on_timeout: bool,
    /// Exit 1 when no test executes a mutant, unless `--allow-no-coverage` names it.
    #[arg(long, conflicts_with_all = ["inspect", "list", "from_report"])]
    fail_on_no_coverage: bool,
    /// With `--fail-on-no-coverage`: do not count the mutant with this id. The mutant
    /// keeps the status `no_coverage`, and it runs when a test executes it. The flag
    /// can repeat. An id that names no mutant of the run changes nothing.
    #[arg(
        long,
        value_name = "ID",
        requires = "fail_on_no_coverage",
        conflicts_with_all = ["inspect", "list", "from_report"],
        value_parser = mutant_id_arg
    )]
    allow_no_coverage: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct DepthArgs {
    /// With `--list`: also list the mutants that a run leaves out, because the
    /// syntax proves that they cannot change a result.
    #[arg(long, requires = "list")]
    pub(super) skipped: bool,
    /// Compile schema mutants alone with `cargo check`. A mutant that fails gets the
    /// status `compile_error` and leaves the score. `survivors` checks each survivor
    /// after its tests, and `all` checks each mutant that a test executes before its
    /// tests.
    #[arg(
        long,
        value_name = "MODE",
        value_enum,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "survivors",
        conflicts_with_all = ["inspect", "list", "from_report", "no_run"]
    )]
    pub(super) typecheck: Option<TypecheckMode>,
}

impl GateArgs {
    /// The gate flags of a run. `--no-findings-gate` relaxes only the survivor gate,
    /// because the other gates are explicit. `--report-only` enforces no gate.
    pub(super) fn flags(self, policy: GatePolicy) -> GateFlags {
        GateFlags {
            survivors: policy.enforces_findings(),
            timeout: self.fail_on_timeout,
            no_coverage: self.fail_on_no_coverage,
            allowed_no_coverage: self.allow_no_coverage,
            report_only: !policy.enforces_explicit(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use fallow_report_protocol::exit_code::EXIT_INVALID_INPUT;

    use super::super::{Parsed, parse};
    use super::GateFlags;

    const ID: &str = "0123456789abcdef";

    fn run(flags: &[&str]) -> Parsed {
        let args = [&["cargo-fallow", "mutation"], flags].concat();
        parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    fn gates(flags: &[&str]) -> GateFlags {
        let Parsed::Mutation(options) = run(flags) else {
            panic!("valid arguments: {flags:?}");
        };
        options.gates
    }

    #[test]
    fn the_explicit_gates_stay_enforced_until_report_only() {
        let both = ["--fail-on-timeout", "--fail-on-no-coverage"];
        for (policy, survivors, report_only) in [
            (&[][..], true, false),
            (&["--no-findings-gate"], false, false),
            (&["--report-only"], false, true),
        ] {
            let flags = gates(&[&both[..], policy].concat());
            assert!(flags.timeout && flags.no_coverage, "{policy:?}");
            assert_eq!(flags.survivors, survivors, "{policy:?}");
            assert_eq!(flags.report_only, report_only, "{policy:?}");
        }
    }

    #[test]
    fn a_gate_flag_needs_a_run_and_an_allowed_id_needs_its_gate() {
        for flag in [
            &["--fail-on-timeout"][..],
            &["--fail-on-no-coverage"],
            &["--allow-no-coverage", ID],
        ] {
            for mode in [
                &["--list"][..],
                &["--inspect", ID],
                &["--from-report", "r.json"],
            ] {
                let args = [flag, mode].concat();
                assert!(
                    matches!(run(&args), Parsed::Exit(EXIT_INVALID_INPUT)),
                    "{args:?}"
                );
            }
        }
        for args in [
            &["--allow-no-coverage", ID][..],
            &["--fail-on-no-coverage", "--allow-no-coverage", "0123"],
        ] {
            assert!(
                matches!(run(args), Parsed::Exit(EXIT_INVALID_INPUT)),
                "{args:?}"
            );
        }
        let upper = ID.to_ascii_uppercase();
        let flags = gates(&["--fail-on-no-coverage", "--allow-no-coverage", &upper]);
        assert_eq!(flags.allowed_no_coverage, [ID]);
    }
}
