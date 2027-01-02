//! The JSON Schema of the CLI. The tests derive the definitions from the
//! report types so the binary only needs the data and the JSON printer.

mod a_to_f;
mod g_to_l;
#[cfg(test)]
mod generate;
mod m_to_r;
mod s_to_z;

use serde_json::{Map, Value, json};

/// The `$id` of the schema.
const SCHEMA_ID: &str =
    "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/output-schema.json";

/// The JSON documents, keyed by the name of their definition: the `kind` of a
/// report, or a name for a document with no `kind`.
const DOCUMENTS: [&str; 54] = [
    "combined",
    "lean",
    "summary",
    "dead-code",
    "health",
    "deps",
    "fix",
    "visibility",
    "inspect",
    "impact-closure",
    "graph-query",
    "guard",
    "path-trace",
    "trace-chain",
    "trace-error",
    "visibility-trace",
    "deps-trace",
    "duplication-trace",
    "files",
    "architecture",
    "size",
    "complexity",
    "duplication",
    "similar-code",
    "similar-code-inspect",
    "api",
    "security",
    "flags",
    "mutation",
    "mutation-inspect",
    "mutation-tasks",
    "mutation-compare",
    "audit",
    "audit-brief",
    "decision-surface",
    "review-envelope",
    "baseline",
    "baseline-prune",
    "health-snapshot",
    "explain",
    "init",
    "doctor",
    "project-info",
    "project-boundaries",
    "project-suppressions",
    "config-show",
    "config-cache",
    "hooks",
    "hooks-status",
    "agent",
    "agent-status",
    "tests-map",
    "tests-select",
    "error",
];

fn document(defs: Map<String, Value>) -> Value {
    let any_of: Vec<_> = DOCUMENTS
        .iter()
        .map(|name| json!({"$ref": format!("#/$defs/document-{name}")}))
        .collect();
    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": SCHEMA_ID,
        "title": "cargo-fallow JSON output",
        "description": "Each document-<name> definition describes one JSON document that cargo-fallow writes. The definitions include command reports, inspect, guard, path-trace, other traces, baselines, snapshots and errors.",
        "anyOf": any_of,
    });
    schema["$defs"] = Value::Object(defs);
    schema
}

/// The same pretty JSON as `docs/output-schema.json`.
pub fn text() -> Result<String, serde_json::Error> {
    let mut defs = Map::new();
    for part in [
        a_to_f::DEFINITIONS,
        g_to_l::DEFINITIONS,
        m_to_r::DEFINITIONS,
        s_to_z::DEFINITIONS,
    ] {
        let entries: Map<String, Value> = serde_json::from_str(part)?;
        defs.extend(entries);
    }
    defs.sort_keys();
    serde_json::to_string_pretty(&document(defs))
}
