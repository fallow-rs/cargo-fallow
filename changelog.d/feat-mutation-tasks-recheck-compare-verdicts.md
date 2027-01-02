### Added

- `cargo fallow mutation` now supports `--verdicts <PATH>` to dismiss
  `survived` and `no_coverage` mutants with validated `equivalent` or `ignore`
  verdict documents across runs, `--from-report`, `tasks`, `recheck`, and
  `compare`.
- `cargo fallow mutation tasks` extracts an ordered, read-only list of open
  survivor and uncovered tasks from a saved mutation JSON report with covering
  tests and shell-safe `recheck` commands.
- `cargo fallow mutation recheck` re-executes only targeted mutant ids from a
  saved mutation JSON report, merges the measured outcomes back into the
  report, and atomically writes the merged JSON with `--write-report` or
  `--json-file`.
- `cargo fallow mutation compare` compares `--base <PATH>` and `--head <PATH>`
  saved mutation JSON reports by stable mutant id, reporting new survivors,
  killed survivors, new uncovered mutants, score delta, and the
  `mutation-regression` gate.
- The read-only MCP `mutation` tool now supports `kind: "tasks"` and
  `kind: "compare"`.
