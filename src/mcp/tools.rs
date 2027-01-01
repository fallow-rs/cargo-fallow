//! Declarative MCP tool manifest, JSON Schema generation, and CLI argument
//! builders.
//!
//! No rule logic lives here. Each tool maps to existing `cargo-fallow`
//! subcommands using `--flag=value` and `--` positional separation so no
//! parameter value can smuggle a CLI flag.

use serde_json::{Map, Value, json};

use super::validate::{did_you_mean, strip_blank_scopes};

/// Resolved action for one validated `tools/call` request.
#[derive(Debug, PartialEq, Eq)]
pub enum ToolAction {
    /// Run a normal `cargo-fallow` command with these arguments.
    Command(Vec<String>),
    /// Return the built-in tool guide in-process without running a command.
    ToolGuide(&'static str),
    /// Write the plan JSON to a private temp file and run `fix --plan=<path>`.
    FixApply(Value),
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
    /// An integer within an inclusive range.
    Int { min: u64, max: Option<u64> },
    /// A finite floating-point number within an inclusive range.
    Number { min: f64, max: f64 },
    /// A JSON object (used by `fix_apply.plan`).
    Object,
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
    /// Handled directly in `Tool::resolve` (not a CLI flag).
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
            ParamKind::Int { min, max } => self.extract_int(value, min, max),
            ParamKind::Number { min, max } => self.extract_number(value, min, max),
            ParamKind::Object => {
                if value.is_object() {
                    Ok(Vec::new())
                } else {
                    Err(format!("`{}` must be a JSON object", self.name))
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

const ANALYZE_KINDS: &[&str] = &[
    "combined",
    "dead-code",
    "architecture",
    "duplication",
    "health",
    "flags",
];
const ANALYZE_COMBINED: &[&str] = &["combined"];
const ANALYZE_NON_COMBINED: &[&str] = &[
    "dead-code",
    "architecture",
    "duplication",
    "health",
    "flags",
];

const AUDIT_KINDS: &[&str] = &["report", "brief", "decisions"];
const AUDIT_REPORT: &[&str] = &["report"];
const AUDIT_BRIEF_OR_DECISIONS: &[&str] = &["brief", "decisions"];
const AUDIT_GATES: &[&str] = &["new-only", "all"];

const MUTATION_KINDS: &[&str] = &["plan", "inspect"];
const MUTATION_PLAN: &[&str] = &["plan"];
const MUTATION_INSPECT: &[&str] = &["inspect"];
const MUTATION_TIERS: &[&str] = &["schema", "rebuild", "all"];

const PROJECT_KINDS: &[&str] = &[
    "info",
    "boundaries",
    "suppressions",
    "affected-tests",
    "api",
];
const PROJECT_SUPPRESSIONS: &[&str] = &["suppressions"];
const PROJECT_TESTS: &[&str] = &["affected-tests"];
const PROJECT_API: &[&str] = &["api"];

const FIX_RULES: &[&str] = &["deps", "visibility"];

const TOOLS: [Tool; 12] = [
    Tool {
        name: "analyze",
        title: "Analyze the workspace",
        description: "Run static analysis and return findings and gate outcomes. Default kind \
            `combined` runs all default checks in one pass. Other kinds run one command: \
            `dead-code`, `architecture`, `duplication`, `health`, or `flags`.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: Some(KindSpec {
            values: ANALYZE_KINDS,
            required: false,
            description: "The analysis command to run.",
        }),
        params: &[
            Param::new(
                "changed_since",
                ParamKind::Text,
                Place::Flag("--changed-since"),
                "Scope findings to files changed since this git ref.",
            ),
            Param::new(
                "base",
                ParamKind::Text,
                Place::Flag("--base"),
                "Alias for `changed_since` and base ref for file-growth checks.",
            ),
            Param::new(
                "packages",
                ParamKind::List,
                Place::Flag("--package"),
                "Scope findings to these workspace members.",
            ),
            Param::new(
                "baseline",
                ParamKind::Text,
                Place::Flag("--baseline"),
                "Compare findings against this baseline file. A relative path starts at the \
                    folder where the server started.",
            ),
            Param::new(
                "no_baseline",
                ParamKind::Switch,
                Place::Flag("--no-baseline"),
                "Ignore the configured baseline file for this run.",
            ),
            Param::new(
                "only_analyses",
                ParamKind::List,
                Place::Flag("--only-analyses"),
                "Run only these analyses. Only for kind `combined`.",
            )
            .for_kinds(ANALYZE_COMBINED),
            Param::new(
                "skip_analyses",
                ParamKind::List,
                Place::Flag("--skip-analyses"),
                "Skip these analyses. Only for kind `combined`.",
            )
            .for_kinds(ANALYZE_COMBINED),
            Param::new(
                "preview",
                ParamKind::Switch,
                Place::Flag("--preview"),
                "Enable opt-in preview rules. Only for kind `combined`.",
            )
            .for_kinds(ANALYZE_COMBINED),
            Param::new(
                "only_rules",
                ParamKind::List,
                Place::Flag("--only-rules"),
                "Report only these rules or rule groups. Not for kind `combined`.",
            )
            .for_kinds(ANALYZE_NON_COMBINED),
            Param::new(
                "skip_rules",
                ParamKind::List,
                Place::Flag("--skip-rules"),
                "Leave out these rules or rule groups. Not for kind `combined`.",
            )
            .for_kinds(ANALYZE_NON_COMBINED),
            Param::new(
                "lean",
                ParamKind::Switch,
                Place::Flag("--lean"),
                "Return a compact summary and findings without per-check sections.",
            ),
            Param::new(
                "summary",
                ParamKind::Switch,
                Place::Flag("--summary"),
                "Return only issue counts and gate outcomes without individual findings.",
            ),
            Param::new(
                "explain",
                ParamKind::Switch,
                Place::Flag("--explain"),
                "Attach `_meta.rules` with rule descriptions and fixes.",
            ),
            Param::new(
                "report_only",
                ParamKind::Switch,
                Place::Flag("--report-only"),
                "Report findings and gate outcomes without enforcing gates.",
            ),
            Param::new(
                "no_findings_gate",
                ParamKind::Switch,
                Place::Flag("--no-findings-gate"),
                "Keep default findings gates advisory while leaving explicit gates active.",
            ),
            Param::new(
                "fail_on_findings",
                ParamKind::Switch,
                Place::Flag("--fail-on-findings"),
                "Promote warning findings to fail gates.",
            ),
        ],
        examples: &[
            r#"{"kind": "combined", "summary": true}"#,
            r#"{"kind": "dead-code", "packages": ["app"], "only_rules": ["unused-deps"]}"#,
            r#"{"kind": "flags"}"#,
        ],
    },
    Tool {
        name: "audit",
        title: "Audit a change against a base commit",
        description: "Judge a branch or working-tree change against a base commit. `report` \
            returns introduced findings, cleared complexity, and a pass/warn/fail verdict. \
            `brief` returns a review brief. `decisions` returns structural decisions.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: Some(KindSpec {
            values: AUDIT_KINDS,
            required: false,
            description: "Audit view: `report`, `brief`, or `decisions`.",
        }),
        params: &[
            Param::new(
                "base",
                ParamKind::Text,
                Place::Flag("--base"),
                "Base git ref to compare against.",
            ),
            Param::new(
                "gate",
                ParamKind::Enum(AUDIT_GATES),
                Place::Flag("--gate"),
                "Findings that count for the verdict (`new-only` or `all`). Only for `report`.",
            )
            .for_kinds(AUDIT_REPORT),
            Param::new(
                "packages",
                ParamKind::List,
                Place::Flag("--package"),
                "Scope audit findings to these workspace members.",
            ),
            Param::new(
                "no_baseline",
                ParamKind::Switch,
                Place::Flag("--no-baseline"),
                "Ignore the configured baseline file for this run.",
            ),
            Param::new(
                "no_cache",
                ParamKind::Switch,
                Place::Flag("--no-cache"),
                "Bypass the base-commit cache for this run.",
            ),
            Param::new(
                "only_analyses",
                ParamKind::List,
                Place::Flag("--only-analyses"),
                "Run only these analyses. Only for kind `report`.",
            )
            .for_kinds(AUDIT_REPORT),
            Param::new(
                "skip_analyses",
                ParamKind::List,
                Place::Flag("--skip-analyses"),
                "Skip these analyses. Only for kind `report`.",
            )
            .for_kinds(AUDIT_REPORT),
            Param::new(
                "summary",
                ParamKind::Switch,
                Place::Flag("--summary"),
                "Return only counts and gate outcomes. Only for kind `report`.",
            )
            .for_kinds(AUDIT_REPORT),
            Param::new(
                "explain",
                ParamKind::Switch,
                Place::Flag("--explain"),
                "Attach `_meta.rules` with rule descriptions and fixes. Only for kind `report`.",
            )
            .for_kinds(AUDIT_REPORT),
            Param::new(
                "report_only",
                ParamKind::Switch,
                Place::Flag("--report-only"),
                "Report audit results without failing gates.",
            ),
            Param::new(
                "fail_on_findings",
                ParamKind::Switch,
                Place::Flag("--fail-on-findings"),
                "Promote warning findings to fail the audit verdict.",
            ),
            Param::new(
                "max_decisions",
                ParamKind::Int {
                    min: 3,
                    max: Some(5),
                },
                Place::Flag("--max-decisions"),
                "Maximum number of decisions (3 to 5). Only for `brief` or `decisions`.",
            )
            .for_kinds(AUDIT_BRIEF_OR_DECISIONS),
        ],
        examples: &[
            r#"{"kind": "report", "base": "origin/main"}"#,
            r#"{"kind": "brief", "base": "origin/main", "max_decisions": 4}"#,
            r#"{"kind": "decisions", "base": "origin/main"}"#,
        ],
    },
    Tool {
        name: "inspect",
        title: "Inspect a file or symbol",
        description: "Show items, references, complexity, hotspots, and active findings for \
            one source file or one Rust symbol. Provide either `file` or `symbol`.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: None,
        params: &[
            Param::new(
                "file",
                ParamKind::Text,
                Place::Flag("--file"),
                "Source file path relative to the workspace root.",
            ),
            Param::new(
                "symbol",
                ParamKind::Text,
                Place::Flag("--symbol"),
                "Rust item as `crate::path::item` or `path/file.rs:item`.",
            ),
        ],
        examples: &[
            r#"{"file": "src/lib.rs"}"#,
            r#"{"symbol": "demo::util::greet"}"#,
        ],
    },
    Tool {
        name: "trace",
        title: "Trace a symbol, dependency, clone, or import path",
        description: "Show evidence behind a finding. Provide one of `symbol`, `dependency` \
            (optionally with `sites: true`), `clone`, or `from` and `to` for a shortest import path.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: None,
        params: &[
            Param::new(
                "symbol",
                ParamKind::Text,
                Place::Flag("--symbol"),
                "Show references to this item (`crate::path::item` or `path/file.rs:item`).",
            ),
            Param::new(
                "dependency",
                ParamKind::Text,
                Place::Flag("--dependency"),
                "Show declarations and uses of this Cargo dependency.",
            ),
            Param::new(
                "sites",
                ParamKind::Switch,
                Place::Flag("--sites"),
                "Include concrete reference sites with column and source text. Requires `dependency`.",
            ),
            Param::new(
                "clone",
                ParamKind::Text,
                Place::Flag("--clone"),
                "Show each copy in the clone group with this fingerprint.",
            ),
            Param::new(
                "from",
                ParamKind::Text,
                Place::PathStart,
                "File, module, or crate where the import path starts.",
            ),
            Param::new(
                "to",
                ParamKind::Text,
                Place::PathEnd,
                "File, module, or crate where the import path ends.",
            ),
        ],
        examples: &[
            r#"{"dependency": "serde", "sites": true}"#,
            r#"{"from": "src/main.rs", "to": "src/util.rs"}"#,
        ],
    },
    Tool {
        name: "guard",
        title: "Check architecture rules for files",
        description: "List architecture boundary rules that apply to existing or proposed files \
            before editing or creating them.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: None,
        params: &[Param::new(
            "files",
            ParamKind::List,
            Place::Positional,
            "Workspace-relative file paths to check.",
        )
        .required()],
        examples: &[r#"{"files": ["src/new_module.rs"]}"#],
    },
    Tool {
        name: "explain",
        title: "Explain a rule or MCP tool",
        description: "Explain one analysis rule (`rule`) or one MCP tool guide (`tool`). \
            Provide either `rule` or `tool`, not both.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: None,
        params: &[
            Param::new(
                "rule",
                ParamKind::Text,
                Place::Positional,
                "Rule id from a finding, for example `unused-dependency`.",
            ),
            Param::new(
                "tool",
                ParamKind::Text,
                Place::Special,
                "MCP tool name to read the built-in usage guide for, for example `analyze`.",
            ),
        ],
        examples: &[
            r#"{"rule": "unused-dependency"}"#,
            r#"{"tool": "fix_apply"}"#,
        ],
    },
    Tool {
        name: "security",
        title: "Scan for security candidates",
        description: "Find production code patterns that may be security defects. Each finding \
            is a candidate to verify.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: None,
        params: &[
            Param::new(
                "candidates",
                ParamKind::Switch,
                Place::Flag("--candidates"),
                "Also include lower-confidence security candidates.",
            ),
            Param::new(
                "only_rules",
                ParamKind::List,
                Place::Flag("--only-rules"),
                "Report only these security rules.",
            ),
            Param::new(
                "skip_rules",
                ParamKind::List,
                Place::Flag("--skip-rules"),
                "Skip these security rules.",
            ),
            Param::new(
                "packages",
                ParamKind::List,
                Place::Flag("--package"),
                "Scope security scan to these workspace members.",
            ),
            Param::new(
                "changed_since",
                ParamKind::Text,
                Place::Flag("--changed-since"),
                "Scope findings to files changed since this git ref.",
            ),
            Param::new(
                "summary",
                ParamKind::Switch,
                Place::Flag("--summary"),
                "Return only counts and gate outcomes.",
            ),
            Param::new(
                "explain",
                ParamKind::Switch,
                Place::Flag("--explain"),
                "Attach `_meta.rules` with rule descriptions and fixes.",
            ),
            Param::new(
                "report_only",
                ParamKind::Switch,
                Place::Flag("--report-only"),
                "Report findings without enforcing gates.",
            ),
            Param::new(
                "fail_on_findings",
                ParamKind::Switch,
                Place::Flag("--fail-on-findings"),
                "Promote warning findings to fail gates.",
            ),
        ],
        examples: &[
            r#"{"summary": true}"#,
            r#"{"candidates": true, "only_rules": ["command-injection"]}"#,
        ],
    },
    Tool {
        name: "mutation",
        title: "Plan or inspect mutation sites",
        description: "Read-only mutation planning and inspection. Never compiles or runs tests. \
            `plan` lists candidate mutants (`mutation --list`). `inspect` shows one mutant from \
            cached coverage (`mutation --inspect --no-build`).",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: Some(KindSpec {
            values: MUTATION_KINDS,
            required: true,
            description: "Required operation: `plan` or `inspect`.",
        }),
        params: &[
            Param::new(
                "package",
                ParamKind::Text,
                Place::Flag("--package"),
                "Target workspace package name.",
            ),
            Param::new(
                "files",
                ParamKind::List,
                Place::Flag("--file"),
                "Restrict planned mutants to these files or folders. Only for kind `plan`.",
            )
            .for_kinds(MUTATION_PLAN),
            Param::new(
                "in_diff",
                ParamKind::Text,
                Place::Flag("--in-diff"),
                "Restrict planned mutants to lines changed since this git ref. Only for `plan`.",
            )
            .for_kinds(MUTATION_PLAN),
            Param::new(
                "tier",
                ParamKind::Enum(MUTATION_TIERS),
                Place::Flag("--tier"),
                "Mutation tier (`schema`, `rebuild`, or `all`). Only for kind `plan`.",
            )
            .for_kinds(MUTATION_PLAN),
            Param::new(
                "mutant_id",
                ParamKind::Text,
                Place::Flag("--inspect"),
                "16-hex-digit mutant id to inspect. Required for kind `inspect`.",
            )
            .for_kinds(MUTATION_INSPECT),
        ],
        examples: &[
            r#"{"kind": "plan", "files": ["src/lib.rs"]}"#,
            r#"{"kind": "inspect", "mutant_id": "0123456789abcdef"}"#,
        ],
    },
    Tool {
        name: "similar_code",
        title: "Find similar functions",
        description: "Find pairs of functions with similar logic under different names or \
            structure. Local search that never fails gates.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: None,
        params: &[
            Param::new(
                "packages",
                ParamKind::List,
                Place::Flag("--package"),
                "Scope search to these workspace members.",
            ),
            Param::new(
                "changed_since",
                ParamKind::Text,
                Place::Flag("--changed-since"),
                "Scope search to files changed since this git ref.",
            ),
            Param::new(
                "top",
                ParamKind::Int { min: 0, max: None },
                Place::Flag("--top"),
                "Maximum number of pairs to return.",
            ),
            Param::new(
                "min_tokens",
                ParamKind::Int {
                    min: 1,
                    max: Some(4_294_967_295),
                },
                Place::Flag("--min-tokens"),
                "Minimum function body size in tokens.",
            ),
            Param::new(
                "min_score",
                ParamKind::Number { min: 0.0, max: 1.0 },
                Place::Flag("--min-score"),
                "Minimum similarity score from 0 to 1.",
            ),
            Param::new(
                "cross_crate",
                ParamKind::Switch,
                Place::Flag("--cross-crate"),
                "Return only pairs spanning two different packages.",
            ),
        ],
        examples: &[r#"{"top": 10, "min_tokens": 25}"#],
    },
    Tool {
        name: "project",
        title: "Inspect project metadata, boundaries, suppressions, tests, or API",
        description: "Read workspace configuration and derived views: `info` (members and \
            targets), `boundaries` (configured boundary rules), `suppressions` (active ignore \
            comments), `affected-tests` (tests selected from a map), or `api` (public API diff).",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: Some(KindSpec {
            values: PROJECT_KINDS,
            required: false,
            description: "Project view: `info`, `boundaries`, `suppressions`, `affected-tests`, or `api`.",
        }),
        params: &[
            Param::new(
                "missing_reason",
                ParamKind::Switch,
                Place::Flag("--missing-reason"),
                "Show only suppressions without a `-- <reason>` note. Only for `suppressions`.",
            )
            .for_kinds(PROJECT_SUPPRESSIONS),
            Param::new(
                "map",
                ParamKind::Text,
                Place::Flag("--map"),
                "Path to a saved test map file. Only for `affected-tests`.",
            )
            .for_kinds(PROJECT_TESTS),
            Param::new(
                "base",
                ParamKind::Text,
                Place::Flag("--base"),
                "Base git ref for public API comparison. Required for kind `api`.",
            )
            .for_kinds(PROJECT_API),
            Param::new(
                "packages",
                ParamKind::List,
                Place::Flag("--package"),
                "Scope public API check to these packages. Only for kind `api`.",
            )
            .for_kinds(PROJECT_API),
            Param::new(
                "public_crate",
                ParamKind::List,
                Place::Flag("--public-crate"),
                "Libraries treated as public API (`*` glob). Only for kind `api`.",
            )
            .for_kinds(PROJECT_API),
            Param::new(
                "all_published",
                ParamKind::Switch,
                Place::Flag("--all-published"),
                "Check every publishable library crate. Only for kind `api`.",
            )
            .for_kinds(PROJECT_API),
        ],
        examples: &[
            r#"{"kind": "info"}"#,
            r#"{"kind": "suppressions", "missing_reason": true}"#,
            r#"{"kind": "api", "base": "origin/main"}"#,
        ],
    },
    Tool {
        name: "fix_preview",
        title: "Preview automatic fixes",
        description: "Compute automatic dependency and visibility fixes without writing files. \
            Returns a `FixReport` with a sealed `plan_digest` and `plan` for `fix_apply`.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: None,
        params: &[
            Param::new(
                "only_rules",
                ParamKind::EnumList(FIX_RULES),
                Place::Flag("--only-rules"),
                "Include only these fix groups (`deps`, `visibility`).",
            ),
            Param::new(
                "skip_rules",
                ParamKind::EnumList(FIX_RULES),
                Place::Flag("--skip-rules"),
                "Skip these fix groups (`deps`, `visibility`).",
            ),
            Param::new(
                "packages",
                ParamKind::List,
                Place::Flag("--package"),
                "Restrict previewed fixes to these workspace members.",
            ),
        ],
        examples: &["{}", r#"{"only_rules": ["deps"], "packages": ["app"]}"#],
    },
    Tool {
        name: "fix_apply",
        title: "Apply a verified fix plan",
        description: "Apply a tamper-evident fix plan produced by `fix_preview`. Verifies the \
            plan digest, rejects symlink escapes or stale files, and rolls back on `cargo check` \
            failure.",
        read_only: false,
        destructive: true,
        idempotent: false,
        kind_spec: None,
        params: &[Param::new(
            "plan",
            ParamKind::Object,
            Place::Special,
            "The full `FixReport` JSON object from `fix_preview`, or its inner `plan` object.",
        )
        .required()],
        examples: &[
            r#"{"plan": {"schema_version": 1, "digest": "...", "files": [], "edits": []}}"#,
        ],
    },
];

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

    /// Validates `arguments` and resolves this call into a [`ToolAction`].
    pub fn resolve(&self, raw_arguments: &Map<String, Value>) -> Result<ToolAction, String> {
        self.check_param_names(raw_arguments)?;
        let arguments = strip_blank_scopes(raw_arguments);
        let kind = self.resolve_kind(&arguments)?;
        self.validate_param_types(&arguments)?;
        self.check_kind_compatibility(kind, &arguments)?;
        self.check_tool_rules(kind, &arguments)?;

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

        self.build_command_args(kind, &arguments)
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

    fn check_tool_rules(
        &self,
        kind: Option<&'static str>,
        arguments: &Map<String, Value>,
    ) -> Result<(), String> {
        match self.name {
            "analyze" => check_analyze_rules(arguments),
            "audit" => check_audit_rules(arguments),
            "inspect" => check_inspect_rules(arguments),
            "trace" => check_trace_rules(arguments),
            "explain" => check_explain_rules(arguments),
            "security" => check_security_rules(arguments),
            "mutation" => check_mutation_rules(kind, arguments),
            "project" => check_project_rules(kind, arguments),
            "fix_preview" => check_conflict(arguments, "only_rules", "skip_rules"),
            _ => Ok(()),
        }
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
            if param.required && values.is_empty() && !matches!(param.kind, ParamKind::Object) {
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

fn command_prefix(tool: &str, kind: Option<&'static str>) -> Vec<String> {
    match (tool, kind) {
        ("analyze", Some("combined") | None) => Vec::new(),
        ("analyze", Some(sub)) => vec![sub.to_owned()],
        ("audit", Some("brief")) => vec!["audit".to_owned(), "--brief".to_owned()],
        ("audit", Some("decisions")) => vec!["audit".to_owned(), "--decisions".to_owned()],
        ("audit", _) => vec!["audit".to_owned()],
        ("mutation", Some("plan")) => vec!["mutation".to_owned(), "--list".to_owned()],
        ("mutation", Some("inspect")) => vec!["mutation".to_owned(), "--no-build".to_owned()],
        ("similar_code", _) => vec!["similar-code".to_owned()],
        ("project", Some("info") | None) => vec!["project".to_owned(), "info".to_owned()],
        ("project", Some("boundaries")) => vec!["project".to_owned(), "boundaries".to_owned()],
        ("project", Some("suppressions")) => vec!["project".to_owned(), "suppressions".to_owned()],
        ("project", Some("affected-tests")) => vec!["tests".to_owned(), "select".to_owned()],
        ("project", Some("api")) => vec!["api".to_owned()],
        ("fix_preview", _) => vec!["fix".to_owned(), "--dry-run".to_owned()],
        _ => vec![tool.to_owned()],
    }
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

fn param_is_active(arguments: &Map<String, Value>, key: &str) -> bool {
    match arguments.get(key) {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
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
    check_conflict(arguments, "summary", "explain")
}

fn check_inspect_rules(arguments: &Map<String, Value>) -> Result<(), String> {
    let has_file = arguments.contains_key("file");
    let has_symbol = arguments.contains_key("symbol");
    match (has_file, has_symbol) {
        (true, true) => Err("Pass either `file` or `symbol`, not both".to_owned()),
        (false, false) => Err("`inspect` requires `file` or `symbol`".to_owned()),
        _ => Ok(()),
    }
}

fn check_trace_rules(arguments: &Map<String, Value>) -> Result<(), String> {
    if param_is_active(arguments, "sites") && !arguments.contains_key("dependency") {
        return Err("`sites` requires `dependency`".to_owned());
    }
    let has_path = arguments.contains_key("from") || arguments.contains_key("to");
    let targets = usize::from(arguments.contains_key("symbol"))
        + usize::from(arguments.contains_key("dependency"))
        + usize::from(arguments.contains_key("clone"))
        + usize::from(has_path);
    match targets {
        0 => Err("`trace` requires `symbol`, `dependency`, `clone`, or `from` and `to`".to_owned()),
        1 => Ok(()),
        _ => Err(
            "Pass only one trace target: `symbol`, `dependency`, `clone`, or `from` and `to`"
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
    if kind == Some("inspect") && !arguments.contains_key("mutant_id") {
        return Err("`mutation` with `kind` = `inspect` requires `mutant_id`".to_owned());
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

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly on unexpected Ok")]
mod tests {
    use super::*;

    fn resolve(tool: &str, arguments: &Value) -> Result<ToolAction, String> {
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
        // Disabled switches and empty lists on incompatible kinds are ignored.
        assert_eq!(
            resolve(
                "analyze",
                &json!({ "kind": "dead-code", "preview": false, "only_analyses": [] })
            ),
            Ok(ToolAction::Command(vec!["dead-code".to_owned()]))
        );
        // Active switches on incompatible kinds and wrong types are rejected.
        let err = resolve("analyze", &json!({ "kind": "dead-code", "preview": true }))
            .expect_err("preview=true invalid for dead-code");
        assert!(err.contains("preview"), "{err}");
        let err = resolve("analyze", &json!({ "kind": "dead-code", "preview": "yes" }))
            .expect_err("wrong type rejected before kind check");
        assert!(err.contains("true or false"), "{err}");

        // explain conflicts with lean and with audit brief/decisions.
        let err = resolve("analyze", &json!({ "lean": true, "explain": true }))
            .expect_err("lean + explain conflict");
        assert!(err.contains("lean") && err.contains("explain"), "{err}");
        for kind in ["brief", "decisions"] {
            let err = resolve("audit", &json!({ "kind": kind, "explain": true }))
                .expect_err("explain invalid on brief/decisions");
            assert!(err.contains("explain"), "{err}");
            assert!(resolve("audit", &json!({ "kind": kind, "explain": false })).is_ok());
        }

        // similar_code accepts top=0 and enforces u32 upper bound on min_tokens.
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
