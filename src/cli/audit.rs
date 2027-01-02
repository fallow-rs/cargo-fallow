//! The arguments of `audit`.

use clap::Args;

use super::{CliError, ErrorCode, Parsed, ResolvedGlobal, parse_analyses};
use crate::audit::report::WorsenedPolicy;
use crate::audit::weakening::WeakeningKind;
use crate::audit::{Gate, Options, View, brief};
use crate::format::Format;
use crate::runner::AnalysisKind;

#[derive(Debug, Args)]
pub(super) struct AuditArgs {
    /// The findings that count for the verdict.
    #[arg(long, value_enum, default_value_t = Gate::NewOnly, value_name = "GATE")]
    gate: Gate,
    /// Print a review brief and exit 0: the size of the change, the review
    /// order, the affected files, the API and dependency changes, and the
    /// decisions.
    #[arg(long)]
    brief: bool,
    /// Print only the structural decisions of the change, and exit 0.
    #[arg(long, conflicts_with = "brief")]
    decisions: bool,
    /// The most decisions of `--brief` and `--decisions`, from 3 to 5.
    #[arg(
        long,
        value_name = "N",
        default_value_t = brief::DEFAULT_DECISIONS,
        value_parser = clap::value_parser!(u8).range(3..=5)
    )]
    max_decisions: u8,
    /// Run only these analyses (comma-separated, repeatable). `dead-code` also
    /// selects `architecture`.
    ///
    /// Values: `dead-code`, `architecture`, `duplication`, `health`.
    #[arg(
        long,
        value_name = "LIST",
        value_delimiter = ',',
        conflicts_with = "skip_analyses"
    )]
    only_analyses: Vec<String>,
    /// Skip these analyses (comma-separated, repeatable). `dead-code` also
    /// skips `architecture`.
    ///
    /// Values: `dead-code`, `architecture`, `duplication`, `health`.
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    skip_analyses: Vec<String>,
    /// Bypass the base-commit cache for this run.
    #[arg(long)]
    no_cache: bool,
    /// Fail when weakening signals are detected (comma-separated, repeatable).
    /// Bare `--fail-on-weakening` enables all kinds.
    ///
    /// Values: `all`, `test-weakened`, `threshold-lowered`, `suppression-added`,
    /// `policy-relaxed`, `security-check-removed`.
    #[arg(
        long,
        value_enum,
        value_name = "KINDS",
        value_delimiter = ',',
        num_args = 0..=1,
        default_missing_value = "all",
        require_equals = false
    )]
    fail_on_weakening: Vec<WeakeningKind>,
    /// Policy for inherited findings whose measured metric became worse.
    ///
    /// Values: `warn`, `error`, `off`.
    #[arg(
        long,
        value_enum,
        default_value_t = WorsenedPolicy::Warn,
        value_name = "POLICY"
    )]
    worsened: WorsenedPolicy,
    /// Audit the staged git index instead of the working tree. Defaults to
    /// comparing against `HEAD` when `--base` is omitted.
    #[arg(long)]
    staged: bool,
}

fn invalid(message: impl Into<String>, help: &str) -> CliError {
    CliError::new(ErrorCode::InvalidArgument, message.into()).with_help(help)
}

/// The analyses of a flag, with `architecture` next to `dead-code`.
fn coupled(flag: &str, values: &[String]) -> Result<Vec<AnalysisKind>, CliError> {
    let mut analyses = parse_analyses(flag, values)?;
    if analyses.contains(&AnalysisKind::TestIntegrity) {
        return Err(invalid(
            format!("{flag}: `audit` does not run `test-integrity`"),
            "Valid analyses: dead-code, architecture, duplication, health.",
        ));
    }
    if analyses.contains(&AnalysisKind::DeadCode) {
        analyses.push(AnalysisKind::Architecture);
    }
    Ok(analyses)
}

/// The format of `--brief` and `--decisions`.
fn brief_format(args: &AuditArgs, format: Format, explicit: bool) -> Result<Format, CliError> {
    if args.gate == Gate::All {
        return Err(invalid(
            "`--brief` and `--decisions` compare with the base commit, and `--gate all` does not",
            "Remove `--gate all`.",
        ));
    }
    // `--ci` alone selects SARIF, which has no form for a brief.
    let format = if explicit { format } else { Format::Human };
    if matches!(format, Format::Human | Format::Json | Format::Markdown) {
        Ok(format)
    } else {
        Err(invalid(
            "`--brief` and `--decisions` have only human, JSON and markdown output",
            "Use `--format human`, `--format json` or `--format markdown`.",
        ))
    }
}

pub(super) fn build(
    args: &AuditArgs,
    resolved: ResolvedGlobal,
    explicit_format: bool,
) -> Result<Parsed, CliError> {
    let ResolvedGlobal {
        global,
        format,
        quiet,
        gate_policy,
        cargo_flags,
        scope,
    } = resolved;
    if scope.baseline.is_some() || scope.save_baseline.is_some() || scope.fail_on_stale_baseline {
        return Err(invalid(
            "`audit` does not take `--baseline`, `--save-baseline` or `--fail-on-stale-baseline`",
            "`--base` names the commit to compare with. `audit` reads the `baseline` key of `[workspace.metadata.fallow]`.",
        ));
    }
    if !args.fail_on_weakening.is_empty() && args.gate == Gate::All {
        return Err(invalid(
            "`--fail-on-weakening` compares with the base commit, and `--gate all` does not",
            "Remove `--gate all` or `--fail-on-weakening`.",
        ));
    }
    let only = coupled("--only-analyses", &args.only_analyses)?;
    let skip = coupled("--skip-analyses", &args.skip_analyses)?;
    let max = usize::from(args.max_decisions);
    let view = if args.brief {
        View::Brief(max)
    } else if args.decisions {
        View::Decisions(max)
    } else {
        View::Verdict
    };
    let format = if view == View::Verdict {
        format
    } else {
        if !(only.is_empty() && skip.is_empty()) {
            return Err(invalid(
                "`--brief` and `--decisions` choose their own analyses",
                "Remove `--only-analyses` and `--skip-analyses`.",
            ));
        }
        brief_format(args, format, explicit_format)?
    };
    let analyses: Vec<AnalysisKind> = Options::ANALYSES
        .into_iter()
        .filter(|kind| (only.is_empty() || only.contains(kind)) && !skip.contains(kind))
        .filter(|kind| !matches!(view, View::Decisions(_)) || *kind == AnalysisKind::Architecture)
        .collect();
    if analyses.is_empty() {
        return Err(invalid(
            "`--skip-analyses` leaves no analysis to run",
            "Remove a value from `--skip-analyses`. `dead-code` also skips `architecture`.",
        ));
    }
    let production = global.production_override();
    Ok(Parsed::Audit(Box::new(Options {
        manifest_path: global.manifest_path,
        format,
        quiet,
        cargo_flags,
        base: scope.changed_since.clone(),
        packages: scope.packages,
        no_baseline: scope.no_baseline,
        explain: scope.explain,
        gate: args.gate,
        gate_policy,
        fail_on_findings: global.fail_on_findings || global.ci,
        fail_on_parse_error: global.fail_on_parse_error,
        analyses,
        production,
        no_cache: args.no_cache,
        fail_on_weakening: args.fail_on_weakening.clone(),
        worsened: args.worsened,
        staged: args.staged,
        view,
    })))
}
