//! Compile-time MCP resources and resource templates.
//!
//! Every resource is rendered strictly in-process from static metadata
//! (`tools`, `task_matrix`, `crate::registry`, and `crate::rule_texts`). No
//! subprocess is spawned and no workspace is loaded.

use serde_json::{Value, json};

use super::task_matrix;
use super::tools;
use super::validate::did_you_mean;
use crate::registry;
use crate::report::TOOL_VERSION;
use crate::rule_texts;

const MIME_JSON: &str = "application/json";
const TOOLS_URI: &str = "cargo-fallow://tools";
const TASK_MATRIX_URI: &str = "cargo-fallow://task-matrix";
const RULES_URI: &str = "cargo-fallow://rules";
const EXPLAIN_INDEX_URI: &str = "cargo-fallow://explain";
const EXPLAIN_PREFIX: &str = "cargo-fallow://explain/";
const TOOL_GUIDE_PREFIX: &str = "cargo-fallow://tools/";

const STATIC_URIS: [&str; 4] = [TOOLS_URI, TASK_MATRIX_URI, RULES_URI, EXPLAIN_INDEX_URI];

struct StaticEntry {
    uri: &'static str,
    name: &'static str,
    title: &'static str,
    description: &'static str,
    priority: f64,
}

const STATIC_ENTRIES: [StaticEntry; 4] = [
    StaticEntry {
        uri: TOOLS_URI,
        name: "tools",
        title: "MCP tool manifest",
        description: "Complete list of cargo-fallow MCP tools, kinds, and parameters.",
        priority: 0.9,
    },
    StaticEntry {
        uri: TASK_MATRIX_URI,
        name: "task-matrix",
        title: "Agent task routing matrix",
        description: "Canonical intent-to-MCP and CLI routing table for Rust workspaces.",
        priority: 0.9,
    },
    StaticEntry {
        uri: RULES_URI,
        name: "rules",
        title: "Rule registry",
        description: "All cargo-fallow rules with check, default severity, summary, and explain URI.",
        priority: 0.7,
    },
    StaticEntry {
        uri: EXPLAIN_INDEX_URI,
        name: "explain",
        title: "Explainable rules index",
        description: "Index of all rules available under cargo-fallow://explain/{rule}.",
        priority: 0.6,
    },
];

/// Returns the `resources/list` payload.
pub fn list() -> Vec<Value> {
    STATIC_ENTRIES
        .iter()
        .map(|entry| {
            let text = render_static(entry.uri).to_string();
            json!({
                "uri": entry.uri,
                "name": entry.name,
                "title": entry.title,
                "description": entry.description,
                "mimeType": MIME_JSON,
                "size": text.len(),
                "annotations": {
                    "audience": ["assistant"],
                    "priority": entry.priority,
                },
            })
        })
        .collect()
}

/// Returns the `resources/templates/list` payload.
pub fn templates() -> Vec<Value> {
    vec![
        json!({
            "uriTemplate": "cargo-fallow://explain/{rule}",
            "name": "explain-rule",
            "title": "Rule explanation",
            "description": "Meaning, example, fix guidance, and docs URL for one cargo-fallow rule.",
            "mimeType": MIME_JSON,
            "annotations": {
                "audience": ["assistant"],
                "priority": 0.6,
            },
        }),
        json!({
            "uriTemplate": "cargo-fallow://tools/{name}",
            "name": "tool-guide",
            "title": "MCP tool guide",
            "description": "Detailed usage guide, parameters, kinds, and examples for one MCP tool.",
            "mimeType": MIME_JSON,
            "annotations": {
                "audience": ["assistant"],
                "priority": 0.7,
            },
        }),
    ]
}

/// Reads one static or templated resource URI in-process.
pub fn read(uri: &str) -> Result<Value, String> {
    if STATIC_URIS.contains(&uri) {
        return Ok(wrap_json(uri, &render_static(uri)));
    }
    if let Some(raw_rule) = uri.strip_prefix(EXPLAIN_PREFIX)
        && !raw_rule.is_empty()
    {
        let rule = percent_decode(raw_rule);
        return read_rule(uri, &rule);
    }
    if let Some(raw_tool) = uri.strip_prefix(TOOL_GUIDE_PREFIX)
        && !raw_tool.is_empty()
    {
        let tool = percent_decode(raw_tool);
        return read_tool(uri, &tool);
    }
    let hint = did_you_mean(uri, &STATIC_URIS, 3);
    Err(format!(
        "Unknown resource URI `{uri}`. Known URIs: {}, cargo-fallow://explain/{{rule}}, cargo-fallow://tools/{{name}}.{hint}",
        STATIC_URIS.join(", ")
    ))
}

fn read_rule(uri: &str, rule_name: &str) -> Result<Value, String> {
    let Some(explanation) = rule_texts::find(rule_name) else {
        let known = rule_texts::names();
        let hint = did_you_mean(rule_name, &known, 3);
        return Err(format!("Unknown rule `{rule_name}`.{hint}"));
    };
    let doc = serde_json::to_value(explanation)
        .map_err(|err| format!("Failed to serialize rule `{rule_name}`: {err}"))?;
    Ok(wrap_json(uri, &doc))
}

fn read_tool(uri: &str, tool_name: &str) -> Result<Value, String> {
    let Some(tool) = tools::find(tool_name) else {
        return Err(tools::unknown_tool_error(tool_name));
    };
    Ok(wrap_json(uri, &tool.guide()))
}

fn wrap_json(uri: &str, payload: &Value) -> Value {
    json!({
        "contents": [{
            "uri": uri,
            "mimeType": MIME_JSON,
            "text": payload.to_string(),
            "_meta": {
                "cargo_fallow_version": TOOL_VERSION,
            },
        }],
    })
}

fn render_static(uri: &str) -> Value {
    match uri {
        TOOLS_URI => tools_payload(),
        TASK_MATRIX_URI => task_matrix::payload(),
        RULES_URI => rules_payload(),
        EXPLAIN_INDEX_URI => explain_index_payload(),
        other => unreachable!("unhandled static resource URI: {other}"),
    }
}

fn tools_payload() -> Value {
    json!({
        "server": "cargo-fallow",
        "version": TOOL_VERSION,
        "tools": tools::all().iter().map(tools::Tool::manifest_entry).collect::<Vec<_>>(),
    })
}

fn rules_payload() -> Value {
    let rows: Vec<Value> = registry::RULES
        .iter()
        .map(|rule| {
            let summary = rule_texts::find(rule.id).map_or("", |entry| entry.meaning);
            json!({
                "id": rule.id,
                "check": rule.check,
                "default_severity": rule.level.as_str(),
                "configurable": !rule.fixed,
                "preview": rule.preview,
                "summary": summary,
                "docs": rule.docs,
                "explain_uri": format!("{EXPLAIN_PREFIX}{}", rule.id),
            })
        })
        .collect();
    json!({
        "note": "Configure non-fixed rules under [workspace.metadata.fallow.rules] in the root Cargo.toml.",
        "rules": rows,
    })
}

fn explain_index_payload() -> Value {
    let rows: Vec<Value> = registry::RULES
        .iter()
        .map(|rule| {
            let summary = rule_texts::find(rule.id).map_or("", |entry| entry.meaning);
            json!({
                "id": rule.id,
                "check": rule.check,
                "summary": summary,
                "uri": format!("{EXPLAIN_PREFIX}{}", rule.id),
            })
        })
        .collect();
    json!({
        "template": "cargo-fallow://explain/{rule}",
        "rules": rows,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly on invalid JSON")]
mod tests {
    use super::*;

    #[test]
    fn static_resources_and_templates_render_valid_json() {
        let listed = list();
        assert_eq!(listed.len(), 4);
        for item in &listed {
            let uri = item["uri"].as_str().expect("uri");
            let read_result = read(uri).expect("read static resource");
            let text = read_result["contents"][0]["text"].as_str().expect("text");
            let parsed: Value = serde_json::from_str(text).expect("valid json");
            assert!(parsed.is_object(), "{uri}");
        }
        assert_eq!(templates().len(), 2);
    }

    #[test]
    fn template_resources_and_unknown_uris_report_suggestions() {
        let rule_doc = read("cargo-fallow://explain/unused-dependency").expect("rule doc");
        let text = rule_doc["contents"][0]["text"].as_str().expect("text");
        let parsed: Value = serde_json::from_str(text).expect("json");
        assert_eq!(parsed["rule"], "unused-dependency");

        let tool_doc = read("cargo-fallow://tools/fix_apply").expect("tool doc");
        let text = tool_doc["contents"][0]["text"].as_str().expect("text");
        let parsed: Value = serde_json::from_str(text).expect("json");
        assert_eq!(parsed["tool"], "fix_apply");

        let err = read("cargo-fallow://explain/unused-dependen").expect_err("unknown rule");
        assert!(err.contains("Did you mean `unused-dependency`"), "{err}");

        let err = read("cargo-fallow://tools/analyz").expect_err("unknown tool");
        assert!(err.contains("Did you mean `analyze`?"), "{err}");

        let err = read("cargo-fallow://rulez").expect_err("unknown uri");
        assert!(err.contains("Did you mean `cargo-fallow://rules`"), "{err}");
    }
}
