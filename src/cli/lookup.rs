//! Pre-edit lookups and the standalone trace command.

use clap::{ArgGroup, Args};

use super::{
    CliError, ErrorCode, Parsed, ResolvedGlobal, VisibilityOptions, duplication,
    require_human_or_json,
};
use crate::check::lookup::{Options, Request};
use crate::structure::{CloneArgs, DuplicationArgs, RuleFilterArgs};
use crate::visibility::trace::inspect::Target;

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub(super) struct InspectArgs {
    /// Inspect a source file relative to the workspace root.
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
    /// Inspect a Rust item by CRATE::PATH or FILE:SYMBOL.
    #[arg(long, value_name = "SYMBOL")]
    symbol: Option<String>,
    /// Compute direct and transitive importers of a workspace source file.
    #[arg(long, value_name = "PATH")]
    impact_closure: Option<String>,
    /// Run a read-only JSON query or bare op name against the workspace graph.
    #[arg(long, value_name = "JSON")]
    query: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").required(true).args(["item", "symbol", "dependency", "clone", "path", "error"])))]
pub(super) struct TraceArgs {
    /// Show references to CRATE::PATH or FILE:SYMBOL.
    #[arg(value_name = "SYMBOL")]
    item: Option<String>,
    /// Show references to CRATE::PATH or FILE:SYMBOL.
    #[arg(long, value_name = "SYMBOL")]
    symbol: Option<String>,
    /// Walk multi-hop callers of the target symbol.
    #[arg(long)]
    callers: bool,
    /// Walk multi-hop callees of the target symbol.
    #[arg(long)]
    callees: bool,
    /// Maximum traversal depth for `--callers` or `--callees` (1 to 8).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=8))]
    depth: Option<u32>,
    /// Resolve a Rust panic backtrace or compiler error file (or `-` for stdin).
    #[arg(long, value_name = "PATH")]
    error: Option<String>,
    /// Show declarations and uses of a Cargo dependency.
    #[arg(long, value_name = "NAME")]
    dependency: Option<String>,
    /// With `--dependency`: list every concrete reference site with column,
    /// imported names, and source text.
    #[arg(long)]
    sites: bool,
    /// Show each copy in a clone group.
    #[arg(long, value_name = "FINGERPRINT")]
    clone: Option<String>,
    /// Find a shortest import path between files, modules or crates.
    #[arg(long, action = clap::ArgAction::Set, num_args = 2, value_names = ["FROM", "TO"])]
    path: Vec<String>,
    #[command(flatten)]
    search: CloneArgs,
}

pub(super) fn inspect(args: InspectArgs, global: ResolvedGlobal) -> Result<Parsed, CliError> {
    if let Some(file) = args.impact_closure {
        return build(Request::ImpactClosure(file), global);
    }
    if let Some(query) = args.query {
        return build(Request::GraphQuery(query), global);
    }
    let target = match args.file {
        Some(file) => Target::File(file),
        None => Target::Symbol(args.symbol.unwrap_or_default()),
    };
    build(Request::Inspect(target), global)
}

pub(super) fn build(request: Request, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    require_human_or_json(resolved.format, request.name())?;
    if resolved.scope.save_baseline.is_some() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "A lookup cannot save a baseline.",
        ));
    }
    let production = resolved.global.production_override();
    Ok(Parsed::Lookup(Box::new(Options {
        request,
        manifest_path: resolved.global.manifest_path,
        format: resolved.format,
        quiet: resolved.quiet,
        cargo_flags: resolved.cargo_flags,
        scope: resolved.scope,
        production,
    })))
}

fn validate_trace_flags(args: &TraceArgs) -> Result<bool, CliError> {
    let has_symbol = args.item.is_some() || args.symbol.is_some();
    let chain_requested = args.callers || args.callees || args.depth.is_some();
    if chain_requested && !has_symbol {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--callers`, `--callees`, and `--depth` require `--symbol <SYMBOL>` or `<SYMBOL>`.",
        ));
    }
    if args.sites && args.dependency.is_none() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--sites` requires `--dependency <NAME>`.",
        ));
    }
    Ok(chain_requested)
}

fn chain_request(args: TraceArgs) -> Request {
    let target = args.item.or(args.symbol).unwrap_or_default();
    let (callers, callees) = if args.callers || args.callees {
        (args.callers, args.callees)
    } else {
        (true, true)
    };
    Request::Chain {
        target,
        callers,
        callees,
        depth: args.depth.unwrap_or(2),
    }
}

pub(super) fn trace(args: TraceArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    require_human_or_json(resolved.format, "trace")?;
    let chain_requested = validate_trace_flags(&args)?;
    if let Some(fingerprint) = args.clone {
        return duplication::build_duplication(
            DuplicationArgs {
                rules: RuleFilterArgs::default(),
                search: args.search,
                threshold: None,
                trace: Some(fingerprint),
            },
            resolved,
        );
    }
    if args.search != CloneArgs::default() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "Clone search options require `--clone`.",
        ));
    }
    if let [from, to] = args.path.as_slice() {
        return build(Request::Path(from.clone(), to.clone()), resolved);
    }
    if let Some(source) = args.error {
        return build(Request::ErrorTrace(source), resolved);
    }
    if chain_requested {
        return build(chain_request(args), resolved);
    }
    let ResolvedGlobal {
        global,
        format,
        quiet,
        cargo_flags,
        scope,
        ..
    } = resolved;
    if let Some(target) = args.dependency {
        return Ok(Parsed::DependencyTrace {
            manifest_path: global.manifest_path,
            format,
            quiet,
            cargo_flags,
            target,
            sites: args.sites,
        });
    }
    Ok(Parsed::DeadCodeTrace {
        options: VisibilityOptions {
            manifest_path: global.manifest_path,
            format,
            quiet,
            cargo_flags,
            scope,
            ..VisibilityOptions::table_only()
        },
        target: args.item.or(args.symbol).unwrap_or_default(),
    })
}
