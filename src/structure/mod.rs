//! The structure checks: crate and module boundaries, file and function size,
//! complexity per function, and duplicated code.
//!
//! Each check is a subcommand with its own report. The four reports share the
//! envelope in [`report`] and the configuration root
//! `[workspace.metadata.fallow]` in [`config`]. [`source`] walks the module
//! tree once and parses each file once through the bounded parse.

pub mod boundaries;
pub mod complexity;
pub mod config;
pub mod crap;
pub mod dupes;
pub mod git;
pub mod report;
pub mod size;
pub mod source;

use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::format::Format;

/// The structure subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check the crate, module, source, item, re-export and cfg rules in
    /// `[workspace.metadata.fallow.boundaries]`.
    Boundaries(BoundariesArgs),
    /// Report large files and functions. With `--base` or `--staged`, also report
    /// a file over the line limit that grew.
    Size(SizeArgs),
    /// Report functions over the cyclomatic or the cognitive complexity limit.
    Complexity(ComplexityArgs),
    /// Find duplicated code in the normalized token streams of the workspace.
    Dupes(DupesArgs),
    /// Report the public API changes of the published libraries between the
    /// merge base of a ref and HEAD: added, removed and changed items, and
    /// crate and feature changes.
    Api(crate::api::ApiArgs),
}

/// The flags that each structure subcommand has.
#[derive(Debug, Clone, Args)]
pub struct CommonArgs {
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,
    /// The output format.
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
    /// Hide the progress lines on stderr. Warnings stay, and the report on stdout does not change.
    #[arg(long)]
    pub quiet: bool,
    #[command(flatten)]
    pub scope: crate::scope::ScopeArgs,
    #[command(flatten)]
    pub cargo: crate::workspace::CargoArgs,
}

/// The flags of `boundaries`.
#[derive(Debug, Clone, Args)]
pub struct BoundariesArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Exit 1 when a rule finds a violation.
    #[arg(
        long,
        visible_alias = "fail-on-issues",
        overrides_with = "fail_on_violations"
    )]
    pub fail_on_violations: bool,
}

/// The flags of `size`.
#[derive(Debug, Clone, Args)]
pub struct SizeArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Compare each `.rs` file that HEAD changes with its version at the merge
    /// base of HEAD and this ref.
    #[arg(long, value_name = "REF", conflicts_with = "staged")]
    pub base: Option<String>,
    /// Compare each staged `.rs` file with its version in HEAD.
    #[arg(long)]
    pub staged: bool,
    /// Exit 1 when a file over the line limit grew, or a new file is over it.
    /// This flag needs `--base` or `--staged`.
    #[arg(long)]
    pub fail_on_growth: bool,
    /// Exit 1 when the growth gate fails. Without `--base` or `--staged` the run
    /// has no growth gate, so this flag changes nothing.
    #[arg(long)]
    pub fail_on_issues: bool,
}

/// The flags of `complexity`.
#[derive(Debug, Clone, Args)]
pub struct ComplexityArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// The cyclomatic limit. A function over it is a finding. The default
    /// comes from the config, else 20.
    #[arg(long, value_name = "N")]
    pub max_cyclomatic: Option<u32>,
    /// The cognitive limit. A function over it is a finding. The default comes
    /// from the config, else 15.
    #[arg(long, value_name = "N")]
    pub max_cognitive: Option<u32>,
    /// Exit 1 when a function is over a limit.
    #[arg(
        long,
        visible_alias = "fail-on-issues",
        overrides_with = "fail_on_complexity"
    )]
    pub fail_on_complexity: bool,
    #[command(flatten)]
    pub coverage: crap::CoverageArgs,
}

/// The flags of `dupes`.
#[derive(Debug, Clone, Args)]
pub struct DupesArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// The normalization mode. The default comes from the config, else `mild`.
    #[arg(long, value_enum)]
    pub mode: Option<dupes::Mode>,
    /// The smallest clone, in tokens. The default comes from the config, else 50.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub min_tokens: Option<u32>,
    /// The smallest clone, in lines. The default comes from the config, else 5.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub min_lines: Option<u32>,
    /// Exit 1 when the duplicated lines are more than this percentage of all
    /// lines.
    #[arg(long, value_name = "PERCENT", value_parser = parse_threshold)]
    pub threshold: Option<f64>,
    /// Exit 1 when the run finds a clone group.
    #[arg(
        long,
        visible_alias = "fail-on-issues",
        overrides_with = "fail_on_clones"
    )]
    pub fail_on_clones: bool,
    /// Leave out test code: test targets, test modules and
    /// items with a test attribute. The default comes from the config.
    #[arg(long, overrides_with = "no_production")]
    pub production: bool,
    /// Keep test code, also when the config sets `production = true`.
    #[arg(long, overrides_with = "production")]
    pub no_production: bool,
    /// Show the instances of one clone group instead of the report. Give the
    /// fingerprint of the group, for example `dup:1a2b3c4d`. The trace ignores
    /// the baseline, `--changed-since` and `--fail-on-issues`.
    #[arg(long, value_name = "FINGERPRINT")]
    pub trace: Option<String>,
}

/// Parses a `--threshold` percentage: a finite number of 0 or more.
fn parse_threshold(value: &str) -> Result<f64, String> {
    let parsed: f64 = value
        .parse()
        .map_err(|_| format!("`{value}` is not a number"))?;
    if parsed.is_finite() && parsed >= 0.0 {
        Ok(parsed)
    } else {
        Err(format!("`{value}` must be a finite number of 0 or more"))
    }
}

impl Command {
    /// The output format of the subcommand.
    pub const fn format(&self) -> Format {
        self.common().format
    }

    const fn common(&self) -> &CommonArgs {
        match self {
            Self::Boundaries(args) => &args.common,
            Self::Size(args) => &args.common,
            Self::Complexity(args) => &args.common,
            Self::Dupes(args) => &args.common,
            Self::Api(args) => &args.common,
        }
    }
}
