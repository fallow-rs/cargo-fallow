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
    /// Rules for the paths, in argument order.
    Guard(Vec<String>),
    /// The shortest import path between the endpoints.
    Path(String, String),
}

impl Request {
    /// The command name in diagnostics.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Inspect(_) => "inspect",
            Self::Guard(_) => "guard",
            Self::Path(..) => "trace",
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
    }
}
