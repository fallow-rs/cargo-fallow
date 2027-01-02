### Added

- Add `cargo fallow config cache status`, `config cache prune`, and `config cache clear` to inspect and safely manage the `audit` base-commit cache under `<target_dir>/fallow/audit/`.
- Add `cargo fallow flags --retirement` to attach a structured retirement plan grouped by flag and package in JSON, human, compact, markdown, and `--summary` output.
- Expose read-only `project(kind="cache-status")` and `analyze(kind="flags", retirement=true)` in `cargo fallow mcp`.
