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
| `analyze` | `kind` (`combined`, `dead-code`, `architecture`, `duplication`, `health`, `flags`), `changed_since`, `base`, `packages`, `baseline`, `no_baseline`, `lean`, `summary`, `explain`, `report_only`, `no_findings_gate`, `fail_on_findings` | `cargo fallow`, or the subcommand of `kind` |
| `audit` | `kind` (`report`, `brief`, `decisions`), `base`, `gate`, `packages`, `no_baseline`, `no_cache`, `only_analyses`, `skip_analyses`, `summary`, `explain`, `report_only`, `fail_on_findings`, `max_decisions` | [`cargo fallow audit`](audit.md) |
| `inspect` | `file` or `symbol` | [`cargo fallow inspect`](lookup.md) |
| `trace` | `symbol`, `dependency` (with optional `sites`), `clone`, or `from` and `to` | [`cargo fallow trace`](trace.md) |
| `guard` | `files` | [`cargo fallow guard`](lookup.md#check-the-rules-for-file-paths) |
| `explain` | `rule` or `tool` | [`cargo fallow explain`](output.md) or built-in tool guide |
| `security` | `candidates`, `only_rules`, `skip_rules`, `packages`, `changed_since`, `summary`, `explain`, `report_only`, `fail_on_findings` | `cargo fallow security` |
| `mutation` | `kind` (`plan` or `inspect`, required), `package`, `files`, `in_diff`, `tier`, `mutant_id` | Read-only `mutation --list` or `mutation --inspect --no-build` |
| `similar_code` | `packages`, `changed_since`, `top`, `min_tokens`, `min_score`, `cross_crate` | `cargo fallow similar-code` |
| `project` | `kind` (`info`, `boundaries`, `suppressions`, `affected-tests`, `api`), `missing_reason`, `map`, `base`, `packages`, `public_crate`, `all_published` | `project`, `tests select`, or `api` |
| `fix_preview` | `only_rules`, `skip_rules`, `packages` | `cargo fallow fix --dry-run` |
| `fix_apply` | `plan` (full `FixReport` from `fix_preview` or its inner `plan` object) | `cargo fallow fix --plan` |

- `analyze` defaults to `kind: "combined"`. `only_analyses`, `skip_analyses`,
  and `preview` apply only to `combined`. `only_rules` and `skip_rules` apply
  to the other kinds.
- `mutation` never compiles or runs tests. It supports only read-only `plan`
  and `inspect` operations.
- `fix_apply` writes the supplied plan to a private temporary file and runs
  `fix --plan`. That command verifies the plan digest, checks file hashes,
  rejects symlink escapes, and rolls back if `cargo check` fails.
- File paths are relative to the workspace root. A relative `baseline` starts
  at the folder where the server started.
- Blank optional scope strings (`changed_since`, `base`, `baseline`, `in_diff`)
  are stripped before running the command.
- Unknown tool names, parameter names, and enum values return nearest-name
  suggestions.

## Resources

The server advertises `resources` in `initialize`. It renders all resources
in-process from compile-time metadata without loading the workspace.

| URI | Description |
| --- | --- |
| `cargo-fallow://tools` | Tool manifest with kinds and parameter names |
| `cargo-fallow://task-matrix` | Intent-to-MCP and CLI routing table |
| `cargo-fallow://rules` | Rule registry with check, default severity, summary, and explain URI |
| `cargo-fallow://explain` | Index of all explainable rules |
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
