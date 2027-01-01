### Added

- `cargo fallow fix --dry-run --format json` now emits a sealed `plan` and `plan_digest`.
- `cargo fallow fix --plan <PATH>` verifies the plan digest, workspace boundaries, and pre-edit file hashes before applying edits with the build and rollback guard.
- Analysis commands and `audit` now accept `--summary` for counts-only output with `gate_outcomes` and matching exit codes in `human` and `json` (`profile: "summary"`) formats.
