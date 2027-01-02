//! The `health` command: its flags and its run.

use clap::Args;

use super::{Parsed, ResolvedGlobal, parse_non_negative_f64, rule_filter_of};
use crate::rules::RuleSurface;
use crate::runner::spec::Limits;
use crate::structure::RuleFilterArgs;
use crate::visibility::config::VisibilityOptions;

/// The flags of `cargo fallow health`.
#[derive(Debug, Args)]
pub(super) struct HealthSubArgs {
    #[command(flatten)]
    rules: RuleFilterArgs,
    /// Maximum cyclomatic complexity threshold (overrides config; default 20).
    #[arg(long, value_name = "N")]
    max_cyclomatic: Option<u32>,
    /// Maximum cognitive complexity threshold (overrides config; default 15).
    #[arg(long, value_name = "N")]
    max_cognitive: Option<u32>,
    /// Maximum CRAP score threshold (overrides config; default 30.0).
    #[arg(long, value_name = "N", value_parser = parse_non_negative_f64)]
    max_crap: Option<f64>,
    /// Maximum physical lines per file for file-growth checks (overrides config; default 2000).
    #[arg(long, value_name = "LINES")]
    max_file_lines: Option<u32>,
    /// Compare staged `.rs` files with HEAD for the file-growth gate.
    #[arg(long)]
    staged: bool,
    #[command(flatten)]
    hotspots: crate::hotspots::HealthArgs,
    #[command(flatten)]
    coverage: crate::structure::crap::CoverageArgs,
    /// Report the source files and the public library functions that no test
    /// runs (`untested-file`, `untested-export`). With `--coverage`, the LCOV
    /// data decides. Without it, the code that the tests can reach decides.
    #[arg(long)]
    coverage_gaps: bool,
}

/// The run of `cargo fallow health`.
pub(super) fn build(args: HealthSubArgs, resolved: ResolvedGlobal) -> Parsed {
    let ResolvedGlobal {
        global,
        format,
        quiet,
        gate_policy,
        cargo_flags,
        scope,
    } = resolved;
    let rule_filter = rule_filter_of(RuleSurface::Health, args.rules);
    Parsed::Run(Box::new(crate::check::Options {
        kind: "health",
        manifest_path: global.manifest_path,
        format,
        quiet,
        only_analyses: Vec::new(),
        skip_analyses: Vec::new(),
        rule_filter,
        gate_policy,
        fail_on_parse_error: global.fail_on_parse_error,
        base: global.changed_since,
        staged: args.staged,
        staged_tree: None,
        cargo_flags,
        scope,
        health: args.hotspots,
        limits: Limits {
            cyclomatic: args.max_cyclomatic,
            cognitive: args.max_cognitive,
            crap: args.max_crap,
            file_lines: args.max_file_lines,
        },
        coverage: args.coverage,
        coverage_gaps: args.coverage_gaps,
        visibility: VisibilityOptions::table_only(),
        production: None,
        preview: false,
    }))
}
