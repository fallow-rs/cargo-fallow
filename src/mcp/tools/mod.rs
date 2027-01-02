//! Declarative MCP tool manifest, JSON Schema generation, and CLI argument
//! builders.
//!
//! No rule logic lives here. Each tool maps to existing `cargo-fallow`
//! subcommands using `--flag=value` and `--` positional separation so no
//! parameter value can smuggle a CLI flag.

mod rules;
mod specs;

use serde_json::{Map, Value, json};

use crate::mcp::budget::DEFAULT_MAX_OUTPUT_BYTES;
use crate::mcp::validate::{did_you_mean, strip_blank_scopes};
use rules::{check_tool_rules, command_prefix, param_is_active};
use specs::TOOLS;

/// Validated tool call with its action and optional response budget.
#[derive(Debug, PartialEq, Eq)]
pub struct ResolvedCall {
    pub tool: &'static str,
    pub kind: Option<&'static str>,
    pub max_output_bytes: Option<usize>,
    pub action: ToolAction,
}

/// Resolved action for one validated `tools/call` request.
#[derive(Debug, PartialEq, Eq)]
pub enum ToolAction {
    /// Run a normal `cargo-fallow` command with these arguments.
    Command(Vec<String>),
    /// Return the built-in tool guide in-process without running a command.
    ToolGuide(&'static str),
    /// Write the plan JSON to a private temp file and run `fix --plan=<path>`.
    FixApply(Value),
    /// Write raw error text to a private temp file and run `trace --error=<path>`.
    TraceError(String),
    /// Write snapshot JSON to a private temp file and run `similar-code inspect`.
    SimilarCodeInspect { snapshot: Value, id: Option<String> },
}

/// The value type of one tool parameter.
#[derive(Debug, Clone, Copy)]
pub enum ParamKind {
    /// A string value.
    Text,
    /// A string value constrained to a static enum.
    Enum(&'static [&'static str]),
    /// A boolean switch (`true` emits the flag).
    Switch,
    /// A list of strings.
    List,
    /// A list of strings constrained to a static enum.
    EnumList(&'static [&'static str]),
    /// A boolean switch (`true` expands to `all`) or a list of enum values.
    BoolOrEnumList(&'static [&'static str]),
    /// An integer within an inclusive range.
    Int { min: u64, max: Option<u64> },
    /// A finite floating-point number within an inclusive range.
    Number { min: f64, max: f64 },
    /// A JSON object (used by `fix_apply.plan`, `inspect.query`, `similar_code.snapshot`).
    Object,
    /// A JSON array of JSON objects (used by `inspect.queries`).
    ObjectList,
}

/// How a parameter becomes CLI arguments.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// `--flag=value` (or `--flag` for `Switch`).
    Flag(&'static str),
    /// Positional argument after `--`.
    Positional,
    /// First argument of `--path FROM TO`.
    PathStart,
    /// Second argument of `--path FROM TO`.
    PathEnd,
    /// Handled directly in `Tool::resolve` (not a generic CLI flag).
    Special,
}

/// Static specification of one tool parameter.
#[derive(Debug)]
pub struct Param {
    pub name: &'static str,
    pub kind: ParamKind,
    place: Place,
    pub required: bool,
    /// When non-empty, only these `kind` values accept this parameter.
    pub allowed_kinds: &'static [&'static str],
    pub description: &'static str,
}

impl Param {
    const fn new(
        name: &'static str,
        kind: ParamKind,
        place: Place,
        description: &'static str,
    ) -> Self {
        Self {
            name,
            kind,
            place,
            required: false,
            allowed_kinds: &[],
            description,
        }
    }

    const fn required(mut self) -> Self {
        self.required = true;
        self
    }

    const fn for_kinds(mut self, kinds: &'static [&'static str]) -> Self {
        self.allowed_kinds = kinds;
        self
    }

    fn schema(&self) -> Value {
        match self.kind {
            ParamKind::Text => json!({ "type": "string", "description": self.description }),
            ParamKind::Enum(values) => json!({
                "type": "string",
                "enum": values,
                "description": self.description,
            }),
            ParamKind::Switch => json!({ "type": "boolean", "description": self.description }),
            ParamKind::List => json!({
                "type": "array",
                "items": { "type": "string" },
                "description": self.description,
            }),
            ParamKind::EnumList(values) => json!({
                "type": "array",
                "items": { "type": "string", "enum": values },
                "description": self.description,
            }),
            ParamKind::BoolOrEnumList(values) => json!({
                "oneOf": [
                    { "type": "boolean" },
                    { "type": "array", "items": { "type": "string", "enum": values } }
                ],
                "description": self.description,
            }),
            ParamKind::Int { min, max } => {
                let mut obj = json!({
                    "type": "integer",
                    "minimum": min,
                    "description": self.description,
                });
                if let Some(max) = max {
                    obj["maximum"] = json!(max);
                }
                obj
            }
            ParamKind::Number { min, max } => json!({
                "type": "number",
                "minimum": min,
                "maximum": max,
                "description": self.description,
            }),
            ParamKind::Object => json!({ "type": "object", "description": self.description }),
            ParamKind::ObjectList => json!({
                "type": "array",
                "items": { "type": "object" },
                "description": self.description,
            }),
        }
    }

    fn extract_values(&self, value: &Value) -> Result<Vec<String>, String> {
        match self.kind {
            ParamKind::Switch => match value.as_bool() {
                Some(false) => Ok(Vec::new()),
                Some(true) => Ok(vec![String::new()]),
                None => Err(format!("`{}` must be true or false", self.name)),
            },
            ParamKind::Text => value
                .as_str()
                .map(|text| vec![text.to_owned()])
                .ok_or_else(|| format!("`{}` must be a string", self.name)),
            ParamKind::Enum(allowed) => self.extract_enum(value, allowed),
            ParamKind::List => self.extract_string_list(value, None),
            ParamKind::EnumList(allowed) => self.extract_string_list(value, Some(allowed)),
            ParamKind::BoolOrEnumList(allowed) => match value {
                Value::Bool(false) => Ok(Vec::new()),
                Value::Bool(true) => Ok(vec!["all".to_owned()]),
                Value::Array(_) => self.extract_string_list(value, Some(allowed)),
                _ => Err(format!(
                    "`{}` must be true, false, or a list of: {}",
                    self.name,
                    allowed.join(", ")
                )),
            },
            ParamKind::Int { min, max } => self.extract_int(value, min, max),
            ParamKind::Number { min, max } => self.extract_number(value, min, max),
            ParamKind::Object => {
                if value.is_object() {
                    Ok(Vec::new())
                } else {
                    Err(format!("`{}` must be a JSON object", self.name))
                }
            }
            ParamKind::ObjectList => {
                let Some(items) = value.as_array() else {
                    return Err(format!("`{}` must be a list of JSON objects", self.name));
                };
                if items.iter().all(Value::is_object) {
                    Ok(Vec::new())
                } else {
                    Err(format!("`{}` must be a list of JSON objects", self.name))
                }
            }
        }
    }

    fn extract_enum(&self, value: &Value, allowed: &[&str]) -> Result<Vec<String>, String> {
        let Some(text) = value.as_str() else {
            return Err(format!(
                "`{}` must be one of: {}",
                self.name,
                allowed.join(", ")
            ));
        };
        if allowed.contains(&text) {
            Ok(vec![text.to_owned()])
        } else {
            let hint = did_you_mean(text, allowed, 2);
            Err(format!(
                "`{}` has unknown value `{text}`. Valid values: {}.{hint}",
                self.name,
                allowed.join(", ")
            ))
        }
    }

    fn extract_string_list(
        &self,
        value: &Value,
        allowed: Option<&[&str]>,
    ) -> Result<Vec<String>, String> {
        let Some(items) = value.as_array() else {
            return Err(format!("`{}` must be a list of strings", self.name));
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let Some(text) = item.as_str() else {
                return Err(format!("`{}` must be a list of strings", self.name));
            };
            if let Some(allowed) = allowed
                && !allowed.contains(&text)
            {
                let hint = did_you_mean(text, allowed, 2);
                return Err(format!(
                    "`{}` has unknown item `{text}`. Valid values: {}.{hint}",
                    self.name,
                    allowed.join(", ")
                ));
            }
            out.push(text.to_owned());
        }
        Ok(out)
    }

    fn extract_int(
        &self,
        value: &Value,
        min: u64,
        max: Option<u64>,
    ) -> Result<Vec<String>, String> {
        let Some(number) = value.as_u64() else {
            return Err(format!("`{}` must be a non-negative integer", self.name));
        };
        if number < min || max.is_some_and(|upper| number > upper) {
            let range = max.map_or_else(
                || format!("at least {min}"),
                |upper| format!("from {min} to {upper}"),
            );
            return Err(format!("`{}` must be {range}", self.name));
        }
        Ok(vec![number.to_string()])
    }

    fn extract_number(&self, value: &Value, min: f64, max: f64) -> Result<Vec<String>, String> {
        let Some(number) = value.as_f64() else {
            return Err(format!("`{}` must be a number", self.name));
        };
        if !number.is_finite() || number < min || number > max {
            return Err(format!(
                "`{}` must be a number from {min} to {max}",
                self.name
            ));
        }
        Ok(vec![number.to_string()])
    }
}

/// Optional `kind` selector specification for a multi-mode tool.
#[derive(Debug, Clone, Copy)]
pub struct KindSpec {
    pub values: &'static [&'static str],
    pub required: bool,
    pub description: &'static str,
}

/// Static specification of one MCP tool.
#[derive(Debug)]
pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
    pub kind_spec: Option<KindSpec>,
    pub params: &'static [Param],
    pub examples: &'static [&'static str],
}

/// All registered MCP tools.
pub fn all() -> &'static [Tool] {
    &TOOLS
}

/// All registered MCP tool names.
pub fn names() -> Vec<&'static str> {
    TOOLS.iter().map(|tool| tool.name).collect()
}

/// Finds a tool by exact name.
pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.name == name)
}

/// Formats an actionable error for an unknown tool name.
pub fn unknown_tool_error(name: &str) -> String {
    let known = names();
    let hint = did_you_mean(name, &known, 3);
    format!("The server has no tool `{name}`.{hint}")
}

/// Returns the `tools/list` payload.
pub fn list() -> Vec<Value> {
    TOOLS.iter().map(Tool::describe).collect()
}

impl Tool {
    /// Returns the MCP `tools/list` schema entry for this tool.
    pub fn describe(&self) -> Value {
        let mut properties = Map::new();
        let mut required: Vec<&str> = Vec::new();
        if let Some(kind) = self.kind_spec {
            let mut schema = json!({
                "type": "string",
                "enum": kind.values,
                "description": kind.description,
            });
            if kind.required {
                required.push("kind");
            } else {
                schema["default"] = json!(kind.values[0]);
            }
            properties.insert("kind".to_owned(), schema);
        }
        for param in self.params {
            properties.insert(param.name.to_owned(), param.schema());
            if param.required {
                required.push(param.name);
            }
        }
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": self.read_only,
                "destructiveHint": self.destructive,
                "idempotentHint": self.idempotent,
                "openWorldHint": false,
            },
        })
    }

    /// Compact summary entry for `cargo-fallow://tools`.
    pub fn manifest_entry(&self) -> Value {
        let mut entry = json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "read_only": self.read_only,
            "guide_uri": format!("cargo-fallow://tools/{}", self.name),
            "parameters": self.params.iter().map(|param| param.name).collect::<Vec<_>>(),
        });
        if let Some(kind) = self.kind_spec {
            entry["kinds"] = json!(kind.values);
            entry["kind_required"] = json!(kind.required);
        }
        entry
    }

    /// Detailed guide document for `cargo-fallow://tools/{name}` and
    /// `explain(tool=...)`.
    pub fn guide(&self) -> Value {
        let params: Vec<Value> = self
            .params
            .iter()
            .map(|param| {
                let mut row = json!({
                    "name": param.name,
                    "required": param.required,
                    "description": param.description,
                });
                if !param.allowed_kinds.is_empty() {
                    row["kinds"] = json!(param.allowed_kinds);
                }
                row
            })
            .collect();
        let mut doc = json!({
            "tool": self.name,
            "title": self.title,
            "description": self.description,
            "read_only": self.read_only,
            "parameters": params,
            "examples": self.examples,
        });
        if let Some(kind) = self.kind_spec {
            doc["kinds"] = json!(kind.values);
            doc["kind_required"] = json!(kind.required);
        }
        doc
    }

    /// Validates `arguments` and resolves this call into a [`ResolvedCall`].
    pub fn resolve(&self, raw_arguments: &Map<String, Value>) -> Result<ResolvedCall, String> {
        self.check_param_names(raw_arguments)?;
        let arguments = strip_blank_scopes(raw_arguments);
        let kind = self.resolve_kind(&arguments)?;
        self.validate_param_types(&arguments)?;
        self.check_kind_compatibility(kind, &arguments)?;
        check_tool_rules(self.name, kind, &arguments)?;
        let max_output_bytes = self.resolve_max_output_bytes(&arguments);
        let action = self.resolve_action(kind, &arguments)?;
        Ok(ResolvedCall {
            tool: self.name,
            kind,
            max_output_bytes,
            action,
        })
    }

    fn resolve_max_output_bytes(&self, arguments: &Map<String, Value>) -> Option<usize> {
        if !self.params.iter().any(|p| p.name == "max_output_bytes") {
            return None;
        }
        let limit = arguments
            .get("max_output_bytes")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
        Some(limit)
    }

    fn resolve_action(
        &self,
        kind: Option<&'static str>,
        arguments: &Map<String, Value>,
    ) -> Result<ToolAction, String> {
        if self.name == "fix_apply" {
            let plan = arguments
                .get("plan")
                .filter(|value| value.is_object())
                .cloned()
                .ok_or_else(|| "`fix_apply` requires a JSON object in `plan`".to_owned())?;
            return Ok(ToolAction::FixApply(plan));
        }

        if self.name == "explain"
            && let Some(tool_value) = arguments.get("tool")
        {
            let tool_name = tool_value
                .as_str()
                .ok_or_else(|| "`tool` must be a string".to_owned())?;
            let target = find(tool_name).ok_or_else(|| unknown_tool_error(tool_name))?;
            return Ok(ToolAction::ToolGuide(target.name));
        }

        if self.name == "trace"
            && let Some(error_trace) = arguments.get("error_trace").and_then(Value::as_str)
        {
            return Ok(ToolAction::TraceError(error_trace.to_owned()));
        }

        if self.name == "similar_code" && kind == Some("inspect") {
            let snapshot = arguments
                .get("snapshot")
                .filter(|value| value.is_object())
                .cloned()
                .ok_or_else(|| {
                    "`similar_code` with `kind` = `inspect` requires a JSON object in `snapshot`"
                        .to_owned()
                })?;
            let id = arguments
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            return Ok(ToolAction::SimilarCodeInspect { snapshot, id });
        }

        if self.name == "inspect" {
            return build_inspect_args(kind, arguments).map(ToolAction::Command);
        }

        self.build_command_args(kind, arguments)
            .map(ToolAction::Command)
    }

    fn check_param_names(&self, arguments: &Map<String, Value>) -> Result<(), String> {
        let mut known: Vec<&str> = self.params.iter().map(|param| param.name).collect();
        if self.kind_spec.is_some() {
            known.push("kind");
        }
        for name in arguments.keys() {
            if !known.contains(&name.as_str()) {
                let hint = did_you_mean(name, &known, 2);
                return Err(format!("`{}` has no parameter `{name}`.{hint}", self.name));
            }
        }
        Ok(())
    }

    fn resolve_kind(&self, arguments: &Map<String, Value>) -> Result<Option<&'static str>, String> {
        let Some(spec) = self.kind_spec else {
            return Ok(None);
        };
        let Some(value) = arguments.get("kind") else {
            if spec.required {
                return Err(format!(
                    "`{}` requires `kind` ({}).",
                    self.name,
                    spec.values.join(", ")
                ));
            }
            if self.name == "inspect" {
                return Ok(Some(infer_inspect_kind(arguments)));
            }
            return Ok(Some(spec.values[0]));
        };
        let Some(raw) = value.as_str() else {
            return Err(format!("`kind` must be one of: {}", spec.values.join(", ")));
        };
        spec.values
            .iter()
            .copied()
            .find(|&k| k == raw)
            .ok_or_else(|| {
                let hint = did_you_mean(raw, spec.values, 2);
                format!("`kind` is not one of: {}.{hint}", spec.values.join(", "))
            })
            .map(Some)
    }

    fn validate_param_types(&self, arguments: &Map<String, Value>) -> Result<(), String> {
        for param in self.params {
            if let Some(value) = arguments.get(param.name) {
                let _ = param.extract_values(value)?;
            }
        }
        Ok(())
    }

    fn check_kind_compatibility(
        &self,
        kind: Option<&'static str>,
        arguments: &Map<String, Value>,
    ) -> Result<(), String> {
        let Some(kind) = kind else {
            return Ok(());
        };
        for param in self.params {
            if param_is_active(arguments, param.name)
                && !param.allowed_kinds.is_empty()
                && !param.allowed_kinds.contains(&kind)
            {
                return Err(format!(
                    "`{}` is not valid for `{}` with `kind` = `{kind}`. Valid kinds: {}.",
                    param.name,
                    self.name,
                    param.allowed_kinds.join(", ")
                ));
            }
        }
        Ok(())
    }

    fn build_command_args(
        &self,
        kind: Option<&'static str>,
        arguments: &Map<String, Value>,
    ) -> Result<Vec<String>, String> {
        let mut out = command_prefix(self.name, kind);
        let mut positional = Vec::new();
        let mut path = [None, None];

        for param in self.params {
            let values = match arguments.get(param.name) {
                Some(value) => param.extract_values(value)?,
                None => Vec::new(),
            };
            if param.required
                && values.is_empty()
                && !matches!(param.kind, ParamKind::Object | ParamKind::ObjectList)
            {
                return Err(format!("`{}` requires `{}`", self.name, param.name));
            }
            push_param_args(param, values, &mut out, &mut positional, &mut path);
        }

        out.extend(import_path(path)?);
        if !positional.is_empty() {
            out.push("--".to_owned());
            out.append(&mut positional);
        }
        Ok(out)
    }
}

fn infer_inspect_kind(arguments: &Map<String, Value>) -> &'static str {
    let has_file = arguments.contains_key("file");
    let has_symbol = arguments.contains_key("symbol");
    let has_query = arguments.contains_key("query") || param_is_active(arguments, "queries");
    if has_symbol && !has_file && !has_query {
        "symbol"
    } else if has_query && !has_file && !has_symbol {
        "query"
    } else {
        "file"
    }
}

fn build_inspect_args(
    kind: Option<&'static str>,
    arguments: &Map<String, Value>,
) -> Result<Vec<String>, String> {
    let mut out = vec!["inspect".to_owned()];
    match kind {
        Some("file") => {
            let file = arguments
                .get("file")
                .and_then(Value::as_str)
                .ok_or_else(|| "`inspect` requires `file`".to_owned())?;
            out.push(format!("--file={file}"));
        }
        Some("symbol") => {
            let symbol = arguments
                .get("symbol")
                .and_then(Value::as_str)
                .ok_or_else(|| "`inspect` requires `symbol`".to_owned())?;
            out.push(format!("--symbol={symbol}"));
        }
        Some("impact-closure") => {
            let file = arguments
                .get("file")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    "`inspect` with `kind` = `impact-closure` requires `file`".to_owned()
                })?;
            out.push(format!("--impact-closure={file}"));
        }
        Some("query") => {
            let payload = if param_is_active(arguments, "queries") {
                arguments.get("queries")
            } else {
                arguments.get("query")
            }
            .ok_or_else(|| {
                "`inspect` with `kind` = `query` requires `queries` or `query`".to_owned()
            })?;
            let serialized = serde_json::to_string(payload)
                .map_err(|err| format!("Cannot serialize `inspect` query: {err}"))?;
            out.push(format!("--query={serialized}"));
        }
        other => return Err(format!("Unsupported `inspect` kind: {other:?}")),
    }
    Ok(out)
}

fn push_param_args(
    param: &Param,
    values: Vec<String>,
    out: &mut Vec<String>,
    positional: &mut Vec<String>,
    path: &mut [Option<String>; 2],
) {
    match (param.place, param.kind) {
        (Place::Flag(flag), ParamKind::Switch) => {
            out.extend(values.iter().map(|_| flag.to_owned()));
        }
        (Place::Flag(flag), _) => {
            out.extend(values.into_iter().map(|value| format!("{flag}={value}")));
        }
        (Place::Positional, _) => positional.extend(values),
        (Place::PathStart, _) => path[0] = values.into_iter().next(),
        (Place::PathEnd, _) => path[1] = values.into_iter().next(),
        (Place::Special, _) => {}
    }
}

fn import_path(ends: [Option<String>; 2]) -> Result<Vec<String>, String> {
    match ends {
        [None, None] => Ok(Vec::new()),
        [Some(from), Some(to)] if !from.starts_with('-') && !to.starts_with('-') => {
            Ok(vec!["--path".to_owned(), from, to])
        }
        _ => Err("An import path needs a file, module, or crate in `from` and in `to`".to_owned()),
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly on unexpected Ok")]
mod tests {
    use super::*;

    fn resolve(tool: &str, arguments: &Value) -> Result<ToolAction, String> {
        resolve_call(tool, arguments).map(|call| call.action)
    }

    fn resolve_call(tool: &str, arguments: &Value) -> Result<ResolvedCall, String> {
        let Some(tool) = find(tool) else {
            return Err(unknown_tool_error(tool));
        };
        let map = arguments.as_object().cloned().unwrap_or_default();
        tool.resolve(&map)
    }

    #[test]
    fn a_value_that_looks_like_a_flag_stays_a_value() {
        assert_eq!(
            resolve(
                "analyze",
                &json!({ "kind": "health", "packages": ["--fix", "b"], "lean": true })
            ),
            Ok(ToolAction::Command(
                ["health", "--package=--fix", "--package=b", "--lean"]
                    .map(str::to_owned)
                    .to_vec()
            ))
        );
        assert_eq!(
            resolve("guard", &json!({ "files": ["--output-file=x"] })),
            Ok(ToolAction::Command(
                ["guard", "--", "--output-file=x"]
                    .map(str::to_owned)
                    .to_vec()
            ))
        );
        assert!(resolve("trace", &json!({ "from": "a", "to": "--output-file=x" })).is_err());
        assert!(resolve("trace", &json!({ "from": "a" })).is_err());
    }

    #[test]
    fn per_kind_validation_and_suggestions_are_actionable() {
        let err = resolve(
            "analyze",
            &json!({ "kind": "health", "only_analyses": ["health"] }),
        )
        .expect_err("only_analyses invalid for health");
        assert!(err.contains("only_analyses"), "{err}");

        let err = resolve("trace", &json!({ "sites": true, "symbol": "a::b" }))
            .expect_err("sites requires dependency");
        assert!(err.contains("dependency"), "{err}");

        let err = resolve(
            "mutation",
            &json!({ "kind": "plan", "mutant_id": "0123456789abcdef" }),
        )
        .expect_err("mutant_id invalid for plan");
        assert!(err.contains("mutant_id"), "{err}");

        let err = resolve("analyze", &json!({ "kind": "healthz" })).expect_err("typo kind");
        assert!(err.contains("Did you mean `health`?"), "{err}");

        let err = resolve("analyze", &json!({ "summaryz": true })).expect_err("typo param");
        assert!(err.contains("Did you mean `summary`?"), "{err}");

        let err = unknown_tool_error("fix_prev");
        assert!(err.contains("Did you mean `fix_preview`?"), "{err}");
    }

    #[test]
    fn disabled_switches_empty_lists_and_explain_conflicts_validate_cleanly() {
        assert_eq!(
            resolve(
                "analyze",
                &json!({ "kind": "dead-code", "preview": false, "only_analyses": [] })
            ),
            Ok(ToolAction::Command(vec!["dead-code".to_owned()]))
        );
        let err = resolve("analyze", &json!({ "kind": "dead-code", "preview": true }))
            .expect_err("preview=true invalid for dead-code");
        assert!(err.contains("preview"), "{err}");
        let err = resolve("analyze", &json!({ "kind": "dead-code", "preview": "yes" }))
            .expect_err("wrong type rejected before kind check");
        assert!(err.contains("true or false"), "{err}");

        let err = resolve("analyze", &json!({ "lean": true, "explain": true }))
            .expect_err("lean + explain conflict");
        assert!(err.contains("lean") && err.contains("explain"), "{err}");
        for kind in ["brief", "decisions"] {
            let err = resolve("audit", &json!({ "kind": kind, "explain": true }))
                .expect_err("explain invalid on brief/decisions");
            assert!(err.contains("explain"), "{err}");
            assert!(resolve("audit", &json!({ "kind": kind, "explain": false })).is_ok());
        }

        assert_eq!(
            resolve("similar_code", &json!({ "top": 0 })),
            Ok(ToolAction::Command(vec![
                "similar-code".to_owned(),
                "--top=0".to_owned()
            ]))
        );
        let err = resolve("similar_code", &json!({ "min_tokens": 4_294_967_296_u64 }))
            .expect_err("min_tokens above u32::MAX rejected");
        assert!(err.contains("min_tokens"), "{err}");
    }

    #[test]
    fn wave_two_tools_resolve_and_validate_cleanly() {
        // inspect: backwards-compatible file/symbol plus impact-closure and query
        assert_eq!(
            resolve("inspect", &json!({ "file": "src/lib.rs" })),
            Ok(ToolAction::Command(vec![
                "inspect".to_owned(),
                "--file=src/lib.rs".to_owned()
            ]))
        );
        assert_eq!(
            resolve("inspect", &json!({ "symbol": "demo::util::greet" })),
            Ok(ToolAction::Command(vec![
                "inspect".to_owned(),
                "--symbol=demo::util::greet".to_owned()
            ]))
        );
        assert_eq!(
            resolve(
                "inspect",
                &json!({ "kind": "impact-closure", "file": "src/util.rs" })
            ),
            Ok(ToolAction::Command(vec![
                "inspect".to_owned(),
                "--impact-closure=src/util.rs".to_owned()
            ]))
        );
        assert_eq!(
            resolve(
                "inspect",
                &json!({ "kind": "query", "queries": [{ "op": "graph.packages" }] })
            ),
            Ok(ToolAction::Command(vec![
                "inspect".to_owned(),
                "--query=[{\"op\":\"graph.packages\"}]".to_owned()
            ]))
        );
        assert!(
            resolve(
                "inspect",
                &json!({ "file": "src/lib.rs", "symbol": "a::b" })
            )
            .is_err()
        );
        assert!(resolve("inspect", &json!({ "kind": "query", "queries": [] })).is_err());

        // trace: call chains and error_trace
        assert_eq!(
            resolve(
                "trace",
                &json!({ "symbol": "demo::a", "callers": true, "callees": true, "depth": 3 })
            ),
            Ok(ToolAction::Command(vec![
                "trace".to_owned(),
                "--symbol=demo::a".to_owned(),
                "--callers".to_owned(),
                "--callees".to_owned(),
                "--depth=3".to_owned(),
            ]))
        );
        assert!(resolve("trace", &json!({ "dependency": "serde", "callers": true })).is_err());
        assert!(resolve("trace", &json!({ "symbol": "demo::a", "depth": 9 })).is_err());
        assert_eq!(
            resolve("trace", &json!({ "error_trace": "error[E0308]: oops" })),
            Ok(ToolAction::TraceError("error[E0308]: oops".to_owned()))
        );
        assert!(resolve("trace", &json!({ "error_trace": "   " })).is_err());
        assert!(
            resolve(
                "trace",
                &json!({ "error_trace": "x".repeat(rules::MAX_ERROR_TRACE_BYTES + 1) })
            )
            .is_err()
        );
        assert!(
            resolve(
                "trace",
                &json!({ "error_trace": "boom", "symbol": "demo::a" })
            )
            .is_err()
        );
    }

    #[test]
    fn wave_two_project_similar_code_and_budget_validate_cleanly() {
        // project: config, doctor, baseline-prune-preview
        assert_eq!(
            resolve("project", &json!({ "kind": "config", "resolved": true })),
            Ok(ToolAction::Command(vec![
                "config".to_owned(),
                "show".to_owned(),
                "--resolved".to_owned(),
            ]))
        );
        assert_eq!(
            resolve("project", &json!({ "kind": "doctor" })),
            Ok(ToolAction::Command(vec!["doctor".to_owned()]))
        );
        assert_eq!(
            resolve(
                "project",
                &json!({ "kind": "baseline-prune-preview", "baseline": "base.json" })
            ),
            Ok(ToolAction::Command(vec![
                "config".to_owned(),
                "baselines".to_owned(),
                "prune".to_owned(),
                "--dry-run".to_owned(),
                "--baseline=base.json".to_owned(),
            ]))
        );
        assert!(resolve("project", &json!({ "kind": "doctor", "resolved": true })).is_err());
        assert!(
            resolve(
                "project",
                &json!({ "kind": "config", "baseline": "a.json" })
            )
            .is_err()
        );

        // similar_code: inspect mode and find-only conflict
        assert_eq!(
            resolve(
                "similar_code",
                &json!({ "kind": "inspect", "snapshot": { "pairs": [] }, "id": "sim-1" })
            ),
            Ok(ToolAction::SimilarCodeInspect {
                snapshot: json!({ "pairs": [] }),
                id: Some("sim-1".to_owned()),
            })
        );
        assert!(resolve("similar_code", &json!({ "kind": "inspect" })).is_err());
        assert!(
            resolve(
                "similar_code",
                &json!({ "kind": "inspect", "snapshot": {}, "top": 5 })
            )
            .is_err()
        );
        assert!(resolve("similar_code", &json!({ "kind": "find", "snapshot": {} })).is_err());

        // max_output_bytes validation and default
        let call = resolve_call("analyze", &json!({})).expect("default budget");
        assert_eq!(call.max_output_bytes, Some(DEFAULT_MAX_OUTPUT_BYTES));
        let call = resolve_call("analyze", &json!({ "max_output_bytes": 2048 })).expect("custom");
        assert_eq!(call.max_output_bytes, Some(2048));
        assert!(resolve_call("analyze", &json!({ "max_output_bytes": 512 })).is_err());
        assert!(resolve_call("analyze", &json!({ "max_output_bytes": "big" })).is_err());
    }

    #[test]
    fn blank_scopes_are_stripped_before_cli_building() {
        assert_eq!(
            resolve(
                "analyze",
                &json!({ "changed_since": "   ", "baseline": "" })
            ),
            Ok(ToolAction::Command(Vec::new()))
        );
        let err = resolve("project", &json!({ "kind": "api", "base": "  " }))
            .expect_err("blank base is stripped and then required");
        assert!(err.contains("requires `base`"), "{err}");
    }

    #[test]
    fn audit_weakening_worsened_and_staged_parameters_validate_cleanly() {
        assert_eq!(
            resolve(
                "audit",
                &json!({
                    "kind": "report",
                    "fail_on_weakening": true,
                    "worsened": "error",
                    "staged": true
                })
            ),
            Ok(ToolAction::Command(vec![
                "audit".to_owned(),
                "--fail-on-weakening=all".to_owned(),
                "--worsened=error".to_owned(),
                "--staged".to_owned(),
            ]))
        );
        assert_eq!(
            resolve(
                "audit",
                &json!({
                    "kind": "report",
                    "fail_on_weakening": ["test-weakened", "suppression-added"],
                    "worsened": "off"
                })
            ),
            Ok(ToolAction::Command(vec![
                "audit".to_owned(),
                "--fail-on-weakening=test-weakened".to_owned(),
                "--fail-on-weakening=suppression-added".to_owned(),
                "--worsened=off".to_owned(),
            ]))
        );
        assert_eq!(
            resolve("audit", &json!({ "kind": "brief", "staged": true })),
            Ok(ToolAction::Command(vec![
                "audit".to_owned(),
                "--brief".to_owned(),
                "--staged".to_owned(),
            ]))
        );
        assert!(
            resolve(
                "audit",
                &json!({ "kind": "brief", "fail_on_weakening": true })
            )
            .is_err()
        );
        assert!(resolve("audit", &json!({ "kind": "brief", "worsened": "error" })).is_err());
        assert!(
            resolve(
                "audit",
                &json!({ "kind": "report", "fail_on_weakening": ["unknown-kind"] })
            )
            .is_err()
        );
        assert!(resolve("audit", &json!({ "kind": "report", "worsened": "bad" })).is_err());
        let err = resolve(
            "audit",
            &json!({ "kind": "report", "gate": "all", "fail_on_weakening": true }),
        )
        .expect_err("fail_on_weakening + gate=all rejected");
        assert!(
            err.contains("fail_on_weakening") && err.contains("all"),
            "{err}"
        );
    }

    #[test]
    fn fix_apply_annotations_mark_non_read_only() {
        let list = list();
        assert_eq!(list.len(), 12);
        for item in &list {
            let name = item["name"].as_str().unwrap_or_default();
            if name == "fix_apply" {
                assert_eq!(item["annotations"]["readOnlyHint"], false);
                assert_eq!(item["annotations"]["destructiveHint"], true);
                assert_eq!(item["annotations"]["idempotentHint"], false);
            } else {
                assert_eq!(item["annotations"]["readOnlyHint"], true, "{name}");
                assert_eq!(item["annotations"]["destructiveHint"], false, "{name}");
                assert_eq!(item["annotations"]["idempotentHint"], true, "{name}");
            }
        }
    }
}
