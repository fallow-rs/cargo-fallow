//! The versions that each report writes.

/// The version of the report protocol that cargo-fallow shares with fallow.
/// fallow refuses a report with another version, or with none.
pub const PROTOCOL_VERSION: u32 = fallow_report_protocol::REPORT_PROTOCOL_VERSION;

/// The version of the report shape of `mutants`. A change that removes a
/// member or changes its type increments it.
pub const SCHEMA_VERSION: u32 = 1;

/// The package version, written to the report.
pub const TOOL_VERSION: &str = env!("CARGO_PKG_VERSION");
