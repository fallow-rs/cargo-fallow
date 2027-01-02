//! Canonical intent-to-CLI and MCP routing table for `cargo-fallow://task-matrix`.

use serde_json::{Value, json};

/// One row of the agent task routing matrix.
pub struct TaskRow {
    /// What the caller wants to accomplish.
    pub intent: &'static str,
    /// Recommended MCP tool name.
    pub mcp_tool: &'static str,
    /// Example MCP arguments JSON.
    pub mcp_args: &'static str,
    /// Equivalent CLI command.
    pub cli: &'static str,
}

/// Canonical task routing rows.
pub const ROWS: &[TaskRow] = &[
    TaskRow {
        intent: "Gate the whole workspace in one pass",
        mcp_tool: "analyze",
        mcp_args: r#"{"kind": "combined"}"#,
        cli: "cargo fallow --format json --quiet",
    },
    TaskRow {
        intent: "Get compact counts and gate outcomes without full findings",
        mcp_tool: "analyze",
        mcp_args: r#"{"kind": "combined", "summary": true}"#,
        cli: "cargo fallow --summary --format json --quiet",
    },
    TaskRow {
        intent: "Judge a branch or PR against a base ref",
        mcp_tool: "audit",
        mcp_args: r#"{"kind": "report", "base": "origin/main"}"#,
        cli: "cargo fallow audit --base origin/main --format json --quiet",
    },
    TaskRow {
        intent: "Generate a PR review brief",
        mcp_tool: "audit",
        mcp_args: r#"{"kind": "brief", "base": "origin/main"}"#,
        cli: "cargo fallow audit --base origin/main --brief --format json --quiet",
    },
    TaskRow {
        intent: "List structural decisions of a change",
        mcp_tool: "audit",
        mcp_args: r#"{"kind": "decisions", "base": "origin/main"}"#,
        cli: "cargo fallow audit --base origin/main --decisions --format json --quiet",
    },
    TaskRow {
        intent: "Inspect one source file before editing",
        mcp_tool: "inspect",
        mcp_args: r#"{"file": "<PATH>"}"#,
        cli: "cargo fallow inspect --file <PATH> --format json --quiet",
    },
    TaskRow {
        intent: "Inspect one Rust symbol before refactoring",
        mcp_tool: "inspect",
        mcp_args: r#"{"symbol": "<CRATE::PATH>"}"#,
        cli: "cargo fallow inspect --symbol <CRATE::PATH> --format json --quiet",
    },
    TaskRow {
        intent: "Compute direct and transitive importers of a source file",
        mcp_tool: "inspect",
        mcp_args: r#"{"kind": "impact-closure", "file": "<PATH>"}"#,
        cli: "cargo fallow inspect --impact-closure <PATH> --format json --quiet",
    },
    TaskRow {
        intent: "Run a read-only structured query against the workspace graph",
        mcp_tool: "inspect",
        mcp_args: r#"{"kind": "query", "queries": [{"op": "graph.packages"}]}"#,
        cli: r#"cargo fallow inspect --query '{"op":"graph.packages"}' --format json --quiet"#,
    },
    TaskRow {
        intent: "Check architecture rules for existing or proposed files",
        mcp_tool: "guard",
        mcp_args: r#"{"files": ["<PATH>"]}"#,
        cli: "cargo fallow guard <PATH> --format json --quiet",
    },
    TaskRow {
        intent: "Walk multi-hop callers and callees of a Rust symbol",
        mcp_tool: "trace",
        mcp_args: r#"{"symbol": "<CRATE::PATH>", "callers": true, "callees": true, "depth": 2}"#,
        cli: "cargo fallow trace --symbol <CRATE::PATH> --callers --callees --depth 2 --format json --quiet",
    },
    TaskRow {
        intent: "Resolve a Rust panic backtrace or compiler error to workspace files and symbols",
        mcp_tool: "trace",
        mcp_args: r#"{"error_trace": "<BACKTRACE_OR_DIAGNOSTIC>"}"#,
        cli: "cargo fallow trace --error <FILE> --format json --quiet",
    },
    TaskRow {
        intent: "Trace declarations and concrete reference sites of a dependency",
        mcp_tool: "trace",
        mcp_args: r#"{"dependency": "<NAME>", "sites": true}"#,
        cli: "cargo fallow trace --dependency <NAME> --sites --format json --quiet",
    },
    TaskRow {
        intent: "Find a shortest import path between files, modules, or crates",
        mcp_tool: "trace",
        mcp_args: r#"{"from": "<FROM>", "to": "<TO>"}"#,
        cli: "cargo fallow trace --path <FROM> <TO> --format json --quiet",
    },
    TaskRow {
        intent: "Find unused dependencies, unused files, and overly broad visibility",
        mcp_tool: "analyze",
        mcp_args: r#"{"kind": "dead-code"}"#,
        cli: "cargo fallow dead-code --format json --quiet",
    },
    TaskRow {
        intent: "Check crate and module architecture boundary rules",
        mcp_tool: "analyze",
        mcp_args: r#"{"kind": "architecture"}"#,
        cli: "cargo fallow architecture --format json --quiet",
    },
    TaskRow {
        intent: "Check complexity, CRAP scores, file sizes, and hotspots",
        mcp_tool: "analyze",
        mcp_args: r#"{"kind": "health"}"#,
        cli: "cargo fallow health --format json --quiet",
    },
    TaskRow {
        intent: "Find exact, structural, or loose duplicated code",
        mcp_tool: "analyze",
        mcp_args: r#"{"kind": "duplication"}"#,
        cli: "cargo fallow duplication --format json --quiet",
    },
    TaskRow {
        intent: "Find unused or dead feature flags and env toggles",
        mcp_tool: "analyze",
        mcp_args: r#"{"kind": "flags"}"#,
        cli: "cargo fallow flags --format json --quiet",
    },
    TaskRow {
        intent: "Build a structured retirement plan for unused or always-on feature flags",
        mcp_tool: "analyze",
        mcp_args: r#"{"kind": "flags", "retirement": true}"#,
        cli: "cargo fallow flags --retirement --format json --quiet",
    },
    TaskRow {
        intent: "Scan production code for security defect candidates",
        mcp_tool: "security",
        mcp_args: "{}",
        cli: "cargo fallow security --format json --quiet",
    },
    TaskRow {
        intent: "Find functions with similar logic in different words",
        mcp_tool: "similar_code",
        mcp_args: r#"{"top": 20}"#,
        cli: "cargo fallow similar-code --top 20 --format json --quiet",
    },
    TaskRow {
        intent: "Inspect candidate pairs from a saved similar-code snapshot",
        mcp_tool: "similar_code",
        mcp_args: r#"{"kind": "inspect", "snapshot": {"kind": "similar-code", "snapshot": {}, "candidates": []}, "id": "sc_<HEX>"}"#,
        cli: "cargo fallow similar-code inspect --candidates <FILE> --id <ID> --format json --quiet",
    },
    TaskRow {
        intent: "List workspace members, targets, and configured sections",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "info"}"#,
        cli: "cargo fallow project info --format json --quiet",
    },
    TaskRow {
        intent: "Show configured and effective workspace rules and defaults",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "config", "resolved": true}"#,
        cli: "cargo fallow config show --resolved --format json --quiet",
    },
    TaskRow {
        intent: "Check workspace setup, config health, and CI scripts",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "doctor"}"#,
        cli: "cargo fallow doctor --format json --quiet",
    },
    TaskRow {
        intent: "Preview stale baseline entries without modifying the baseline file",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "baseline-prune-preview"}"#,
        cli: "cargo fallow config baselines prune --dry-run --format json --quiet",
    },
    TaskRow {
        intent: "Inspect audit base-commit cache status without modifying files",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "cache-status"}"#,
        cli: "cargo fallow config cache status --format json --quiet",
    },
    TaskRow {
        intent: "List configured architecture boundary rules",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "boundaries"}"#,
        cli: "cargo fallow project boundaries --format json --quiet",
    },
    TaskRow {
        intent: "List active suppression comments across the workspace",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "suppressions"}"#,
        cli: "cargo fallow project suppressions --format json --quiet",
    },
    TaskRow {
        intent: "Select tests affected by current working-tree changes",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "affected-tests"}"#,
        cli: "cargo fallow tests select --format json --quiet",
    },
    TaskRow {
        intent: "Compare published library public APIs against a base ref",
        mcp_tool: "project",
        mcp_args: r#"{"kind": "api", "base": "origin/main"}"#,
        cli: "cargo fallow api --base origin/main --format json --quiet",
    },
    TaskRow {
        intent: "List mutation candidates without compiling or running tests",
        mcp_tool: "mutation",
        mcp_args: r#"{"kind": "plan"}"#,
        cli: "cargo fallow mutation --list --format json --quiet",
    },
    TaskRow {
        intent: "Extract open survivor and uncovered tasks from a saved mutation report",
        mcp_tool: "mutation",
        mcp_args: r#"{"kind": "tasks", "from_report": "<REPORT.json>"}"#,
        cli: "cargo fallow mutation tasks --from-report <REPORT.json> --format json --quiet",
    },
    TaskRow {
        intent: "Compare two saved mutation reports for new survivors and score delta",
        mcp_tool: "mutation",
        mcp_args: r#"{"kind": "compare", "base_report": "<BASE.json>", "head_report": "<HEAD.json>"}"#,
        cli: "cargo fallow mutation compare --base <BASE.json> --head <HEAD.json> --format json --quiet",
    },
    TaskRow {
        intent: "Preview automatic dependency and visibility fixes with a sealed plan",
        mcp_tool: "fix_preview",
        mcp_args: "{}",
        cli: "cargo fallow fix --dry-run --format json --quiet",
    },
    TaskRow {
        intent: "Apply a verified fix plan from fix_preview",
        mcp_tool: "fix_apply",
        mcp_args: r#"{"plan": {"schema_version": 1, "digest": "<HEX>", "files": [], "edits": []}}"#,
        cli: "cargo fallow fix --plan <PATH> --format json --quiet",
    },
    TaskRow {
        intent: "Explain a rule or read a tool usage guide",
        mcp_tool: "explain",
        mcp_args: r#"{"rule": "<RULE>"}"#,
        cli: "cargo fallow explain <RULE> --format json",
    },
];

/// Renders the task matrix JSON payload.
pub fn payload() -> Value {
    let rows: Vec<Value> = ROWS
        .iter()
        .map(|row| {
            json!({
                "intent": row.intent,
                "mcp_tool": row.mcp_tool,
                "mcp_args": row.mcp_args,
                "cli": row.cli,
            })
        })
        .collect();
    json!({
        "note": "Canonical routing table from task intent to MCP tool and CLI command. Use fix_preview before fix_apply.",
        "rows": rows,
    })
}
