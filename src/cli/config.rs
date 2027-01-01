//! Arguments of `cargo fallow config`.

use clap::Subcommand;

use super::{CliError, GlobalArgs, Parsed, ResolvedGlobal, require_human_or_json};
use crate::config_cmd::{Action, BaselinePruneOptions, Options};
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
