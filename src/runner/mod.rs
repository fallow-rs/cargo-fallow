//! The runner of the static checks.
//!
//! [`CheckName`] names each check that a run can have. A [`session::Session`]
//! holds the module graphs that one thread of a run reads.

pub mod session;

use clap::ValueEnum;
use serde::Serialize;

/// One check of the run.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum CheckName {
    /// The parse of each target root file: the `parse-error` gate.
    Parse,
    /// Unused dependencies, the same as `cargo fallow deps`.
    Deps,
    /// Unused source files, the same as `cargo fallow files`.
    Files,
    /// Visibility in the fast mode, the same as `cargo fallow visibility`.
    Visibility,
    /// Boundary rules, the same as `cargo fallow boundaries`.
    Boundaries,
    /// File and function size, the same as `cargo fallow size`.
    Size,
    /// Complexity, the same as `cargo fallow complexity`.
    Complexity,
    /// Duplicated code, the same as `cargo fallow dupes`.
    Dupes,
}

impl CheckName {
    /// Each check, in run and report order.
    pub const ALL: [Self; 8] = [
        Self::Parse,
        Self::Deps,
        Self::Files,
        Self::Visibility,
        Self::Boundaries,
        Self::Size,
        Self::Complexity,
        Self::Dupes,
    ];

    /// The name in the report.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Deps => "deps",
            Self::Files => "files",
            Self::Visibility => "visibility",
            Self::Boundaries => "boundaries",
            Self::Size => "size",
            Self::Complexity => "complexity",
            Self::Dupes => "dupes",
        }
    }
}
