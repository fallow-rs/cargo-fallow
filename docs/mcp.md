# MCP server

`cargo fallow mcp` serves the read-only commands as tools of the
[Model Context Protocol](https://modelcontextprotocol.io). The client starts
the command and sends JSON-RPC messages on stdin. The server writes only
messages to stdout.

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
The server also accepts `--offline`, `--locked` and `--frozen`.

## Tools

| Tool | Parameters | Command |
| --- | --- | --- |
| `analyze` | `kind`, `changed_since`, `packages`, `baseline`, `lean`, and the filters below | `cargo fallow`, or the command of `kind`: `dead-code`, `architecture`, `duplication` or `health` |
| `inspect` | `file` or `symbol` | [`cargo fallow inspect`](lookup.md) |
| `guard` | `files` | [`cargo fallow guard`](lookup.md#check-the-rules-for-file-paths) |
| `trace` | `symbol`, `dependency` or `clone`, or `from` and `to` | [`cargo fallow trace`](trace.md) |
| `explain` | `rule` | [`cargo fallow explain`](output.md) |

- The default `kind` of `analyze` is `combined`. This kind accepts
  `only_analyses`, `skip_analyses` and `preview`. The other kinds accept
  `only_rules` and `skip_rules`.
- `lean` gives a short report without the section of each check.
- A file path is relative to the workspace root. A relative `baseline` starts at
  the folder where the server started, the same as for the command.
- No tool changes a file of the workspace.

## Results

A result has the JSON document of the command in `structuredContent`, and the
same document as text in `content`. The [JSON Schema](output-schema.json)
describes each document.

- A failed gate is a normal result. Read the verdict in `gate_outcomes`.
- `isError` is true when the command gives exit code 2. The document is then
  the [error document](output.md) with a `code` and a `help` text.

The server runs one analysis at a time. A cancelled call that waits does not
start. The server speaks the protocol versions `2025-11-25`, `2025-06-18` and
`2024-11-05`.
