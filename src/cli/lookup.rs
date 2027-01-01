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
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").required(true).args(["item", "symbol", "dependency", "clone", "path"])))]
pub(super) struct TraceArgs {
    /// Show references to CRATE::PATH or FILE:SYMBOL.
    #[arg(value_name = "SYMBOL")]
    item: Option<String>,
    /// Show references to CRATE::PATH or FILE:SYMBOL.
    #[arg(long, value_name = "SYMBOL")]
    symbol: Option<String>,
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

pub(super) fn trace(args: TraceArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    require_human_or_json(resolved.format, "trace")?;
    if args.sites && args.dependency.is_none() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--sites` requires `--dependency <NAME>`.",
        ));
    }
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
