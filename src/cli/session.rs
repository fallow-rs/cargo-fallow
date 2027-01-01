//! The commands that stay open: `watch`, `mcp` and `lsp`.

use std::num::NonZeroU32;
use std::time::Duration;

use clap::{ArgMatches, Args, Subcommand};

use super::reporting::check_flags;
use super::{CliError, CombinedArgs, ErrorCode, Parsed, ResolvedGlobal, build_combined};
use crate::{check, mcp, watch};

/// The command of a session with its options.
#[derive(Debug)]
pub enum Session {
    /// Run `watch`.
    Watch(watch::Options),
    /// Run `mcp`.
    Mcp(mcp::Options),
    /// Run `lsp`.
    Lsp(Box<check::Options>),
}

#[derive(Debug, Subcommand)]
pub(super) enum SessionCommand {
    /// Run the combined analysis again after each change in the workspace.
    Watch(WatchArgs),
    /// Serve read-only analysis tools, compile-time resources, and verified
    /// fix-plan replay (`fix_apply`) over the Model Context Protocol on stdin
    /// and stdout.
    Mcp,
    /// Serve findings and quick fixes to an editor with the Language Server
    /// Protocol on stdin and stdout.
    Lsp(LspArgs),
}

/// The analyses of each run.
#[derive(Debug, Args)]
struct AnalysisArgs {
    /// Run only these analyses (comma-separated, repeatable).
    ///
    /// Values: `dead-code`, `duplication`, `health`, `architecture`, `test-integrity`.
    #[arg(
        long,
        value_name = "LIST",
        value_delimiter = ',',
        conflicts_with = "skip_analyses"
    )]
    only_analyses: Vec<String>,
    /// Skip these analyses (comma-separated, repeatable).
    ///
    /// Values: `dead-code`, `duplication`, `health`, `architecture`, `test-integrity`.
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    skip_analyses: Vec<String>,
    /// Enable opt-in preview rules (such as test-integrity) at `warn` severity
    /// unless overridden in `[workspace.metadata.fallow.rules]`.
    #[arg(long)]
    preview: bool,
}

#[derive(Debug, Args)]
pub(super) struct WatchArgs {
    #[command(flatten)]
    analyses: AnalysisArgs,
    /// Keep the earlier output on the terminal between runs.
    #[arg(long)]
    no_clear: bool,
    /// The least time between two reads of the workspace files, in
    /// milliseconds.
    #[arg(
        long,
        value_name = "MS",
        default_value_t = 500,
        value_parser = clap::value_parser!(u64).range(1..=60_000)
    )]
    poll_interval: u64,
    /// Stop after this number of runs.
    #[arg(long, value_name = "N", hide = true)]
    max_runs: Option<NonZeroU32>,
}

#[derive(Debug, Args)]
pub(super) struct LspArgs {
    #[command(flatten)]
    analyses: AnalysisArgs,
    /// Accepted for clients that always add it. The server has no other
    /// transport.
    #[arg(long, hide = true)]
    stdio: bool,
}

pub(super) fn build(command: SessionCommand, global: ResolvedGlobal) -> Result<Parsed, CliError> {
    if global.scope.save_baseline.is_some() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "A session cannot save a baseline.",
        )
        .with_help("Run bare `cargo fallow` with `--save-baseline`."));
    }
    Ok(Parsed::Session(match command {
        SessionCommand::Watch(args) => Session::Watch(watch::Options {
            run: combined(args.analyses, global)?,
            no_clear: args.no_clear,
            interval: Duration::from_millis(args.poll_interval),
            max_runs: args.max_runs.map(NonZeroU32::get),
        }),
        SessionCommand::Mcp => Session::Mcp(mcp::Options {
            manifest_path: global.global.manifest_path,
            cargo_flags: global.cargo_flags,
        }),
        SessionCommand::Lsp(args) => Session::Lsp(combined(args.analyses, global)?),
    }))
}

fn combined(
    analyses: AnalysisArgs,
    global: ResolvedGlobal,
) -> Result<Box<check::Options>, CliError> {
    let parsed = build_combined(
        CombinedArgs {
            only_analyses: analyses.only_analyses,
            skip_analyses: analyses.skip_analyses,
            preview: analyses.preview,
            staged: false,
            hotspots: crate::hotspots::HealthArgs::default(),
            coverage: crate::structure::crap::CoverageArgs::default(),
        },
        global,
    )?;
    let Parsed::Run(options) = parsed else {
        unreachable!("the combined command gives a run");
    };
    // A wrong selection stops the command before the session starts.
    options.selected_checks()?;
    Ok(options)
}

/// Refuses the global flags that a server does not use.
pub(super) fn validate(session: &Session, matches: &ArgMatches) -> Result<(), CliError> {
    match session {
        Session::Watch(_) => Ok(()),
        Session::Mcp(_) => check_flags(matches, &["manifest_path", "offline", "locked", "frozen"]),
        Session::Lsp(_) => check_flags(
            matches,
            &[
                "manifest_path",
                "offline",
                "locked",
                "frozen",
                "changed_since",
                "baseline",
                "no_baseline",
                "packages",
                "production",
                "no_production",
                "only_analyses",
                "skip_analyses",
                "preview",
                "stdio",
                "AnalysisArgs",
                "LspArgs",
            ],
        ),
    }
}
