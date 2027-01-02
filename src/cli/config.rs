//! Arguments of `cargo fallow config`.

use clap::Subcommand;

use super::{CliError, GlobalArgs, Parsed, ResolvedGlobal, require_human_or_json};
use crate::config_cmd::{Action, BaselinePruneOptions, CacheAction, Options};
use crate::error::ErrorCode;

#[derive(Debug, Clone, Subcommand)]
pub(super) enum ConfigCommand {
    /// Show `[workspace.metadata.fallow]` and optional effective rule severities.
    Show {
        /// Include effective severities for every rule and resolved defaults.
        #[arg(long)]
        resolved: bool,
    },
    /// Manage baseline files.
    #[command(subcommand)]
    Baselines(BaselinesCommand),
    /// Inspect, prune, or clear the audit base-commit cache.
    #[command(subcommand)]
    Cache(CacheCommand),
}

#[derive(Debug, Clone, Subcommand)]
pub(super) enum CacheCommand {
    /// Show audit cache status without modifying files.
    Status,
    /// Remove corrupt, stale, expired, or excess audit cache entries.
    Prune {
        /// Preview cache entries that would be removed without deleting files.
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Delete the selected cache entries from disk.
        #[arg(long, conflicts_with = "dry_run")]
        yes: bool,
        /// Maximum number of valid cache entries to retain (default: 16).
        #[arg(long, value_name = "N")]
        max_entries: Option<usize>,
        /// Remove cache entries older than this many days.
        #[arg(long, value_name = "DAYS")]
        max_age_days: Option<u64>,
    },
    /// Remove all audit cache files.
    Clear {
        /// Preview cache entries that would be removed without deleting files.
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Delete all audit cache files from disk.
        #[arg(long, conflicts_with = "dry_run")]
        yes: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub(super) enum BaselinesCommand {
    /// Remove stale baseline entries after a full workspace analysis.
    Prune {
        /// Preview stale entries without modifying the baseline file.
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Write the pruned baseline file to disk.
        #[arg(long, conflicts_with = "dry_run")]
        yes: bool,
    },
}

pub(super) fn build(command: &ConfigCommand, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    require_human_or_json(resolved.format, "config")?;
    let action = match command {
        ConfigCommand::Show { resolved: is_res } => {
            validate_show_globals(&resolved.global)?;
            Action::Show { resolved: *is_res }
        }
        ConfigCommand::Baselines(BaselinesCommand::Prune { dry_run, yes }) => {
            validate_prune_globals(&resolved.global)?;
            Action::BaselinesPrune(BaselinePruneOptions {
                baseline: resolved.global.baseline,
                dry_run: *dry_run,
                yes: *yes,
            })
        }
        ConfigCommand::Cache(cache_cmd) => {
            validate_cache_globals(&resolved.global)?;
            let cache_action = match cache_cmd {
                CacheCommand::Status => CacheAction::Status,
                CacheCommand::Prune {
                    dry_run,
                    yes,
                    max_entries,
                    max_age_days,
                } => CacheAction::Prune {
                    dry_run: *dry_run,
                    yes: *yes,
                    max_entries: *max_entries,
                    max_age_days: *max_age_days,
                },
                CacheCommand::Clear { dry_run, yes } => CacheAction::Clear {
                    dry_run: *dry_run,
                    yes: *yes,
                },
            };
            Action::Cache(cache_action)
        }
    };
    Ok(Parsed::Config(Options {
        manifest_path: resolved.global.manifest_path,
        format: resolved.format,
        quiet: resolved.quiet,
        cargo_flags: resolved.cargo_flags,
        action,
    }))
}

fn validate_show_globals(global: &GlobalArgs) -> Result<(), CliError> {
    if global.changed_since.is_some()
        || !global.packages.is_empty()
        || global.baseline.is_some()
        || global.save_baseline.is_some()
        || global.no_baseline
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`config show` does not accept scope or baseline flags",
        )
        .with_help("Run `cargo fallow config show [--resolved] [--format json]`."));
    }
    Ok(())
}

fn validate_cache_globals(global: &GlobalArgs) -> Result<(), CliError> {
    if global.changed_since.is_some()
        || !global.packages.is_empty()
        || global.baseline.is_some()
        || global.save_baseline.is_some()
        || global.no_baseline
        || global.production
        || global.no_production
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`config cache` does not accept scope, production, or baseline flags",
        )
        .with_help(
            "Run `cargo fallow config cache <status|prune|clear> [--format json]` without narrowing flags.",
        ));
    }
    Ok(())
}

fn validate_prune_globals(global: &GlobalArgs) -> Result<(), CliError> {
    let refused = if global.changed_since.is_some() {
        Some("--changed-since / --base")
    } else if !global.packages.is_empty() {
        Some("--package")
    } else if global.no_baseline {
        Some("--no-baseline")
    } else if global.save_baseline.is_some() {
        Some("--save-baseline")
    } else if global.production {
        Some("--production")
    } else if global.no_production {
        Some("--no-production")
    } else {
        None
    };
    if let Some(flag) = refused {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "`config baselines prune` does not accept `{flag}`: a narrowed run would remove valid baseline entries"
            ),
        )
        .with_help("Remove the narrowing flag so pruning evaluates the full workspace."));
    }
    Ok(())
}
