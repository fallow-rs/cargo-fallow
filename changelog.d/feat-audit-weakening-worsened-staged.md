### Added

- Detect anti-gaming weakening signals (`test-weakened`, `threshold-lowered`,
  `suppression-added`, `policy-relaxed`, `security-check-removed`) in
  `cargo fallow audit` and enforce them with `--fail-on-weakening [KINDS]`.
- Detect worsened inherited findings in `cargo fallow audit` with `worsened`,
  `base_metric`, `head_metric`, `attribution.worsened_count`, and
  `--worsened <warn|error|off>`.
- Add `--staged` to `cargo fallow audit` to analyze only the staged git index
  (respecting `GIT_INDEX_FILE`) in an isolated temporary tree.
- Expose `fail_on_weakening`, `worsened`, and `staged` on the MCP `audit` tool.
