//! Static MCP tool specifications and parameter tables.

use super::{KindSpec, Param, ParamKind, Place, Tool};
use crate::mcp::budget::{MAX_MAX_OUTPUT_BYTES, MIN_MAX_OUTPUT_BYTES};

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
const ANALYZE_FLAGS: &[&str] = &["flags"];

const AUDIT_KINDS: &[&str] = &["report", "brief", "decisions"];
const AUDIT_REPORT: &[&str] = &["report"];
const AUDIT_BRIEF_OR_DECISIONS: &[&str] = &["brief", "decisions"];
const AUDIT_GATES: &[&str] = &["new-only", "all"];
const AUDIT_WORSENED: &[&str] = &["warn", "error", "off"];
const AUDIT_WEAKENING_KINDS: &[&str] = &[
    "all",
    "test-weakened",
    "threshold-lowered",
    "suppression-added",
    "policy-relaxed",
    "security-check-removed",
];

const INSPECT_KINDS: &[&str] = &["file", "symbol", "impact-closure", "query"];
const INSPECT_FILE_OR_IMPACT: &[&str] = &["file", "impact-closure"];
const INSPECT_SYMBOL: &[&str] = &["symbol"];
const INSPECT_QUERY: &[&str] = &["query"];

const MUTATION_KINDS: &[&str] = &["plan", "inspect", "tasks", "compare"];
const MUTATION_PLAN: &[&str] = &["plan"];
const MUTATION_INSPECT: &[&str] = &["inspect"];
const MUTATION_PLAN_OR_INSPECT: &[&str] = &["plan", "inspect"];
const MUTATION_TASKS: &[&str] = &["tasks"];
const MUTATION_COMPARE: &[&str] = &["compare"];
const MUTATION_TASKS_OR_COMPARE: &[&str] = &["tasks", "compare"];
const MUTATION_TIERS: &[&str] = &["schema", "rebuild", "all"];

const SIMILAR_KINDS: &[&str] = &["find", "inspect"];
const SIMILAR_FIND: &[&str] = &["find"];
const SIMILAR_INSPECT: &[&str] = &["inspect"];

const PROJECT_KINDS: &[&str] = &[
    "info",
    "boundaries",
    "suppressions",
    "affected-tests",
    "api",
    "config",
    "doctor",
    "baseline-prune-preview",
    "cache-status",
];
const PROJECT_SUPPRESSIONS: &[&str] = &["suppressions"];
const PROJECT_TESTS: &[&str] = &["affected-tests"];
const PROJECT_API: &[&str] = &["api"];
const PROJECT_CONFIG: &[&str] = &["config"];
const PROJECT_BASELINE_PRUNE: &[&str] = &["baseline-prune-preview"];

const FIX_RULES: &[&str] = &["deps", "visibility"];

const fn max_output_bytes_param() -> Param {
    Param::new(
        "max_output_bytes",
        ParamKind::Int {
            min: MIN_MAX_OUTPUT_BYTES,
            max: Some(MAX_MAX_OUTPUT_BYTES),
        },
        Place::Special,
        "Maximum UTF-8 byte size for the JSON response (1024 to 16777216, default 524288). \
            Oversized responses return a valid JSON truncation envelope with `next_steps`.",
    )
}

pub(super) const TOOLS: [Tool; 12] = [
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
                "retirement",
                ParamKind::Switch,
                Place::Flag("--retirement"),
                "Attach a structured flag retirement plan. Only for kind `flags`.",
            )
            .for_kinds(ANALYZE_FLAGS),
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
            max_output_bytes_param(),
        ],
        examples: &[
            r#"{"kind": "combined", "summary": true}"#,
            r#"{"kind": "dead-code", "packages": ["app"], "only_rules": ["unused-deps"]}"#,
            r#"{"kind": "flags", "retirement": true}"#,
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
                "fail_on_weakening",
                ParamKind::BoolOrEnumList(AUDIT_WEAKENING_KINDS),
                Place::Flag("--fail-on-weakening"),
                "Fail when weakening signals are detected (`true` for all kinds, or a list of kinds). Only for kind `report`.",
            )
            .for_kinds(AUDIT_REPORT),
            Param::new(
                "worsened",
                ParamKind::Enum(AUDIT_WORSENED),
                Place::Flag("--worsened"),
                "Policy for inherited findings whose metric grew worse (`warn`, `error`, or `off`). Only for kind `report`.",
            )
            .for_kinds(AUDIT_REPORT),
            Param::new(
                "staged",
                ParamKind::Switch,
                Place::Flag("--staged"),
                "Audit the staged git index instead of the working tree.",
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
            max_output_bytes_param(),
        ],
        examples: &[
            r#"{"kind": "report", "base": "origin/main"}"#,
            r#"{"kind": "brief", "base": "origin/main", "max_decisions": 4}"#,
            r#"{"kind": "decisions", "base": "origin/main"}"#,
        ],
    },
    Tool {
        name: "inspect",
        title: "Inspect a file, symbol, impact closure, or workspace graph",
        description: "Inspect one source file (`file`), one Rust symbol (`symbol`), the direct \
            and transitive importers of a file (`impact-closure`), or run read-only graph queries \
            (`query`). When `kind` is omitted, `file`, `symbol`, or `queries`/`query` selects the mode.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: Some(KindSpec {
            values: INSPECT_KINDS,
            required: false,
            description: "Inspect mode: `file`, `symbol`, `impact-closure`, or `query`.",
        }),
        params: &[
            Param::new(
                "file",
                ParamKind::Text,
                Place::Special,
                "Source file path relative to the workspace root. Required for `file` and `impact-closure`.",
            )
            .for_kinds(INSPECT_FILE_OR_IMPACT),
            Param::new(
                "symbol",
                ParamKind::Text,
                Place::Flag("--symbol"),
                "Rust item as `crate::path::item` or `path/file.rs:item`. Required for `symbol`.",
            )
            .for_kinds(INSPECT_SYMBOL),
            Param::new(
                "queries",
                ParamKind::ObjectList,
                Place::Special,
                "Array of read-only graph query objects (`{ op, params? }`). Only for `query`.",
            )
            .for_kinds(INSPECT_QUERY),
            Param::new(
                "query",
                ParamKind::Object,
                Place::Special,
                "Single read-only graph query object (`{ op, params? }`). Only for `query`.",
            )
            .for_kinds(INSPECT_QUERY),
            max_output_bytes_param(),
        ],
        examples: &[
            r#"{"file": "src/lib.rs"}"#,
            r#"{"symbol": "demo::util::greet"}"#,
            r#"{"kind": "impact-closure", "file": "src/util.rs"}"#,
            r#"{"kind": "query", "queries": [{"op": "graph.packages"}]}"#,
        ],
    },
    Tool {
        name: "trace",
        title: "Trace a symbol, call chain, dependency, clone, path, or error trace",
        description: "Show evidence behind a finding or runtime trace. Provide one of `symbol` \
            (optionally with `callers`, `callees`, and `depth`), `dependency` (optionally with \
            `sites: true`), `clone`, `error_trace`, or `from` and `to` for a shortest import path.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: None,
        params: &[
            Param::new(
                "symbol",
                ParamKind::Text,
                Place::Flag("--symbol"),
                "Show references or call chains for this item (`crate::path::item` or `path/file.rs:item`).",
            ),
            Param::new(
                "callers",
                ParamKind::Switch,
                Place::Flag("--callers"),
                "Walk multi-hop callers of `symbol`. Requires `symbol`.",
            ),
            Param::new(
                "callees",
                ParamKind::Switch,
                Place::Flag("--callees"),
                "Walk multi-hop callees of `symbol`. Requires `symbol`.",
            ),
            Param::new(
                "depth",
                ParamKind::Int {
                    min: 1,
                    max: Some(8),
                },
                Place::Flag("--depth"),
                "Maximum traversal depth (1 to 8) for `callers` or `callees`. Requires `symbol`.",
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
                "error_trace",
                ParamKind::Text,
                Place::Special,
                "Raw Rust panic backtrace or rustc diagnostic text (up to 256 KiB) to resolve.",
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
            max_output_bytes_param(),
        ],
        examples: &[
            r#"{"symbol": "demo::util::greet", "callers": true, "depth": 2}"#,
            r#"{"dependency": "serde", "sites": true}"#,
            r#"{"from": "src/main.rs", "to": "src/util.rs"}"#,
            r#"{"error_trace": "error[E0308]: mismatched types\n --> src/main.rs:3:5"}"#,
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
            max_output_bytes_param(),
        ],
        examples: &[
            r#"{"summary": true}"#,
            r#"{"candidates": true, "only_rules": ["command-injection"]}"#,
        ],
    },
    Tool {
        name: "mutation",
        title: "Plan, inspect, extract tasks, or compare mutation reports",
        description: "Read-only mutation planning, inspection, task extraction, and report \
            comparison. Never compiles or runs tests. `plan` lists candidate mutants \
            (`mutation --list`). `inspect` shows one mutant from cached coverage \
            (`mutation --inspect --no-build`). `tasks` extracts open tasks from a saved JSON \
            report (`mutation tasks`). `compare` compares base and head JSON reports \
            (`mutation compare`).",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: Some(KindSpec {
            values: MUTATION_KINDS,
            required: true,
            description: "Required operation: `plan`, `inspect`, `tasks`, or `compare`.",
        }),
        params: &[
            Param::new(
                "package",
                ParamKind::Text,
                Place::Flag("--package"),
                "Target workspace package name. Only for `plan` and `inspect`.",
            )
            .for_kinds(MUTATION_PLAN_OR_INSPECT),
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
            Param::new(
                "from_report",
                ParamKind::Text,
                Place::Flag("--from-report"),
                "Path to a saved mutation JSON report. Required for kind `tasks`.",
            )
            .for_kinds(MUTATION_TASKS),
            Param::new(
                "base_report",
                ParamKind::Text,
                Place::Flag("--base"),
                "Path to the base mutation JSON report. Required for kind `compare`.",
            )
            .for_kinds(MUTATION_COMPARE),
            Param::new(
                "head_report",
                ParamKind::Text,
                Place::Flag("--head"),
                "Path to the head mutation JSON report. Required for kind `compare`.",
            )
            .for_kinds(MUTATION_COMPARE),
            Param::new(
                "verdicts",
                ParamKind::Text,
                Place::Flag("--verdicts"),
                "Path to a JSON verdict document. Only for `tasks` and `compare`.",
            )
            .for_kinds(MUTATION_TASKS_OR_COMPARE),
            Param::new(
                "limit",
                ParamKind::Int { min: 1, max: None },
                Place::Flag("--limit"),
                "Maximum number of tasks to return. Only for kind `tasks`.",
            )
            .for_kinds(MUTATION_TASKS),
            Param::new(
                "file",
                ParamKind::Text,
                Place::Flag("--file"),
                "Restrict tasks to this file or folder. Only for kind `tasks`.",
            )
            .for_kinds(MUTATION_TASKS),
            max_output_bytes_param(),
        ],
        examples: &[
            r#"{"kind": "plan", "files": ["src/lib.rs"]}"#,
            r#"{"kind": "inspect", "mutant_id": "0123456789abcdef"}"#,
            r#"{"kind": "tasks", "from_report": "mutation-report.json", "limit": 10}"#,
            r#"{"kind": "compare", "base_report": "base.json", "head_report": "head.json"}"#,
        ],
    },
    Tool {
        name: "similar_code",
        title: "Find or inspect similar functions",
        description: "Find pairs of functions with similar logic (`find`, default) or inspect \
            candidates from a saved discovery snapshot (`inspect`). Read-only and never fails gates.",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: Some(KindSpec {
            values: SIMILAR_KINDS,
            required: false,
            description: "Operation: `find` (default) or `inspect`.",
        }),
        params: &[
            Param::new(
                "packages",
                ParamKind::List,
                Place::Flag("--package"),
                "Scope search to these workspace members. Only for kind `find`.",
            )
            .for_kinds(SIMILAR_FIND),
            Param::new(
                "changed_since",
                ParamKind::Text,
                Place::Flag("--changed-since"),
                "Scope search to files changed since this git ref. Only for kind `find`.",
            )
            .for_kinds(SIMILAR_FIND),
            Param::new(
                "top",
                ParamKind::Int { min: 0, max: None },
                Place::Flag("--top"),
                "Maximum number of pairs to return. Only for kind `find`.",
            )
            .for_kinds(SIMILAR_FIND),
            Param::new(
                "min_tokens",
                ParamKind::Int {
                    min: 1,
                    max: Some(4_294_967_295),
                },
                Place::Flag("--min-tokens"),
                "Minimum function body size in tokens. Only for kind `find`.",
            )
            .for_kinds(SIMILAR_FIND),
            Param::new(
                "min_score",
                ParamKind::Number { min: 0.0, max: 1.0 },
                Place::Flag("--min-score"),
                "Minimum similarity score from 0 to 1. Only for kind `find`.",
            )
            .for_kinds(SIMILAR_FIND),
            Param::new(
                "cross_crate",
                ParamKind::Switch,
                Place::Flag("--cross-crate"),
                "Return only pairs spanning two different packages. Only for kind `find`.",
            )
            .for_kinds(SIMILAR_FIND),
            Param::new(
                "snapshot",
                ParamKind::Object,
                Place::Special,
                "JSON report object from `similar_code` kind `find`. Required for kind `inspect`.",
            )
            .for_kinds(SIMILAR_INSPECT),
            Param::new(
                "id",
                ParamKind::Text,
                Place::Flag("--id"),
                "Candidate pair id to inspect. Omit to inspect all pairs. Only for kind `inspect`.",
            )
            .for_kinds(SIMILAR_INSPECT),
            max_output_bytes_param(),
        ],
        examples: &[
            r#"{"top": 10, "min_tokens": 25}"#,
            r#"{"kind": "inspect", "snapshot": {"kind": "similar-code", "snapshot": {}, "candidates": []}, "id": "sc_0123456789abcdef"}"#,
        ],
    },
    Tool {
        name: "project",
        title: "Inspect project metadata, config, diagnostics, boundaries, suppressions, tests, or API",
        description: "Read workspace configuration and derived views: `info`, `boundaries`, \
            `suppressions`, `affected-tests`, `api`, `config` (`config show`), `doctor`, \
            `baseline-prune-preview` (`config baselines prune --dry-run`), or `cache-status` \
            (`config cache status`).",
        read_only: true,
        destructive: false,
        idempotent: true,
        kind_spec: Some(KindSpec {
            values: PROJECT_KINDS,
            required: false,
            description: "Project view: `info`, `boundaries`, `suppressions`, `affected-tests`, \
                `api`, `config`, `doctor`, `baseline-prune-preview`, or `cache-status`.",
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
            Param::new(
                "resolved",
                ParamKind::Switch,
                Place::Flag("--resolved"),
                "Include effective severities for every rule and resolved defaults. Only for `config`.",
            )
            .for_kinds(PROJECT_CONFIG),
            Param::new(
                "baseline",
                ParamKind::Text,
                Place::Flag("--baseline"),
                "Path to a baseline file to preview pruning. Only for `baseline-prune-preview`.",
            )
            .for_kinds(PROJECT_BASELINE_PRUNE),
            max_output_bytes_param(),
        ],
        examples: &[
            r#"{"kind": "info"}"#,
            r#"{"kind": "config", "resolved": true}"#,
            r#"{"kind": "doctor"}"#,
            r#"{"kind": "baseline-prune-preview"}"#,
            r#"{"kind": "cache-status"}"#,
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
