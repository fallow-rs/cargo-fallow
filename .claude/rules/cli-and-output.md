---
paths:
  - "src/cli/**"
  - "src/render/**"
  - "src/finding.rs"
  - "src/section.rs"
  - "src/report.rs"
  - "src/console.rs"
  - "src/error.rs"
  - "src/schema/**"
  - "docs/output-schema.json"
---

# CLI and output contract

- Preserve exit codes: `0` when no enforced gate failed, `1` when an enforced
  gate failed, and `2` for invalid input or execution errors. `report` exits
  `0` after a successful render and preserves the original gate outcome in
  its summary.
- With `--format json`, write exit code `2` errors as a structured JSON error
  document on stdout, not plain text on stderr.
- Route progress, warnings, and terminal text through `src/console.rs`,
  respecting `--quiet`, `NO_COLOR`, and `CLICOLOR`.
- Keep all output deterministic (sorted findings and keys) with
  workspace-relative `/` paths.
- Preserve `fallow-report-protocol` compatibility, `src/render/saved.rs`
  round-tripping for `report --from`, and `docs/output-schema.json` sync.
- Singular/pluralize dynamic counts in human, markdown, and stderr messages.
- Never install or advertise a binary named `fallow`.
