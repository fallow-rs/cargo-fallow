//! Arguments of `cargo fallow project`.

use clap::Subcommand;

use super::{CliError, Parsed, ResolvedGlobal, require_human_or_json};
use crate::project::{Action, Options};

#[derive(Debug, Clone, Copy, Subcommand)]
pub(super) enum ProjectCommand {
    /// Show workspace members, targets, configured sections, and baseline path.
    Info,
    /// List configured `[workspace.metadata.fallow.boundaries]` rules.
    Boundaries,
    /// List active suppression comments across the workspace.
    Suppressions {
        /// Show only suppression comments without a `-- <reason>` explanation.
        #[arg(long)]
        missing_reason: bool,
    },
}

pub(super) fn build(command: ProjectCommand, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    require_human_or_json(resolved.format, "project")?;
    let action = match command {
        ProjectCommand::Info => Action::Info,
        ProjectCommand::Boundaries => Action::Boundaries,
        ProjectCommand::Suppressions { missing_reason } => Action::Suppressions { missing_reason },
    };
    Ok(Parsed::Project(Options {
        manifest_path: resolved.global.manifest_path,
        format: resolved.format,
        quiet: resolved.quiet,
        cargo_flags: resolved.cargo_flags,
        action,
    }))
}
