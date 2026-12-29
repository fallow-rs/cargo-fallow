### Changed

- Each JSON report now has `protocol_version`, `schema_version` and
  `type_aware`, the same header as a report of fallow 4. This includes the
  error document and the reports of `init`, `explain`, `doctor`, `hooks`,
  `agent` and `tests`. `type_aware.enabled` is `true` only when
  `visibility --precise` used rust-analyzer. A reader that refuses an unknown
  member must accept the new members.
- `cargo fallow mutants --from-report` adds the header members that the saved
  report of an older version does not have.
- `docs/output-schema.json` now has the `Severity`, `Action` and `TextEdit`
  definitions of `fallow-report-protocol` 4.1. The definition `Severity`
  replaces `DepsSeverity`, and `ExplainReport` replaces `ExplainRule`.
- `cargo fallow schema` prints the published schema file from the binary. The
  output is the same as before, and the binary is smaller.
