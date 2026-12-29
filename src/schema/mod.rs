//! The JSON Schema of each JSON document that the tool writes.
//!
//! `cargo fallow schema` prints `docs/output-schema.json`, which is part of the
//! binary. The tests generate the schema from the report types and compare it
//! with the file. The generator is test code, because it is larger than the
//! schema and a run does not need it.

#[cfg(test)]
mod generate;

/// The published schema as pretty JSON.
pub const TEXT: &str = include_str!("../../docs/output-schema.json");
