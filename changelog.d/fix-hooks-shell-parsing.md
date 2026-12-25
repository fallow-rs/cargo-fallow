### Fixed

- `cargo fallow hooks` now routes backtick command substitutions, mid-word
  variable expansions, indirect command variables, and wrapped shell forms
  (`env`, `command`, `exec`, `sh -c`, `eval`, `{ ...; }`) through the agent
  gate instead of skipping them.
- The agent gate script now compares `CARGO_FALLOW_GATE_MIN_VERSION` with
  SemVer 2.0.0 rules in bash instead of `sort -V`, so prerelease binaries are
  ordered below final releases and BSD `sort` without `-V` does not block
  commits.
