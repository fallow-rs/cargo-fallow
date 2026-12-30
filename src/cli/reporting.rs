//! Output options at the command boundary.

use std::path::{Path, PathBuf};

use clap::ArgMatches;
use clap::parser::ValueSource;

use super::{CliError, Format, Output, Parsed};
use crate::audit::{Options, View};
use crate::render::output::invalid;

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
    let format = match &parsed {
        Parsed::Report {
            from,
            mutation_report,
            format,
        } => {
            check_flags(matches, &["from", "mutation_report", "Report"])?;
            if *format == Format::Badge {
                return Err(invalid("Use bare `cargo fallow` for the badge"));
            }
            if mutation_report.is_some() && !format.accepts_mutation() {
                return Err(invalid(
                    "`--mutation-report` requires a PR comment, a review or `github-summary`",
                ));
            }
            let mut inputs = vec![from.as_path()];
            inputs.extend(mutation_report.as_deref());
            output.validate(*format, &inputs)?;
            return Ok(parsed);
        }
        Parsed::Viz { .. } => {
            check_viz(output, matches)?;
            Format::Human
        }
        Parsed::SimilarCode(_) => {
            return super::similar_code::validate(output, matches).map(|()| parsed);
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
        Parsed::Security { options, .. } | Parsed::Flags(options) => options.format,
        Parsed::Mutation(options) if options.inspect.is_none() && options.from_report.is_none() => {
            options.format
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
    output.validate(format, &input_paths(&parsed, matches))?;
    Ok(parsed)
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
