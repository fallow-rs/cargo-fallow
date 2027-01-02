//! Context-window budget guard for MCP tool responses.
//!
//! When a read-only JSON response exceeds `max_output_bytes`, this module
//! replaces the oversized payload with a compact, valid JSON truncation
//! envelope that fits within `max_output_bytes`, preserves key status fields,
//! and provides tool-specific `next_steps`.

use serde_json::{Map, Value, json};

/// Default byte ceiling for read-only MCP analysis and inspection responses.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 524_288;

/// Minimum allowed `max_output_bytes` parameter value.
pub const MIN_MAX_OUTPUT_BYTES: u64 = 1_024;

/// Maximum allowed `max_output_bytes` parameter value.
pub const MAX_MAX_OUTPUT_BYTES: u64 = 16_777_216;

/// Applies `max_output_bytes` to a successful JSON tool response.
///
/// Returns `Some(envelope)` when `actual_bytes > max_output_bytes`, or `None`
/// when the original payload fits within budget. The returned envelope always
/// serializes to at most `max_output_bytes` UTF-8 bytes.
pub fn truncate_if_needed(
    tool: &'static str,
    kind: Option<&'static str>,
    document: &Value,
    actual_bytes: usize,
    max_output_bytes: usize,
) -> Option<Value> {
    if actual_bytes <= max_output_bytes {
        return None;
    }

    let mut envelope = Map::new();
    envelope.insert("truncated".to_owned(), Value::Bool(true));
    envelope.insert("tool".to_owned(), Value::String(tool.to_owned()));
    envelope.insert("actual_bytes".to_owned(), json!(actual_bytes));
    envelope.insert("max_output_bytes".to_owned(), json!(max_output_bytes));
    if let Some(kind) = kind {
        envelope.insert("kind".to_owned(), Value::String(kind.to_owned()));
    }

    if let Some(total_issues) = document.get("total_issues").filter(|v| !v.is_null()) {
        try_insert(
            &mut envelope,
            "total_issues",
            total_issues.clone(),
            max_output_bytes,
        );
    }
    if let Some(healthy) = document.get("healthy").filter(|v| v.is_boolean()) {
        try_insert(&mut envelope, "healthy", healthy.clone(), max_output_bytes);
    }

    insert_next_steps(&mut envelope, tool, kind, max_output_bytes);

    if let Some(gate_outcomes) = document.get("gate_outcomes").filter(|v| !v.is_null()) {
        insert_gate_outcomes(&mut envelope, gate_outcomes, max_output_bytes);
    }

    if let Some(summary) = document.get("summary").filter(|v| !v.is_null()) {
        try_insert(&mut envelope, "summary", summary.clone(), max_output_bytes);
    }

    Some(Value::Object(envelope))
}

fn try_insert(
    envelope: &mut Map<String, Value>,
    key: &str,
    value: Value,
    max_bytes: usize,
) -> bool {
    let previous = envelope.insert(key.to_owned(), value);
    if encoded_len(envelope) <= max_bytes {
        return true;
    }
    match previous {
        Some(old) => {
            envelope.insert(key.to_owned(), old);
        }
        None => {
            envelope.remove(key);
        }
    }
    false
}

fn encoded_len(map: &Map<String, Value>) -> usize {
    serde_json::to_string(map).map_or(usize::MAX, |text| text.len())
}

fn insert_next_steps(
    envelope: &mut Map<String, Value>,
    tool: &str,
    kind: Option<&str>,
    max_bytes: usize,
) {
    if try_insert(
        envelope,
        "next_steps",
        next_steps_for(tool, kind),
        max_bytes,
    ) {
        return;
    }
    let fallback = json!([{
        "action": "raise_budget",
        "description": "Increase `max_output_bytes` if you need the full JSON report."
    }]);
    try_insert(envelope, "next_steps", fallback, max_bytes);
}

fn insert_gate_outcomes(
    envelope: &mut Map<String, Value>,
    gate_outcomes: &Value,
    max_bytes: usize,
) {
    if try_insert(envelope, "gate_outcomes", gate_outcomes.clone(), max_bytes) {
        return;
    }
    if let Some(compact) = compact_gate_outcomes(gate_outcomes)
        && try_insert(envelope, "gate_outcomes", compact, max_bytes)
    {
        return;
    }
    try_insert(
        envelope,
        "gate_outcomes_omitted",
        Value::Bool(true),
        max_bytes,
    );
    if let Some(failed) = any_gate_failed(gate_outcomes) {
        try_insert(envelope, "any_gate_failed", Value::Bool(failed), max_bytes);
    }
}

fn compact_gate_outcomes(gate_outcomes: &Value) -> Option<Value> {
    match gate_outcomes {
        Value::Object(map) => {
            let mut compact = Map::with_capacity(map.len());
            for (name, outcome) in map {
                let status = outcome
                    .get("status")
                    .and_then(Value::as_str)
                    .map(|s| Value::String(s.to_owned()))
                    .or_else(|| outcome.get("passed").cloned())
                    .unwrap_or(Value::Null);
                compact.insert(name.clone(), status);
            }
            Some(Value::Object(compact))
        }
        Value::Array(items) => {
            let compact: Vec<Value> = items
                .iter()
                .map(|item| {
                    let mut entry = Map::new();
                    if let Some(gate) = item.get("gate") {
                        entry.insert("gate".to_owned(), gate.clone());
                    }
                    if let Some(status) = item.get("status") {
                        entry.insert("status".to_owned(), status.clone());
                    } else if let Some(passed) = item.get("passed") {
                        entry.insert("passed".to_owned(), passed.clone());
                    }
                    Value::Object(entry)
                })
                .collect();
            Some(Value::Array(compact))
        }
        _ => None,
    }
}

fn any_gate_failed(gate_outcomes: &Value) -> Option<bool> {
    match gate_outcomes {
        Value::Object(map) => Some(map.values().any(outcome_failed)),
        Value::Array(items) => Some(items.iter().any(outcome_failed)),
        _ => None,
    }
}

fn outcome_failed(outcome: &Value) -> bool {
    outcome
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|status| status == "fail")
        || outcome
            .get("passed")
            .and_then(Value::as_bool)
            .is_some_and(|passed| !passed)
}

const RAISE_BUDGET_DESC: &str = "Increase `max_output_bytes` if you need the full JSON report.";

fn mutation_next_steps(kind: Option<&str>) -> &'static [(&'static str, &'static str)] {
    match kind {
        Some("tasks") => &[
            (
                "narrow_scope",
                "Lower `limit` or filter `tasks` with `file` or `verdicts`.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        Some("compare") => &[
            (
                "narrow_scope",
                "Pass `verdicts` to dismiss known equivalent mutants.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        _ => &[
            (
                "narrow_scope",
                "Filter `plan` with `package`, `files`, or `in_diff`.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
    }
}

fn next_steps_for(tool: &str, kind: Option<&str>) -> Value {
    let rows: &[(&str, &str)] = match (tool, kind) {
        ("analyze", _) => &[
            (
                "summary",
                "Pass `summary: true` to return counts and gate outcomes without findings.",
            ),
            (
                "narrow_scope",
                "Filter with `packages` or `changed_since` to inspect fewer files.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        ("audit", _) => &[
            (
                "summary",
                "Pass `summary: true` on kind `report`, or use `kind: \"brief\"` for a compact review.",
            ),
            (
                "narrow_scope",
                "Filter with `packages` or `only_analyses` to reduce findings.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        ("security", _) => &[
            (
                "summary",
                "Pass `summary: true` to return counts and gate outcomes without findings.",
            ),
            (
                "narrow_scope",
                "Filter with `packages`, `changed_since`, or `only_rules`.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        ("inspect", _) => &[
            (
                "narrow_query",
                "Filter graph queries with `package`, `file`, `prefix`, or `limit`, or inspect one file or symbol.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        ("trace", _) => &[
            (
                "narrow_trace",
                "Lower `depth` or trace one direction (`callers` or `callees`) instead of both.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        ("mutation", kind) => mutation_next_steps(kind),
        ("similar_code", Some("inspect")) => &[
            (
                "narrow_results",
                "Pass `id` to inspect a single candidate pair.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        ("similar_code", _) => &[
            (
                "narrow_results",
                "Lower `top`, raise `min_score` or `min_tokens`, or filter with `packages`.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        ("project", Some("api")) => &[
            (
                "narrow_scope",
                "Filter `api` with `packages` to compare fewer crates.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
        _ => &[
            (
                "narrow_scope",
                "Choose a narrower `kind` to inspect one project view.",
            ),
            ("raise_budget", RAISE_BUDGET_DESC),
        ],
    };
    Value::Array(
        rows.iter()
            .map(|(action, description)| json!({ "action": action, "description": description }))
            .collect(),
    )
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly on unexpected None")]
mod tests {
    use super::*;

    #[test]
    fn returns_none_when_within_budget() {
        let doc = json!({ "total_issues": 0 });
        assert!(truncate_if_needed("analyze", Some("combined"), &doc, 512, 1024).is_none());
    }

    #[test]
    fn returns_valid_envelope_preserving_summary_and_gates() {
        let doc = json!({
            "total_issues": 14,
            "gate_outcomes": { "dead-code": { "status": "fail", "enforced": true } },
            "summary": { "dead_code": 14 },
        });
        let envelope = truncate_if_needed("analyze", Some("combined"), &doc, 2048, 1024)
            .expect("should truncate");
        assert!(envelope.to_string().len() <= 1024);
        assert_eq!(envelope["truncated"], true);
        assert_eq!(envelope["tool"], "analyze");
        assert_eq!(envelope["kind"], "combined");
        assert_eq!(envelope["actual_bytes"], 2048);
        assert_eq!(envelope["max_output_bytes"], 1024);
        assert_eq!(envelope["total_issues"], 14);
        assert_eq!(envelope["gate_outcomes"]["dead-code"]["status"], "fail");
        assert_eq!(envelope["summary"]["dead_code"], 14);
        assert!(!envelope["next_steps"].as_array().expect("steps").is_empty());
    }

    #[test]
    fn realistic_multi_gate_analyze_fits_within_1024_bytes() {
        let doc = json!({
            "total_issues": 4,
            "gate_outcomes": {
                "boundary-violations": { "status": "pass", "enforced": true, "observed": 0.0, "threshold": 0.0 },
                "duplication-findings": { "status": "pass", "enforced": true, "observed": 0.0, "threshold": 0.0 },
                "error-severity-findings": { "status": "fail", "enforced": true, "observed": 1.0, "threshold_label": "error" },
                "file-growth": { "status": "skipped", "enforced": false },
                "health-findings": { "status": "pass", "enforced": true, "observed": 0.0, "threshold": 0.0 },
                "parse-error": { "status": "pass", "enforced": false, "observed": 0.0 },
                "unused-files": { "status": "pass", "enforced": true, "observed": 0.0, "threshold": 0.0 },
                "visibility-findings": { "status": "fail", "enforced": true, "observed": 1.0, "threshold": 0.0, "files": [{ "path": "unused_dep/src/lib.rs", "error_count": 1, "panicked": false }] }
            },
            "summary": { "dead_code": 4 },
        });
        let envelope = truncate_if_needed("analyze", Some("combined"), &doc, 16_099, 1024)
            .expect("should truncate");
        let serialized = envelope.to_string();
        assert!(
            serialized.len() <= 1024,
            "envelope exceeded 1024 bytes ({}): {serialized}",
            serialized.len()
        );
        // Compact gate_outcomes preserves every gate status without dropping failures.
        assert_eq!(envelope["gate_outcomes"]["visibility-findings"], "fail");
        assert_eq!(envelope["gate_outcomes"]["boundary-violations"], "pass");
    }

    #[test]
    fn omits_huge_gate_outcomes_with_explicit_flag_and_failure_indicator() {
        let mut gates = Map::new();
        for index in 0..80 {
            gates.insert(
                format!("very-long-gate-name-number-{index:03}"),
                json!({ "status": if index == 5 { "fail" } else { "pass" }, "enforced": true }),
            );
        }
        let doc = json!({
            "total_issues": 1,
            "gate_outcomes": Value::Object(gates),
        });
        let envelope = truncate_if_needed("analyze", Some("combined"), &doc, 50_000, 1024)
            .expect("should truncate");
        let serialized = envelope.to_string();
        assert!(serialized.len() <= 1024, "len={}", serialized.len());
        assert!(envelope.get("gate_outcomes").is_none());
        assert_eq!(envelope["gate_outcomes_omitted"], true);
        assert_eq!(envelope["any_gate_failed"], true);
    }

    #[test]
    fn preserves_doctor_healthy_and_uses_kind_aware_next_steps() {
        let doc = json!({ "healthy": false, "checks": [] });
        let envelope = truncate_if_needed("project", Some("doctor"), &doc, 5000, 1024)
            .expect("should truncate");
        assert_eq!(envelope["healthy"], false);
        let doctor_steps = envelope["next_steps"].to_string();
        assert!(!doctor_steps.contains("packages"), "{doctor_steps}");

        let api_env = truncate_if_needed("project", Some("api"), &json!({}), 5000, 1024)
            .expect("should truncate");
        assert!(api_env["next_steps"].to_string().contains("packages"));

        let inspect_env =
            truncate_if_needed("similar_code", Some("inspect"), &json!({}), 5000, 1024)
                .expect("should truncate");
        let inspect_steps = inspect_env["next_steps"].to_string();
        assert!(inspect_steps.contains("id"), "{inspect_steps}");
        assert!(!inspect_steps.contains("top"), "{inspect_steps}");
        assert!(!inspect_steps.contains("min_score"), "{inspect_steps}");
        assert!(!inspect_steps.contains("packages"), "{inspect_steps}");
    }

    #[test]
    fn omits_summary_when_summary_exceeds_budget() {
        let huge = "x".repeat(4096);
        let doc = json!({
            "total_issues": 2,
            "summary": { "blob": huge },
        });
        let envelope = truncate_if_needed("project", Some("config"), &doc, 5000, 1024)
            .expect("should truncate");
        assert!(envelope.to_string().len() <= 1024);
        assert_eq!(envelope["truncated"], true);
        assert!(envelope.get("summary").is_none());
    }
}
