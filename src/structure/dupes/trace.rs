//! `dupes --trace <fingerprint>`: the instances of one clone group.

use std::fmt::Write as _;

use serde::Serialize;

use super::CloneGroup;
use crate::console::printable;
use crate::error::{CliError, ErrorCode};

/// The `kind` of the trace document.
pub const KIND: &str = "dupes-trace";

/// The trace of one fingerprint. The field order is the wire order.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DupesTrace {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the trace shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `dupes-trace`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The type analysis status of the run.
    pub type_aware: fallow_report_protocol::TypeAwareStatus,
    /// The value of `--trace`.
    pub fingerprint: String,
    /// The clone group with the fingerprint, as in the `findings` of a
    /// `dupes` report.
    pub clone_groups: Vec<CloneGroup>,
}

/// The trace of `fingerprint` in the clone groups of a `dupes` report with no
/// scope.
pub fn trace(groups: &[CloneGroup], fingerprint: &str) -> Result<DupesTrace, CliError> {
    let clone_groups: Vec<CloneGroup> = groups
        .iter()
        .filter(|group| group.fingerprint == fingerprint)
        .cloned()
        .collect();
    if clone_groups.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("no clone group has the fingerprint `{fingerprint}`"),
        )
        .with_help(
            "Give the `fingerprint` of a clone group of `cargo fallow dupes --format json`, \
             with the same `--mode`, `--min-tokens` and `--min-lines`.",
        ));
    }
    Ok(DupesTrace {
        protocol_version: crate::report::PROTOCOL_VERSION,
        schema_version: crate::trace::SCHEMA_VERSION,
        version: crate::report::TOOL_VERSION,
        kind: KIND,
        language: "rust",
        type_aware: crate::report::NO_TYPE_ANALYSIS,
        fingerprint: fingerprint.to_owned(),
        clone_groups,
    })
}

impl DupesTrace {
    /// The trace as text for a person.
    pub fn human(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(
            text,
            "cargo fallow dupes --trace {}",
            printable(&self.fingerprint)
        );
        for group in &self.clone_groups {
            let _ = writeln!(
                text,
                "\n{} lines, {} tokens:",
                group.line_count, group.token_count
            );
            for instance in &group.instances {
                let _ = writeln!(
                    text,
                    "  {}:{}-{}",
                    printable(&instance.file),
                    instance.start_line,
                    instance.end_line
                );
            }
        }
        text
    }
}
