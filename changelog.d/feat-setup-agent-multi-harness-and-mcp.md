### Added

- `cargo fallow setup agent` detects Claude Code, Codex, OpenCode, and GitHub Copilot from project markers, user config folders, and session variables.
- `cargo fallow setup agent` registers the `cargo-fallow` MCP server (`Part::Mcp`) idempotently for each harness. Unrelated servers and TOML comments stay untouched.
- `cargo fallow setup agent install`, `status`, and `uninstall` accept `--user` for user-level skills and MCP entries under `$HOME`, `$CODEX_HOME`, `$XDG_CONFIG_HOME`, and `$COPILOT_HOME`.
