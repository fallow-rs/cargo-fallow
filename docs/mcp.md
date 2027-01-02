# MCP server

`cargo fallow mcp` exposes workspace analysis commands and compile-time
reference resources over the [Model Context Protocol](https://modelcontextprotocol.io).
The client starts the command and sends JSON-RPC messages on stdin. The server
writes only JSON-RPC messages to stdout.

## Set up a client

Run `cargo fallow setup agent install` to register the MCP server for Claude
Code, Codex, OpenCode, and GitHub Copilot. Add `--user` for user-level
configuration. See [Hooks and agent setup](hooks.md#agent-setup-in-one-step).

To configure a client by hand, install [cargo-fallow](../README.md#install) and
add a stdio server to its configuration. Many clients use this form:

```json
{
  "mcpServers": {
    "cargo-fallow": {
      "command": "cargo-fallow",
      "args": ["mcp"]
    }
  }
}
```

The [editor guide](editors.md#mcp-server) has the form for each editor.

The server analyzes the workspace of its current folder. If the client starts
it in another folder, add `"--manifest-path", "/path/to/Cargo.toml"` to `args`.
The server also accepts `--offline`, `--locked`, and `--frozen`.

## Tools

Every tool except `fix_apply` is read-only (`readOnlyHint: true`,
`destructiveHint: false`, `idempotentHint: true`). `fix_apply` applies a
verified preview plan and declares `readOnlyHint: false`,
`destructiveHint: true`, and `idempotentHint: false`.

| Tool | Key parameters | Command |
| --- | --- | --- |
| `analyze` | `kind` (`combined`, `dead-code`, `architecture`, `duplication`, `health`, `flags`), `retirement`, `changed_since`, `base`, `packages`, `baseline`, `no_baseline`, `lean`, `summary`, `explain`, `report_only`, `no_findings_gate`, `fail_on_findings`, `max_output_bytes` | `cargo fallow`, or the subcommand of `kind` |
| `audit` | `kind` (`report`, `brief`, `decisions`), `base`, `gate`, `packages`, `no_baseline`, `no_cache`, `only_analyses`, `skip_analyses`, `summary`, `explain`, `report_only`, `fail_on_findings`, `fail_on_weakening`, `worsened`, `staged`, `max_decisions`, `max_output_bytes` | [`cargo fallow audit`](audit.md) |
| `inspect` | `kind` (`file`, `symbol`, `impact-closure`, `query`), `file`, `symbol`, `queries`, `query`, `max_output_bytes` | [`cargo fallow inspect`](lookup.md) |
| `trace` | `symbol` (with optional `callers`, `callees`, `depth`), `dependency` (with optional `sites`), `clone`, `error_trace`, or `from` and `to`, `max_output_bytes` | [`cargo fallow trace`](trace.md) |
| `guard` | `files` | [`cargo fallow guard`](lookup.md#check-the-rules-for-file-paths) |
| `explain` | `rule` or `tool` | [`cargo fallow explain`](output.md) or built-in tool guide |
| `security` | `candidates`, `only_rules`, `skip_rules`, `packages`, `changed_since`, `summary`, `explain`, `report_only`, `fail_on_findings`, `max_output_bytes` | `cargo fallow security` |
| `mutation` | `kind` (`plan`, `inspect`, `tasks`, or `compare`, required), `package`, `files`, `in_diff`, `tier`, `mutant_id`, `from_report`, `base_report`, `head_report`, `verdicts`, `limit`, `file`, `max_output_bytes` | Read-only `mutation --list`, `--inspect --no-build`, `mutation tasks`, or `mutation compare` |
| `similar_code` | `kind` (`find`, `inspect`), `packages`, `changed_since`, `top`, `min_tokens`, `min_score`, `cross_crate`, `snapshot`, `id`, `max_output_bytes` | `cargo fallow similar-code` or `similar-code inspect` |
| `project` | `kind` (`info`, `boundaries`, `suppressions`, `affected-tests`, `api`, `config`, `doctor`, `baseline-prune-preview`, `cache-status`), `missing_reason`, `map`, `base`, `packages`, `public_crate`, `all_published`, `resolved`, `baseline`, `max_output_bytes` | `project`, `tests select`, `api`, `config show`, `doctor`, `config baselines prune --dry-run`, or `config cache status` |
| `fix_preview` | `only_rules`, `skip_rules`, `packages` | `cargo fallow fix --dry-run` |
| `fix_apply` | `plan` (full `FixReport` from `fix_preview` or its inner `plan` object) | `cargo fallow fix --plan` |

- `analyze` defaults to `kind: "combined"`. `only_analyses`, `skip_analyses`,
  and `preview` apply only to `combined`. `only_rules` and `skip_rules` apply
  to the other kinds. `retirement` applies only to `flags`.
- `inspect` infers `file`, `symbol`, or `query` when `kind` is omitted. Pass
  `kind: "impact-closure"` with `file` for direct and transitive importers.
  Pass `kind: "query"` with `queries` or `query` for graph queries.
- `trace` supports multi-hop `callers`, `callees`, and `depth` (1 to 8) on
  `symbol`, and raw panic or rustc text in `error_trace` (up to 256 KiB).
- `similar_code` defaults to `kind: "find"`. Pass `kind: "inspect"` with a
  `snapshot` object from `find` and an optional `id` to inspect candidates.
- `project` also exposes read-only `config` (with `resolved`), `doctor`,
  `baseline-prune-preview` (with optional `baseline`), and `cache-status`.
- `mutation` never compiles or runs tests. It supports only read-only `plan`,
  `inspect`, `tasks`, and `compare` operations. It never exposes `recheck` or
  full mutation execution.
- `fix_apply` writes the supplied plan to a private temporary file and runs
  `fix --plan`. That command verifies the plan digest, checks file hashes,
  rejects symlink escapes, and rolls back if `cargo check` fails.
- File paths are relative to the workspace root. A relative `baseline` starts
  at the folder where the server started.
- Blank optional scope strings (`changed_since`, `base`, `baseline`, `in_diff`)
  are stripped before running the command.
- Unknown tool names, parameter names, and enum values return nearest-name
  suggestions.

## Context budget guard

The eight read-only analysis and inspection tools (`analyze`, `audit`,
`inspect`, `trace`, `security`, `mutation`, `similar_code`, `project`) accept
`max_output_bytes` (1024 to 16777216, default 524288). The limit applies to the
JSON payload of successful read-only responses. Error responses stay intact.

When a JSON payload exceeds `max_output_bytes`, both `content` and
`structuredContent` carry a valid JSON truncation envelope that fits within
`max_output_bytes`. The envelope includes `truncated: true`, `actual_bytes`,
`max_output_bytes`, and tool-specific `next_steps`. Optional fields
(`total_issues`, `gate_outcomes`, `healthy`, `summary`) appear when present
and within budget.

## Resources

The server advertises `resources` in `initialize`. It renders all resources
in-process from compile-time metadata without loading the workspace.

| URI | Description |
| --- | --- |
| `cargo-fallow://tools` | Tool manifest with kinds and parameter names |
| `cargo-fallow://task-matrix` | Intent-to-MCP and CLI routing table |
| `cargo-fallow://rules` | Rule registry with check, default severity, summary, and explain URI |
| `cargo-fallow://explain` | Index of all explainable rules |
| `cargo-fallow://schema/output` | JSON Schema (draft 2020-12) for every JSON output document |
| `cargo-fallow://explain/{rule}` | Explanation JSON for one rule |
| `cargo-fallow://tools/{name}` | Usage guide, parameters, and examples for one MCP tool |

## Warm session and results

The worker thread keeps parsed syntax trees across consecutive calls in one
MCP session. When a `.rs` file changes on disk, its content hash changes and
the server parses that file again on the next call.

A tool result places the JSON document in `structuredContent` and the same
JSON text in `content`. The [JSON Schema](output-schema.json) describes each
document.

- A failed gate is a normal result (`isError: false`). Read `gate_outcomes`
  for the verdict.
- `isError` is true when tool arguments fail validation or the command exits
  with code 2.
- The server runs one tool call at a time. A cancelled call that waits does
  not start. The server speaks protocol versions `2025-11-25`, `2025-06-18`,
  and `2024-11-05`.
