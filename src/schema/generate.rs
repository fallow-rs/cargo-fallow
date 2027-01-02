//! Derive the schema from the Rust report types and check the embedded definitions.

use super::{DOCUMENTS, document};
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde_json::{Map, Value, json};

use crate::report::RustGateName;
use crate::structure::report::Report;

fn definitions() -> Map<String, Value> {
    let mut generator = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator();
    let documents: Vec<(&str, Schema)> = DOCUMENTS
        .iter()
        .map(|&name| (name, subschema(&mut generator, name)))
        .collect();
    let _ = generator.subschema_for::<crate::render::saved::RenderData>();
    let mut defs: Map<String, Value> = generator.take_definitions(true).into_iter().collect();
    for (name, schema) in documents {
        let key = format!("document-{name}");
        defs.insert(key, with_constants(name, schema.to_value()));
    }
    let mut row = defs["Finding"].clone();
    for key in ["actions", "category", "impact"] {
        row["properties"].as_object_mut().map(|map| map.remove(key));
        if let Some(fields) = row["required"].as_array_mut() {
            fields.retain(|field| field != key);
        }
    }
    defs.insert("LeanFinding".into(), row);
    for (name, value) in &mut defs {
        if let Some(description) = shared_description(name) {
            strip_descriptions(value);
            value["description"] = json!(description);
        }
        close_gate_names(value);
    }
    defs.insert(
        "ReportHeader".to_owned(),
        Value::Object(members(REPORT_HEADER)),
    );
    defs.sort_keys();
    defs
}

/// The documents with no `kind` and no `language` member, or with a `kind`
/// that the type gives and no `language`.
const NO_KIND: [&str; 13] = [
    "lean",
    "summary",
    "baseline",
    "explain",
    "error",
    "init",
    "doctor",
    "hooks",
    "hooks-status",
    "agent",
    "agent-status",
    "tests-map",
    "tests-select",
];

/// The files that a later run reads. They are not reports, so they have no
/// report header.
const STORED: [&str; 2] = ["baseline", "health-snapshot"];

/// The members that `section::with_header` puts first in each report. This
/// schema and the next ones are JSON text, because a `json!` literal of this
/// size adds much more code to the binary.
const REPORT_HEADER: &str = r##"{
    "description": "The header of each report, the same as in fallow.",
    "type": "object",
    "properties": {
        "protocol_version": {
            "description": "The version of the shared report protocol.",
            "type": "integer",
            "minimum": 0
        },
        "schema_version": {
            "description": "The version of the document shape.",
            "type": "integer",
            "minimum": 0
        },
        "type_aware": { "$ref": "#/$defs/TypeAwareStatus" }
    },
    "required": ["protocol_version", "schema_version", "type_aware"]
}"##;

/// The members that the type of a report with a fixed `kind` does not give.
const CONSTANTS: &str = r#"{
    "kind": {},
    "language": { "const": "rust" },
    "_meta": {
        "description": "With `--explain`: the meaning, an example and the fix of each rule with a finding, keyed by rule, and the documentation address.",
        "type": "object",
        "properties": {
            "rules": { "type": "object" },
            "docs": { "type": "string" }
        }
    }
}"#;

/// The members of a check that reads suppression comments.
const SUPPRESSIONS: &str = r#"{
    "suppressed": {
        "description": "The number of findings that a suppression comment hid.",
        "type": "integer",
        "minimum": 0
    },
    "stale_suppressions": {
        "description": "The suppression comments of the check that hid no finding.",
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "line": { "type": "integer", "minimum": 1 },
                "kinds": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["path", "line", "kinds"]
        }
    }
}"#;

/// The members of a constant schema. `tests/schema.rs` compares the document
/// with the published file, so a syntax error in the text fails that test.
fn members(text: &str) -> Map<String, Value> {
    serde_json::from_str(text).unwrap_or_default()
}

/// A schema with one member.
fn single(name: &str, value: Value) -> Value {
    Value::Object(Map::from_iter([(name.to_owned(), value)]))
}

/// The document schema with the report header, and the fixed `kind` and
/// `language` of the document. The structure reports share one type, so the
/// type cannot give the value.
fn with_constants(name: &str, schema: Value) -> Value {
    if STORED.contains(&name) {
        return schema;
    }
    let mut parts = vec![schema];
    if !NO_KIND.contains(&name) {
        let mut constants = members(CONSTANTS);
        constants.insert("kind".to_owned(), single("const", name.into()));
        if matches!(
            name,
            "combined"
                | "dead-code"
                | "health"
                | "api"
                | "architecture"
                | "duplication"
                | "mutation"
        ) {
            constants.insert("render".into(), json!({"$ref":"#/$defs/RenderData"}));
        }
        if crate::suppress::check_name(name).is_some() {
            constants.extend(members(SUPPRESSIONS));
        }
        parts.push(single("properties", Value::Object(constants)));
    }
    parts.push(single("$ref", "#/$defs/ReportHeader".into()));
    single("allOf", Value::Array(parts))
}

/// The description of a type of `fallow-report-protocol`. The text of that
/// crate names the parts of the JavaScript CLI, so this schema uses its own.
fn shared_description(name: &str) -> Option<&'static str> {
    match name {
        "ErrorOutput" => Some("The error document of exit code 2, on stdout with `--format json`."),
        "GateOutcome" => Some("The outcome of one gate."),
        "GateStatus" => Some("`pass`, `warn`, `fail` or `skipped`."),
        "GateFile" => Some("A file that a gate judged."),
        "GateFileReason" => Some("The reason that a gate judged a file."),
        "GateAdjustment" => Some("Items that a gate counts in another way than the report."),
        "GateAdjustmentReason" => Some("The reason that a gate counts an item in another way."),
        "TypeAwareStatus" => Some(
            "The type analysis status of the run. `enabled` is true when rust-analyzer decided a candidate of `visibility --precise`. `version` is then the version of the `ra_ap_*` crates, and `null` in each other report.",
        ),
        _ => None,
    }
}

/// Removes each `description` in a schema.
fn strip_descriptions(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("description");
            map.values_mut().for_each(strip_descriptions);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_descriptions),
        _ => {}
    }
}

/// Limits the keys of each `gate_outcomes` map to the gate names.
fn close_gate_names(value: &mut Value) {
    let Value::Object(map) = value else {
        if let Value::Array(items) = value {
            items.iter_mut().for_each(close_gate_names);
        }
        return;
    };
    if let Some(Value::Object(properties)) = map.get_mut("properties")
        && let Some(Value::Object(gates)) = properties.get_mut("gate_outcomes")
    {
        let names: Vec<&str> = RustGateName::ALL.iter().map(|name| name.as_str()).collect();
        gates.insert("propertyNames".to_owned(), json!({ "enum": names }));
    }
    map.values_mut().for_each(close_gate_names);
}

/// The schema of one document, as a reference into the definitions.
fn subschema(generator: &mut SchemaGenerator, name: &str) -> Schema {
    use crate::structure::{boundaries, complexity, dupes, size};
    match name {
        "lean" => schemars::json_schema!({
            "description":"The compact JSON profile of an analysis report.",
            "type":"object",
            "required":["profile","kind","language","version","total_issues","findings","gate_outcomes"],
            "properties":{
                "profile":{"const":"lean"},
                "kind":{"enum":["combined","dead-code","health","architecture","duplication","api","mutation","security","flags"]},
                "language":{"const":"rust"},
                "version":{"type":"string"},
                "total_issues":{"type":"integer","minimum":0},
                "findings":{"type":"array","items":{"$ref":"#/$defs/LeanFinding"}},
                "gate_outcomes":{"type":"object","additionalProperties":{"$ref":"#/$defs/GateOutcome"}}
            }
        }),
        "summary" => schemars::json_schema!({
            "description":"The counts-only summary JSON profile of an analysis report.",
            "type":"object",
            "required":["profile","kind","language","version","total_issues","gate_outcomes"],
            "properties":{
                "profile":{"const":"summary"},
                "kind":{"enum":["combined","dead-code","health","architecture","duplication","api","mutation","security","flags","audit"]},
                "language":{"const":"rust"},
                "version":{"type":"string"},
                "total_issues":{"type":"integer","minimum":0},
                "suppressed":{"type":"integer","minimum":0},
                "summary":{"type":"object"},
                "gate_outcomes":{"type":"object","additionalProperties":{"$ref":"#/$defs/GateOutcome"}}
            }
        }),
        "combined" | "dead-code" | "health" => {
            generator.subschema_for::<crate::check::report::CheckReport>()
        }
        "deps" => generator.subschema_for::<crate::deps::report::DepsReport>(),
        "fix" => generator.subschema_for::<crate::fix::FixReport>(),
        "visibility" => generator.subschema_for::<crate::visibility::report::VisibilityReport>(),
        "files" => structure::<crate::files::Summary, crate::files::Finding>(generator),
        "architecture" => structure::<boundaries::Summary, boundaries::Finding>(generator),
        "size" => structure::<size::Summary, size::Finding>(generator),
        "complexity" => structure::<complexity::Summary, complexity::Finding>(generator),
        "duplication" => structure::<dupes::Summary, dupes::CloneGroup>(generator),
        "api" => structure::<crate::api::Summary, crate::api::Finding>(generator),
        "security" => structure::<crate::security::Summary, crate::security::Finding>(generator),
        "flags" => structure::<crate::flags::Summary, crate::flags::Finding>(generator),
        "baseline" => generator.subschema_for::<crate::baseline::File>(),
        "health-snapshot" => generator.subschema_for::<crate::hotspots::snapshot::Snapshot>(),
        _ => audit_subschema(generator, name),
    }
}

/// The schema of a document of `audit` or `mutation`.
fn audit_subschema(generator: &mut SchemaGenerator, name: &str) -> Schema {
    match name {
        "mutation" => generator.subschema_for::<crate::mutation::report::Report>(),
        "mutation-inspect" => generator.subschema_for::<crate::mutation::report::InspectReport>(),
        "mutation-tasks" => {
            generator.subschema_for::<crate::mutation::tasks::MutationTasksReport>()
        }
        "mutation-compare" => {
            generator.subschema_for::<crate::mutation::compare::MutationCompareReport>()
        }
        "audit" => generator.subschema_for::<crate::audit::report::AuditReport>(),
        "audit-brief" => generator.subschema_for::<crate::audit::brief::AuditBrief<'_>>(),
        "decision-surface" => generator.subschema_for::<crate::audit::brief::DecisionSurface>(),
        "review-envelope" => generator.subschema_for::<crate::audit::review::ReviewEnvelope>(),
        _ => utility_subschema(generator, name),
    }
}

/// The schema of a lookup or trace command.
fn utility_subschema(generator: &mut SchemaGenerator, name: &str) -> Schema {
    match name {
        "inspect" => generator.subschema_for::<crate::check::lookup::inspect::InspectReport>(),
        "impact-closure" => generator.subschema_for::<crate::trace::impact::ImpactClosureReport>(),
        "graph-query" => generator.subschema_for::<crate::trace::query::GraphQueryReport>(),
        "guard" => {
            generator.subschema_for::<crate::structure::boundaries::guard::GuardReport<'_>>()
        }
        "path-trace" => generator.subschema_for::<crate::trace::path::PathTrace>(),
        "trace-chain" => generator.subschema_for::<crate::trace::chain::SymbolChainTrace>(),
        "trace-error" => generator.subschema_for::<crate::trace::error::ErrorTrace>(),
        "visibility-trace" => {
            generator.subschema_for::<crate::visibility::trace::VisibilityTrace>()
        }
        "deps-trace" => generator.subschema_for::<crate::deps::trace::DepsTrace>(),
        "duplication-trace" => {
            generator.subschema_for::<crate::structure::dupes::trace::DupesTrace>()
        }
        "similar-code" => generator.subschema_for::<crate::structure::similar::Report>(),
        "similar-code-inspect" => {
            generator.subschema_for::<crate::structure::similar::inspect::InspectReport>()
        }
        _ => setup_and_project_subschema(generator, name),
    }
}

/// The schema of project, config, setup, tests, or error documents.
fn setup_and_project_subschema(generator: &mut SchemaGenerator, name: &str) -> Schema {
    match name {
        "explain" => generator.subschema_for::<crate::rule_texts::Explanation>(),
        "init" => generator.subschema_for::<crate::init::InitReport>(),
        "doctor" => generator.subschema_for::<crate::doctor::DoctorReport>(),
        "project-info" => generator.subschema_for::<crate::project::ProjectInfoReport>(),
        "project-boundaries" => {
            generator.subschema_for::<crate::project::ProjectBoundariesReport>()
        }
        "project-suppressions" => {
            generator.subschema_for::<crate::project::ProjectSuppressionsReport>()
        }
        "config-show" => generator.subschema_for::<crate::config_cmd::ConfigShowReport>(),
        "config-cache" => generator.subschema_for::<crate::config_cmd::ConfigCacheReport>(),
        "baseline-prune" => generator.subschema_for::<crate::config_cmd::BaselinePruneReport>(),
        "hooks" => generator.subschema_for::<crate::hooks::install::HooksReport>(),
        "hooks-status" => generator.subschema_for::<crate::hooks::install::HooksStatus>(),
        "agent" => generator.subschema_for::<crate::agent::AgentReport>(),
        "agent-status" => generator.subschema_for::<crate::agent::AgentStatus>(),
        "tests-map" => generator.subschema_for::<crate::affected::MapReport>(),
        "tests-select" => generator.subschema_for::<crate::affected::SelectReport>(),
        _ => generator.subschema_for::<fallow_report_protocol::ErrorOutput>(),
    }
}

fn structure<S: JsonSchema, F: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<Report<S, F>>()
}

/// Each module holds a contiguous range of the sorted definitions. This
/// keeps each embedded file within the package limit.
fn module_text(entries: &[String]) -> String {
    format!(
        "// @generated by the schema test. See `docs/output.md`.\n\npub(super) const DEFINITIONS: &str = r##\"{{\n{}\n}}\"##;\n",
        entries.join(",\n")
    )
}

#[test]
fn the_embedded_definitions_match_the_report_types() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let update = std::env::var_os("CARGO_FALLOW_UPDATE_SCHEMA").is_some();
    let defs = definitions();
    let mut a_to_f = Vec::new();
    let mut g_to_l = Vec::new();
    let mut m_to_r = Vec::new();
    let mut s_to_z = Vec::new();
    for (name, value) in &defs {
        let first = name
            .bytes()
            .next()
            .map_or(b'z', |byte| byte.to_ascii_lowercase());
        let part = match first {
            b'a'..=b'f' => &mut a_to_f,
            b'g'..=b'l' => &mut g_to_l,
            b'm'..=b'r' => &mut m_to_r,
            _ => &mut s_to_z,
        };
        part.push(format!("{}:{value}", serde_json::to_string(name)?));
    }
    let published = format!("{}\n", serde_json::to_string_pretty(&document(defs))?);
    for (name, text) in [
        ("src/schema/a_to_f.rs", module_text(&a_to_f)),
        ("src/schema/g_to_l.rs", module_text(&g_to_l)),
        ("src/schema/m_to_r.rs", module_text(&m_to_r)),
        ("src/schema/s_to_z.rs", module_text(&s_to_z)),
        ("docs/output-schema.json", published),
    ] {
        let path = root.join(name);
        if update {
            std::fs::write(&path, &text)?;
        }
        assert!(
            std::fs::read_to_string(path)? == text,
            "{name} differs from the report types. Run the schema test with CARGO_FALLOW_UPDATE_SCHEMA=1."
        );
    }
    Ok(())
}

mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::runner::CheckName;

    #[test]
    fn the_sections_schema_names_each_check_with_a_report() {
        let schema = document(definitions());
        let named: BTreeSet<&str> = schema["$defs"]["CheckSections"]["properties"]
            .as_object()
            .map_or_default(|properties| properties.keys().map(String::as_str).collect());
        // The parse gate has no report of its own.
        let checks: BTreeSet<&str> = CheckName::ALL
            .iter()
            .filter(|name| **name != CheckName::Parse)
            .map(|name| name.as_str())
            .collect();
        assert_eq!(named, checks);
    }

    #[test]
    fn each_report_fixes_its_kind_and_each_gate_map_its_keys() {
        let schema = document(definitions());
        assert_eq!(
            schema["$defs"]["document-duplication"]["allOf"][1]["properties"]["kind"]["const"],
            "duplication"
        );
        let gates = &schema["$defs"]["CheckReport"]["properties"]["gate_outcomes"];
        assert!(
            gates["propertyNames"]["enum"]
                .as_array()
                .is_some_and(|names| names.iter().any(|name| name == "stale-baseline")),
            "{gates:#}"
        );
        assert!(
            !schema["$defs"]["GateOutcome"]
                .to_string()
                .contains("cli_report"),
            "the shared types use this tool's descriptions"
        );
    }
}
