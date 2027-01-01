### Added

- Expand `cargo fallow mcp` to 12 tools: `analyze`, `audit`, `inspect`, `trace`, `guard`, `explain`, `security`, read-only `mutation`, `similar_code`, `project`, `fix_preview`, and `fix_apply`.
- Advertise and serve compile-time MCP resources (`cargo-fallow://tools`, `cargo-fallow://task-matrix`, `cargo-fallow://rules`, `cargo-fallow://explain`) and templates (`cargo-fallow://explain/{rule}`, `cargo-fallow://tools/{name}`) in-process without loading the workspace.
- Add MCP parameter validation with blank-scope stripping, per-kind checks, and nearest-name suggestions (`Did you mean ...?`) for unknown tools, parameters, enum values, rules, and resource URIs.
- Reuse parsed syntax trees across consecutive `cargo fallow mcp` calls with a warm in-process parse session that invalidates when files change on disk.
- Add unwind-safe RAII rollback guards in `fix` so pending file edits and `Cargo.lock` restore automatically if post-write verification panics.
- Update `skills/cargo-fallow/SKILL.md`, generated agent adapters, `README.md`, and `docs/mcp.md` for the expanded MCP server.
