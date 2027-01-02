//! Per-tool validation rules and command-prefix mapping for MCP tools.

use serde_json::{Map, Value};

/// Maximum UTF-8 byte length accepted for `trace.error_trace` (256 KiB).
pub const MAX_ERROR_TRACE_BYTES: usize = 262_144;

/// Returns the `cargo-fallow` subcommand prefix for one tool and resolved kind.
pub fn command_prefix(tool: &str, kind: Option<&'static str>) -> Vec<String> {
    match (tool, kind) {
        ("analyze", Some("combined") | None) => Vec::new(),
        ("analyze", Some(sub)) => vec![sub.to_owned()],
        ("audit", Some("brief")) => vec!["audit".to_owned(), "--brief".to_owned()],
        ("audit", Some("decisions")) => vec!["audit".to_owned(), "--decisions".to_owned()],
        ("audit", _) => vec!["audit".to_owned()],
        ("mutation", Some("plan")) => vec!["mutation".to_owned(), "--list".to_owned()],
        ("mutation", Some("inspect")) => vec!["mutation".to_owned(), "--no-build".to_owned()],
        ("mutation", Some("tasks")) => vec!["mutation".to_owned(), "tasks".to_owned()],
        ("mutation", Some("compare")) => vec!["mutation".to_owned(), "compare".to_owned()],
        ("similar_code", _) => vec!["similar-code".to_owned()],
        ("project", kind) => project_command_prefix(kind),
        ("fix_preview", _) => vec!["fix".to_owned(), "--dry-run".to_owned()],
        _ => vec![tool.to_owned()],
    }
}

fn project_command_prefix(kind: Option<&'static str>) -> Vec<String> {
    let args: &[&str] = match kind {
        Some("boundaries") => &["project", "boundaries"],
        Some("suppressions") => &["project", "suppressions"],
        Some("affected-tests") => &["tests", "select"],
        Some("api") => &["api"],
        Some("config") => &["config", "show"],
        Some("doctor") => &["doctor"],
        Some("baseline-prune-preview") => &["config", "baselines", "prune", "--dry-run"],
        Some("cache-status") => &["config", "cache", "status"],
        _ => &["project", "info"],
    };
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// Returns whether a parameter in `arguments` is actively set.
///
/// Disabled boolean switches (`false`) and empty arrays (`[]`) are treated as
/// inactive after type validation.
pub fn param_is_active(arguments: &Map<String, Value>, key: &str) -> bool {
    match arguments.get(key) {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

/// Runs cross-parameter validation rules for one tool.
pub fn check_tool_rules(
    tool: &str,
    kind: Option<&'static str>,
    arguments: &Map<String, Value>,
) -> Result<(), String> {
    match tool {
        "analyze" => check_analyze_rules(arguments),
        "audit" => check_audit_rules(arguments),
        "inspect" => check_inspect_rules(kind, arguments),
        "trace" => check_trace_rules(arguments),
        "explain" => check_explain_rules(arguments),
        "security" => check_security_rules(arguments),
        "mutation" => check_mutation_rules(kind, arguments),
        "similar_code" => check_similar_code_rules(kind, arguments),
        "project" => check_project_rules(kind, arguments),
        "fix_preview" => check_conflict(arguments, "only_rules", "skip_rules"),
        _ => Ok(()),
    }
}

fn check_conflict(arguments: &Map<String, Value>, left: &str, right: &str) -> Result<(), String> {
    if param_is_active(arguments, left) && param_is_active(arguments, right) {
        return Err(format!("Cannot pass both `{left}` and `{right}`"));
    }
    Ok(())
}

fn check_analyze_rules(arguments: &Map<String, Value>) -> Result<(), String> {
    check_conflict(arguments, "changed_since", "base")?;
    check_conflict(arguments, "baseline", "no_baseline")?;
    check_conflict(arguments, "only_analyses", "skip_analyses")?;
    check_conflict(arguments, "only_rules", "skip_rules")?;
    check_conflict(arguments, "lean", "summary")?;
    check_conflict(arguments, "lean", "explain")?;
    check_conflict(arguments, "summary", "explain")?;
    check_conflict(arguments, "no_findings_gate", "fail_on_findings")
}

fn check_audit_rules(arguments: &Map<String, Value>) -> Result<(), String> {
    check_conflict(arguments, "only_analyses", "skip_analyses")?;
    check_conflict(arguments, "summary", "explain")?;
    if param_is_active(arguments, "fail_on_weakening")
        && arguments.get("gate").and_then(Value::as_str) == Some("all")
    {
        return Err(
            "`fail_on_weakening` compares with the base commit, and `gate` = `all` does not"
                .to_owned(),
        );
    }
    Ok(())
}

fn check_inspect_rules(
    kind: Option<&'static str>,
    arguments: &Map<String, Value>,
) -> Result<(), String> {
    match kind {
        Some("file") => {
            if !arguments.contains_key("file") {
                return Err("`inspect` with `kind` = `file` requires `file`".to_owned());
            }
            Ok(())
        }
        Some("symbol") => {
            if !arguments.contains_key("symbol") {
                return Err("`inspect` with `kind` = `symbol` requires `symbol`".to_owned());
            }
            Ok(())
        }
        Some("impact-closure") => {
            if !arguments.contains_key("file") {
                return Err("`inspect` with `kind` = `impact-closure` requires `file`".to_owned());
            }
            Ok(())
        }
        Some("query") => {
            let has_queries = param_is_active(arguments, "queries");
            let has_query = arguments.contains_key("query");
            match (has_queries, has_query) {
                (true, true) => Err("Pass either `queries` or `query`, not both".to_owned()),
                (false, false) => Err(
                    "`inspect` with `kind` = `query` requires a non-empty `queries` array or a `query` object"
                        .to_owned(),
                ),
                _ => Ok(()),
            }
        }
        _ => Ok(()),
    }
}

fn check_trace_rules(arguments: &Map<String, Value>) -> Result<(), String> {
    if param_is_active(arguments, "sites") && !arguments.contains_key("dependency") {
        return Err("`sites` requires `dependency`".to_owned());
    }
    let has_chain = param_is_active(arguments, "callers")
        || param_is_active(arguments, "callees")
        || arguments.contains_key("depth");
    if has_chain && !arguments.contains_key("symbol") {
        return Err("`callers`, `callees`, and `depth` require `symbol`".to_owned());
    }
    if let Some(error_trace) = arguments.get("error_trace").and_then(Value::as_str) {
        if error_trace.trim().is_empty() {
            return Err("`error_trace` cannot be empty".to_owned());
        }
        if error_trace.len() > MAX_ERROR_TRACE_BYTES {
            return Err("`error_trace` exceeds the 256 KiB limit".to_owned());
        }
    }
    let has_path = arguments.contains_key("from") || arguments.contains_key("to");
    let targets = usize::from(arguments.contains_key("symbol"))
        + usize::from(arguments.contains_key("dependency"))
        + usize::from(arguments.contains_key("clone"))
        + usize::from(arguments.contains_key("error_trace"))
        + usize::from(has_path);
    match targets {
        0 => Err(
            "`trace` requires `symbol`, `dependency`, `clone`, `error_trace`, or `from` and `to`"
                .to_owned(),
        ),
        1 => Ok(()),
        _ => Err(
            "Pass only one trace target: `symbol`, `dependency`, `clone`, `error_trace`, or `from` and `to`"
                .to_owned(),
        ),
    }
}

fn check_explain_rules(arguments: &Map<String, Value>) -> Result<(), String> {
    let has_rule = arguments.contains_key("rule");
    let has_tool = arguments.contains_key("tool");
    match (has_rule, has_tool) {
        (true, true) => Err("Pass either `rule` or `tool`, not both".to_owned()),
        (false, false) => Err("`explain` requires `rule` or `tool`".to_owned()),
        _ => Ok(()),
    }
}

fn check_security_rules(arguments: &Map<String, Value>) -> Result<(), String> {
    check_conflict(arguments, "only_rules", "skip_rules")?;
    check_conflict(arguments, "summary", "explain")
}

fn check_mutation_rules(
    kind: Option<&'static str>,
    arguments: &Map<String, Value>,
) -> Result<(), String> {
    match kind {
        Some("inspect") if !arguments.contains_key("mutant_id") => {
            Err("`mutation` with `kind` = `inspect` requires `mutant_id`".to_owned())
        }
        Some("tasks") if !arguments.contains_key("from_report") => {
            Err("`mutation` with `kind` = `tasks` requires `from_report`".to_owned())
        }
        Some("compare") => {
            if !arguments.contains_key("base_report") {
                return Err("`mutation` with `kind` = `compare` requires `base_report`".to_owned());
            }
            if !arguments.contains_key("head_report") {
                return Err("`mutation` with `kind` = `compare` requires `head_report`".to_owned());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn check_similar_code_rules(
    kind: Option<&'static str>,
    arguments: &Map<String, Value>,
) -> Result<(), String> {
    if kind == Some("inspect") && !arguments.contains_key("snapshot") {
        return Err("`similar_code` with `kind` = `inspect` requires `snapshot`".to_owned());
    }
    Ok(())
}

fn check_project_rules(
    kind: Option<&'static str>,
    arguments: &Map<String, Value>,
) -> Result<(), String> {
    if kind == Some("api") {
        if !arguments.contains_key("base") {
            return Err("`project` with `kind` = `api` requires `base`".to_owned());
        }
        check_conflict(arguments, "public_crate", "all_published")?;
    }
    Ok(())
}
