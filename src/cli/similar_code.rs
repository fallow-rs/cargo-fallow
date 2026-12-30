//! The `similar-code` command: its flags and its run.

use clap::{ArgMatches, Args};

use super::reporting::check_flags;
use super::{CliError, Output, Parsed, ResolvedGlobal, require_human_or_json};
use crate::render::output::invalid;
use crate::structure::similar::{DEFAULT_MIN_SCORE, DEFAULT_MIN_TOKENS, DEFAULT_TOP, Options};

/// The flags of `cargo fallow similar-code`.
#[derive(Debug, Args)]
pub(super) struct SimilarCodeArgs {
    /// The smallest score of a pair, from 0 to 1.
    #[arg(long, value_name = "SCORE", default_value_t = DEFAULT_MIN_SCORE, value_parser = parse_score)]
    min_score: f64,
    /// The smallest function body to compare, in tokens.
    #[arg(long, value_name = "N", default_value_t = DEFAULT_MIN_TOKENS, value_parser = clap::value_parser!(u32).range(1..))]
    min_tokens: u32,
    /// Show at most this number of pairs.
    #[arg(long, value_name = "N", default_value_t = DEFAULT_TOP)]
    top: usize,
    /// Show only pairs with functions of two packages.
    #[arg(long)]
    cross_crate: bool,
}

/// The names of the flags that the command accepts.
const FLAGS: [&str; 11] = [
    "manifest_path",
    "offline",
    "locked",
    "frozen",
    "changed_since",
    "packages",
    "min_score",
    "min_tokens",
    "top",
    "cross_crate",
    "SimilarCodeArgs",
];

fn parse_score(value: &str) -> Result<f64, String> {
    match value.parse::<f64>() {
        Ok(score) if (0.0..=1.0).contains(&score) => Ok(score),
        _ => Err(format!("`{value}` must be a number from 0 to 1")),
    }
}

/// The run of `cargo fallow similar-code`.
pub(super) fn build(args: &SimilarCodeArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    require_human_or_json(resolved.format, "similar-code")?;
    Ok(Parsed::SimilarCode(Options {
        manifest_path: resolved.global.manifest_path,
        format: resolved.format,
        quiet: resolved.quiet,
        cargo_flags: resolved.cargo_flags,
        changed_since: resolved.global.changed_since,
        packages: resolved.global.packages,
        min_score: args.min_score,
        min_tokens: args.min_tokens,
        top: args.top,
        cross_crate: args.cross_crate,
    }))
}

/// Checks the shared flags. The search has no findings, so no output flag applies.
pub(super) fn validate(output: &Output, matches: &ArgMatches) -> Result<(), CliError> {
    check_flags(matches, &FLAGS)?;
    if output == &Output::default() {
        Ok(())
    } else {
        Err(invalid("`similar-code` writes only to stdout"))
    }
}
