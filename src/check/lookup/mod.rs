//! Read-only queries about the code and the boundary rules of a workspace.

pub mod inspect;

use std::path::PathBuf;

use crate::console::Progress;
use crate::error::CliError;
use crate::format::Format;
use crate::runner;
use crate::scope::ScopeArgs;
use crate::structure::boundaries;
use crate::trace;
use crate::visibility::trace::inspect::Target;

/// A single query.
#[derive(Debug)]
pub enum Request {
    /// Evidence for a file or symbol.
    Inspect(Target),
    /// Direct and transitive importers of a workspace source file.
    ImpactClosure(String),
    /// Structured read-only graph query.
    GraphQuery(String),
    /// Rules for the paths, in argument order.
    Guard(Vec<String>),
    /// The shortest import path between the endpoints.
    Path(String, String),
    /// Multi-hop caller and callee chains for a symbol.
    Chain {
        target: String,
        callers: bool,
        callees: bool,
        depth: u32,
    },
    /// Resolve Rust panic backtraces and compiler diagnostics.
    ErrorTrace(String),
}

impl Request {
    /// The command name in diagnostics.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Inspect(_) | Self::ImpactClosure(_) | Self::GraphQuery(_) => "inspect",
            Self::Guard(_) => "guard",
            Self::Path(..) | Self::Chain { .. } | Self::ErrorTrace(_) => "trace",
        }
    }
}

/// The common options of the queries.
#[derive(Debug)]
pub struct Options {
    pub request: Request,
    pub manifest_path: Option<PathBuf>,
    pub format: Format,
    pub quiet: bool,
    pub cargo_flags: Vec<String>,
    pub scope: ScopeArgs,
    pub production: Option<bool>,
}

/// Writes one query result. Lookups have no gates.
pub fn run(options: &Options) -> Result<u8, CliError> {
    let progress = Progress::new(options.quiet);
    let load = || {
        runner::load(
            options.manifest_path.as_deref(),
            &options.cargo_flags,
            progress,
        )
    };
    match &options.request {
        Request::Inspect(target) => inspect::run(options, target),
        Request::ImpactClosure(file) => {
            let workspace = load()?;
            progress.step("Computing the impact closure");
            let report = trace::impact::run(&workspace, file)?;
            trace::write(options.format, &report.human(), &report)
        }
        Request::GraphQuery(raw) => {
            let workspace = load()?;
            progress.step("Querying the workspace graph");
            let report = trace::query::run(&workspace, raw)?;
            trace::write(options.format, &report.human(), &report)
        }
        Request::Guard(paths) => {
            let workspace = load()?;
            let settings = boundaries::settings(&workspace)?;
            let report = boundaries::guard::guard(&workspace, &settings, paths)?;
            trace::write(options.format, &report.human(), &report)
        }
        Request::Path(from, to) => {
            let workspace = load()?;
            progress.step("Resolving the imports");
            let report = trace::path::find(&workspace, from, to)?;
            trace::write(options.format, &report.human(), &report)
        }
        Request::Chain {
            target,
            callers,
            callees,
            depth,
        } => {
            let workspace = load()?;
            progress.step("Tracing the call chain");
            let report = trace::chain::run(
                &workspace,
                &trace::chain::ChainRequest {
                    target,
                    callers: *callers,
                    callees: *callees,
                    depth: *depth,
                },
            )?;
            trace::write(options.format, &report.human(), &report)
        }
        Request::ErrorTrace(source) => {
            let workspace = load()?;
            progress.step("Resolving the error trace");
            let report = trace::error::run(&workspace, source)?;
            trace::write(options.format, &report.human(), &report)
        }
    }
}
