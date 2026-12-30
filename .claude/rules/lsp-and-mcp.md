---
paths:
  - "src/lsp/**"
  - "src/mcp/**"
  - "src/rpc.rs"
  - "src/watch/**"
  - "src/runner/retained.rs"
---

# LSP, MCP, and watch constraints

- `src/lsp/` and `src/mcp/` hold no rule logic.
- Each MCP tool in `src/mcp/tools.rs` maps its parameters to CLI command
  arguments and returns the same JSON document as the CLI.
- LSP diagnostics come from the shared static runner, and quick fixes come
  from the planner in `src/fix/`.
- Share input file lists and ignore rules through `src/watch/`, and reuse
  unchanged parses through `src/runner/retained.rs`.
- Keep JSON-RPC framing in `src/rpc.rs` clean: never write non-protocol bytes
  to stdout while serving LSP or MCP.
- Never panic on malformed Rust files or invalid RPC payloads.
