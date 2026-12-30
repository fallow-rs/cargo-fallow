//! The structure checks: crate and module boundaries, file and function size,
//! complexity per function, and duplicated code.
//!
//! The reports share the envelope in [`report`] and the configuration root
//! `[workspace.metadata.fallow]` in [`config`]. [`source`] walks the module
//! tree once and parses each file once through the bounded parse.

pub mod boundaries;
pub mod cfg;
pub mod complexity;
pub mod config;
pub mod crap;
pub mod dupes;
pub mod git;
pub mod imports;
pub mod report;
pub mod similar;
pub mod size;
pub mod source;
pub mod standalone;
pub mod visit;

use clap::Args;

/// Rule-selection arguments shared by standalone analysis commands.
#[derive(Debug, Clone, Default, Args)]
pub struct RuleFilterArgs {
    /// Report only these rules or groups (comma-separated, repeatable). An
    /// empty list reports nothing.
    #[arg(
        long = "only-rules",
        value_name = "LIST",
        value_delimiter = ',',
        conflicts_with = "skip_rules"
    )]
    pub only_rules: Vec<String>,
    /// Exclude these rules or groups (comma-separated, repeatable).
    #[arg(long = "skip-rules", value_name = "LIST", value_delimiter = ',')]
    pub skip_rules: Vec<String>,
}

/// The flags of `architecture`.
#[derive(Debug, Clone, Args)]
pub struct ArchitectureArgs {
    #[command(flatten)]
    pub rules: RuleFilterArgs,
}

/// The flags of `duplication`.
#[derive(Debug, Clone, Args)]
pub struct DuplicationArgs {
    #[command(flatten)]
    pub rules: RuleFilterArgs,
    #[command(flatten)]
    pub search: CloneArgs,
    /// Fail if duplication exceeds this percentage (0 to 100). Zero permits no
    /// duplication.
    #[arg(long, value_name = "PERCENT", value_parser = parse_threshold)]
    pub threshold: Option<f64>,
    /// Show the instances of one clone group instead of the report. Give the
    /// fingerprint of the group, for example `dup:1a2b3c4d`.
    #[arg(long, value_name = "FINGERPRINT")]
    pub trace: Option<String>,
}

/// Options that select clone groups.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
pub struct CloneArgs {
    /// Match exact tokens (default), consistent local renames (`structural`),
    /// or all identifiers and literals (`loose`).
    #[arg(long, value_name = "MODE")]
    pub mode: Option<String>,
    /// The smallest clone, in tokens. The default comes from the config, else 50.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub min_tokens: Option<u32>,
    /// The smallest clone, in lines. The default comes from the config, else 5.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub min_lines: Option<u32>,
    /// Minimum number of instances before reporting a clone group. The default
    /// comes from the config, else 2.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(2..))]
    pub min_occurrences: Option<u32>,
    /// Report only clone groups with instances in two or more folders.
    #[arg(long)]
    pub skip_local: bool,
    /// Leave `use` and `extern crate` items out of token streams (default).
    #[arg(long, conflicts_with = "no_ignore_imports")]
    pub ignore_imports: bool,
    /// Include `use` and `extern crate` items in token streams.
    #[arg(long, conflicts_with = "ignore_imports")]
    pub no_ignore_imports: bool,
}

/// Parses a `--threshold` percentage: a finite number between 0 and 100.
fn parse_threshold(value: &str) -> Result<f64, String> {
    let parsed: f64 = value
        .parse()
        .map_err(|_| format!("`{value}` is not a number"))?;
    if parsed.is_finite() && (0.0..=100.0).contains(&parsed) {
        Ok(if parsed == 0.0 { 0.0 } else { parsed })
    } else {
        Err(format!(
            "`{value}` must be a finite number between 0 and 100"
        ))
    }
}
