//! Output options at the command boundary.

use std::path::{Path, PathBuf};

use clap::ArgMatches;
use clap::parser::ValueSource;

use super::{CliError, Format, Output, Parsed};
use crate::audit::{Options, View};
use crate::fsio::resolve;
use crate::render::output::invalid;
use crate::workspace::Outputs;

pub(super) fn format_was_explicit(matches: &ArgMatches) -> bool {
    let mut current = matches;
    while let Some((_, sub)) = current.subcommand() {
        current = sub;
    }
    current.value_source("format") == Some(ValueSource::CommandLine)
        || matches.value_source("format") == Some(ValueSource::CommandLine)
}

pub(super) fn validate(
    parsed: Parsed,
    output: &Output,
    matches: &ArgMatches,
) -> Result<Parsed, CliError> {
    if let Parsed::Report {
        from,
        mutation_report,
        format,
    } = &parsed
    {
        validate_report(from, mutation_report.as_deref(), *format, output, matches)?;
        return Ok(parsed);
    }
    let format = match &parsed {
        Parsed::Viz { .. } => {
            check_viz(output, matches)?;
            Format::Human
        }
        Parsed::SimilarCode(_) => {
            return super::similar_code::validate(output, matches).map(|()| parsed);
        }
        Parsed::SimilarCodeInspect(_) => {
            return super::similar_code::validate_inspect(output, matches).map(|()| parsed);
        }
        Parsed::Run(options) | Parsed::DeadCodePrecise(options) => options.format,
        Parsed::Architecture { format, .. }
        | Parsed::Duplication {
            format,
            trace: None,
            ..
        } => *format,
        Parsed::Api(options) => options.format,
        Parsed::Audit(options) => audit_format(options, output)?,
        Parsed::Security { options, .. } | Parsed::Flags(options, _) => options.format,
        Parsed::Mutation(options) if options.inspect.is_none() && options.from_report.is_none() => {
            options.format
        }
        Parsed::MutationRecheck(options) => {
            validate_recheck_output(output)?;
            options.run.format
        }
        Parsed::Session(session) if output == &Output::default() => {
            super::session::validate(session, matches)?;
            return Ok(parsed);
        }
        _ if output == &Output::default() => return Ok(parsed),
        _ => {
            return Err(invalid(
                "These output options require an analysis command or `report`",
            ));
        }
    };
    validate_summary_conflicts(output, matches)?;
    output.validate(format, &input_paths(&parsed, matches))?;
    Ok(parsed)
}

fn validate_report(
    from: &Path,
    mutation_report: Option<&Path>,
    format: Format,
    output: &Output,
    matches: &ArgMatches,
) -> Result<(), CliError> {
    check_flags(matches, &["from", "mutation_report", "Report"])?;
    if output.summary {
        return Err(invalid("`--summary` requires an analysis command"));
    }
    if format == Format::Badge {
        return Err(invalid("Use bare `cargo fallow` for the badge"));
    }
    if mutation_report.is_some() && !format.accepts_mutation() {
        return Err(invalid(
            "`--mutation-report` requires a PR comment, a review or `github-summary`",
        ));
    }
    let mut inputs = vec![from];
    inputs.extend(mutation_report);
    output.validate(format, &inputs)
}

fn validate_recheck_output(output: &Output) -> Result<(), CliError> {
    if output.primary_file.is_some() || output.sarif_file.is_some() || output.summary || output.lean
    {
        return Err(invalid(
            "`mutation recheck` supports only `--write-report` and `--json-file` output options",
        ));
    }
    Ok(())
}

fn validate_summary_conflicts(output: &Output, matches: &ArgMatches) -> Result<(), CliError> {
    if !output.summary {
        return Ok(());
    }
    if matches.get_one::<PathBuf>("save_baseline").is_some() {
        return Err(invalid("`--summary` cannot be used with `--save-baseline`"));
    }
    if matches.get_flag("explain") {
        return Err(invalid("`--summary` cannot be used with `--explain`"));
    }
    Ok(())
}

/// The files that the command writes. The read of the workspace checks them.
pub(super) fn written_files(parsed: &Parsed, output: &Output, matches: &ArgMatches) -> Outputs {
    let path = |id: &str| matches.get_one::<PathBuf>(id).cloned();
    let mut files: Vec<PathBuf> = output.files().map(Path::to_path_buf).collect();
    let mut inputs = Vec::from_iter(path("baseline"));
    if let Parsed::Run(options) | Parsed::DeadCodePrecise(options) = parsed {
        let snapshot = options.health.save_snapshot.as_deref();
        let snapshot = snapshot.filter(|path| !path.is_empty()).map(Path::new);
        // The snapshot can replace the file of `--trend-from`: the run reads the
        // old snapshot first.
        let trend = options.health.trend_from.as_deref();
        let replaced = |old: &Path| snapshot.is_some_and(|new| resolve(new) == resolve(old));
        inputs.extend(trend.filter(|old| !replaced(old)).map(Path::to_path_buf));
        files.extend(snapshot.map(Path::to_path_buf));
        inputs.extend(options.coverage.path.clone());
    }
    if let Parsed::Tests(crate::affected::Action::Map(options)) = parsed {
        files.extend(options.out.clone());
    }
    if let Parsed::Mutation(options) = parsed {
        inputs.extend(options.verdicts.clone());
    }
    if let Parsed::MutationRecheck(options) = parsed {
        files.extend(options.write_reports.clone());
        inputs.extend(options.verdicts.clone());
    }
    Outputs {
        files,
        baseline: path("save_baseline"),
        inputs,
    }
}

/// The files that an analysis reads. An output file must not replace one of them.
fn input_paths<'a>(parsed: &'a Parsed, matches: &'a ArgMatches) -> Vec<&'a Path> {
    let mut inputs: Vec<&Path> = ["manifest_path", "baseline", "save_baseline"]
        .into_iter()
        .filter_map(|id| matches.get_one::<PathBuf>(id).map(PathBuf::as_path))
        .collect();
    if let Parsed::Run(options) | Parsed::DeadCodePrecise(options) = parsed {
        inputs.extend(options.coverage.path.as_deref());
        inputs.extend(options.health.trend_from.as_deref());
        if let Some(path) = &options.health.save_snapshot {
            inputs.push(Path::new(path));
        }
    }
    inputs
}

fn check_viz(output: &Output, matches: &ArgMatches) -> Result<(), CliError> {
    check_flags(matches, &["manifest_path", "offline", "locked", "frozen"])?;
    if output.summary {
        return Err(invalid("`--summary` requires an analysis command"));
    }
    if output.json_file.is_some()
        || output.sarif_file.is_some()
        || matches.get_one::<Format>("format") != Some(&Format::Human)
    {
        return Err(invalid(
            "`viz` writes HTML only. Use `--output-file` for a file.",
        ));
    }
    Ok(())
}

fn audit_format(options: &Options, output: &Output) -> Result<Format, CliError> {
    if output.lean {
        return Err(invalid("`audit` has no `--lean` output"));
    }
    if output.summary && options.view != View::Verdict {
        return Err(invalid(
            "`--summary` cannot be used with `--brief` or `--decisions`",
        ));
    }
    if output.sarif_file.is_some() && options.view != View::Verdict {
        return Err(invalid(
            "`--brief` and `--decisions` have no SARIF output for `--sarif-file`",
        ));
    }
    Ok(options.format)
}

pub(super) fn check_flags(matches: &ArgMatches, extra: &[&str]) -> Result<(), CliError> {
    for args in [Some(matches), matches.subcommand().map(|(_, m)| m)]
        .into_iter()
        .flatten()
    {
        for id in args.ids() {
            if args.value_source(id.as_str()) == Some(ValueSource::CommandLine)
                && !matches!(
                    id.as_str(),
                    "format"
                        | "quiet"
                        | "primary_file"
                        | "sarif_file"
                        | "json_file"
                        | "pretty"
                        | "lean"
                        | "summary"
                        | "Output"
                        | "GlobalArgs"
                        | "Cli"
                )
                && !extra.contains(&id.as_str())
            {
                return Err(invalid(format!(
                    "This command does not accept `--{}`",
                    id.as_str().replace('_', "-")
                )));
            }
        }
    }
    Ok(())
}
