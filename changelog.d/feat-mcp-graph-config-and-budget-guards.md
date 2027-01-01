### Added

- Wire `inspect` (`impact-closure`, `query`), `trace` (`callers`, `callees`, `depth`, `error_trace`), `project` (`config`, `doctor`, `baseline-prune-preview`), and `similar_code` (`inspect`) into `cargo fallow mcp`.
- Add the compile-time `cargo-fallow://schema/output` MCP resource returning the JSON output schema in-process.
- Add `max_output_bytes` context-budget guards to read-only MCP analysis and inspection tools with valid JSON truncation envelopes and structured `next_steps`.

### Changed

- Read-only `cargo fallow mcp` JSON responses over 512 KiB now return a compact truncation envelope by default instead of the full payload. Pass a higher `max_output_bytes` value to request larger payloads.
