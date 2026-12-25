//! The errors that stop a run with exit code 2.

use std::io;

/// The stable machine-readable code of a [`CliError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// A flag or a flag value is not valid.
    InvalidArgument,
    /// The `--manifest-path` file does not exist.
    ManifestNotFound,
    /// `cargo metadata` failed.
    MetadataFailed,
    /// The report could not be written.
    OutputFailed,
    /// The `mutants` command cannot run: the package does not build, the tests
    /// fail with no mutant, or a file operation or a process failed.
    MutationFailed,
    /// A table under `[workspace.metadata.fallow]` is not valid.
    InvalidConfig,
    /// A check did not finish before its time limit.
    TimedOut,
    /// `visibility --precise` cannot decide: a part of the load is missing, or
    /// the worker stopped early and the run is a gate.
    PreciseFailed,
    /// `mutants --inspect --no-build` found no coverage map for this source in
    /// the cache.
    NoCachedMap,
    /// `fix` cannot apply its edits, or the workspace does not load after the
    /// edits. The command wrote back the old bytes of each file.
    FixFailed,
    /// `tests select` found no test map for an ancestor of `HEAD`.
    NoTestMap,
    /// `tests map` cannot build the map: the workspace does not build, a tool
    /// is missing, or a file operation or a process failed.
    TestMapFailed,
}

impl ErrorCode {
    /// The wire spelling of the code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "CARGO_FALLOW_INVALID_ARGUMENT",
            Self::ManifestNotFound => "CARGO_FALLOW_MANIFEST_NOT_FOUND",
            Self::MetadataFailed => "CARGO_FALLOW_METADATA_FAILED",
            Self::OutputFailed => "CARGO_FALLOW_OUTPUT_FAILED",
            Self::MutationFailed => "CARGO_FALLOW_MUTATION_FAILED",
            Self::InvalidConfig => "CARGO_FALLOW_INVALID_CONFIG",
            Self::TimedOut => "CARGO_FALLOW_TIMED_OUT",
            Self::PreciseFailed => "CARGO_FALLOW_PRECISE_FAILED",
            Self::NoCachedMap => "CARGO_FALLOW_NO_CACHED_MAP",
            Self::FixFailed => "CARGO_FALLOW_FIX_FAILED",
            Self::NoTestMap => "CARGO_FALLOW_NO_TEST_MAP",
            Self::TestMapFailed => "CARGO_FALLOW_TEST_MAP_FAILED",
        }
    }
}

/// An error that stops the run. The exit code is always 2.
#[derive(Debug, Clone)]
pub struct CliError {
    /// The message for the user.
    pub message: String,
    /// The stable code.
    pub code: ErrorCode,
    /// A remediation hint, when there is one.
    pub help: Option<String>,
}

impl CliError {
    /// An error with a code and a message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code,
            help: None,
        }
    }

    /// Adds a remediation hint.
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// The error for a failed write of the report.
    pub fn output(err: &io::Error) -> Self {
        Self::new(
            ErrorCode::OutputFailed,
            format!("cannot write the report: {err}"),
        )
    }
}
